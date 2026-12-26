//! 下载新建模拟器要用的系统：起各平台自己的下载工具，从它打出的字里认进度和许可协议。没有人在问也接着下。

use std::{
    collections::BTreeMap,
    fs,
    io::{self, PipeReader, PipeWriter, Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use runode_types::simulator::{SimulatorDownload, SimulatorDownloadStep, SimulatorPlatform};

use crate::tool::{self, POLL, QUICK};

/// 取消时先请工具自己收尾，过这么久还没退就强行结束。
const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
/// 工具问同不同意许可协议时，问句的末尾。
const PROMPT: &str = "(y/N)";

/// 一个平台要怎么下载一个系统。
pub(crate) struct Plan {
    pub(crate) command: Command,
    /// 下载和解开一共要这么多字节，和它们放在哪块磁盘上。
    pub(crate) needed: u64,
    pub(crate) disk: PathBuf,
}

struct Running {
    /// 工具的进程号；已经退了、在收尾时为空。
    pid: Option<u32>,
    percent: Option<u8>,
    cancelled: bool,
}

enum Download {
    Running(Running),
    Ended(SimulatorDownload),
}

type Key = (SimulatorPlatform, String);

fn downloads() -> MutexGuard<'static, BTreeMap<Key, Download>> {
    static DOWNLOADS: Mutex<BTreeMap<Key, Download>> = Mutex::new(BTreeMap::new());
    DOWNLOADS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 有系统正在下载。
pub fn downloading() -> bool {
    downloads().values().any(|download| matches!(download, Download::Running(_)))
}

/// `platform` 的 `system` 下载得怎么样了，先照 `step` 做。
pub fn download(platform: SimulatorPlatform, system: &str, step: SimulatorDownloadStep) -> SimulatorDownload {
    let key = (platform, system.to_owned());
    match step {
        SimulatorDownloadStep::Check => {}
        SimulatorDownloadStep::Cancel => cancel(&key),
        SimulatorDownloadStep::Start { agreed } => {
            if let Err(err) = start(&key, agreed) {
                return SimulatorDownload::Failed { reason: err.to_string() };
            }
        }
    }
    match downloads().get(&key) {
        None => SimulatorDownload::Idle,
        Some(Download::Running(running)) => SimulatorDownload::Running { percent: running.percent },
        Some(Download::Ended(ended)) => ended.clone(),
    }
}

fn start(key: &Key, agreed: String) -> io::Result<()> {
    if running(key) {
        return Ok(());
    }
    let Plan { command, needed, disk } = crate::download_plan(key.0, &key.1)?;
    let mut all = downloads();
    if matches!(all.get(key), Some(Download::Running(_))) {
        return Ok(());
    }
    if let Some(free) = free_space(&disk)
        && free < needed
    {
        all.insert(key.clone(), Download::Ended(SimulatorDownload::NoRoom { needed, free }));
        return Ok(());
    }
    let (child, said, answers) = spawn(command)?;
    all.insert(key.clone(), Download::Running(Running { pid: Some(child.id()), percent: None, cancelled: false }));
    drop(all);
    let key = key.clone();
    thread::spawn(move || follow(&key, child, said, answers, &agreed));
    Ok(())
}

/// `key` 正在下载。取消了、工具还没退完的先等它退完。
fn running(key: &Key) -> bool {
    let deadline = Instant::now() + CANCEL_TIMEOUT * 2;
    loop {
        match downloads().get(key) {
            Some(Download::Running(running)) if running.cancelled && Instant::now() < deadline => {}
            Some(Download::Running(_)) => return true,
            _ => return false,
        }
        thread::sleep(POLL);
    }
}

/// 起下载工具，返回它、它打出的字（标准输出和标准错误合成一条）和答它的话的那一头。
fn spawn(mut command: Command) -> io::Result<(Child, PipeReader, PipeWriter)> {
    let (said, out) = io::pipe()?;
    let (stdin, answers) = io::pipe()?;
    command.stdin(stdin).stdout(out.try_clone()?).stderr(out);
    runode_subprocess::isolate(&mut command);
    let child = command.spawn()?;
    Ok((child, said, answers))
}

/// 跟着下载工具到它退出为止，记下结果。
fn follow(key: &Key, mut child: Child, out: PipeReader, answers: PipeWriter, agreed: &str) {
    let said = listen(out, answers, agreed, |percent| {
        if let Some(Download::Running(running)) = downloads().get_mut(key) {
            running.percent = Some(percent);
        }
    });
    // 收了尸进程号就可能归了别的进程，先不让 `cancel` 再用它。
    let cancelled = match downloads().get_mut(key) {
        Some(Download::Running(running)) => {
            running.pid = None;
            running.cancelled
        }
        _ => false,
    };
    let succeeded = child.wait().is_ok_and(|status| status.success());
    let ended = if cancelled { SimulatorDownload::Idle } else { outcome(key, &said, succeeded, agreed) };
    if ended != SimulatorDownload::Done {
        remove_partial(&said);
    }
    downloads().insert(key.clone(), Download::Ended(ended));
}

/// 读工具打出的字到它退出为止，全部返回。它问同不同意用户同意过的许可协议（`agreed`）时答 y；问到别的就不再答，它读不到
/// 回答，当作不同意。
fn listen(mut out: PipeReader, answers: PipeWriter, agreed: &str, mut on_percent: impl FnMut(u8)) -> String {
    let text = |said: &[u8]| String::from_utf8_lossy(said).replace("\r\n", "\n");
    let mut answers = Some(answers);
    let mut answered = 0;
    let mut said = Vec::new();
    let mut chunk = [0; 4096];
    while let Ok(read @ 1..) = out.read(&mut chunk) {
        said.extend_from_slice(&chunk[..read]);
        let tail = String::from_utf8_lossy(&said[said.len().saturating_sub(chunk.len())..]);
        if let Some(percent) = last_percent(&tail) {
            on_percent(percent);
        }
        // 问了话它就停在问句上等。
        let Some(stdin) = answers.as_mut().filter(|_| tail.trim_end_matches([':', ' ']).ends_with(PROMPT)) else {
            continue;
        };
        let said = text(&said);
        let asked = questions(&said);
        if asked.len() > answered {
            answered = asked.len();
            let accepted = asked.last().is_some_and(|asked| !dir_taken(asked) && agreed.contains(license(asked)));
            if !accepted || stdin.write_all(b"y\n").is_err() {
                answers = None;
            }
        }
    }
    text(&said)
}

fn outcome(key: &Key, said: &str, succeeded: bool, agreed: &str) -> SimulatorDownload {
    if dir_taken(said) {
        let reason = "an unfinished download of it is in the way; finish it or clear it in DevEco Studio";
        return SimulatorDownload::Failed { reason: reason.into() };
    }
    if let Some(text) = pending_license(said, agreed) {
        return SimulatorDownload::License { text };
    }
    // 没装成的工具有的也成功退出，以装没装上为准。
    let downloaded = || {
        let systems = crate::systems(key.0, false).unwrap_or_default();
        systems.iter().any(|system| system.id == key.1)
    };
    if succeeded && downloaded() {
        return SimulatorDownload::Done;
    }
    let last = said.split(['\n', '\r']).map(str::trim).rfind(|line| !line.is_empty());
    SimulatorDownload::Failed { reason: last.unwrap_or("the download tool said nothing").to_owned() }
}

/// 请 `key` 的下载工具停下；没在下载时把上回的结果忘掉。
fn cancel(key: &Key) {
    let mut all = downloads();
    let Some(Download::Running(running)) = all.get_mut(key) else {
        all.remove(key);
        return;
    };
    running.cancelled = true;
    let Some(pid) = running.pid else { return };
    drop(all);
    interrupt(pid);
    let key = key.clone();
    thread::spawn(move || {
        thread::sleep(CANCEL_TIMEOUT);
        let all = downloads();
        if matches!(all.get(&key), Some(Download::Running(running)) if running.pid == Some(pid)) {
            runode_subprocess::kill_tree(pid);
        }
    });
}

/// 像在终端里按 Ctrl+C 那样请 `isolate` 过的 `pid` 停下：xcodebuild 收到它才会叫系统的下载服务也停下。
#[cfg(unix)]
fn interrupt(pid: u32) {
    let _ = tool::run(Command::new("/bin/kill").args(["-INT", "--", &format!("-{pid}")]), QUICK);
}

#[cfg(windows)]
fn interrupt(pid: u32) {
    runode_subprocess::kill_tree(pid);
}

/// `text` 里最后一个百分数，去掉小数。
fn last_percent(text: &str) -> Option<u8> {
    let before = &text[..text.rfind('%')?];
    let number = before.rsplit(|c: char| !c.is_ascii_digit() && c != '.').next()?;
    number.split('.').next()?.parse().ok().filter(|percent| *percent <= 100)
}

/// 工具每问一次话，问句的末尾之前、上一次问话之后打出的字。
fn questions(said: &str) -> Vec<&str> {
    let mut parts: Vec<_> = said.split(PROMPT).collect();
    parts.pop();
    parts
}

/// `asked` 问的那份许可协议的全文；没有全文时是问句本身。
fn license(asked: &str) -> &str {
    // 前面是进度，用回车盖着写在同一行；最后一行是问句。
    let text = asked.rsplit('\r').next().unwrap_or_default().trim_start_matches([':', ' ']);
    let (text, question) = text.rsplit_once('\n').unwrap_or(("", text));
    if text.trim().is_empty() { question.trim() } else { text.trim() }
}

/// 工具问了同不同意、用户还没同意过的那几份协议的全文；没有时为空。
fn pending_license(said: &str, agreed: &str) -> Option<String> {
    let texts: Vec<_> = questions(said).into_iter().map(license).filter(|text| !agreed.contains(text)).collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// 鸿蒙的下载目录里有没下完的文件，工具问要不要清掉重下：可能是别的程序正在下，不替用户答。
fn dir_taken(said: &str) -> bool {
    said.contains("clear the directory and re-download")
}

/// 删掉鸿蒙的工具没下完、没解完的那个目录：它不会接着下，留着时下一次还会问要不要清掉。
fn remove_partial(said: &str) {
    // 它看过目录是空的才开始下、报下了多少字节，之后里面就都是这一次的；没到这一步时里面可能是别的程序正在下的。
    if dir_taken(said) || !said.contains(" bytes)") {
        return;
    }
    let dir = said.lines().find_map(|line| line.trim().strip_prefix("the image will be download to "));
    if let Some(dir) = dir.map(Path::new).filter(|dir| dir.is_absolute()) {
        let _ = fs::remove_dir_all(dir);
    }
}

/// `path` 所在的磁盘还有多少字节，说不出来时为空。
///
/// shortcut: Windows 上不查，放不下时由下载工具自己报错，有人在 Windows 上碰到再补。
fn free_space(path: &Path) -> Option<u64> {
    let path = path.ancestors().find(|path| path.exists())?;
    if cfg!(windows) {
        return None;
    }
    available(&tool::text(Command::new("/bin/df").arg("-Pk").arg(path), QUICK).ok()?)?.checked_mul(1024)
}

/// `df -Pk` 说还能用多少千字节：已用百分比的前一列。挂载点的名字里可能有空格。
fn available(said: &str) -> Option<u64> {
    let words: Vec<_> = said.lines().nth(1)?.split_whitespace().collect();
    let used = words.iter().position(|word| word.strip_suffix('%').is_some_and(|used| used.parse::<u8>().is_ok()))?;
    words.get(used.checked_sub(1)?)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_progress_of_each_tool() {
        let xcode = "Downloading iOS 26.4 Simulator (23E244) (arm64): 0.2% (19 MB of 8.46 GB)\rDownloading iOS 26.4";
        assert_eq!(last_percent(xcode), Some(0));
        assert_eq!(last_percent("[====      ] 11% Downloading arm64-v8a-35_r01.zip.."), Some(11));
        assert_eq!(last_percent("\n61.3% (1336540396/2179209640 bytes)"), Some(61));
        assert_eq!(last_percent("Preparing to download..."), None);
    }

    /// 前面的进度和问句本身不算协议的内容；同意过的几份不再给出。
    #[test]
    fn finds_the_licences_still_to_accept() {
        let said = "[==  ] 10% Computing updates...   \rLicense one:\n-----\nTerms A\n-----\nAccept? (y/N): \
                    License two:\nTerms B\nAccept? (y/N): Skipping following packages";
        let one = "License one:\n-----\nTerms A\n-----";
        let two = "License two:\nTerms B";
        assert_eq!(pending_license(said, ""), Some(format!("{one}\n\n{two}")));
        assert_eq!(pending_license(said, one), Some(two.into()));
        assert_eq!(pending_license(said, &format!("{one}\n\n{two}")), None);
        assert_eq!(pending_license("100% done", ""), None);
        assert_eq!(pending_license("\rContinue? (y/N): ", ""), Some("Continue?".into()));
    }

    /// 只清掉自己开始下了的；还没开始下、工具在问要不要清掉时，里面的不是这一次的，什么都不删。
    #[test]
    fn removes_only_its_own_partial_download() {
        let dir = std::env::temp_dir().join(format!("runode-partial-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("system.img"), "half").unwrap();
        let said = format!("the image will be download to {}\n", dir.display());
        remove_partial(&said);
        remove_partial(&format!("{said}Terms: 100% of it\nAccept? (y/N): "));
        remove_partial(&format!("{said}Please confirm whether to clear the directory and re-download? (y/N): "));
        assert!(dir.join("system.img").exists());
        remove_partial(&format!("{said}\n1.0% (1/100 bytes)"));
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn knows_the_free_space_of_a_directory_not_made_yet() {
        assert!(free_space(&std::env::temp_dir().join("runode-not-there/deeper")).unwrap() > 0);
    }

    #[test]
    fn reads_the_free_space_of_a_disk_with_a_space_in_its_name() {
        let head = "Filesystem 1024-blocks Used Available Capacity Mounted on";
        assert_eq!(
            available(&format!("{head}\n/dev/disk5s1 976000000 500000000 476000000 52% /Volumes/My T7")),
            Some(476_000_000)
        );
        assert_eq!(available(head), None);
    }

    /// 走一遍真的子进程：只有用户看过的那几份协议答 y，别的问题都不答。
    #[cfg(unix)]
    #[test]
    fn answers_only_the_accepted_licences() {
        let answers = |agreed: &str| -> String {
            let ask = r#"ask() { printf "$1\nAccept? (y/N): "; read a; answers="$answers[$a]"; }
                ask 'Terms 1'; ask 'Terms 2'; ask 'the image will be download to /x'; ask 'Terms 3'; echo "$answers""#;
            let mut command = Command::new("/bin/sh");
            command.args(["-c", ask]);
            let (mut child, out, answers) = spawn(command).unwrap();
            let said = listen(out, answers, agreed, |_| {});
            child.wait().unwrap();
            said.rsplit(' ').next().unwrap().trim().to_owned()
        };
        assert_eq!(answers(""), "[][][][]");
        assert_eq!(answers("Terms 1"), "[y][][][]");
        assert_eq!(answers("Terms 1\n\nTerms 2\n\nTerms 3"), "[y][y][][]");
        assert_eq!(answers("Terms 2"), "[][][][]");
    }

    /// 问要不要清掉下载目录时，哪怕前面打出的字用户同意过也不答。
    #[cfg(unix)]
    #[test]
    fn never_clears_a_directory_for_the_user() {
        let mut command = Command::new("/bin/sh");
        let ask = r#"printf 'Terms\nPlease confirm whether to clear the directory and re-download? (y/N): '; read a; echo "[$a]""#;
        command.args(["-c", ask]);
        let (mut child, out, answers) = spawn(command).unwrap();
        let said = listen(out, answers, "Terms", |_| {});
        child.wait().unwrap();
        assert!(said.ends_with("[]\n"), "{said}");
    }
}
