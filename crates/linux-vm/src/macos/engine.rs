//! 引擎：按需开机，没人用就关机，把里面开着的端口在这台电脑上打开。

use std::{
    cell::OnceCell,
    fs::{self, File},
    io::{self, BufReader},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsExcludedFromBackupKey};
use runode_types::engine::{EnginePhase, EngineSettings, EngineStatus, RefusedPort};

use super::{
    forward::Forwards,
    machine::{Config, Directory, Machine, has_rosetta, random_address},
};
use crate::{
    packages::{self, Package},
    wire::{self, Open, Order, Report, Service, Share, Start, Transport, read_line, write_line},
};

/// 开机到 dockerd 能连最多等多久。头一次要建文件系统，盘上东西多时 dockerd 也起得慢。
const START_LIMIT: Duration = Duration::from_secs(90);

/// 请它关机以后最多等多久，过了就断电。里面停容器、停服务各有自己的时限，加起来比这短。
const STOP_LIMIT: Duration = Duration::from_secs(55);

/// 开着机时隔多久看一次电脑有没有睡过。
const CLOCK_CHECK: Duration = Duration::from_secs(30);

/// 共享进去的目录：写在 `docker run -v` 里的路径多半在这几处下面，按原来的路径挂。
const SHARED: [&str; 4] = ["/Users", "/Volumes", "/private/tmp", "/private/var/folders"];

const TOOLS_TAG: &str = "tools";
const ROSETTA_TAG: &str = "rosetta";

/// 照一份设置还要下载什么。
type Wanted = Box<dyn Fn(&EngineSettings) -> Vec<Package> + Send + Sync>;

/// 收到 k3s 的 kubeconfig。
type Told = Box<dyn Fn(&str) -> io::Result<()> + Send + Sync>;

/// 引擎的东西都放在哪里，要什么。
pub struct Options {
    /// 放着下载的文件、数据盘和 `daemon.json` 的目录。
    pub root: PathBuf,
    /// 虚拟机控制台的日志，每次开机从头写。
    pub console: PathBuf,
    /// 除了虚拟机自己要的，照这份设置还要一起下载的。
    pub tools: Wanted,
    /// 要用的都下载好了，正要开机：让用户的 docker 找得到它。没办成也照样开机。
    pub installed: Box<dyn Fn() -> io::Result<()> + Send + Sync>,
    /// 先试国内的下载源。
    pub china_first: bool,
    /// k3s 能连了：照它的 kubeconfig 让用户的 kubectl 找得到它。
    pub kubeconfig: Told,
}

pub struct Engine {
    options: Options,
    state: Mutex<State>,
    changed: Condvar,
    /// 不要再下载了。
    cancel: AtomicBool,
    /// 占着它才下载：开机的和加 k3s 的下到同一个文件里。
    installing: Mutex<()>,
}

struct State {
    settings: EngineSettings,
    status: EngineStatus,
    machine: Option<Arc<Machine>>,
    /// 管着整台机器的那条连接，往上写 `Order`。
    control: Option<UnixStream>,
    /// 吩咐过它跑 k3s。
    kubernetes: bool,
    /// 有一个线程在 `Engine::add_kubernetes` 里。
    adding_kubernetes: bool,
    /// 它跑着的 k3s 的 kubeconfig。
    kubeconfig: Option<String>,
    forwards: Option<Forwards>,
    /// 有几条外来的连接开着。
    uses: usize,
    /// 从什么时候起没人用，有人在用时为空。
    idle_since: Option<Instant>,
    stopping_since: Option<Instant>,
}

impl State {
    fn order(&self, order: &Order) {
        if let Some(control) = &self.control
            && let Err(err) = write_line(control, order)
        {
            tracing::warn!("cannot tell the virtual machine: {err}");
        }
    }

    /// 有没有人在用变了以后，重新算从什么时候起空闲。
    fn note_use(&mut self) {
        let idle = self.status.phase == EnginePhase::On && self.uses == 0 && self.status.containers == 0;
        self.idle_since = idle.then(|| self.idle_since.unwrap_or_else(Instant::now));
    }

    /// 离该关机还有多久，不会关时为空。
    fn until_idle(&self) -> Option<Duration> {
        let limit = Duration::from_secs(u64::from(self.settings.idle_minutes) * 60);
        (!limit.is_zero()).then_some(limit.saturating_sub(self.idle_since?.elapsed()))
    }
}

/// 一条外来的连接开着，放掉时算用完了。
pub struct Use(Arc<Engine>);

impl Drop for Use {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.uses -= 1;
        state.note_use();
        drop(state);
        self.0.changed.notify_all();
    }
}

impl Engine {
    pub fn new(options: Options, settings: EngineSettings) -> Arc<Self> {
        let state = State {
            settings,
            status: EngineStatus::default(),
            machine: None,
            control: None,
            kubernetes: false,
            adding_kubernetes: false,
            kubeconfig: None,
            forwards: None,
            uses: 0,
            idle_since: None,
            stopping_since: None,
        };
        Arc::new(Self {
            options,
            state: Mutex::new(state),
            changed: Condvar::new(),
            cancel: AtomicBool::new(false),
            installing: Mutex::new(()),
        })
    }

    pub fn status(&self) -> EngineStatus {
        self.lock().status.clone()
    }

    /// 等到和 `seen` 不一样，最多等 `limit`，返回现在的。
    pub fn wait_change(&self, seen: &EngineStatus, limit: Duration) -> EngineStatus {
        let same = |state: &mut State| state.status == *seen;
        let waited = self.changed.wait_timeout_while(self.lock(), limit, same);
        waited.unwrap_or_else(PoisonError::into_inner).0.status.clone()
    }

    /// 换设置。
    pub fn set(self: &Arc<Self>, settings: EngineSettings) {
        let mut state = self.lock();
        state.settings = settings;
        self.fit_kubernetes(&mut state);
        let unlinked = state.status.kubectl_unlinked.is_some();
        let config = state.kubeconfig.clone().filter(|_| unlinked);
        drop(state);
        self.changed.notify_all();
        // 上次没办成的，用户可能已经把挡着的挪开了。
        if let Some(config) = config {
            self.link_kubernetes(&config);
        }
    }

    /// 让用户的 kubectl 找得到 k3s，之后才说它能连了。
    fn link_kubernetes(&self, config: &str) {
        let linked = (self.options.kubeconfig)(config);
        let mut state = self.lock();
        if state.kubernetes {
            state.status.kubernetes = true;
            state.status.kubernetes_problem = None;
            state.status.kubectl_unlinked = linked.err().map(|err| err.to_string());
        }
        drop(state);
        self.changed.notify_all();
    }

    /// 开着机时，让里面照设置跑或者不跑 k3s。
    fn fit_kubernetes(self: &Arc<Self>, state: &mut State) {
        let wanted = state.settings.kubernetes;
        if state.status.phase != EnginePhase::On || state.kubernetes == wanted {
            return;
        }
        state.status.kubernetes_problem = None;
        if !wanted {
            (state.kubernetes, state.kubeconfig) = (false, None);
            (state.status.kubernetes, state.status.kubectl_unlinked) = (false, None);
            state.order(&Order::Kubernetes(false));
        } else if !std::mem::replace(&mut state.adding_kubernetes, true) {
            let engine = Arc::clone(self);
            thread::spawn(move || engine.add_kubernetes());
        }
    }

    /// 开着机时打开 k3s，没下载过的先下载。
    fn add_kubernetes(&self) {
        let settings = self.lock().settings;
        let installed = self.install(&settings);
        let mut state = self.lock();
        state.adding_kubernetes = false;
        // 在开机时，下载到哪了由开机的写。
        if state.status.phase != EnginePhase::Starting {
            state.status.download = None;
        }
        // 下载的时候可能关了机，关了又开，或者又不要它了。
        if state.status.phase == EnginePhase::On && state.settings.kubernetes && !state.kubernetes {
            match installed {
                Ok(()) => {
                    state.kubernetes = true;
                    state.order(&Order::Kubernetes(true));
                }
                Err(err) => state.status.kubernetes_problem = Some(err.to_string()),
            }
        }
        drop(state);
        self.changed.notify_all();
    }

    /// 下载照 `settings` 要用、还没有的。
    fn install(&self, settings: &EngineSettings) -> io::Result<()> {
        let _alone = self.installing.lock().unwrap_or_else(PoisonError::into_inner);
        let mut wanted = vec![Package::Image];
        if settings.kubernetes {
            wanted.push(Package::K3s);
        }
        wanted.extend((self.options.tools)(settings));
        packages::install(&wanted, &self.options.root, self.options.china_first, &self.cancel, &|download| {
            let mut state = self.lock();
            // 虚拟机自己停了以后，还没下完的不算在启动。
            if matches!(state.status.phase, EnginePhase::Starting | EnginePhase::On) {
                state.status.download = Some(download);
                self.changed.notify_all();
            }
        })
    }

    /// 开机，等到 dockerd 能连；已经开着时马上返回。
    pub fn start(self: &Arc<Self>) -> io::Result<()> {
        let mut deadline = Instant::now() + START_LIMIT;
        let mut state = self.lock();
        let mut asked = false;
        loop {
            match state.status.phase {
                EnginePhase::On => return Ok(()),
                // 看着它开的，却又关着了：没开起来，或者被停下了。
                EnginePhase::Off if asked => {
                    let problem = state.status.problem.clone().unwrap_or_else(|| "it was stopped".into());
                    return Err(io::Error::other(problem));
                }
                EnginePhase::Off => {
                    asked = true;
                    self.cancel.store(false, Ordering::Relaxed);
                    state.status = EngineStatus { phase: EnginePhase::Starting, ..EngineStatus::default() };
                    let engine = Arc::clone(self);
                    thread::Builder::new().name("vm-control".into()).spawn(move || engine.run())?;
                    self.changed.notify_all();
                    continue;
                }
                EnginePhase::Starting => asked = true,
                EnginePhase::Stopping => {}
            }
            if state.status.download.is_some() {
                deadline = Instant::now() + START_LIMIT;
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                self.begin_stop(&mut state);
                return Err(io::Error::new(io::ErrorKind::TimedOut, "Docker does not come up"));
            };
            state = self.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// 停掉容器、关机，等它关好。
    pub fn stop(&self) {
        let mut state = self.lock();
        self.begin_stop(&mut state);
        drop(self.changed.wait_while(state, |state| state.status.phase != EnginePhase::Off));
    }

    /// 连进开着的虚拟机，不叫醒关着的。
    pub fn open(&self, open: &Open) -> io::Result<UnixStream> {
        let machine = {
            let state = self.lock();
            let machine = state.machine.clone().filter(|_| state.status.phase == EnginePhase::On);
            machine.ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "the engine is stopped"))?
        };
        connect(&machine, open)
    }

    /// 有一条外来的连接开着，留着它就不算空闲。
    pub fn hold(self: &Arc<Self>) -> Use {
        let mut state = self.lock();
        state.uses += 1;
        state.note_use();
        Use(Arc::clone(self))
    }

    /// 用户的 docker 找不找得到它，找不到时是原因。
    pub fn docker_linked(&self, linked: io::Result<()>) {
        self.lock().status.docker_unlinked = linked.err().map(|err| err.to_string());
        self.changed.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin_stop(&self, state: &mut State) {
        if matches!(state.status.phase, EnginePhase::Starting | EnginePhase::On) {
            state.status.phase = EnginePhase::Stopping;
            state.stopping_since = Some(Instant::now());
            state.idle_since = None;
            state.order(&Order::Shutdown);
            self.cancel.store(true, Ordering::Relaxed);
            self.changed.notify_all();
        }
    }

    /// 从开机到关机。
    fn run(self: &Arc<Self>) {
        let result = self.live();
        let mut state = self.lock();
        if let Err(err) = &result {
            tracing::warn!("the virtual machine stopped: {err}");
        }
        let problem = state.status.problem.take().or_else(|| result.err().map(|err| err.to_string()));
        state.status = EngineStatus { problem, ..EngineStatus::default() };
        (state.machine, state.control, state.forwards) = (None, None, None);
        (state.kubernetes, state.kubeconfig) = (false, None);
        (state.idle_since, state.stopping_since) = (None, None);
        drop(state);
        self.changed.notify_all();
    }

    fn live(self: &Arc<Self>) -> io::Result<()> {
        let settings = self.lock().settings;
        let root = &self.options.root;
        self.install(&settings)?;
        let linked = (self.options.installed)();
        self.docker_linked(linked);
        {
            let mut state = self.lock();
            state.status.download = None;
            if state.status.phase == EnginePhase::Stopping {
                return Ok(());
            }
        }
        self.changed.notify_all();
        let data = data_disk(root);
        prepare_disk(&data, u64::from(settings.disk) << 30)?;
        let daemon_json = match fs::read_to_string(daemon_json(root)) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err),
        };
        let shares: Vec<_> = SHARED.into_iter().filter(|path| fs::metadata(path).is_ok_and(|it| it.is_dir())).collect();
        let shares: Vec<_> = (shares.iter().enumerate())
            .map(|(index, path)| Share { tag: format!("share{index}"), path: (*path).to_owned() })
            .collect();
        let mut directories: Vec<_> = (shares.iter())
            .map(|share| Directory { tag: share.tag.clone(), path: share.path.clone().into(), read_only: false })
            .collect();
        let tools = root.join("tools");
        fs::create_dir_all(&tools)?;
        directories.push(Directory { tag: TOOLS_TAG.into(), path: tools, read_only: true });
        let rosetta = (cfg!(target_arch = "aarch64") && has_rosetta()).then_some(ROSETTA_TAG);
        let (stopped, stop) = mpsc::channel();
        let image = |name: &str| Package::Image.path(root).join(name);
        let machine = Machine::boot(
            Config {
                cpus: settings.cpus as usize,
                memory: u64::from(settings.memory) << 30,
                kernel: &image("kernel"),
                initrd: &image("initrd"),
                root: &image("root.erofs"),
                data: &data,
                network_address: &network_address(&data.with_extension("mac"))?,
                console: File::create(&self.options.console)?,
                shares: directories,
                rosetta,
            },
            stopped,
        )?;
        let machine = Arc::new(machine);
        self.lock().machine = Some(Arc::clone(&machine));
        {
            let (engine, machine) = (Arc::clone(self), Arc::clone(&machine));
            thread::Builder::new().name("vm-watch".into()).spawn(move || engine.watch(&machine))?;
        }
        let start = Start {
            clock: now(),
            shares,
            tools: Some(TOOLS_TAG.into()),
            rosetta: rosetta.map(Into::into),
            daemon_json,
            kubernetes: settings.kubernetes,
        };
        let stop = Stopped { told: stop, reason: OnceCell::new() };
        let listened = self.listen(&machine, &stop, start);
        // 管着它的连接一断，里面自己会关机；关不掉就断电。
        self.lock().control = None;
        if !stop.within(STOP_LIMIT) {
            machine.cut_power();
            stop.within(Duration::from_secs(5));
        }
        if self.lock().status.phase == EnginePhase::Stopping {
            return Ok(());
        }
        let reason = stop.reason().or_else(|| last_words(&self.options.console));
        match (listened, reason) {
            (_, Some(reason)) => Err(io::Error::other(reason)),
            (Err(err), None) => Err(err),
            (Ok(()), None) => Err(io::Error::other("the virtual machine shut down by itself")),
        }
    }

    /// 吩咐它开始，听它说话，直到它关机。
    fn listen(self: &Arc<Self>, machine: &Arc<Machine>, stop: &Stopped, start: Start) -> io::Result<()> {
        let control = loop {
            // 内核还在开机时没人听这个端口。
            match connect(machine, &Open::Control) {
                Ok(control) => break control,
                Err(err) if stop.within(Duration::from_millis(20)) => return Err(err),
                Err(err) if self.lock().status.phase != EnginePhase::Starting => {
                    // 还没有连接能告诉它关机，这时也还没有东西要存。
                    machine.cut_power();
                    return Err(err);
                }
                Err(_) => {}
            }
        };
        {
            let mut state = self.lock();
            state.control = Some(control.try_clone()?);
            state.kubernetes = start.kubernetes;
            state.forwards = Some(self.forwards()?);
            state.order(&Order::Start(start));
            // 还没连上时就让它停的，那时没处吩咐。
            if state.status.phase == EnginePhase::Stopping {
                state.order(&Order::Shutdown);
            }
        }
        let mut reports = BufReader::new(control);
        while let Some(report) = read_line(&mut reports)? {
            self.follow(report)?;
        }
        Ok(())
    }

    fn follow(self: &Arc<Self>, report: Report) -> io::Result<()> {
        let mut state = self.lock();
        match report {
            Report::Hello { version } if version != wire::VERSION => {
                return Err(io::Error::other(format!("the engine image is version {version}")));
            }
            Report::Hello { .. } => return Ok(()),
            Report::Docker => {
                state.status.problem = None;
                if state.status.phase == EnginePhase::Starting {
                    state.status.phase = EnginePhase::On;
                    // 启动的时候可能改过设置。
                    self.fit_kubernetes(&mut state);
                }
            }
            // 吩咐它停之前报的。
            Report::Kubernetes { .. } if !state.kubernetes => {}
            Report::Kubernetes { config } => {
                state.kubeconfig = Some(config.clone());
                drop(state);
                self.link_kubernetes(&config);
                return Ok(());
            }
            Report::Running(running) => {
                state.status.containers = running.containers;
                if let Some(forwards) = &state.forwards {
                    forwards.set(running.ports);
                }
            }
            Report::Failed { what, log } => {
                tracing::warn!("{what:?} quit inside the virtual machine: {log}");
                if what == Service::Kubernetes {
                    state.status.kubernetes_problem = state.kubernetes.then_some(log);
                } else {
                    state.status.problem = Some(log);
                    // 开着开着退出的，里面会再起；开机时就起不来的，多半是配置写错了，再起也一样。
                    if state.status.phase == EnginePhase::Starting {
                        self.begin_stop(&mut state);
                    }
                }
            }
        }
        state.note_use();
        drop(state);
        self.changed.notify_all();
        Ok(())
    }

    fn forwards(self: &Arc<Self>) -> io::Result<Forwards> {
        let (inside, outside) = (Arc::downgrade(self), Arc::downgrade(self));
        let gone = || io::Error::from(io::ErrorKind::NotConnected);
        Forwards::new(Arc::new(move |open| inside.upgrade().ok_or_else(gone)?.open(&open)), move |refused| {
            if let Some(engine) = outside.upgrade() {
                engine.lock().status.refused = (refused.into_iter())
                    .map(|(port, reason)| RefusedPort {
                        port: port.port,
                        udp: port.transport == Transport::Udp,
                        reason,
                    })
                    .collect();
                engine.changed.notify_all();
            }
        })
    }

    /// 开着机时守着：没人用够久了就关机，电脑睡过一觉就对时，关不掉就断电。
    fn watch(&self, machine: &Arc<Machine>) {
        let mut clock = (SystemTime::now(), Instant::now());
        let mut state = self.lock();
        while state.machine.as_ref().is_some_and(|current| Arc::ptr_eq(current, machine)) {
            if state.until_idle() == Some(Duration::ZERO) {
                tracing::info!("nothing uses the virtual machine, shutting it down");
                self.begin_stop(&mut state);
            }
            if state.stopping_since.is_some_and(|since| since.elapsed() > STOP_LIMIT) {
                tracing::warn!("the virtual machine does not shut down, cutting its power");
                machine.cut_power();
                state.stopping_since = None;
            }
            // `Instant` 在电脑睡着时不走，和墙上的钟对不上就是睡过了。
            let (wall, awake) = (clock.0.elapsed().unwrap_or_default(), clock.1.elapsed());
            if wall.abs_diff(awake) > Duration::from_secs(1) {
                state.order(&Order::Clock(now()));
                clock = (SystemTime::now(), Instant::now());
            }
            let wait = state.until_idle().map_or(CLOCK_CHECK, |left| left.min(CLOCK_CHECK));
            state = self.changed.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// 停机的消息只来一次，来过就记着。
struct Stopped {
    told: mpsc::Receiver<Option<String>>,
    reason: OnceCell<Option<String>>,
}

impl Stopped {
    /// 最多等 `limit`，返回停了没有。
    fn within(&self, limit: Duration) -> bool {
        if self.reason.get().is_none()
            && let Ok(reason) = self.told.recv_timeout(limit)
        {
            let _ = self.reason.set(reason);
        }
        self.reason.get().is_some()
    }

    fn reason(&self) -> Option<String> {
        self.reason.get().cloned().flatten()
    }
}

/// 里面在控制台上说的最后一句：它自己关了机、又没来得及经连接说的，原因在这里。
fn last_words(console: &Path) -> Option<String> {
    let text = String::from_utf8_lossy(&fs::read(console).ok()?).into_owned();
    text.lines().rev().find_map(|line| Some(line.trim().strip_prefix("runode: ")?.to_owned()))
}

fn connect(machine: &Machine, open: &Open) -> io::Result<UnixStream> {
    let stream = machine.connect(wire::PORT)?;
    write_line(&stream, open)?;
    Ok(stream)
}

/// 现在的 Unix 时间，毫秒数。
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_millis().try_into().unwrap_or(u64::MAX)
}

/// 数据盘：Docker 的镜像、容器和卷，k3s 的数据。
pub fn data_disk(root: &Path) -> PathBuf {
    root.join("data.img")
}

/// dockerd 的配置文件，用户自己写，可以没有。
pub fn daemon_json(root: &Path) -> PathBuf {
    root.join("daemon.json")
}

/// 这台虚拟机的网卡地址，头一次随机挑一个，以后都用它：系统按它分 IP，IP 一变 k3s 就要重启一次。
fn network_address(path: &Path) -> io::Result<String> {
    if let Ok(address) = fs::read_to_string(path)
        && !address.is_empty()
    {
        return Ok(address);
    }
    let address = random_address();
    fs::write(path, &address)?;
    Ok(address)
}

/// 数据盘没有就建，比 `size` 小就撑大。文件是稀疏的，写了的部分才占地方。
fn prepare_disk(path: &Path, size: u64) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let fresh = !path.exists();
    let disk = runode_paths::private_options().write(true).create(true).truncate(false).open(path)?;
    if disk.metadata()?.len() < size {
        disk.set_len(size)?;
    }
    if fresh {
        // 一有改动整个文件就要重新备份一遍，时间机器的盘很快就满了。
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: 这一项要的就是装着布尔值的 NSNumber。
        let excluded =
            unsafe { url.setResourceValue_forKey_error(Some(&NSNumber::new_bool(true)), NSURLIsExcludedFromBackupKey) };
        if let Err(err) = excluded {
            tracing::warn!("cannot keep the disk out of the backups: {err}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    /// 不下载、不开机的引擎，东西放在 `root`。
    fn engine(root: &Path, installed: impl Fn() -> io::Result<()> + Send + Sync + 'static) -> Arc<Engine> {
        for package in [Package::Image, Package::K3s] {
            packages::pretend_installed(root, package);
        }
        let options = Options {
            console: root.join("console.log"),
            root: root.to_owned(),
            tools: Box::new(|_| Vec::new()),
            installed: Box::new(installed),
            china_first: false,
            kubeconfig: Box::new(|config| if config == "taken" { Err(io::Error::other(config)) } else { Ok(()) }),
        };
        Engine::new(options, EngineSettings { kubernetes: false, ..EngineSettings::for_computer(4, 8) })
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("runode-engine-{name}-{}", std::process::id()))
    }

    #[test]
    fn stopping_it_while_it_starts_does_not_start_it_again() {
        let root = temp("stop");
        let starts = Arc::new(AtomicUsize::new(0));
        let (reached, starting) = mpsc::channel();
        let (go, wait) = mpsc::channel::<()>();
        let (counted, wait) = (Arc::clone(&starts), Mutex::new(wait));
        let engine = engine(&root, move || {
            counted.fetch_add(1, Ordering::Relaxed);
            let _ = reached.send(());
            let _ = wait.lock().unwrap().recv();
            Ok(())
        });
        let start = {
            let engine = Arc::clone(&engine);
            thread::spawn(move || engine.start())
        };
        starting.recv().unwrap();
        let stop = {
            let engine = Arc::clone(&engine);
            thread::spawn(move || engine.stop())
        };
        while engine.status().phase != EnginePhase::Stopping {
            thread::sleep(Duration::from_millis(1));
        }
        drop(go);
        stop.join().unwrap();
        assert!(start.join().unwrap().is_err());
        assert_eq!(starts.load(Ordering::Relaxed), 1);
        assert_eq!(engine.status(), EngineStatus::default());
        fs::remove_dir_all(&root).unwrap();
    }

    /// 等到 `engine` 的情况满足 `reached`。
    fn wait_for(engine: &Engine, reached: impl Fn(&EngineStatus) -> bool) {
        for _ in 0..500 {
            if reached(&engine.status()) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("{:?}", engine.status());
    }

    #[test]
    fn k3s_is_told_once_however_often_the_settings_change() {
        let root = temp("k3s");
        let engine = engine(&root, || Ok(()));
        let (control, inside) = UnixStream::pair().unwrap();
        inside.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut orders = BufReader::new(inside);
        {
            let mut state = engine.lock();
            state.control = Some(control);
            state.status.phase = EnginePhase::On;
        }
        let off = engine.lock().settings;
        let on = |cpus| EngineSettings { kubernetes: true, cpus, ..off };
        // 还在下载时又改了几次。
        let downloading = engine.installing.lock().unwrap();
        for settings in [on(1), on(2), off, on(3)] {
            engine.set(settings);
        }
        drop(downloading);
        wait_for(&engine, |_| engine.lock().kubernetes);
        engine.set(on(4));
        engine.set(off);
        let told: Vec<Order> = (0..2).map(|_| read_line(&mut orders).unwrap().unwrap()).collect();
        assert!(matches!(told[..], [Order::Kubernetes(true), Order::Kubernetes(false)]), "{told:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn each_reason_goes_away_with_what_caused_it() {
        let root = temp("reasons");
        let engine = engine(&root, || Ok(()));
        engine.lock().status.phase = EnginePhase::On;
        engine.docker_linked(Err(io::Error::other("taken")));
        let settings = EngineSettings { kubernetes: true, ..engine.lock().settings };
        engine.set(settings);
        wait_for(&engine, |_| engine.lock().kubernetes);
        let failed = || Report::Failed { what: Service::Kubernetes, log: "quit".into() };
        engine.follow(failed()).unwrap();
        let reasons = |engine: &Engine| {
            let status = engine.status();
            [status.problem, status.kubernetes_problem, status.docker_unlinked, status.kubectl_unlinked]
                .map(|reason| reason.unwrap_or_default())
        };
        assert_eq!(reasons(&engine), ["", "quit", "taken", ""]);
        engine.follow(Report::Kubernetes { config: "taken".into() }).unwrap();
        assert_eq!(reasons(&engine), ["", "", "taken", "taken"]);
        // dockerd 又起来了一次，用户的 docker 还是找不到它。
        engine.follow(Report::Docker).unwrap();
        assert_eq!(reasons(&engine), ["", "", "taken", "taken"]);
        engine.docker_linked(Ok(()));
        engine.follow(failed()).unwrap();
        engine.set(EngineSettings { kubernetes: false, ..settings });
        // 关掉以后才到的不算。
        engine.follow(failed()).unwrap();
        assert_eq!(reasons(&engine), ["", "", "", ""]);
        fs::remove_dir_all(&root).unwrap();
    }
}
