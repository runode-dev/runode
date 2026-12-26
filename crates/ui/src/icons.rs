//! 桌面 app 的图标都在这里，连同文件编进二进制：部件自己画的、窗口和各页用的，以及 GitHub Actions 的状态图标
//! （`github_actions`）和各家 agent 的 logo（`agent_logos`）。app 的资源（`AssetSource`）从 `all` 里取，
//! 文件类型的彩色图标在 `file_icons`，`all` 也一并列出。

crate::icons! {
    pub FILES, "icons/", "../assets/icons/";
    pub CHEVRON_RIGHT_ICON = "chevron-right",
    pub CHEVRON_DOWN_ICON = "chevron-down",
    /// 常用动作：运行、加、刷新、同步、打开文件、删除、编辑、在终端里跑、在浏览器里打开、取消、复制、固定。
    pub PLAY_ICON = "play",
    pub PLUS_ICON = "plus",
    pub REFRESH_ICON = "refresh",
    pub SYNC_ICON = "sync",
    pub OPEN_FILE_ICON = "open-file",
    pub TRASH_ICON = "trash",
    pub PENCIL_ICON = "pencil",
    pub TERMINAL_ICON = "terminal",
    pub GLOBE_ICON = "globe",
    pub BAN_ICON = "ban",
    pub COPY_ICON = "copy",
    pub PIN_ICON = "pin",
    pub CODE_ICON = "code",
    /// 取消暂存、放弃改动和打勾。
    pub MINUS_ICON = "minus",
    pub DISCARD_ICON = "discard",
    pub CHECK_ICON = "check",
    pub ARROW_DOWN_ICON = "arrow-down",
    pub ARROW_UP_ICON = "arrow-up",
    /// 跳到 app 外面（系统设置）去办。
    pub ARROW_UP_RIGHT_ICON = "arrow-up-right",
    /// 通知。
    pub BELL_ICON = "bell",
    pub MAXIMIZE_ICON = "maximize",
    pub MINIMIZE_ICON = "minimize",
    /// 搬到单独的窗口里、搬回来。
    pub POP_OUT_ICON = "pop-out",
    pub POP_IN_ICON = "pop-in",
    /// 分屏浮到别的分屏上面、停靠回去。
    pub FLOAT_ICON = "float",
    pub DOCK_ICON = "dock",
    /// 「更多」菜单。
    pub MORE_ICON = "more",
    /// 切换树形式、列表形式的按钮，画的是切过去以后的样子。
    pub VIEW_TREE_ICON = "view-tree",
    pub VIEW_LIST_ICON = "view-list",
    /// 浏览文件夹、在访达里打开。
    pub FOLDER_OPEN_ICON = "folder-open",
    /// 侧栏里的项目，以及添加项目。
    pub FOLDER_ICON = "folder",
    pub FOLDER_PLUS_ICON = "folder-plus",
    /// 侧栏里一起收起、一起展开所有项目。
    pub COLLAPSE_ALL_ICON = "chevrons-collapse",
    pub EXPAND_ALL_ICON = "chevrons-expand",
    /// 关闭、清空。
    pub CLOSE_ICON = "close",
    pub BRANCH_ICON = "branch",
    pub GIT_ICON = "git",
    /// 让 AI 写东西。
    pub SPARKLE_ICON = "sparkle",
    /// 搜索框前面的过滤图标和搜索图标。
    pub FILTER_ICON = "filter",
    pub SEARCH_ICON = "search",
    pub STASH_APPLY_ICON = "stash-apply",
    pub STASH_POP_ICON = "stash-pop",
    pub DIFF_ICON = "diff",
    pub WRAP_ICON = "wrap",
    /// GitHub 提示块（`> [!NOTE]` 这类）标题前的图标。
    pub ALERT_NOTE_ICON = "alert-note",
    pub ALERT_TIP_ICON = "alert-tip",
    pub ALERT_IMPORTANT_ICON = "alert-important",
    pub ALERT_WARNING_ICON = "alert-warning",
    pub ALERT_CAUTION_ICON = "alert-caution",
    pub SIDEBAR_ICON = "sidebar",
    /// 文件树和右侧面板。
    pub FILES_ICON = "files",
    pub PANEL_RIGHT_ICON = "panel-right",
    /// 向上的箭头（展开）。
    pub CHEVRON_UP_ICON = "chevron-up",
    pub SPLIT_RIGHT_ICON = "split-right",
    pub SPLIT_DOWN_ICON = "split-down",
    /// 深色底上的提示符。
    pub PROMPT_ICON = "prompt",
    /// 去看等回答的分屏。
    pub EYE_ICON = "eye",
    /// 防止休眠、内存、终端数、端口和远程主机。
    pub COFFEE_ICON = "coffee",
    pub MEMORY_ICON = "memory",
    pub SHELL_ICON = "shell",
    pub POWERSHELL_ICON = "powershell",
    pub PLUG_ICON = "plug",
    pub SERVER_ICON = "server",
    pub PHONE_ICON = "phone",
    /// 定时和看板。
    pub CLOCK_ICON = "clock",
    /// 立即触发一次定时。
    pub ZAP_ICON = "zap",
    pub KANBAN_ICON = "kanban",
    /// 新建任务。
    pub KANBAN_PLUS_ICON = "kanban-plus",
    /// 返回和设置各页的图标。
    pub ARROW_LEFT_ICON = "arrow-left",
    pub SETTINGS_ICON = "settings",
    pub SLIDERS_ICON = "sliders",
    pub PALETTE_ICON = "palette",
    pub KEYBOARD_ICON = "keyboard",
    pub MIC_ICON = "mic",
    pub MONITOR_ICON = "monitor",
    /// 试听提示音，手机模拟器的音量加。
    pub VOLUME_ICON = "volume",
    /// 手机模拟器机身上的键：音量减、主屏幕、最近任务、旋转、锁屏，和关掉模拟器。
    pub VOLUME_DOWN_ICON = "volume-down",
    pub HOME_ICON = "home",
    pub APP_SWITCHER_ICON = "app-switcher",
    pub ROTATE_ICON = "rotate",
    pub LOCK_ICON = "lock",
    pub POWER_ICON = "power",
    /// 停下在跑的容器。
    pub STOP_ICON = "stop",
    /// 容器页，和它左边列的各类东西：容器、镜像、卷、网络、Pod、工作负载。
    pub CONTAINER_ICON = "container",
    pub LAYERS_ICON = "layers",
    pub DISK_ICON = "disk",
    pub NETWORK_ICON = "network",
    pub POD_ICON = "pod",
    pub WORKLOAD_ICON = "workload",
    /// 代码编辑器的查找栏用的：区分大小写、整词、替换和上一个匹配。文件名是 gpui-component 定的。
    pub CASE_SENSITIVE_ICON = "case-sensitive",
    pub WHOLE_WORD_ICON = "whole-word",
    pub REPLACE_ICON = "replace",
    pub CHEVRON_LEFT_ICON = "chevron-left",
}

/// GitHub Actions 页的标签和工作流的图标，运行和 step 各种状态的图标（出自 vscode-github-actions，MIT，
/// 见图标目录里的 LICENSE）。
pub mod github_actions {
    crate::icons! {
        pub FILES, "icons/actions/", "../assets/icons/actions/";
        pub WORKFLOW_ICON = "workflow",
        pub SUCCESS_ICON = "success",
        pub FAILURE_ICON = "failure",
        pub CANCELLED_ICON = "cancelled",
        pub SKIPPED_ICON = "skipped",
        pub INPROGRESS_ICON = "inprogress",
        pub QUEUED_ICON = "queued",
        pub WAITING_ICON = "waiting",
        pub PENDING_ICON = "pending",
    }
}

/// 各家 agent 的 logo，出处和许可写在图标目录的 `LICENSE` 里；哪个 agent 用哪个、按原色还是染色由 app 定。
pub mod agent_logos {
    crate::icons! {
        pub FILES, "icons/agents/", "../assets/icons/agents/";
        pub PI = "pi",
        pub CLAUDE = "claude",
        pub CODEX = "codex",
        pub GEMINI = "gemini",
        pub CURSOR = "cursor",
        pub DEVIN = "devin",
        pub ANTIGRAVITY = "antigravity",
        pub CLINE = "cline",
        pub MASTRACODE = "mastracode",
        pub OPENCODE = "opencode",
        pub GITHUB_COPILOT = "github-copilot",
        pub KIMI = "kimi",
        pub KIRO = "kiro",
        pub AMP = "amp",
        pub GROK = "grok",
        pub HERMES = "hermes",
        pub KILO = "kilo",
        pub QODER = "qoder",
        pub QWEN = "qwen",
        pub GOOSE = "goose",
        pub JUNIE = "junie",
        pub OPENHANDS = "openhands",
        pub TRAE = "trae",
        pub CODEBUDDY = "codebuddy",
        pub MISTRAL_VIBE = "mistral-vibe",
        pub JULES = "jules",
        pub OMP = "omp",
        pub MUSE = "muse",
    }
}

/// SSH 主机和手机模拟器上跑的系统的 logo，出处和许可写在图标目录的 `LICENSE` 里。
pub mod system_logos {
    crate::icons! {
        pub FILES, "icons/systems/", "../assets/icons/systems/";
        pub ANDROID = "android",
        pub APPLE = "apple",
        pub HARMONYOS = "harmonyos",
        pub LINUX = "linux",
        pub WINDOWS = "windows",
    }
}

/// 编进二进制的图标：`svg()`、`img()` 这类元素按路径向 GPUI 要文件，GPUI 再来这里取。app 建应用时交给 GPUI。
pub struct Assets;

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        Ok(all().find(|(name, _)| *name == path).map(|(_, data)| std::borrow::Cow::Borrowed(*data)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(all().filter(|(name, _)| name.starts_with(path)).map(|(name, _)| (*name).into()).collect())
    }
}

/// 所有图标的资源路径和内容，`Assets` 按路径从这里取。
pub fn all() -> impl Iterator<Item = &'static (&'static str, &'static [u8])> {
    FILES
        .iter()
        .chain(github_actions::FILES)
        .chain(agent_logos::FILES)
        .chain(system_logos::FILES)
        .chain(crate::file_icons::FILES)
}
