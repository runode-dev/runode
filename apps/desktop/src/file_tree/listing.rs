//! 读文件树要显示的目录，以及按 git 状态给路径找标记。不碰界面；app 在后台读 git 状态
//! 的同一次任务里调 `list_dirs`，文件树展开目录、改了文件时也在后台调。

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use runode_git::{self as git, FileStatus};

pub use runode_files::Listings;
pub(crate) use runode_files::{DirEntry, MAX_COMPACT, single_dir};

/// 读 `dirs` 这些目录，被忽略的子目录（按 git 状态 `git` 算）不往下看。
pub fn list_dirs(dirs: Vec<PathBuf>, git: Option<&git::Repos>) -> Listings {
    runode_files::list_dirs(dirs, |child| {
        git.is_some_and(|git| child.strip_prefix(&git.main.root).is_ok_and(|rel| git.is_ignored(rel)))
    })
}

/// 文件树里一项的 git 标记。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decoration {
    None,
    Status(FileStatus),
    /// 目录里有改动的文件。
    ContainsChanges,
    Ignored,
}

/// 按一份 git 状态算好的改动表：哪些文件有改动、哪些目录里含着改动。改动多时算一遍不便宜，文件树按
/// 快照留着一份，git 状态换了才重算。
#[derive(Default)]
pub(crate) struct GitChanges {
    /// 主仓库和子仓库里有改动的文件，相对主仓库根。
    statuses: HashMap<PathBuf, FileStatus>,
    /// 含有改动文件的目录，相对主仓库根。
    changed_dirs: HashSet<PathBuf>,
}

impl GitChanges {
    pub(crate) fn new(git: Option<&git::Repos>) -> Self {
        let statuses: HashMap<_, _> = git.iter().flat_map(|git| git.statuses()).collect();
        let mut changed_dirs = HashSet::new();
        for path in statuses.keys() {
            for dir in path.ancestors().skip(1).filter(|dir| !dir.as_os_str().is_empty()) {
                // 记过的目录，它上面各级也都记过了。
                if !changed_dirs.insert(dir.to_path_buf()) {
                    break;
                }
            }
        }
        Self { statuses, changed_dirs }
    }
}

/// 按 git 状态给文件树里的路径找标记。子模块和嵌套仓库里的文件按它们自己那个仓库的状态。`changes` 要是
/// 按同一份 `git` 算的。
pub(crate) struct Decorator<'a> {
    git: Option<&'a git::Repos>,
    changes: &'a GitChanges,
}

impl<'a> Decorator<'a> {
    pub(crate) fn new(git: Option<&'a git::Repos>, changes: &'a GitChanges) -> Self {
        Self { git, changes }
    }

    pub(crate) fn of(&self, path: &Path, is_dir: bool) -> Decoration {
        let Some(git) = self.git else {
            return Decoration::None;
        };
        let Ok(rel) = path.strip_prefix(&git.main.root) else {
            return Decoration::None;
        };
        if git.is_ignored(rel) {
            return Decoration::Ignored;
        }
        let own = self.changes.statuses.get(rel).copied();
        if is_dir {
            // 目录自己也可能有状态：子模块记着的提交号变了，嵌套仓库在外层是个未跟踪的目录。
            if own.is_some() || self.changes.changed_dirs.contains(rel) {
                return Decoration::ContainsChanges;
            }
        } else if let Some(status) = own {
            return Decoration::Status(status);
        }
        Decoration::None
    }
}
