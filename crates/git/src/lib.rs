//! 项目目录的 git：读工作区相对 HEAD 的逐行改动、每个文件的状态、分支和 stash；主仓库里的子模块和嵌套仓库各读一份。
//! 暂存、按块暂存、提交、切分支、stash 和同步远端这些写操作，以及读提交历史和图表（`graph`），
//! 挂在 `Repo` 上。另有预览栏看一个文件的整篇 diff（`view`）、一对改过的行里改了哪些字
//! （`changed_words`）和文件树按名字和内容找文件（`search`）。
//! 一律调 `git` 命令行，不直接读写 git 目录里的对象。

mod branch;
mod error;
mod exec;
mod graph;
mod info;
mod ops;
mod parse;
mod patch;
mod repos;
mod search;
mod snapshot;
mod view;
mod words;
#[cfg(target_os = "macos")]
mod xcode;

pub use branch::{Branch, valid_branch_name};
pub use error::{GitError, Refusal};
pub use graph::{
    Commit, CommitRef, GraphLine, GraphRow, Half, History, LaneColor, RefKind, graph_layout, refs_changed,
    without_parent_dirs,
};
pub use info::{Operation, RepoInfo, Stash};
pub use ops::{CommitOptions, Repo, Result};
pub use patch::{HunkAction, hunk_actionable};
pub use repos::{RepoKind, Repos, snapshot_repos};
pub use search::{GrepMatch, GrepQuery, grep, list_files};
pub use snapshot::{
    FileDiff, FileStatus, Hunk, Line, LineKind, Section, Snapshot, UntrackedCache, open_regular_nofollow, snapshot,
};
pub use view::{DiffRow, DiffSide, DiffView, ReadOptions, TooLarge, first_lines, merge_rows};
pub use words::changed_words;

use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
};

/// 起 git 时设给它的 `PATH`：git 本身、它拉起的过滤器（git-lfs）和钩子都照它找程序。没设时继承本进程的。
pub(crate) static PATH: OnceLock<OsString> = OnceLock::new();

/// 设定此后起的 git 用的 `PATH`，只有第一次设的算数。
pub fn set_path(path: OsString) {
    let _ = PATH.set(path);
}

/// 给 `command` 设上 `PATH`（设过的话）。
fn apply_path(command: &mut Command) {
    if let Some(path) = PATH.get() {
        command.env("PATH", path);
    }
}

/// 在 `dir` 里跑 git 的命令，各处共用的开头：标准输入是空的，非 ASCII 路径原样输出。
/// 关掉 `core.fsmonitor` 和 `log.showSignature`：仓库自己的配置能把前者、以及校验签名用的
/// `gpg.*.program` 设成任意命令，进一个别人给的目录不能因此跑了里面的脚本。
/// 命令行上的 `-c` 压过仓库的配置，也传给 git 自己拉起的 git。其余会执行命令的配置：
/// `diff.external` 和 textconv 由 `snapshot::DIFF` 关掉，过滤器另由 `filter_overrides` 覆盖。
/// `runnable` 为假时不起 git，是 `GitError::Spawn`。
pub(crate) fn git_command(dir: &Path) -> Result<Command> {
    if !runnable(false) {
        return Err(GitError::Spawn(NOT_RUNNABLE.to_owned()));
    }
    let mut command = Command::new("git");
    hide_window(&mut command);
    apply_path(&mut command);
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false", "-c", "core.fsmonitor=false", "-c", "log.showSignature=false"])
        .stdin(Stdio::null());
    Ok(command)
}

/// `runnable` 为假时 `GitError::Spawn` 里的话。
const NOT_RUNNABLE: &str = "git is not installed";

/// 按名字起 `git` 能不能跑起来，判断时不起 git。macOS 上由 `xcode::git_runnable` 判断（`recheck` 时不用记着的
/// 结果），认出没装命令行开发者工具时那个一执行就弹框让用户装的壳子；别的系统上一律为真，没装时起 git 只是失败。
fn runnable(recheck: bool) -> bool {
    #[cfg(target_os = "macos")]
    return xcode::git_runnable(recheck);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = recheck;
        true
    }
}

/// git 输出里的一段路径。Unix 上按原样的字节，不是 UTF-8 的文件名也找得到；Windows 上的路径不是
/// 字节串，git 按 UTF-8 输出，解不开的字换成替换符。
#[cfg(unix)]
pub(crate) fn os_str(bytes: &[u8]) -> Cow<'_, OsStr> {
    Cow::Borrowed(std::os::unix::ffi::OsStrExt::from_bytes(bytes))
}

#[cfg(not(unix))]
pub(crate) fn os_str(bytes: &[u8]) -> Cow<'_, OsStr> {
    match String::from_utf8_lossy(bytes) {
        Cow::Borrowed(text) => Cow::Borrowed(OsStr::new(text)),
        Cow::Owned(text) => Cow::Owned(text.into()),
    }
}

pub(crate) use runode_subprocess::hide_window;

/// 这台机器上的 git 跑得起来：没装时为假。当场查 `runnable`，不用记着的结果，查到的也留给之后各处起 git 时用；
/// 它为真才起一次 `git --version`，放到后台跑。
pub fn installed() -> bool {
    if !runnable(true) {
        return false;
    }
    let mut command = Command::new("git");
    hide_window(&mut command);
    apply_path(&mut command);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub(crate) fn git<S: AsRef<OsStr>>(dir: &Path, args: &[S]) -> Option<Vec<u8>> {
    git_with(dir, &[], args)
}

/// 在 `dir` 里跑一条 git 命令，另外设上 `env` 里的环境变量（`filter_overrides` 给的）。
pub(crate) fn git_with<S: AsRef<OsStr>>(dir: &Path, env: &[(OsString, OsString)], args: &[S]) -> Option<Vec<u8>> {
    let mut command = git_command(dir).ok()?;
    command.args(args).envs(env.iter().cloned()).stderr(Stdio::null()).env("GIT_OPTIONAL_LOCKS", "0");
    let output = command.output().ok()?;
    output.status.success().then_some(output.stdout)
}

/// 覆盖掉 `dir` 所在仓库自己配置的过滤器的环境变量，设给只读的 `status`、`diff`：
/// `.gitattributes` 指定的过滤器在 git 比对工作区文件时执行，仓库的配置能把它设成任意命令，
/// 后台自动读状态不能因此跑了别人目录里的脚本；暂存、提交这些写操作要靠过滤器，不覆盖。
/// 只管仓库级的配置，用户全局装的和 `LFS_COMMANDS` 照旧；仓库级配了 `lfs.extension.*` 时，
/// 所有过滤器一样覆盖掉（git-lfs clean 会执行它配的命令）。`required` 也要关掉，免得 git 报错。
/// 经 `GIT_CONFIG_KEY_n`、`GIT_CONFIG_VALUE_n` 给而不用 `-c`：`-c` 在第一个 `=` 处切开键和值，
/// 名字里带 `=` 的过滤器（`.gitattributes` 能写 `filter=a=b`）就覆盖不到。名字按 git 输出的字节拼进键里，
/// 不是 UTF-8 的名字照样覆盖得到。
pub(crate) fn filter_overrides(dir: &Path) -> Vec<(OsString, OsString)> {
    let Some(out) = git(
        dir,
        &["config", "-z", "--show-scope", "--get-regexp", r"^(filter\..*\.(clean|process)|lfs\.extension\..*)$"],
    ) else {
        return Vec::new();
    };
    // 接在继承来的那组后面（比如容器里设的 `safe.directory`），从 0 编会把它们冲掉。
    let base: usize = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|count| count.parse().ok()).unwrap_or(0);
    override_env(&local_filter_names(&out), base)
}

/// 关掉 `names` 这些过滤器的 `GIT_CONFIG_*` 环境变量，从第 `base` 条编起。
fn override_env(names: &[&[u8]], base: usize) -> Vec<(OsString, OsString)> {
    if names.is_empty() {
        return Vec::new();
    }
    let items = names.iter().flat_map(|name| {
        [("clean", ""), ("process", ""), ("required", "false")].map(|(key, value)| {
            let key = [b"filter.".as_slice(), name, b".", key.as_bytes()].concat();
            (os_str(&key).into_owned(), value)
        })
    });
    let mut env = vec![("GIT_CONFIG_COUNT".into(), (base + names.len() * 3).to_string().into())];
    for (n, (key, value)) in (base..).zip(items) {
        env.push((format!("GIT_CONFIG_KEY_{n}").into(), key));
        env.push((format!("GIT_CONFIG_VALUE_{n}").into(), value.into()));
    }
    env
}

/// `git lfs install` 写的过滤器命令，跑的是用户自己装的 git-lfs，不是仓库给的脚本。
const LFS_COMMANDS: [&str; 2] = ["git-lfs clean -- %f", "git-lfs filter-process"];

/// `git config -z --show-scope --get-regexp` 的输出（每条是 `范围\0键\n值\0`）里仓库级（`local`、
/// `worktree`）的过滤器名，去重，大小写照原样；命令是 `LFS_COMMANDS` 之一的那条不算，
/// 除非仓库级配了 `lfs.extension.*`，那时不论哪一级、什么命令的过滤器都算上。
fn local_filter_names(out: &[u8]) -> Vec<&[u8]> {
    let mut entries = Vec::new();
    let mut fields = out.split(|&byte| byte == 0);
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        let (key, value) = match entry.iter().position(|&byte| byte == b'\n') {
            Some(at) => (&entry[..at], &entry[at + 1..]),
            None => (entry, &[][..]),
        };
        entries.push((matches!(scope, b"local" | b"worktree"), key, value));
    }
    let local_extension = entries.iter().any(|&(local, key, _)| local && key.starts_with(b"lfs.extension."));
    let mut names = Vec::new();
    for (local, key, value) in entries {
        let counts = local_extension || (local && !LFS_COMMANDS.iter().any(|command| command.as_bytes() == value));
        if !counts {
            continue;
        }
        let name = key
            .strip_prefix(b"filter.")
            .and_then(|rest| rest.iter().rposition(|&byte| byte == b'.').map(|dot| &rest[..dot]));
        if let Some(name) = name.filter(|name| !names.contains(name)) {
            names.push(name);
        }
    }
    names
}

/// `dir` 所在仓库的根目录（按 `dir` 的写法）和 git 目录。
pub(crate) fn find_repo(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let paths = git(dir, &["rev-parse", "--show-toplevel", "--absolute-git-dir"])?;
    let paths = String::from_utf8_lossy(&paths);
    let mut paths = paths.lines();
    let root = local_root(dir, PathBuf::from(paths.next()?));
    let git_dir = PathBuf::from(paths.next()?);
    Some((root, git_dir))
}

/// `dir` 所在仓库的根目录，按 `dir` 的写法；不在仓库里时为空。
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    find_repo(dir).map(|(root, _)| root)
}

/// `dir` 在不在 git 仓库里；比读整份状态便宜，只问一次 git。
pub fn in_repo(dir: &Path) -> bool {
    find_repo(dir).is_some()
}

/// `dir` 所在仓库当前的分支，还没有提交的新分支也算；HEAD 分离时是提交的短哈希，不在仓库里时为空。
pub fn current_branch(dir: &Path) -> Option<String> {
    let out =
        git(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).or_else(|| git(dir, &["rev-parse", "--short", "HEAD"]))?;
    Some(String::from_utf8_lossy(&out).trim().to_owned()).filter(|name| !name.is_empty())
}

/// runode 新建的工作树放在主工作树下的这个目录里，一个工作树占一级。
pub const WORKTREES_DIR: &str = ".worktrees";

/// 看板任务的工作树上拉出的分支名的前缀，后面接工作树的目录名。
pub const TASK_BRANCH_PREFIX: &str = "runode/";

/// 一个工作树属于哪个仓库：路径都没解开符号链接。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoLocation {
    /// 各个工作树共用的 git 目录，同一个仓库的工作树都一样。
    pub common_dir: PathBuf,
    /// 主工作树的根目录；裸仓库没有，单独放 git 目录的仓库从链接工作树里找不到，都为空。
    pub main_worktree: Option<PathBuf>,
}

/// `dir` 所在的工作树属于哪个仓库；不在工作树里（不在仓库里，或者在裸仓库、git 目录里面）时为空。
/// `git worktree list` 列的主工作树是共用 git 目录去掉 `/.git`，子模块、单独放 git 目录的仓库都不对，不用它：
/// 在主工作树里时自己的 git 目录就是共用的那个，取工作树的根；在链接工作树里时看共用 git 目录记的
/// `core.worktree`（子模块记着），没有时共用 git 目录叫 `.git` 就取它的上一级。
pub fn repo_location(dir: &Path) -> Option<RepoLocation> {
    let out = git(dir, &["rev-parse", "--git-dir", "--git-common-dir", "--show-toplevel"])?;
    let out = String::from_utf8_lossy(&out);
    let mut lines = out.lines().map(str::trim).filter(|line| !line.is_empty());
    // git 在仓库根上答相对 `dir` 的 `.git`，在子目录和链接工作树里答绝对路径。
    let (git_dir, common_dir) = (dir.join(lines.next()?), dir.join(lines.next()?));
    let top = PathBuf::from(lines.next()?);
    let same =
        |a: &Path, b: &Path| a == b || fs::canonicalize(a).ok().is_some_and(|a| fs::canonicalize(b).ok() == Some(a));
    let main_worktree = if same(&git_dir, &common_dir) {
        Some(local_root(dir, top))
    } else {
        let config = common_dir.join("config");
        let configured = git(
            dir,
            &[
                OsStr::new("config"),
                OsStr::new("--file"),
                config.as_os_str(),
                OsStr::new("--get"),
                OsStr::new("core.worktree"),
            ],
        );
        match configured.map(|out| String::from_utf8_lossy(&out).trim().to_owned()).filter(|value| !value.is_empty()) {
            Some(value) => Some(common_dir.join(value)),
            None => common_dir
                .parent()
                .filter(|_| common_dir.file_name().is_some_and(|name| name == ".git"))
                .map(Path::to_path_buf),
        }
    };
    Some(RepoLocation { common_dir, main_worktree })
}

/// `dir` 所在仓库 `origin` 远端的地址；没有这个远端时为空。
pub fn origin_url(dir: &Path) -> Option<String> {
    let out = git(dir, &["remote", "get-url", "origin"])?;
    Some(String::from_utf8_lossy(&out).trim().to_owned()).filter(|url| !url.is_empty())
}

/// `dir` 所在仓库的当前分支比上游多几个提交；没有上游、HEAD 分离或不在仓库里时为 0。
pub fn ahead_of_upstream(dir: &Path) -> usize {
    git(dir, &["rev-list", "--count", "@{upstream}..HEAD"])
        .and_then(|out| String::from_utf8_lossy(&out).trim().parse().ok())
        .unwrap_or(0)
}

/// git 给的仓库根解析过符号链接；按 `dir` 的写法换回来，界面拿 `dir` 下的路径和它比前缀
/// 才对得上。`dir` 本身不在仓库根下面（仓库内部的符号链接）时保持原样。按层数往上数到的那一级
/// 不一定就是仓库根：`dir` 经过仓库里指向别的深度的符号链接、或者是 `sub`、`.` 这样的相对写法
/// 数到了头（空路径），都核对它解析出来是不是仓库根，不是就用 git 给的。
fn local_root(dir: &Path, root: PathBuf) -> PathBuf {
    let (Ok(real_dir), Ok(real_root)) = (fs::canonicalize(dir), fs::canonicalize(&root)) else {
        return root;
    };
    let Ok(rel) = real_dir.strip_prefix(&real_root) else {
        return root;
    };
    dir.ancestors()
        .nth(rel.components().count())
        .filter(|local| !local.as_os_str().is_empty() && fs::canonicalize(local).is_ok_and(|real| real == real_root))
        .map_or(root, Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(out: &str) -> Vec<&str> {
        local_filter_names(out.as_bytes()).into_iter().map(|name| std::str::from_utf8(name).unwrap()).collect()
    }

    #[test]
    fn picks_filters_from_repository_config_only() {
        let out = "local\0filter.evil.clean\nsh -c x\0global\0filter.lfs.clean\ngit-lfs clean\0\
                   worktree\0filter.My Odd.x.process\ncat\0system\0filter.sys.process\ncat\0\
                   local\0filter.evil.process\ncat\0local\0filter.Up.clean\n\0\
                   local\0filter.lfs.clean\ngit-lfs clean -- %f\0local\0filter.lfs.process\ngit-lfs filter-process\0\
                   local\0filter.fake.process\ngit-lfs filter-process; sh x\0";
        assert_eq!(names(out), ["evil", "My Odd.x", "Up", "fake"]);
        assert!(names("").is_empty());
    }

    #[test]
    fn repository_lfs_extension_disables_lfs_filters_too() {
        let lfs = "global\0filter.lfs.clean\ngit-lfs clean -- %f\0global\0filter.lfs.process\ngit-lfs filter-process\0\
                   local\0filter.mine.clean\ngit-lfs clean -- %f\0";
        assert!(names(lfs).is_empty());
        // 全局配的扩展是用户自己的，不算。
        assert!(names(&format!("{lfs}global\0lfs.extension.x.clean\nfoo\0")).is_empty());
        let evil = format!("{lfs}local\0lfs.extension.x.clean\nsh -c evil\0");
        assert_eq!(names(&evil), ["lfs", "mine"]);
        let evil = format!("{lfs}worktree\0lfs.extension.x.priority\n0\0");
        assert_eq!(names(&evil), ["lfs", "mine"]);
    }

    #[cfg(unix)]
    #[test]
    fn overrides_filter_names_that_are_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let out = b"local\0filter.bad\xff.clean\nsh -c x\0";
        let names = local_filter_names(out);
        assert_eq!(names, [b"bad\xff".as_slice()]);
        let env = override_env(&names, 2);
        assert_eq!(env[0], ("GIT_CONFIG_COUNT".into(), "5".into()));
        assert_eq!(env[1].0, "GIT_CONFIG_KEY_2");
        assert_eq!(env[1].1.as_bytes(), b"filter.bad\xff.clean");
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_symlinked_spelling_of_the_root() {
        let base = std::env::temp_dir().join(format!("runode-git-root-{}", std::process::id()));
        let real = base.join("real");
        std::fs::create_dir_all(real.join("sub")).unwrap();
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(local_root(&link.join("sub"), real.clone()), link);
        assert_eq!(local_root(&link, real.clone()), link);
        assert_eq!(local_root(&real.join("sub"), real.clone()), real);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn falls_back_to_the_git_root_when_the_spelling_does_not_lead_there() {
        let base = std::env::temp_dir().join(format!("runode-git-root-inner-{}", std::process::id()));
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("deep/sub")).unwrap();
        // 仓库里的符号链接指向更深的一层：往上数两级数到了仓库外面，不能当仓库根。
        let link = repo.join("link");
        std::os::unix::fs::symlink(repo.join("deep/sub"), &link).unwrap();
        assert_eq!(local_root(&link, repo.clone()), repo);
        assert_eq!(local_root(&repo.join("deep/sub"), repo.clone()), repo);
        // 相对的写法数到头是空路径（测试的当前目录是这个 crate 的目录，仓库根当它的上一级），也用 git 给的。
        let parent = std::env::current_dir().unwrap().parent().unwrap().to_path_buf();
        assert_eq!(local_root(Path::new("."), parent.clone()), parent);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
