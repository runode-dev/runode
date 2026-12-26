//! 开关小 Linux：起一个一直开着的 `wsl.exe`，它停了小 Linux 也就停了。

use std::{
    fs::File,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpStream},
    process::{ChildStdin, ChildStdout, Stdio},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use runode_types::engine::EngineSettings;
use windows_sys::Win32::System::{
    SystemInformation::{GlobalMemoryStatusEx, IMAGE_FILE_MACHINE_AMD64, MEMORYSTATUSEX},
    Threading::{GetCurrentProcess, IsWow64Process2},
};

use super::{Stream, distro};
use crate::{
    docker_paths,
    engine::Options,
    wire::{Door, Open, Published, Start, knock},
};

/// 里面的程序，和它在 WSL 里跑时的参数。
const GUEST: [&str; 2] = ["/usr/sbin/runode-vm-guest", "--wsl"];

/// 连里面的门、等它答应最多多久。
const CONNECT_LIMIT: Duration = Duration::from_secs(5);

/// 门开了以后最多等多久才连得上：WSL 隔一会儿才看一次里面开了哪些端口，再在这台电脑上也开。
const DOOR_LIMIT: Duration = Duration::from_secs(15);

/// 这台电脑上能不能跑：里面的程序都是 x86-64 的，WSL 只跑和电脑一样架构的。
pub fn supported() -> bool {
    let (mut process, mut native) = (0, 0);
    // SAFETY: 当前进程的句柄一直有效，两个指针指着本地变量。
    let known = unsafe { IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) } != 0;
    known && native == IMAGE_FILE_MACHINE_AMD64
}

/// 这台电脑有几个核、多少内存（GB）。
pub fn computer() -> (u32, u32) {
    let cores = thread::available_parallelism().map_or(1, usize::from);
    let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: 指针指着本地的结构，长度已经填好。
    let known = unsafe { GlobalMemoryStatusEx(&mut memory) } != 0;
    let memory = if known { (memory.ullTotalPhys >> 30).max(1) } else { 1 };
    (cores.try_into().unwrap_or(1), memory.try_into().unwrap_or(1))
}

/// 开着的小 Linux。
pub struct Machine {
    /// 里面那个程序的标准输入输出，拿走了就为空。
    control: Mutex<Option<(ChildStdout, ChildStdin)>>,
    door: OnceLock<Door>,
    /// 里面的程序已经退出。
    gone: Arc<AtomicBool>,
}

/// 起里面的程序，连同要告诉它的。它停下、发行版也停好以后 `stopped` 收到一句。
///
/// shortcut: 核数、内存和磁盘归 WSL 统一管，设置里的不起作用；所有发行版也共用一套网络，别的发行版里也有 dockerd 时
/// 两边会改到同一份防火墙规则，占同样的端口。WSL 能给单个发行版设上限、分开网络时再改
pub fn boot(
    options: &Options,
    _settings: &EngineSettings,
    stopped: mpsc::Sender<Option<String>>,
) -> io::Result<(Machine, Start)> {
    let console = File::create(&options.console)?;
    let tools = options.root.join("tools");
    std::fs::create_dir_all(&tools)?;
    let tools = docker_paths::inside(&tools.to_string_lossy())
        .ok_or_else(|| io::Error::other(format!("WSL cannot read {}", options.root.display())))?;
    // 上次引擎的进程是崩掉的话，里面可能还有东西在跑。WSL 不应答时也在这里就报出来，不等 dockerd。
    distro::terminate()?;
    let mut command = distro::inside(&GUEST);
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(console).spawn()?;
    let gone = Arc::new(AtomicBool::new(false));
    let machine = Machine {
        control: Mutex::new(child.stdout.take().zip(child.stdin.take())),
        door: OnceLock::new(),
        gone: Arc::clone(&gone),
    };
    thread::Builder::new().name("vm-wait".into()).spawn(move || {
        let _ = child.wait();
        gone.store(true, Ordering::Relaxed);
        let _ = distro::terminate();
        let _ = stopped.send(None);
    })?;
    Ok((machine, Start { tools: Some(tools), ..Start::default() }))
}

impl Machine {
    /// 从里面开的门连进去，接到 `open` 说的地方。
    pub fn connect(&self, open: &Open) -> io::Result<Stream> {
        let door = self.door.get().ok_or(io::ErrorKind::NotConnected)?;
        let stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, door.port).into(), CONNECT_LIMIT)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(CONNECT_LIMIT))?;
        knock(&stream, &door.key, open)?;
        stream.set_read_timeout(None)?;
        Ok(Stream::new(stream))
    }

    /// 管着整个小 Linux 的那条连接，读和写的两头，只能拿一次。
    pub fn control(&self) -> io::Result<(Box<dyn Read + Send>, Box<dyn Write + Send>)> {
        let control = self.control.lock().unwrap_or_else(PoisonError::into_inner).take();
        let (read, write) = control.ok_or(io::ErrorKind::BrokenPipe)?;
        Ok((Box::new(read), Box::new(write)))
    }

    /// 以后从 `door` 连进去，等到真的连得上。
    pub fn enter_by(&self, door: Door) -> io::Result<()> {
        let _ = self.door.set(door);
        let deadline = Instant::now() + DOOR_LIMIT;
        loop {
            match self.connect(&Open::Docker) {
                Ok(_) => return Ok(()),
                // 它停了的原因另有地方说。
                Err(_) if self.gone.load(Ordering::Relaxed) => return Ok(()),
                Err(err) if Instant::now() >= deadline => {
                    return Err(io::Error::other(format!(
                        "cannot reach the engine through localhost ({err}); if .wslconfig in your home folder sets \
                         localhostForwarding to false, remove that line, run `wsl --shutdown` and try again"
                    )));
                }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    /// 马上停掉里面的一切。
    pub fn cut_power(&self) {
        thread::spawn(distro::terminate);
    }
}

/// 容器和服务的端口由 WSL 开在这台电脑上，这边没有要开的。
///
/// shortcut: WSL 只转本机的 localhost 上的 TCP，UDP 和局域网里别的电脑连不进来，端口被占着时也不报；有人要用时照 macOS
/// 那样由引擎自己开
pub struct Forwards;

impl Forwards {
    pub fn new(
        _connect: Arc<dyn Fn(Open) -> io::Result<Stream> + Send + Sync>,
        _refused: impl Fn(Vec<(Published, Option<String>)>) + Send + 'static,
    ) -> io::Result<Self> {
        Ok(Self)
    }

    pub fn set(&self, _ports: Vec<Published>) {}
}
