//! runode：面向 AI 编程 agent 的桌面工作台。终端用 libghostty-vt 仿真，窗口和绘制用 GPUI。
//! 带子命令启动时是命令行（`runode list` 等），不开窗口（`runode_cli`）；`runode --host` 是单独
//! 一个进程跑的终端宿主，`runode --host --take-over` 是升级时接手旧宿主会话的新宿主
//! （`host_process`）；`runode --screen` 是远程桌面的采集进程，`runode --screen-guard` 是 Windows 上替它换回
//! 显示模式的看守进程，`runode --screen-permissions` 是 macOS 上替它查授权的子进程（`screen_process`）；`runode --simulator` 是管手机模拟器的进程（`simulator_process`）；`runode --containers` 是管容器的进程（`container_process`）；`runode --speech` 是语音输入的识别子进程（`dictation::worker`）；
//! `runode --ssh-bridge` 是桌面经 ssh 连过来时在远端跑的桥接（`host_client::bridge`）；`runode --ssh-service` 把远端的宿主装成登录服务（`host_client::bridge::service`）；
//! `runode --ssh-project` 替桌面读远端的项目（`project_host::serve`）；`runode --ssh-lsp` 替桌面在远端起语言服务器（`preview_panel::lsp::remote`）；`runode --ssh-screen` 把桌面经 ssh 看这台
//! 电脑的远程桌面接到采集进程上，`runode --ssh-simulator` 把这台电脑上的手机模拟器接到模拟器进程上（`screen_process::ssh`）。ssh 要问用户时也调这个程序当 askpass（`runode_ssh::askpass`）。
//!
//! Windows 上这个程序是界面程序，打开时不带控制台窗口；在终端里跑命令行用同一个包里的控制台程序
//! `rn`。

#![cfg_attr(windows, windows_subsystem = "windows")]

mod about;
mod agent_prompts;
mod alerts;
mod assets;
mod config;
mod container_process;
mod containers_page;
#[cfg(target_os = "linux")]
mod desktop_entry;
#[cfg(windows)]
mod desktop_session;
mod dictation;
#[cfg(any(target_os = "macos", windows))]
mod engine_process;
mod file_tree;
mod fs_probe;
mod gh;
mod git_panel;
mod git_view;
mod github_actions;
mod host_client;
mod host_process;
mod i18n;
mod kanban;
mod keybinds;
mod logging;
mod menus;
mod mobile_page;
mod motion;
mod onboarding;
mod own_engine;
mod prespawn;
mod preview_panel;
mod process_env;
mod project_host;
mod prompt;
mod remote_access;
mod remote_hosts;
mod review;
mod screen_process;
mod screen_viewer;
mod settings;
mod simulator_process;
mod sound;
mod startup;
mod subprocess;
mod system_probe;
mod terminal_view;
mod update;
mod window;

// 界面文字的翻译；某种语言缺了某个键时取英文。
rust_i18n::i18n!("locales", fallback = "en");

// 共用的界面部件，各模块照旧写 `crate::ui::…`。
use runode_ui as ui;

use std::path::PathBuf;

use futures::channel::mpsc::UnboundedReceiver;
use gpui::App;
use gpui_platform::application;

use crate::window::{open_window, open_window_with};

/// 窗口里一个 workspace 的标识，由窗口给，挪动位置后不变；各页按它分开记每个 workspace 的状态。
pub type WorkspaceId = u64;

/// `--open` 等别的进程开出的窗口连上宿主的上限。
const OPEN_HAND_OVER_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// 打开 `Dirs::open_lock_file`；没有地方放时为 `None`。
fn open_lock(dirs: &runode_paths::Dirs) -> Option<std::fs::File> {
    dirs.create_runtime_dir().ok()?;
    runode_paths::private_options().create(true).truncate(false).write(true).open(dirs.open_lock_file()?).ok()
}

fn main() {
    // ssh 调 askpass 时只给一句提示当参数，先于一切参数认出来，免得被当成子命令。
    if let Some(code) = runode_ssh::askpass::run_if_requested() {
        std::process::exit(code);
    }
    startup::begin();
    process_env::fix();
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // shell 的补全脚本问候选时先于一切参数：补第一个词时参数是空的，不能当成要开窗口；
    // 敲到 `runode --host` 按 Tab 也不能真的拉起宿主。
    if let Some(index) = runode_cli::completion_index() {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let env = runode_cli::Env::from_process(env!("RUNODE_BUILD"));
        std::process::exit(runode_cli::complete(&args, index, &env, &mut std::io::stdout().lock()));
    }
    // SAFETY: 还没起任何线程，也没建 VT。
    unsafe { runode_terminal::install_png_decoder() };
    if args == ["--host"] {
        std::process::exit(host_process::run(false));
    }
    if args == ["--host", "--stay"] {
        std::process::exit(host_process::run(true));
    }
    #[cfg(unix)]
    if args == ["--host", "--take-over"] {
        std::process::exit(host_process::take_over());
    }
    #[cfg(unix)]
    if args == ["--host", "--upgrade"] {
        std::process::exit(host_client::upgrade());
    }
    if args == ["--ssh-bridge"] {
        std::process::exit(host_client::bridge::run());
    }
    #[cfg(unix)]
    if args == ["--ssh-service"] {
        std::process::exit(host_client::bridge::service::run());
    }
    if args == ["--ssh-project"] {
        std::process::exit(project_host::serve::run());
    }
    if args.first().is_some_and(|arg| arg == "--ssh-lsp") {
        std::process::exit(preview_panel::lsp::remote::run(&args[1..]));
    }
    if args == ["--speech"] {
        std::process::exit(dictation::worker::run());
    }
    #[cfg(target_os = "linux")]
    if args == ["--desktop-entry"] {
        std::process::exit(desktop_entry::run());
    }
    if args == ["--ssh-screen"] {
        std::process::exit(screen_process::ssh::run());
    }
    if args == ["--ssh-simulator"] {
        std::process::exit(screen_process::ssh::run_simulator());
    }
    if args == ["--screen"] {
        std::process::exit(screen_process::run());
    }
    if args == ["--simulator"] {
        std::process::exit(simulator_process::run());
    }
    if args == ["--containers"] {
        std::process::exit(container_process::run());
    }
    #[cfg(any(target_os = "macos", windows))]
    if args == ["--engine"] {
        std::process::exit(engine_process::run());
    }
    #[cfg(target_os = "macos")]
    if args == ["--screen-permissions"] {
        std::process::exit(screen_process::print_permissions());
    }
    #[cfg(windows)]
    if let [flag, pid] = args.as_slice()
        && flag == "--screen-guard"
        && let Ok(pid) = pid.to_string_lossy().parse()
    {
        std::process::exit(screen_process::guard(pid));
    }
    // 系统的「打开方式」交来的文件和文件夹（`--open 路径…`）：app 开着就交给它，没开着就接着往下开窗口来打开。
    // 不带路径时是从应用菜单启动的。
    let open: Option<Vec<std::path::PathBuf>> = args
        .first()
        .is_some_and(|arg| arg == "--open")
        .then(|| args[1..].iter().filter_map(|path| std::path::absolute(path).ok()).collect());
    let _opening = match open.as_deref() {
        Some(paths) if !paths.is_empty() => {
            let env = runode_cli::Env::from_process(env!("RUNODE_BUILD"));
            if runode_cli::open_in_app(paths, &env) {
                return;
            }
            let lock = open_lock(&env.dirs);
            // 系统给每个选中的文件各起一个进程时（Windows），拿到锁的开窗口，别的等它的窗口连上宿主再交给它。
            if lock.as_ref().is_some_and(|lock| matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock))) {
                let deadline = std::time::Instant::now() + OPEN_HAND_OVER_WAIT;
                while std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    if runode_cli::open_in_app(paths, &env) {
                        return;
                    }
                }
            }
            lock
        }
        _ => None,
    };
    if open.is_none() && runode_cli::wants_cli(&args) {
        // 界面程序没有控制台：接上终端的，输出才看得见（shell 不等它跑完，正经用 `rn`）。
        #[cfg(windows)]
        // SAFETY: 只是接上父进程的控制台，没有指针参数。
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(
                windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
            )
        };
        let args: Vec<String> = args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut env = runode_cli::Env::from_process(env!("RUNODE_BUILD"));
        // 没有桌面 app 替命令行拉起宿主时（无头构建、没有图形会话），命令行自己拉起。
        #[cfg(target_os = "linux")]
        if !cfg!(feature = "linux-desktop")
            || ["DISPLAY", "WAYLAND_DISPLAY"]
                .iter()
                .all(|key| std::env::var_os(key).is_none_or(|value| value.is_empty()))
        {
            env.launch_host = runode_paths::runode_exe().ok();
        }
        runode_cli::prepare_console();
        let code = runode_cli::run(&args, &env, &mut std::io::stdout().lock(), &mut std::io::stderr().lock());
        std::process::exit(code);
    }
    logging::init_stderr();
    startup::mark_main();
    // 每个终端占两个描述符，从 Finder 启动时软上限只有 256。
    #[cfg(unix)]
    if let Err(err) = runode_terminal::pty::raise_fd_limit() {
        tracing::warn!("failed to raise the open file limit: {err}");
    }
    // 在后台线程里读配置、定宿主怎么跑、连上它，再提前拉起第一个 shell（启动要几十毫秒），和 GPUI
    // 初始化同时进行；主线程第一次用到宿主时等它连好。
    host_client::start(prespawn::start());
    // 本进程里跑的 git 要用户的 PATH，先在后台问好。
    std::thread::spawn(|| process_env::user_path(None));
    #[cfg(target_os = "linux")]
    desktop_entry::refresh();

    #[cfg(target_os = "macos")]
    menus::drop_system_full_screen_item();
    let app = application().with_assets(ui::icons::Assets);
    // 启动时系统交来的文件在 `run` 的回调之前就到。
    let (opened, open_paths) = futures::channel::mpsc::unbounded();
    if let Some(paths) = open {
        _ = opened.unbounded_send(paths);
    }
    app.on_open_urls(move |urls| {
        let paths = urls.iter().filter_map(|url| runode_lsp::uri::to_path(&url.parse().ok()?)).collect();
        _ = opened.unbounded_send(paths);
    });
    app.run(|cx: &mut App| {
        startup::mark("app_run");
        // 系统通知认这个身份：Windows 上是 AppUserModelID，Linux 上是通知里的程序名。macOS 上由 .app 的
        // bundle id 定。
        if !cfg!(target_os = "macos") {
            cx.set_app_identity(runode_update::BUNDLE_ID, "Runode");
        }
        assets::install_fonts(cx);
        // 它自带的中文译文不认 `zh-Hans`、`zh-Hant`，编辑器里露得出的文字由 locales 的 `gpui_component` 给。
        rust_i18n::extend!(gpui_component);
        gpui_component::init(cx);
        preview_panel::register_languages();
        startup::mark("fonts_install");
        config::install(cx);
        startup::mark("config_install");
        motion::sync(cx);
        update::install(cx);
        menus::install(cx);
        startup::mark("menus_install");
        window::install(cx);
        startup::mark("workspace_install");
        remote_hosts::install(cx);
        cx.on_window_closed(|cx, _| {
            if window::terminal_windows(cx) == 0 {
                cx.quit();
            }
        })
        .detach();

        prompt::install(cx);
        // 上次退出时开着的窗口原样恢复，没有时开一个新窗口。提前拉起的 shell 在家目录里，
        // 交给第一个窗口里从家目录开始的终端；没用上就丢掉，丢掉时会结束它。
        let mut shell = prespawn::take();
        startup::mark("prespawn_take");
        // 引导页靠窗口存档在不在认出全新安装，要在开窗口之前看。
        let first = onboarding::first_launch();
        let saved = window::saved_window_options(cx);
        host_client::hosts::hold_new_hosts(!cx.global::<config::AppConfig>().0.ssh_restore_on_launch);
        // 窗口在主线程的队列里一个个开。几个窗口要一起排进去、中间不等：别的任务插进来时窗口还没开全，会把缺了
        // 窗口的布局报给宿主、写进存档。
        let opening: Vec<_> = if saved.is_empty() {
            vec![open_window(cx, shell.take())]
        } else {
            saved.into_iter().map(|(saved, options)| open_window_with(cx, options, Some(saved), shell.take())).collect()
        };
        // 排在窗口后面：办宿主转来的请求时要找得到窗口。
        window::serve_requests(cx);
        window::find_simulator_tools(host_client::hosts::HostId::Local, cx);
        window::find_container_tools(host_client::hosts::HostId::Local, cx);
        cx.spawn(async move |cx| {
            for window in opening {
                window.await;
            }
            host_client::hosts::hold_new_hosts(false);
            startup::mark("open_window");
            cx.update(|cx| windows_opened(first, open_paths, cx));
        })
        .detach();
    });
}

/// 启动时的窗口都开出来以后做剩下的事。`first` 是全新安装后第一次启动，`open_paths` 收系统交来的要打开的文件和文件夹。
fn windows_opened(first: bool, open_paths: UnboundedReceiver<Vec<PathBuf>>, cx: &mut App) {
    let dirs = runode_paths::Dirs::from_env();
    let skill_env = runode_agent_skill::Env::from_dirs(&dirs, |key| std::env::var_os(key));
    let scripts_dir = dirs.schedule_scripts_dir();
    cx.background_executor()
        .spawn(async move {
            match runode_agent_skill::refresh(&skill_env) {
                Ok(true) => tracing::info!("updated the agent skill to this version"),
                Ok(false) => {}
                Err(err) => tracing::warn!("failed to update the agent skill: {err}"),
            }
            if let Some(dir) = scripts_dir
                && let Err(err) = kanban::install_scripts(&dir)
            {
                tracing::warn!("failed to write the schedule scripts: {err}");
            }
            // 放最后：要重新登记时等引擎先停下。
            #[cfg(any(target_os = "macos", windows))]
            engine_process::refresh();
        })
        .detach();
    if first {
        window::show_onboarding(cx);
    }
    window::watch_background(cx);
    git_view::check_git_installed(cx, |_| {});
    window::watch_devices(cx);
    window::watch_todos(cx);
    window::watch_status(cx);
    window::serve_open_paths(open_paths, cx);
    cx.activate(true);
    host_client::show_notice(cx);
    // 窗口先出来；未打包运行时才需要的图标解码放到最后。
    about::install_icon();
}
