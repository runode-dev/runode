//! `runode remote …`：不经宿主，对着临时目录里远程访问的文件跑。配对要监听方开着，这里开一个只听
//! 回环地址、接不到宿主的监听；配对本身（手机那一侧）由 `runode-remote` 自己的测试管。

mod common;

use std::{path::PathBuf, sync::Arc, thread, time::Duration};

use common::run;
use runode_cli::{Env, exit};
use runode_paths::Dirs;
use runode_protocol::remote::{PAIRING_TTL, PairingUri};
use runode_remote::{Bind, Listener, Options, PairingTicket, list_devices};

const PHONE: &str = "00112233445566778899aabbccddeeff";
const TABLET: &str = "0011ffeeddccbbaa9988776655443322";

/// 一个临时目录，`Env::dirs` 指向它。
struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rnr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn dirs(&self) -> Dirs {
        Dirs::from_vars(|_| Some(self.0.clone().into()))
    }

    fn env(&self) -> Env {
        Env { dirs: self.dirs(), build: "test".into(), ..Env::default() }
    }

    /// 照设备表的格式写两台设备。
    fn write_devices(&self) {
        self.write_device_list(&[(PHONE, "Ethan 的 iPhone", 1, 2), (TABLET, "iPad", 3, 4)]);
        // 第二台记成电脑；第一台照旧表的样子不写种类，读出来是手机。
        let path = self.dirs().remote_access_devices_file().unwrap();
        let json = std::fs::read_to_string(&path).unwrap();
        let json = json.replacen(r#""name":"iPad","#, r#""name":"iPad","kind":"desktop","#, 1);
        std::fs::write(path, json).unwrap();
    }

    /// 照设备表的格式写下这些设备：标识、名字、配对时刻、最后一次连上的时刻。
    fn write_device_list(&self, devices: &[(&str, &str, u64, u64)]) {
        let dir = self.dirs().remote_access_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let key = "BAEIDxYdJCsyOUBHTlVcY2pxeH-GjZSboqmwt77FzNPa4ejv9v0ECxIZICcuNTxDSlFYX2ZtdHuCiZCXnqWss7o";
        let devices: Vec<String> = devices
            .iter()
            .map(|(id, name, paired, seen)| {
                format!(
                    r#"{{"device_id":"{id}","name":"{name}","public_key":"{key}","paired_at":{paired},"last_seen":{seen}}}"#
                )
            })
            .collect();
        let json = format!(r#"{{"version":1,"devices":[{}]}}"#, devices.join(","));
        std::fs::write(self.dirs().remote_access_devices_file().unwrap(), json).unwrap();
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn devices_are_listed_and_revoked_by_prefix() {
    let root = Root::new("devices");
    let env = root.env();
    let (code, out, _) = run("remote devices", &env);
    assert_eq!(code, exit::OK);
    assert!(out.contains("No paired devices"), "{out}");
    root.write_devices();
    let (code, out, _) = run("remote devices", &env);
    assert_eq!(code, exit::OK);
    assert!(out.starts_with("ID "), "{out}");
    let ago = format!("{}d ago", (runode_remote::now_unix() - 1) / 86_400);
    assert_eq!(
        out,
        format!(
            "ID                                NAME             KIND      PAIRED      LAST SEEN\n\
             {PHONE}  Ethan 的 iPhone  phone     {ago}  {ago}\n\
             {TABLET}  iPad             computer  {ago}  {ago}\n"
        )
    );
    assert!(out.contains(PHONE) && out.contains("Ethan 的 iPhone") && out.contains("iPad"), "{out}");
    let (_, json, _) = run("remote devices --json", &env);
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json[1]["device_id"], TABLET);
    assert_eq!((json[0]["kind"].as_str(), json[1]["kind"].as_str()), (Some("mobile"), Some("desktop")));
    // 前缀对上两台时列出来，不撤销。
    let (code, _, err) = run("remote revoke 0011", &env);
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("matches 2 devices"), "{err}");
    let (code, out, _) = run("remote revoke 00112233", &env);
    assert_eq!(code, exit::OK);
    assert!(out.contains("Revoked Ethan 的 iPhone"), "{out}");
    let left = list_devices(&root.dirs()).unwrap();
    assert_eq!(left.iter().map(|device| device.name.as_str()).collect::<Vec<_>>(), ["iPad"]);
    let (code, _, err) = run(&format!("remote revoke {PHONE}"), &env);
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("no paired device"), "{err}");
}

#[test]
fn the_paired_column_is_ten_wide_even_when_short() {
    let root = Root::new("short");
    let now = runode_remote::now_unix();
    root.write_device_list(&[(TABLET, "iPad", now, now)]);
    let (code, out, _) = run("remote devices", &root.env());
    assert_eq!(code, exit::OK);
    assert_eq!(
        out,
        format!(
            "ID                                NAME  KIND      PAIRED      LAST SEEN\n\
             {TABLET}  iPad  phone     just now    just now\n"
        )
    );
}

#[test]
fn pairing_turns_remote_access_on_in_the_config_and_waits_for_the_listener() {
    let root = Root::new("off");
    let env = root.env();
    let pairing = thread::spawn(move || run("remote pair --addr 127.0.0.1", &env));
    // 命令改好配置后在等；监听方（这里是测试）读到配置起来，命令接着出二维码。
    let config = root.dirs().config_file().unwrap();
    for _ in 0..100 {
        if config.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "remote-access = true\n");
    let _listener = Listener::start(Options {
        dirs: root.dirs(),
        port: 0,
        bind: Bind::Loopback,
        host_name: Some("测试的 Mac".into()),
        advertise: false,
        tunnel: false,
        connect: Arc::new(|| Err(std::io::Error::other("no host in this test"))),
        connect_screen: Arc::new(|| Err(std::io::Error::other("no screen in this test"))),
        connect_speech: Arc::new(|| Err(std::io::Error::other("no speech"))),
        connect_media: Arc::new(|| Err(std::io::Error::other("no media"))),
        connect_files: Arc::new(|| Err(std::io::Error::other("no files"))),
        connect_project: None,
    })
    .unwrap();
    let file = root.dirs().remote_access_pairing_file().unwrap();
    for _ in 0..100 {
        if file.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _replacement = PairingTicket::begin(&root.dirs(), PAIRING_TTL).unwrap();
    let (code, out, err) = pairing.join().unwrap();
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("replaced"), "{err}");
    assert!(out.starts_with("Remote access was off: set `remote-access = true` in "), "{out}");
    assert!(out.contains('▀'), "{out}");
}

#[test]
fn pairing_shows_a_code_and_a_link_and_waits() {
    let root = Root::new("pair");
    let listener = Listener::start(Options {
        dirs: root.dirs(),
        port: 0,
        bind: Bind::Loopback,
        host_name: Some("测试的 Mac".into()),
        advertise: false,
        tunnel: false,
        connect: Arc::new(|| Err(std::io::Error::other("no host in this test"))),
        connect_screen: Arc::new(|| Err(std::io::Error::other("no screen in this test"))),
        connect_speech: Arc::new(|| Err(std::io::Error::other("no speech"))),
        connect_media: Arc::new(|| Err(std::io::Error::other("no media"))),
        connect_files: Arc::new(|| Err(std::io::Error::other("no files"))),
        connect_project: None,
    })
    .unwrap();
    let env = root.env();
    let pairing = thread::spawn(move || run("remote pair --addr 127.0.0.1", &env));
    // 等命令写好口令文件，再用另一次配对换掉它，命令就不再等了。
    let file = root.dirs().remote_access_pairing_file().unwrap();
    for _ in 0..100 {
        if file.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let replacement = PairingTicket::begin(&root.dirs(), PAIRING_TTL).unwrap();
    let (code, out, err) = pairing.join().unwrap();
    assert_eq!(code, exit::FAILED);
    assert!(err.contains("replaced"), "{err}");
    assert!(out.contains('▀'), "{out}");
    let uri: PairingUri = out.lines().find(|line| line.starts_with("runode://")).unwrap().parse().unwrap();
    assert_eq!(uri.host_name, "测试的 Mac");
    assert_eq!(uri.port, listener.local_addrs()[0].port());
    assert_eq!(uri.addrs[0], "127.0.0.1".parse::<std::net::IpAddr>().unwrap());
    assert_ne!(uri.secret, replacement.secret());
    let status = runode_remote::listener_status(&root.dirs()).unwrap().unwrap();
    assert_eq!(uri.fingerprint.to_vec(), status.fingerprint.0);
}

/// 设了它时 `ctrl_c_withdraws_the_pairing_code` 是被测的子进程，值是它的临时目录。
#[cfg(unix)]
const CHILD_ROOT: &str = "RUNODE_TEST_PAIR_ROOT";

/// Ctrl-C 停下等待时删掉口令文件，退出码是 130。信号发给整个进程，所以 `pair` 跑在重新起的这个测试
/// 程序里，不打断同一进程里别的测试。
#[cfg(unix)]
#[test]
fn ctrl_c_withdraws_the_pairing_code() {
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        // 被测的 `pair` 要按默认处理 SIGINT 才接得住它：跑测试的进程可能忽略着 SIGINT（后台任务），忽略会经 exec
        // 传到这里。
        // SAFETY: 只把一个信号换回默认处理，这时还没装别的处理函数。
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        let env = Env { dirs: Dirs::from_vars(|_| Some(root.clone())), build: "test".into(), ..Env::default() };
        std::process::exit(run("remote pair --addr 127.0.0.1", &env).0);
    }
    let root = Root::new("signal");
    let _listener = Listener::start(Options {
        dirs: root.dirs(),
        port: 0,
        bind: Bind::Loopback,
        host_name: Some("测试的 Mac".into()),
        advertise: false,
        tunnel: false,
        connect: Arc::new(|| Err(std::io::Error::other("no host in this test"))),
        connect_screen: Arc::new(|| Err(std::io::Error::other("no screen in this test"))),
        connect_speech: Arc::new(|| Err(std::io::Error::other("no speech"))),
        connect_media: Arc::new(|| Err(std::io::Error::other("no media"))),
        connect_files: Arc::new(|| Err(std::io::Error::other("no files"))),
        connect_project: None,
    })
    .unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "ctrl_c_withdraws_the_pairing_code", "--nocapture"])
        .env(CHILD_ROOT, &root.0)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let file = root.dirs().remote_access_pairing_file().unwrap();
    for _ in 0..250 {
        if file.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(file.exists());
    let pid = i32::try_from(child.id()).unwrap();
    // SAFETY: 给自己起的子进程发信号。
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert!(!file.exists());
}
