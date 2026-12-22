//! 远程访问（`runode_remote`：手机或配对过的别的电脑经网络连上宿主）跟着宿主活：宿主跑在哪个进程里，
//! 监听就开在哪个进程里，门禁过了的连接经 `Host::connect_pair` 接到宿主上，要远程桌面的接到采集进程上
//! （`screen_process::client::connect_or_explain`），要电脑识别录音的接到 `dictation::remote`，交来图片、视频的接到
//! `media`，手机要管理文件的接到 `files`，别的电脑要读写项目的接到本进程里起的项目服务上（`connect_project`）。开关（配置项
//! `remote-access`）、端口（`remote-access-port`）、给手机看的名字（`remote-access-name`）和在哪听、
//! 经不经互联网（`remote-access-address`）随配置变，几秒内生效。agent 等回答时给手机的推送也在这个进程里发，设置（`remote-access-push`
//! 这几项、`apns-*` 和 `fcm-service-account-file`）同样随配置变。
//!
//! 宿主跑在 app 里时，app 每次应用配置都告诉它；单独跑的宿主
//! （`runode --host`）不管界面，自己读配置文件，文件变了就重读（`follow_config`）。app 连着单独跑的
//! 宿主时不开监听，免得两个进程抢同一个端口。
//!
//! `pairing` 是窗口里的配对设备页在界面上给手机配对的那部分。

pub mod channel;
pub mod files;
#[cfg(windows)]
pub mod firewall;
pub mod media;
pub mod pairing;

use std::{
    path::PathBuf,
    sync::{Arc, Weak, mpsc},
    thread,
    time::{Duration, SystemTime},
};

use gpui::{App, AppContext as _, Task};
use runode_config::Config;
use runode_host::Host;
use runode_protocol::remote::ChannelRefusal;
use runode_remote::{ApnsKey, Bind, Connect, Listen, Options, PushSettings, Service};

use crate::host_client::UnixStream;

/// 盯不了文件时，单独跑的宿主隔多久看一次配置文件、设备表和配对口令；有配对口令在等时也按它看过期没有。
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// 配置要远程访问怎么开；关着时为 `None`。
pub fn wanted(config: &Config) -> Option<Listen> {
    config.remote_access.then(|| {
        let (bind, tunnel) = match config.remote_access_address {
            None => (Bind::All, false),
            Some(addr) if addr.is_unspecified() => (Bind::All, true),
            Some(addr) => (Bind::Addr(addr), false),
        };
        Listen { port: config.remote_access_port, name: config.remote_access_name.clone(), bind, tunnel }
    })
}

/// 远程访问照 `listen` 开着（为空时关着），推送照配置 `config` 设。
pub fn apply(service: &Service, listen: Option<Listen>, config: &Config) {
    service.set(listen);
    service.set_push(push_settings(config));
}

/// 配置里推送的设置。直连 APNs 要 `apns-key-file`、`apns-key-id`、`apns-team-id`、`apns-bundle-id`
/// 四项都配了，缺几项时不直连，记一条警告。
fn push_settings(config: &Config) -> PushSettings {
    let key = [&config.apns_key_file, &config.apns_key_id, &config.apns_team_id, &config.apns_bundle_id];
    let direct = match key {
        [Some(file), Some(key_id), Some(team_id), Some(bundle)] => Some(ApnsKey {
            key_file: runode_paths::Dirs::from_env().expand_home(file),
            key_id: key_id.clone(),
            team_id: team_id.clone(),
            bundle: bundle.clone(),
        }),
        [None, None, None, None] => None,
        _ => {
            tracing::warn!(
                "apns-key-file, apns-key-id, apns-team-id and apns-bundle-id go together; not pushing straight to APNs"
            );
            None
        }
    };
    PushSettings {
        enabled: config.remote_access_push,
        text: config.remote_access_push_text,
        done: config.remote_access_push_done,
        delay: config.remote_access_push_delay,
        direct,
        fcm_account: config
            .fcm_service_account_file
            .as_ref()
            .map(|file| runode_paths::Dirs::from_env().expand_home(file)),
        ..PushSettings::default()
    }
}

/// 在后台发一次测试推送（`runode_remote::send_test_push`），用这时全局配置里的推送设置，推送开没开都发。回推到了
/// 几台；一台都没推到时回给用户看的那句话。
pub fn send_test_push(cx: &App) -> Task<Result<usize, String>> {
    let dirs = runode_paths::Dirs::from_env();
    let settings = push_settings(&cx.global::<crate::config::AppConfig>().0);
    let content = runode_remote::TestPush {
        title: rust_i18n::t!("settings.test_push.push_title").into_owned(),
        lines: vec![rust_i18n::t!("settings.test_push.push_line").into_owned()],
    };
    cx.background_spawn(async move {
        match runode_remote::send_test_push(&dirs, &settings, &content) {
            Ok(0) => {
                // 配对了手机却没有登记时，要用户去手机上重连、看原因，和还没配对分开提示。
                let paired = runode_remote::list_devices(&dirs)
                    .is_ok_and(|devices| devices.iter().any(|device| device.kind.is_mobile()));
                let key = if paired { "settings.test_push.not_registered" } else { "settings.test_push.no_phone" };
                Err(rust_i18n::t!(key).into_owned())
            }
            Ok(count) => Ok(count),
            Err(err) => Err(rust_i18n::t!("settings.test_push.failed", err = err).into_owned()),
        }
    })
}

/// 门禁过了的连接接到 `host` 上的远程访问，先关着，由调用方按配置 `apply`。起不了后台线程时
/// 记日志，返回 `None`。
pub fn service(host: &Host) -> Option<Service> {
    let host = host.clone();
    let connect: Connect = Arc::new(move || host.connect_pair());
    let options = Options {
        dirs: runode_paths::Dirs::from_env(),
        port: 0,
        bind: Bind::All,
        host_name: None,
        advertise: true,
        tunnel: false,
        connect,
        connect_screen: Arc::new(crate::screen_process::client::connect_or_explain),
        connect_speech: Arc::new(crate::dictation::remote::connect),
        connect_media: Arc::new(media::connect),
        connect_files: Arc::new(files::connect),
        connect_project: Some(Arc::new(connect_project)),
    };
    Service::start(options).map_err(|err| tracing::warn!("cannot start remote access: {err}")).ok()
}

/// 配对过的电脑要读写这台电脑上的项目：对面的构建 `build` 和这边的相同时开一对 socket，另一头起线程跑
/// 项目服务（`project_host::serve`），对面断开时线程结束；构建不同时回这边的构建，项目那套协议不管兼容。
fn connect_project(build: &str) -> Result<UnixStream, ChannelRefusal> {
    let ours = env!("RUNODE_BUILD");
    if build != ours {
        return Err(ChannelRefusal::BuildMismatch { build: ours.into() });
    }
    let unavailable = |err: std::io::Error| ChannelRefusal::Unavailable { message: err.to_string() };
    let (ours, theirs) = UnixStream::pair().map_err(unavailable)?;
    let output = theirs.try_clone().map_err(unavailable)?;
    thread::Builder::new()
        .name("remote-project".into())
        .spawn(move || crate::project_host::serve::serve_on(theirs, output))
        .map_err(unavailable)?;
    Ok(ours)
}

/// 单独跑的宿主的远程访问：读一遍配置定下开不开，之后在后台线程里盯着配置文件，变了就重读。返回的
/// `Following` 丢掉时监听停下，看配置的线程随之结束。
///
/// 同一个线程也盯着设备表和配对口令，重新判断宿主空闲时要不要留着（`Host::set_stay_up`）：
/// 开着远程访问、又有手机可能连上来时不因空闲退出，不然手机连不上来开新会话。
pub fn follow_config(host: &Host) -> Option<Following> {
    let service = Arc::new(service(host)?);
    // 宿主进程里没有界面，系统外观无从知道；远程访问的两项和主题无关，按深色读即可。读之前先取各配置
    // 文件的修改时间：读的时候、开始盯之前有人改了，看配置的线程头一轮就重读。
    let before = crate::config::watch_stamp(&Config::default());
    let config = Config::load(true);
    let seen = crate::config::seen_after(&before, &config);
    let dirs = runode_paths::Dirs::from_env();
    apply(&service, wanted(&config), &config);
    let mut stay = StayUp::default();
    host.set_stay_up(stay.check(&config, &dirs));
    let weak = Arc::downgrade(&service);
    let host = host.clone();
    let (wake, events) = mpsc::channel();
    let watch_wake = wake.clone();
    let spawned = thread::Builder::new()
        .name("remote-access-config".into())
        .spawn(move || watch(&weak, &host, &dirs, (config, seen), stay, watch_wake, &events));
    if let Err(err) = spawned {
        tracing::warn!("cannot follow the config for remote access, keeping what it says now: {err}");
    }
    Some(Following { service: Some(service), wake })
}

/// `follow_config` 开着的远程访问。
pub struct Following {
    service: Option<Arc<Service>>,
    /// 叫醒看配置的线程；它平时等着文件的动静，不定时醒。
    wake: mpsc::Sender<()>,
}

impl Drop for Following {
    fn drop(&mut self) {
        // 先放掉监听，再叫醒看配置的线程，它看到监听没了就结束。
        drop(self.service.take());
        self.wake.send(()).ok();
    }
}

/// `loaded` 是 `follow_config` 读出的配置和读之前各配置文件的修改时间。
fn watch(
    service: &Weak<Service>,
    host: &Host,
    dirs: &runode_paths::Dirs,
    loaded: (Config, crate::config::Stamps),
    mut stay: StayUp,
    wake: mpsc::Sender<()>,
    events: &mpsc::Receiver<()>,
) {
    let mut files = crate::config::FileWatch::new(move || {
        wake.send(()).ok();
    })
    .inspect_err(|err| {
        tracing::warn!("cannot watch the files remote access follows, checking them every second: {err}")
    })
    .ok();
    let (mut config, mut seen) = loaded;
    // 刚开始盯时先看一遍，盯上之前改的也不漏。
    let mut wait = false;
    let mut coverage = Coverage::default();
    loop {
        // 有目录没盯上（`FileWatch::follow` 下一轮再试）时不能只等动静，按时醒来再试。
        let mut covered = false;
        let mut fresh = false;
        if let Some(files) = &mut files {
            let mut paths = config.watch_paths();
            paths.extend(dirs.remote_access_devices_file());
            paths.extend(dirs.remote_access_pairing_file());
            covered = files.follow(&paths);
            fresh = coverage.newly_covered(files.watching(), covered);
        }
        // 刚盯全或者盯上了新目录时先比一遍再等；等着的配对口令过期时文件不变，也要按时看一眼。
        let woken = if !wait || fresh {
            false
        } else if covered && !stay.awaiting_pairing() {
            events.recv().is_ok()
        } else {
            events.recv_timeout(WATCH_INTERVAL).is_ok()
        };
        wait = true;
        if woken {
            thread::sleep(crate::config::WATCH_DEBOUNCE);
            while events.try_recv().is_ok() {}
        }
        let Some(service) = service.upgrade() else { return };
        let stamp = crate::config::watch_stamp(&config);
        if stamp != seen {
            config = Config::load(true);
            // 重读可能引入新的文件（比如换了主题），按新配置重新记录；读之前就盯着的用读之前取的
            // 时间，读的时候有人写进来下一轮照样重读。
            seen = crate::config::seen_after(&stamp, &config);
            apply(&service, wanted(&config), &config);
        }
        host.set_stay_up(stay.check(&config, dirs));
    }
}

/// 看配置的线程上一轮盯全时盯着的目录（`FileWatch::watching`）。
#[derive(Default)]
struct Coverage(Option<Vec<PathBuf>>);

impl Coverage {
    /// 这一轮要盯的都盯上了（`covered`），盯着的目录 `dirs` 上一轮却没盯全、或者不是这些：盯上之前在
    /// 新盯的目录里改的不会再有动静，要先比一遍再等。按目录比不按文件比，因为要盯的文件不变时目录也会变
    /// （文件所在的目录建出来了、符号链接改指别处）。
    fn newly_covered(&mut self, dirs: &[PathBuf], covered: bool) -> bool {
        let fresh = covered && self.0.as_deref() != Some(dirs);
        self.0 = covered.then(|| dirs.to_vec());
        fresh
    }
}

/// 文件的修改时刻和大小；没变时不必重新读。
type FileStamp = (SystemTime, u64);

fn file_stamp(path: Option<PathBuf>) -> Option<FileStamp> {
    let meta = std::fs::metadata(path?).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// 单独跑的宿主空闲时要不要留着。记着上次读设备表、配对口令文件时它们的样子和读出的
/// 结论，文件没变就不再读。
#[derive(Default)]
struct StayUp {
    devices: Option<(Option<FileStamp>, bool)>,
    pairing: Option<(Option<FileStamp>, bool)>,
}

impl StayUp {
    /// 配置开着远程访问，而且有配对过的设备，或者有还在等设备的配对口令（`runode remote pair` 正在等）。
    fn check(&mut self, config: &Config, dirs: &runode_paths::Dirs) -> bool {
        if !config.remote_access {
            self.pairing = None;
            return false;
        }
        let devices = file_stamp(dirs.remote_access_devices_file());
        let has_devices = match self.devices {
            Some((seen, has)) if seen == devices => has,
            _ => runode_remote::list_devices(dirs).is_ok_and(|devices| !devices.is_empty()),
        };
        self.devices = Some((devices, has_devices));
        // 等着的口令到点就过期，文件却不变，所以在等时每次都读。
        let pairing = file_stamp(dirs.remote_access_pairing_file());
        let pending = match self.pairing {
            Some((seen, false)) if seen == pairing => false,
            _ => runode_remote::pairing_pending(dirs),
        };
        self.pairing = Some((pairing, pending));
        has_devices || pending
    }

    /// 上次看时有配对口令在等。
    fn awaiting_pairing(&self) -> bool {
        matches!(self.pairing, Some((_, true)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_are_served_only_to_the_same_build() {
        let ours = env!("RUNODE_BUILD");
        assert_eq!(connect_project("别的构建").err(), Some(ChannelRefusal::BuildMismatch { build: ours.into() }));
        let stream = connect_project(ours).unwrap();
        // 对面一断开，项目服务读到结尾就结束，这头随之读到结尾。
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(std::io::Read::read(&mut &stream, &mut [0u8; 16]).unwrap(), 0);
    }

    #[test]
    fn the_default_port_is_the_protocol_default() {
        assert_eq!(Config::default().remote_access_port, runode_protocol::remote::DEFAULT_PORT);
        assert_eq!(wanted(&Config::default()), None);
        let config = Config { remote_access: true, remote_access_port: 9000, ..Config::default() };
        assert_eq!(wanted(&config).map(|listen| listen.port), Some(9000));
    }

    #[test]
    fn only_the_unspecified_address_reaches_over_the_internet() {
        let reach = |address: Option<&str>| {
            let config = Config {
                remote_access: true,
                remote_access_address: address.map(|addr| addr.parse().unwrap()),
                ..Config::default()
            };
            wanted(&config).map(|listen| (listen.bind, listen.tunnel)).unwrap()
        };
        assert_eq!(reach(None), (Bind::All, false));
        assert_eq!(reach(Some("0.0.0.0")), (Bind::All, true));
        assert_eq!(reach(Some("::")), (Bind::All, true));
        assert_eq!(reach(Some("10.0.0.10")), (Bind::Addr("10.0.0.10".parse().unwrap()), false));
    }

    #[test]
    fn push_settings_follow_the_config() {
        assert_eq!(push_settings(&Config::default()), PushSettings::default());
        let config = Config {
            apns_key_file: Some("/keys/AuthKey_X.p8".into()),
            apns_key_id: Some("X".into()),
            apns_team_id: Some("T".into()),
            apns_bundle_id: Some("cn.example.app".into()),
            fcm_service_account_file: Some("/keys/firebase-adminsdk.json".into()),
            remote_access_push_text: false,
            remote_access_push_done: false,
            ..Config::default()
        };
        let settings = push_settings(&config);
        assert!(!settings.text && !settings.done);
        assert_eq!(settings.fcm_account.as_deref(), Some(std::path::Path::new("/keys/firebase-adminsdk.json")));
        let key = settings.direct.unwrap();
        assert_eq!((key.key_file.to_str(), key.bundle.as_str()), (Some("/keys/AuthKey_X.p8"), "cn.example.app"));
        // 缺了一项不直连。
        assert_eq!(push_settings(&Config { apns_team_id: None, ..config }).direct, None);
    }

    /// 目录先盯不上、改了文件以后才盯上，这之间的改动没有动静：盯上的那一轮要先比一遍，不能直接干等。
    #[test]
    fn newly_covered_files_are_checked_before_waiting() {
        let mut coverage = Coverage::default();
        let dirs = vec![PathBuf::from("/config/runode")];
        assert!(!coverage.newly_covered(&dirs, false), "没盯全时按时醒，不用另比");
        assert!(coverage.newly_covered(&dirs, true), "刚盯上");
        assert!(!coverage.newly_covered(&dirs, true), "一直盯着，只等动静");
        let more = vec![PathBuf::from("/config/runode"), PathBuf::from("/config/runode/themes")];
        assert!(coverage.newly_covered(&more, true), "重读的配置引入了新目录里的文件");
        assert!(!coverage.newly_covered(&dirs, false));
        assert!(coverage.newly_covered(&dirs, true), "又盯不上以后再盯上");
    }

    /// 要盯的文件没变，所在的目录建出来以后改盯它：这一轮也要先比一遍，盯上之前在里面写的不会再有动静。
    #[test]
    fn a_newly_created_parent_dir_is_checked_before_waiting() {
        let root = std::env::temp_dir().join(format!("rdr-coverage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths = [root.join("remote/devices.json")];
        let mut files = crate::config::FileWatch::new(|| {}).unwrap();
        let mut coverage = Coverage::default();
        let covered = files.follow(&paths);
        coverage.newly_covered(files.watching(), covered);
        let covered = files.follow(&paths);
        assert!(!coverage.newly_covered(files.watching(), covered));
        std::fs::create_dir(root.join("remote")).unwrap();
        std::fs::write(&paths[0], "[]").unwrap();
        let covered = files.follow(&paths);
        assert!(covered);
        assert!(coverage.newly_covered(files.watching(), covered), "盯的目录变了");
        drop(files);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_host_stays_up_while_a_phone_may_connect() {
        let root = std::env::temp_dir().join(format!("rdr-stay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = runode_paths::Dirs { data: Some(root.join("runode")), ..runode_paths::Dirs::default() };
        let on = Config { remote_access: true, ..Config::default() };
        let off = Config::default();
        // 一直用同一个，文件变了要看得出来，没变时沿用上次的结论。
        let mut stay = StayUp::default();
        // 开着远程访问，但没有配对过的设备、也没人在配对：照旧空闲退出。
        assert!(!stay.check(&on, &dirs));
        assert!(!stay.awaiting_pairing());
        // 正在配对。
        let ticket = runode_remote::PairingTicket::begin(&dirs, Duration::from_secs(60)).unwrap();
        assert!(stay.check(&on, &dirs));
        assert!(stay.awaiting_pairing());
        assert!(!stay.check(&off, &dirs));
        assert!(!stay.awaiting_pairing());
        assert!(stay.check(&on, &dirs));
        drop(ticket);
        assert!(!stay.check(&on, &dirs));
        assert!(!stay.awaiting_pairing());
        // 有配对过的设备。
        let devices = dirs.remote_access_devices_file().unwrap();
        std::fs::write(
            &devices,
            r#"{"version":1,"devices":[{"device_id":"00112233445566778899aabbccddeeff","name":"手机",
                "public_key":"BA","paired_at":1,"last_seen":1}]}"#,
        )
        .unwrap();
        assert!(stay.check(&on, &dirs));
        assert!(stay.check(&on, &dirs));
        assert!(!stay.check(&off, &dirs));
        // 设备都撤销了。
        std::fs::write(&devices, r#"{"version":1,"devices":[]}"#).unwrap();
        assert!(!stay.check(&on, &dirs));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
