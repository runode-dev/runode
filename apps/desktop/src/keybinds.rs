//! 装上快捷键：`keybind` 的写法、动作名和默认绑定在 `runode_config::keybind`，这里把解析好的
//! 动作换成 GPUI 的动作，定下各自在哪些上下文里生效，再加上命令的快捷键（`TaskKeys`）和搜索框、多行输入框
//! 自己的编辑键。

use gpui::{App, Global, KeyBinding};
use runode_config::{
    Keybind,
    keybind::{self, Action},
};

use crate::{
    config::AppConfig,
    menus::{
        About, CloseAllWindows, CloseWindow, Hide, HideOthers, Minimize, NewWindow, OpenConfiguration, OpenSettings,
        Quit, ReloadConfiguration, ShowAll, ToggleFullScreen, Zoom,
    },
    terminal_view::{
        ClearScreen, DecreaseFontSize, Dictate, IncreaseFontSize, JumpToPrompt, PasteSelection, ReloadShell,
        ResetFontSize, ScrollPageDown, ScrollPageUp, ScrollToBottom, ScrollToSelection, ScrollToTop, SearchSelection,
        SendText, StartSearch, WriteScreenFile,
    },
    ui::{
        actions::{Copy, Cut, FocusTerminal, InsertFilePath, Paste, Redo, SelectAll, Undo},
        input::{EndSearch, SearchNext, SearchPrevious},
        textarea::SubmitText,
    },
    window::{
        ArrangePanes, ClosePane, CloseTab, CloseWorkspace, CollapseSelectedFile, CopyPath, CopyRelativePath,
        DeleteFile, EqualizePanes, ExpandSelectedFile, FocusNextPane, FocusPane, FocusPreviousPane, GotoAgent,
        MovePaneToNewTab, MovePaneToWindow, NewAgentTab, NewShellTab, NewSplitDown, NewSplitRight, NewTab, NewTodo,
        NewWorkspace, NextAgent, NextTab, NextWorkspace, OpenSelectedFile, PreviousTab, PreviousWorkspace, RenameFile,
        RenameWorkspace, ResizePane, RevealInFinder, RunTaskKey, SelectFirstFile, SelectLastFile, SelectLastTab,
        SelectLastWorkspace, SelectNextFile, SelectPreviousFile, SelectTab, SelectWorkspace, SwapPane, TaskKeys,
        ToggleFiles, ToggleGit, ToggleGitHubActions, ToggleKanban, TogglePaneFloat, TogglePaneFold, TogglePaneZoom,
        ToggleSchedules, ToggleSidebar, ToggleStatusBar, ToggleTasks,
    },
};

/// 绑定生效的上下文，`None` 表示全局。
type Contexts = &'static [Option<&'static str>];

const GLOBAL: Contexts = &[None];
const WINDOW: Contexts = &[Some("Window")];
const TERMINAL: Contexts = &[Some("Terminal")];
/// 终端的搜索框（单行输入框 `InputState`）不在 `Terminal` 上下文里，搜索导航在那里也要能用。
const TERMINAL_AND_TEXT_FIELD: Contexts = &[Some("Terminal"), Some("TextField")];
/// 预览栏和 Review 页里的文字也能全选；单行、多行输入框都能全选、复制、粘贴。
const SELECT_ALL: Contexts = &[Some("Terminal"), Some("TextField"), Some("TextArea"), Some("Preview"), Some("Review")];
/// 预览栏和 Review 页里选中的文字也能复制；文件树里复制、粘贴的是选中的文件。
const COPY: Contexts =
    &[Some("Terminal"), Some("TextField"), Some("TextArea"), Some("Preview"), Some("Review"), Some("FileTree")];
const PASTE: Contexts = &[Some("Terminal"), Some("TextField"), Some("TextArea"), Some("FileTree")];
/// 文件树有焦点、又不在新建或改名时；改名时方向键这些归输入框。
const FILE_TREE: &str = "FileTree && !editing";
const INSERT_PATH: Contexts = &[Some(FILE_TREE), Some("Preview"), Some("GitPanel")];
const FOCUS_TERMINAL: Contexts = &[Some(FILE_TREE), Some("GitPanel")];

/// 配置里的动作对应的 GPUI 动作，以及它生效的上下文。
fn gpui_action(action: Action) -> (Box<dyn gpui::Action>, Contexts) {
    fn boxed(action: impl gpui::Action) -> Box<dyn gpui::Action> {
        Box::new(action)
    }
    match action {
        Action::About => (boxed(About), GLOBAL),
        Action::Quit => (boxed(Quit), GLOBAL),
        Action::OpenSettings => (boxed(OpenSettings), GLOBAL),
        Action::OpenConfig => (boxed(OpenConfiguration), GLOBAL),
        Action::ReloadConfig => (boxed(ReloadConfiguration), GLOBAL),
        Action::Hide => (boxed(Hide), GLOBAL),
        Action::HideOthers => (boxed(HideOthers), GLOBAL),
        Action::ShowAll => (boxed(ShowAll), GLOBAL),
        Action::NewWindow => (boxed(NewWindow), GLOBAL),
        Action::CloseWindow => (boxed(CloseWindow), GLOBAL),
        Action::CloseAllWindows => (boxed(CloseAllWindows), GLOBAL),
        Action::Minimize => (boxed(Minimize), GLOBAL),
        Action::ToggleMaximize => (boxed(Zoom), GLOBAL),
        Action::ToggleFullscreen => (boxed(ToggleFullScreen), GLOBAL),
        Action::NewTab => (boxed(NewTab), WINDOW),
        Action::NewShellTab(n) => (boxed(NewShellTab(n)), WINDOW),
        Action::NewAgentTab(n) => (boxed(NewAgentTab(n)), WINDOW),
        Action::CloseTab => (boxed(CloseTab), WINDOW),
        Action::NextTab => (boxed(NextTab), WINDOW),
        Action::PreviousTab => (boxed(PreviousTab), WINDOW),
        Action::LastTab => (boxed(SelectLastTab), WINDOW),
        Action::GotoTab(n) => (boxed(SelectTab(n)), WINDOW),
        Action::NewSplitRight => (boxed(NewSplitRight), WINDOW),
        Action::NewSplitDown => (boxed(NewSplitDown), WINDOW),
        Action::CloseSurface => (boxed(ClosePane), WINDOW),
        Action::FocusPreviousSplit => (boxed(FocusPreviousPane), WINDOW),
        Action::FocusNextSplit => (boxed(FocusNextPane), WINDOW),
        Action::FocusSplit(direction) => (boxed(FocusPane(direction)), WINDOW),
        Action::ResizeSplit(direction) => (boxed(ResizePane(direction)), WINDOW),
        Action::SwapSplit(direction) => (boxed(SwapPane(direction)), WINDOW),
        Action::MoveSplitToNewTab => (boxed(MovePaneToNewTab), WINDOW),
        Action::EqualizeSplits => (boxed(EqualizePanes), WINDOW),
        Action::ToggleSplitZoom => (boxed(TogglePaneZoom), WINDOW),
        Action::ToggleSplitFold => (boxed(TogglePaneFold), WINDOW),
        Action::ToggleSplitFloat => (boxed(TogglePaneFloat), WINDOW),
        Action::MoveSplitToWindow => (boxed(MovePaneToWindow), WINDOW),
        Action::ArrangeSplits => (boxed(ArrangePanes), WINDOW),
        Action::NewWorkspace => (boxed(NewWorkspace), WINDOW),
        Action::CloseWorkspace => (boxed(CloseWorkspace), WINDOW),
        Action::RenameWorkspace => (boxed(RenameWorkspace), WINDOW),
        Action::NextWorkspace => (boxed(NextWorkspace), WINDOW),
        Action::PreviousWorkspace => (boxed(PreviousWorkspace), WINDOW),
        Action::LastWorkspace => (boxed(SelectLastWorkspace), WINDOW),
        Action::GotoWorkspace(n) => (boxed(SelectWorkspace(n)), WINDOW),
        Action::ToggleSidebar => (boxed(ToggleSidebar), WINDOW),
        Action::ToggleStatusBar => (boxed(ToggleStatusBar), WINDOW),
        Action::ToggleGit => (boxed(ToggleGit), WINDOW),
        Action::ToggleFiles => (boxed(ToggleFiles), WINDOW),
        Action::ToggleGitHubActions => (boxed(ToggleGitHubActions), WINDOW),
        Action::ToggleTasks => (boxed(ToggleTasks), WINDOW),
        Action::GotoAgent => (boxed(GotoAgent), WINDOW),
        Action::NextAgent => (boxed(NextAgent), WINDOW),
        Action::ToggleKanban => (boxed(ToggleKanban), WINDOW),
        Action::ToggleSchedules => (boxed(ToggleSchedules), WINDOW),
        Action::NewTodo => (boxed(NewTodo), WINDOW),
        Action::Copy => (boxed(Copy), COPY),
        Action::Paste => (boxed(Paste), PASTE),
        Action::PasteSelection => (boxed(PasteSelection), TERMINAL),
        Action::SelectAll => (boxed(SelectAll), SELECT_ALL),
        Action::ClearScreen => (boxed(ClearScreen), TERMINAL),
        Action::ReloadShell => (boxed(ReloadShell), TERMINAL),
        Action::ScrollToTop => (boxed(ScrollToTop), TERMINAL),
        Action::ScrollToBottom => (boxed(ScrollToBottom), TERMINAL),
        Action::ScrollPageUp => (boxed(ScrollPageUp), TERMINAL),
        Action::ScrollPageDown => (boxed(ScrollPageDown), TERMINAL),
        Action::ScrollToSelection => (boxed(ScrollToSelection), TERMINAL),
        Action::JumpToPrompt(n) => (boxed(JumpToPrompt(n)), TERMINAL),
        Action::SendText(text) => (boxed(SendText(text)), TERMINAL),
        Action::StartSearch => (boxed(StartSearch), TERMINAL),
        Action::SearchSelection => (boxed(SearchSelection), TERMINAL),
        Action::SearchNext => (boxed(SearchNext), TERMINAL_AND_TEXT_FIELD),
        Action::SearchPrevious => (boxed(SearchPrevious), TERMINAL_AND_TEXT_FIELD),
        Action::EndSearch => (boxed(EndSearch), TERMINAL_AND_TEXT_FIELD),
        Action::WriteScreenFile(file) => (boxed(WriteScreenFile(file)), TERMINAL),
        Action::IncreaseFontSize => (boxed(IncreaseFontSize), TERMINAL),
        Action::DecreaseFontSize => (boxed(DecreaseFontSize), TERMINAL),
        Action::ResetFontSize => (boxed(ResetFontSize), TERMINAL),
        Action::Dictate => (boxed(Dictate), TERMINAL),
    }
}

/// 这个构建跑在哪个系统上，解析手边没有 `App` 的按键写法时用。
pub(crate) const OS: gpui::OperatingSystem = if cfg!(target_os = "macos") {
    gpui::OperatingSystem::Mac
} else if cfg!(windows) {
    gpui::OperatingSystem::Windows
} else {
    gpui::OperatingSystem::Linux
};

/// `KeyBinding::new` 只认写明的修饰键，`secondary` 在这里换成 macOS 上的 Cmd、别处的 Ctrl。
macro_rules! secondary {
    ($keys:literal) => {
        if cfg!(target_os = "macos") { concat!("cmd-", $keys) } else { concat!("ctrl-", $keys) }
    };
}

/// 单行、多行输入框自己的编辑键，搜索时在终端里按 Esc 关掉搜索栏，以及文件树里的按键，不开放配置。
fn fixed_bindings() -> Vec<KeyBinding> {
    let tree = Some(FILE_TREE);
    let mut bindings = vec![
        KeyBinding::new("enter", SearchNext, Some("TextField")),
        KeyBinding::new("shift-enter", SearchPrevious, Some("TextField")),
        KeyBinding::new("escape", EndSearch, Some("TextField")),
        KeyBinding::new(secondary!("x"), Cut, Some("TextField")),
        KeyBinding::new(secondary!("z"), Undo, Some("TextField")),
        KeyBinding::new(secondary!("shift-z"), Redo, Some("TextField")),
        // 点回终端后搜索栏还开着，Esc 照样关掉它；没在搜索时 Esc 照常发给程序。
        KeyBinding::new("escape", EndSearch, Some("Terminal && searching")),
        // 多行输入框里回车换行（输入框自己处理），secondary-enter 提交。macOS 的默认配置里 cmd-enter 是全局的
        // 切换全屏，GPUI 把全局绑定当作和最深的上下文一样深，同样深时后加的优先，所以这条放在后面就盖过它。
        KeyBinding::new(secondary!("enter"), SubmitText, Some("TextArea")),
        KeyBinding::new(secondary!("x"), Cut, Some("TextArea")),
        KeyBinding::new(secondary!("z"), Undo, Some("TextArea")),
        KeyBinding::new(secondary!("shift-z"), Redo, Some("TextArea")),
        KeyBinding::new("up", SelectPreviousFile, tree),
        KeyBinding::new("down", SelectNextFile, tree),
        KeyBinding::new("home", SelectFirstFile, tree),
        KeyBinding::new("end", SelectLastFile, tree),
        KeyBinding::new(secondary!("up"), SelectFirstFile, tree),
        KeyBinding::new("left", CollapseSelectedFile, tree),
        KeyBinding::new("right", ExpandSelectedFile, tree),
        // 空格在预览栏里打开，回车改名。
        KeyBinding::new("space", OpenSelectedFile, tree),
        KeyBinding::new(secondary!("down"), OpenSelectedFile, tree),
        KeyBinding::new("enter", RenameFile, tree),
        KeyBinding::new("f2", RenameFile, tree),
        KeyBinding::new(secondary!("backspace"), DeleteFile, tree),
        KeyBinding::new(secondary!("x"), Cut, tree),
        KeyBinding::new(secondary!("alt-r"), RevealInFinder, tree),
        KeyBinding::new(secondary!("alt-c"), CopyPath, tree),
        KeyBinding::new(secondary!("alt-shift-c"), CopyRelativePath, tree),
    ];
    // 和 VS Code 的 Claude Code 扩展把选区交给 agent 的键一样。
    bindings.extend(INSERT_PATH.iter().map(|c| KeyBinding::new(secondary!("alt-k"), InsertFilePath, *c)));
    // 和 Zed、VS Code 在 macOS 上跳到行号的键一样。
    bindings.push(KeyBinding::new("ctrl-g", crate::preview_panel::GoToLine, Some("Preview")));
    // 和 Zed、VS Code 选下一处相同文字的键一样。
    bindings.push(KeyBinding::new(secondary!("d"), crate::preview_panel::SelectNextOccurrence, Some("Preview")));
    // 编辑器里打开查找、替换的键，焦点在查找栏里时照样管用。
    let replace = if cfg!(target_os = "macos") { "cmd-shift-f" } else { "ctrl-h" };
    bindings.push(KeyBinding::new(secondary!("f"), gpui_component::input::Search, Some("FindBar")));
    bindings.push(KeyBinding::new(replace, gpui_component::input::Replace, Some("FindBar")));
    bindings.extend(FOCUS_TERMINAL.iter().map(|c| KeyBinding::new("escape", FocusTerminal, *c)));
    // macOS 各个 app 通用的全屏快捷键 🌐F。
    if cfg!(target_os = "macos") {
        bindings.push(KeyBinding::new("fn-f", ToggleFullScreen, None));
    }
    // 别的平台上终端里单按 Ctrl 的键归 shell，复制、粘贴是 Ctrl+Shift 加字母；终端外照那里的习惯单按 Ctrl。
    if cfg!(not(target_os = "macos")) {
        let outside_terminal = |contexts: Contexts| contexts.iter().flatten().filter(|c| **c != "Terminal");
        bindings.extend(outside_terminal(COPY).map(|c| KeyBinding::new("ctrl-c", Copy, Some(c))));
        bindings.extend(outside_terminal(PASTE).map(|c| KeyBinding::new("ctrl-v", Paste, Some(c))));
        bindings.extend(outside_terminal(SELECT_ALL).map(|c| KeyBinding::new("ctrl-a", SelectAll, Some(c))));
        bindings.extend(["TextField", "TextArea"].map(|c| KeyBinding::new("ctrl-y", Redo, Some(c))));
    }
    bindings
}

/// 上次装上的 `keybind`、命令的快捷键、界面语言和菜单里有没有「退出并结束所有会话」（跟着配置项
/// `terminal-host` 变），配置重载但都没变时不必重绑、重设菜单。
#[derive(PartialEq)]
struct Bound(Vec<Keybind>, TaskKeys, String, bool);

impl Global for Bound {}

/// `gpui_component::init` 给代码编辑器装的按键里有上下文的那些。`bind` 每次先清空键位表，再照这份装回去。
struct EditorKeys(Vec<KeyBinding>);

impl Global for EditorKeys {}

/// 按当前配置装上快捷键，并在配置重载后跟着更新。要在 `gpui_component::init` 之后调。
pub fn install(cx: &mut App) {
    let editor =
        cx.key_bindings().borrow().bindings().filter(|binding| binding.predicate().is_some()).cloned().collect();
    cx.set_global(EditorKeys(editor));
    bind(cx);
    cx.observe_global::<AppConfig>(bind).detach();
}

fn bind(cx: &mut App) {
    let keybinds = cx.global::<AppConfig>().0.keybinds.clone();
    let tasks = cx.try_global::<TaskKeys>().cloned().unwrap_or_default();
    let locale = crate::i18n::current();
    let end_sessions = crate::window::end_sessions_in_menu();
    let bound = Bound(keybinds, tasks, locale, end_sessions);
    if cx.try_global::<Bound>() == Some(&bound) {
        return;
    }
    let mut bindings = Vec::new();
    let table = keybind::resolve(&bound.0);
    for (keys, action) in &table {
        // 设置页里没有分屏，关分屏的键收起设置页。
        if *action == Action::CloseSurface {
            bindings.extend(load(keys, Box::new(crate::settings::CloseSettings), Some("Settings"), cx));
        }
        let (action, contexts) = gpui_action(action.clone());
        for context in contexts {
            bindings.extend(load(keys, action.boxed_clone(), *context, cx));
        }
    }
    bindings.extend(task_bindings(&table, &bound.1.triggers(), cx));
    // 固定绑定放在后面：同一上下文里后加的优先，搜索时 Esc 照样先关搜索栏；菜单上的快捷键
    // 取的是一个动作最早的绑定，这样「查找下一个」显示 ⌘G 而不是搜索框里的回车。
    bindings.extend(fixed_bindings());
    cx.clear_key_bindings();
    // 编辑器的按键放在前面，同一个键在同一上下文里配置的绑定优先。
    cx.bind_keys(cx.global::<EditorKeys>().0.clone());
    cx.bind_keys(bindings);
    // 菜单上显示的快捷键是设置菜单时从键位表里查的，换了绑定要重设一次。
    crate::menus::set_menus(cx);
    cx.set_global(bound);
}

/// 命令的快捷键 `triggers`（GPUI 的写法），要放在配置 `table` 的绑定后面，同一上下文里先试它们。这个键原来的
/// 动作在哪些上下文里生效，它也在那里绑一份，不然更深的上下文里原来的动作先跑。这里没绑这个键时
/// `RunTaskKey` 往下传，原来的动作照样跑。
fn task_bindings(table: &[(String, Action)], triggers: &[&str], cx: &App) -> Vec<KeyBinding> {
    let mut bindings = Vec::new();
    for keys in triggers {
        let mut contexts = WINDOW.to_vec();
        let action = table.iter().find(|(bound, _)| bound == keys).map(|(_, action)| gpui_action(action.clone()).1);
        contexts.extend(action.into_iter().flatten().filter(|context| !WINDOW.contains(context)));
        for context in contexts {
            bindings.extend(load(keys, Box::new(RunTaskKey((*keys).to_owned())), context, cx));
        }
    }
    bindings
}

/// 把一条按键写法绑到 `action` 上，只在 `context` 里生效；写法不认得时记一条警告，返回 `None`。
fn load(keys: &str, action: Box<dyn gpui::Action>, context: Option<&str>, cx: &App) -> Option<KeyBinding> {
    let predicate = context.map(|c| gpui::KeyBindingContextPredicate::parse(c).unwrap().into());
    KeyBinding::load(keys, action, predicate, false, None, cx)
        .inspect_err(|err| tracing::warn!("keybind {keys}: {err}"))
        .ok()
}

/// 触发键（`keybind` 的写法）一个键一个键帽（`ui::keys`），连按的几个键各一组；`digit` 显示成 1…9，认不出的
/// 原样一个键帽。
pub(crate) fn caps(trigger: &str) -> Vec<Vec<String>> {
    let Ok(keys) = keybind::parse_trigger(trigger) else {
        return vec![vec![trigger.to_owned()]];
    };
    keys.split(' ')
        .map(|stroke| {
            let digits = stroke.strip_suffix("digit").map(|prefix| format!("{prefix}1"));
            let Ok(keystroke) = gpui::Keystroke::parse_with_os(digits.as_deref().unwrap_or(stroke), OS) else {
                return vec![stroke.to_owned()];
            };
            let mut caps = crate::ui::keys::caps(keystroke.modifiers, &keystroke.key);
            if digits.is_some()
                && let Some(key) = caps.last_mut()
            {
                *key = "1…9".to_owned();
            }
            caps
        })
        .collect()
}

/// 触发键写成一段字。
pub(crate) fn caps_text(trigger: &str) -> String {
    caps(trigger).iter().map(|stroke| crate::ui::keys::join(stroke)).collect::<Vec<_>>().join(" ")
}

/// Cmd（别的平台是 Ctrl）加 `key` 写成一段字，给界面文字里提到这类快捷键的地方用。
pub(crate) fn secondary_text(key: &str) -> String {
    caps_text(&format!("{}+{key}", if cfg!(target_os = "macos") { "cmd" } else { "ctrl" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triggers_show_as_keycaps() {
        let [control, _, shift, platform] = crate::ui::keys::MODIFIER_CAPS;
        assert_eq!(caps("shift+cmd+t"), [[shift, platform, "T"]]);
        assert_eq!(caps("cmd+digit"), [[platform, "1…9"]]);
        assert_eq!(caps("ctrl+a>left"), [vec![control, "A"], vec!["←"]]);
        assert_eq!(caps("nope+t"), [["nope+t"]]);
    }

    /// 配置里的每个动作名都能换成 GPUI 动作，生效的上下文都是 GPUI 认的写法。默认绑定之外，
    /// 带参数的动作再按参数的写法各试一个值。
    #[test]
    fn every_action_name_builds() {
        let samples = ["", ":1", ":-1", ":right", ":previous", ":next", ":copy", ":x"];
        for spec in keybind::ACTIONS {
            let built: Vec<_> = samples
                .iter()
                .filter_map(|param| keybind::parse_action(&format!("{}{param}", spec.name)).ok())
                .map(gpui_action)
                .collect();
            assert!(!built.is_empty(), "no sample parameter builds {}", spec.name);
            for (action, contexts) in built {
                assert!(!contexts.is_empty(), "{} has no context", action.name());
                for context in contexts.iter().flatten() {
                    assert!(gpui::KeyBindingContextPredicate::parse(context).is_ok(), "{context}");
                }
            }
        }
        for (keys, _) in keybind::resolve(&[]) {
            for stroke in keys.split_whitespace() {
                assert!(gpui::Keystroke::parse_with_os(stroke, OS).is_ok(), "{keys}");
            }
        }
    }

    /// 多行输入框里 secondary-enter 是提交，盖过 macOS 默认配置里全局的 cmd-enter（切换全屏）；别处照旧切换全屏。
    #[test]
    fn secondary_enter_submits_in_textarea() {
        let mut bindings = Vec::new();
        gpui::TestAppContext::single().update(|cx| {
            for (keys, action) in keybind::resolve(&[]) {
                let (action, contexts) = gpui_action(action);
                for context in contexts {
                    bindings.extend(load(&keys, action.boxed_clone(), *context, cx));
                }
            }
        });
        bindings.extend(fixed_bindings());
        let keymap = gpui::Keymap::new(bindings);
        let input = [gpui::Keystroke::parse(secondary!("enter")).unwrap()];
        let first = |contexts: &[&str]| {
            let stack: Vec<_> = contexts.iter().map(|c| gpui::KeyContext::parse(c).unwrap()).collect();
            keymap.bindings_for_input(&input, &stack).0.first().map(|binding| binding.action().name())
        };
        assert_eq!(first(&["Window", "TextArea"]), Some(gpui::Action::name(&SubmitText)));
        if cfg!(target_os = "macos") {
            assert_eq!(first(&["Window", "Terminal"]), Some(gpui::Action::name(&ToggleFullScreen)));
        }
    }

    /// 命令的键在原来动作生效的上下文里排在它前面（它往下传时原来的动作接着跑），没绑别的动作的键也在窗口里生效。
    #[test]
    fn task_keys_come_before_the_bound_action() {
        let table = keybind::resolve(&[]);
        let mut bindings: Vec<KeyBinding> = Vec::new();
        let new_tab =
            table.iter().find(|(_, action)| *action == Action::NewTab).map(|(keys, _)| keys.as_str()).unwrap();
        gpui::TestAppContext::single().update(|cx| {
            for (keys, action) in &table {
                let (action, contexts) = gpui_action(action.clone());
                for context in contexts {
                    bindings.extend(load(keys, action.boxed_clone(), *context, cx));
                }
            }
            bindings.extend(task_bindings(&table, &[new_tab, "ctrl-alt-shift-f9"], cx));
        });
        let keymap = gpui::Keymap::new(bindings);
        let actions = |keys: &str| {
            let input = [gpui::Keystroke::parse_with_os(keys, OS).unwrap()];
            let stack: Vec<_> = ["Window", "Terminal"].iter().map(|c| gpui::KeyContext::parse(c).unwrap()).collect();
            let (found, _) = keymap.bindings_for_input(&input, &stack);
            found.iter().map(|binding| binding.action().name()).collect::<Vec<_>>()
        };
        let run = gpui::Action::name(&RunTaskKey(String::new()));
        assert_eq!(actions(new_tab)[..2], [run, gpui::Action::name(&NewTab)]);
        assert_eq!(actions("ctrl-alt-shift-f9"), [run]);
    }

    /// 配置这边转出来的触发键 GPUI 都认：每个有名字的键、功能键、单个字符，各配上修饰键和按键序列。
    #[test]
    fn every_accepted_trigger_is_a_gpui_keystroke() {
        let mut keys: Vec<String> = keybind::NAMED_KEYS.iter().map(|(name, _)| (*name).to_owned()).collect();
        keys.extend((1..=24).map(|n| format!("f{n}")));
        keys.extend((b'!'..=b'~').filter(|&b| b != b'+' && b != b'>').map(|b| char::from(b).to_string()));
        keys.extend(["digit_1", "key_a", "key_a-b", "key_-"].map(str::to_owned));
        let mut accepted = 0;
        for key in &keys {
            for trigger in [key.clone(), format!("ctrl+shift+{key}"), format!("cmd+alt+{key}"), format!("ctrl+a>{key}")]
            {
                let Ok(keys) = keybind::parse_trigger(&trigger) else {
                    continue;
                };
                accepted += 1;
                for stroke in keys.split(' ') {
                    assert!(
                        gpui::Keystroke::parse_with_os(stroke, OS).is_ok(),
                        "{trigger} gives {stroke}, which GPUI rejects"
                    );
                }
            }
        }
        assert!(accepted > 400, "{accepted}");
        assert!(keybind::parse_trigger("cmd+key_a-b").is_err());
    }
}
