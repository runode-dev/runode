//! 自带的 Docker 引擎的 LaunchAgent：launchd 替它占着 socket，有人连才拉起 `runode --engine`，平常没有进程。

use std::{
    fmt::Write as _,
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use runode_paths::Dirs;

use super::{launchctl, launchd_domain, plist_with, remove_if_there, xml_escape};

const LABEL: &str = if cfg!(debug_assertions) { "dev.runode.engine-dev" } else { "dev.runode.engine" };

/// launchd 等引擎自己退出的时间，过了就杀掉：引擎要先等容器停下。这是 launchd 肯给的最长时间。
const EXIT_LIMIT: Duration = Duration::from_secs(60);

/// launchd 替引擎占着的 socket，引擎按 `Sockets` 里的名字接过去。
pub struct Sockets<'a> {
    pub docker: (&'a str, &'a Path),
    /// 只在本机听的 TCP 端口。
    pub kubernetes: (&'a str, u16),
}

fn file(dirs: &Dirs) -> Option<PathBuf> {
    Some(dirs.home.as_ref()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

pub fn is_installed(dirs: &Dirs) -> bool {
    file(dirs).is_some_and(|file| file.exists())
}

/// 登记，马上占住 socket。已经照同样的内容登记过时什么也不做；内容变了（app 换了地方）时重新登记，引擎在跑的先停下。
pub fn install(dirs: &Dirs, exe: &Path, sockets: &Sockets) -> io::Result<()> {
    let file = file(dirs).ok_or_else(|| io::Error::other("no home directory"))?;
    let content = content(dirs, exe, sockets);
    let target = format!("{}/{LABEL}", launchd_domain()?);
    let loaded = launchctl(&["print", &target]).is_ok();
    if loaded && fs::read_to_string(&file).is_ok_and(|now| now == content) {
        return Ok(());
    }
    if loaded {
        boot_out(&target)?;
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    runode_paths::replace_file(&file, content.as_bytes())?;
    launchctl(&["bootstrap", &launchd_domain()?, &file.to_string_lossy()]).inspect_err(|_| {
        let _ = fs::remove_file(&file);
    })
}

/// 取消登记、放开 socket，引擎在跑的先停下。原来就没登记时返回 `false`。
pub fn uninstall(dirs: &Dirs) -> io::Result<bool> {
    let target = format!("{}/{LABEL}", launchd_domain()?);
    if launchctl(&["print", &target]).is_ok() {
        boot_out(&target)?;
    }
    file(dirs).map_or(Ok(false), |file| remove_if_there(&file))
}

/// 取消登记，等到引擎的进程退出：没退出时 launchd 仍记着它，同一个名字不能再登记。
fn boot_out(target: &str) -> io::Result<()> {
    let told = launchctl(&["bootout", target]);
    let deadline = Instant::now() + EXIT_LIMIT + Duration::from_secs(5);
    while launchctl(&["print", target]).is_ok() {
        if Instant::now() >= deadline {
            return told.and(Err(io::Error::new(io::ErrorKind::TimedOut, "the engine does not quit")));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn content(dirs: &Dirs, exe: &Path, sockets: &Sockets) -> String {
    let mut more = String::new();
    // launchd 给的是账户的家目录，这里的 socket 和引擎要用的目录却是照 `dirs` 定的。
    if let Some(home) = &dirs.home {
        let _ = writeln!(
            more,
            "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>HOME</key>\n\t\t<string>{}</string>\n\t</dict>",
            xml_escape(&home.to_string_lossy())
        );
    }
    let _ = write!(
        more,
        "\t<key>Sockets</key>\n\t<dict>\n\
         \t\t<key>{}</key>\n\t\t<dict>\n\t\t\t<key>SockPathName</key>\n\t\t\t<string>{}</string>\n\
         \t\t\t<key>SockPathMode</key>\n\t\t\t<integer>384</integer>\n\t\t</dict>\n\
         \t\t<key>{}</key>\n\t\t<dict>\n\t\t\t<key>SockNodeName</key>\n\t\t\t<string>127.0.0.1</string>\n\
         \t\t\t<key>SockServiceName</key>\n\t\t\t<string>{}</string>\n\t\t</dict>\n\t</dict>\n",
        sockets.docker.0,
        xml_escape(&sockets.docker.1.to_string_lossy()),
        sockets.kubernetes.0,
        sockets.kubernetes.1,
    );
    // 按交互的进程调度：后台的会被限速，虚拟机里跟着变慢。
    more.push_str("\t<key>ProcessType</key>\n\t<string>Interactive</string>\n");
    let _ = writeln!(more, "\t<key>ExitTimeOut</key>\n\t<integer>{}</integer>", EXIT_LIMIT.as_secs());
    plist_with(LABEL, &[&exe.to_string_lossy(), "--engine"], &more)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchd_reads_the_agent_and_starts_nothing_by_itself() {
        let dirs = Dirs::from_vars(|key| (key == "HOME").then(|| "/Users/a&b".into()));
        let sockets = Sockets { docker: ("docker", Path::new("/Users/a&b/x.sock")), kubernetes: ("kubernetes", 26443) };
        let text = content(&dirs, Path::new("/Applications/Runode.app/Contents/MacOS/runode"), &sockets);
        let file = std::env::temp_dir().join(format!("runode-engine-{}.plist", std::process::id()));
        fs::write(&file, &text).unwrap();
        let read = |key: &str| {
            let mut plutil = std::process::Command::new("plutil");
            let out = plutil.args(["-extract", key, "raw", "-o", "-"]).arg(&file).output().unwrap();
            out.status.success().then(|| String::from_utf8(out.stdout).unwrap().trim().to_owned())
        };
        assert_eq!(read("Sockets.docker.SockPathName").as_deref(), Some("/Users/a&b/x.sock"));
        assert_eq!(read("Sockets.docker.SockPathMode").as_deref(), Some("384"));
        assert_eq!(read("Sockets.kubernetes.SockServiceName").as_deref(), Some("26443"));
        assert_eq!(read("EnvironmentVariables.HOME").as_deref(), Some("/Users/a&b"));
        assert_eq!(read("ProgramArguments.1").as_deref(), Some("--engine"));
        assert_eq!(read("RunAtLoad"), None);
        fs::remove_file(&file).unwrap();
    }
}
