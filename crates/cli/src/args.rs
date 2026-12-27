//! 解析命令行参数。选项可以写在位置参数前后，`--` 之后的都当位置参数。

use std::{net::IpAddr, path::PathBuf, time::Duration};

use runode_autostart::Kind;
use runode_protocol::{
    Placement,
    todo::{MAX_RUN_TIMEOUT, Outcome, When},
};
use runode_todo::LocalTime;
use runode_types::{
    input::parse_key_list,
    simulator::{SimulatorAction, SimulatorPlatform},
};

use crate::{
    help,
    select::Selector,
    spec::{BUTTONS, PLATFORMS, UNTIL, is_command_count, list, subcommand_list},
};

/// `simulator swipe` 没给 `--duration` 时划多久，毫秒。
const DEFAULT_SWIPE_MS: u32 = 300;
/// `--duration` 最多给这么多毫秒。
const MAX_SWIPE_MS: u32 = 10_000;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Command {
    /// 打印说明：没给话题是总览，给了是 `help::PAGES` 里那一页。
    Help(Option<&'static str>),
    Version,
    List {
        json: bool,
    },
    Read {
        session: Option<Selector>,
        lines: Option<u32>,
        /// 读倒数第几条命令的输出。
        command: Option<u32>,
    },
    Send {
        session: Selector,
        text: Text,
        /// 文字按粘贴发，不逐字打。
        paste: bool,
        /// 打完字以后依次按的键，每项是 `runode_types::input::parse_keys` 认的写法。
        keys: Vec<String>,
        enter: bool,
        wait: bool,
        timeout: Option<Duration>,
    },
    Wait {
        session: Selector,
        until: Until,
        timeout: Option<Duration>,
    },
    Open {
        placement: Placement,
        near: Option<Selector>,
        cwd: Option<PathBuf>,
        focus: bool,
        fold: Option<bool>,
        command: String,
    },
    Kill {
        session: Selector,
    },
    Focus {
        session: Option<Selector>,
    },
    Move {
        session: Option<Selector>,
        placement: Placement,
        near: Option<Selector>,
        focus: bool,
    },
    Swap {
        a: Selector,
        b: Selector,
        focus: bool,
    },
    EngineStatus {
        json: bool,
    },
    EngineEnable {
        /// 把 docker 默认连的换成它。
        current: bool,
    },
    EngineDisable,
    EngineStart,
    EngineStop,
    /// 请用户同意信任本地域名的证书。
    EngineDomains,
    EngineDelete {
        yes: bool,
    },
    /// 开关 k3s。
    EngineKubernetes {
        on: bool,
    },
    SimulatorList {
        json: bool,
    },
    /// 在 app 里打开一台模拟器的画面。
    SimulatorShow {
        device: Option<String>,
    },
    /// 打印一台模拟器屏幕上的元素树。
    SimulatorElements {
        device: Option<String>,
        json: bool,
    },
    /// 列新建模拟器时能挑的系统，`all` 时连还没下载的一起列。
    SimulatorSystems {
        platform: SimulatorPlatform,
        all: bool,
        json: bool,
    },
    /// 列一个系统上能建的机型。`system` 是标识或名字，没给时是下载过的里面最新的。
    SimulatorModels {
        platform: SimulatorPlatform,
        system: Option<String>,
        json: bool,
    },
    /// 新建一台模拟器。没给 `system` 时是下载过的里面最新的，没给 `model` 时是最新的机型。
    SimulatorCreate {
        platform: SimulatorPlatform,
        name: String,
        system: Option<String>,
        model: Option<String>,
    },
    /// 下载一个系统，等它下完。
    SimulatorDownload {
        platform: SimulatorPlatform,
        system: String,
    },
    /// 对一台模拟器办一件事。`device` 是标识或名字，没给时是唯一开着的那台；`action` 里的路径可以是相对的。
    Simulator {
        device: Option<String>,
        action: SimulatorAction,
    },
    /// 给手机配对远程访问。`addrs` 是除了本机地址以外另外放进配对 URI 的地址，排在前面。
    RemotePair {
        addrs: Vec<IpAddr>,
    },
    RemoteDevices {
        json: bool,
    },
    /// 撤销一台配对过的设备；`device` 是它的标识或者标识的前缀。
    RemoteRevoke {
        device: String,
    },
    /// 装上登录时自启。
    ServiceInstall {
        kind: Kind,
    },
    ServiceUninstall {
        kind: Kind,
    },
    ServiceStatus,
    /// 让这个构建的宿主接手正在跑的宿主的会话。
    ServiceUpgrade,
    /// 把编进这一版的 skill 装给这台电脑上的 agent。
    SkillInstall,
    /// 往看板上加一张任务。
    TodoAdd {
        spec: Spec,
        start: bool,
        /// 排进队里，`Queue::after` 给了时等那张任务先做完。
        queue: Option<Queue>,
    },
    /// `todo queue`、`todo unqueue`：`queue` 为空时不再排队。
    TodoQueue {
        id: String,
        queue: Option<Queue>,
    },
    /// 打印看板的并发上限，给了 `limit` 时改成它（0 是不限）。
    TodoLimit {
        limit: Option<u32>,
    },
    TodoList {
        json: bool,
    },
    /// 打印一张任务的全部内容；`id` 是标识或编号（`5`、`#5`）。
    TodoShow {
        id: String,
        json: bool,
    },
    TodoDone {
        id: String,
    },
    TodoStart {
        id: String,
    },
    TodoRemove {
        id: String,
    },
    /// 报自己所在的任务会话的结局和结果。
    TodoReport {
        outcome: Outcome,
        text: Text,
    },
    /// 加一个定时；工作树默认不开（`Spec::worktree` 是用户要了）。`run_timeout` 只跟着 `run` 给，分钟。
    ScheduleAdd {
        spec: Spec,
        timing: Timing,
        run: Option<String>,
        run_timeout: Option<u32>,
    },
    ScheduleList {
        json: bool,
    },
    ScheduleRemove {
        id: String,
    },
    /// `schedule pause`、`schedule resume`。
    SchedulePause {
        id: String,
        paused: bool,
    },
    ScheduleFire {
        id: String,
    },
    /// 列定时的检查记录。
    ScheduleRuns {
        id: String,
        json: bool,
    },
    /// 打印给这种 shell 装的补全脚本。
    Completions {
        shell: Shell,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shell {
    Bash,
    Fish,
    Zsh,
}

/// `todo add`、`schedule add` 共有的部分。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Spec {
    pub(crate) title: String,
    pub(crate) prompt: String,
    /// 没给时是当前目录。
    pub(crate) cwd: Option<PathBuf>,
    /// 没给时是 `runode_protocol::todo::DEFAULT_AGENT`。
    pub(crate) agent: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    /// 要新开的工作树。
    pub(crate) worktree: bool,
    pub(crate) skills: Vec<String>,
    pub(crate) auto: bool,
    pub(crate) auto_done: bool,
    /// 分钟。
    pub(crate) time_limit: Option<u32>,
}

/// 排队：`after` 是要先等的任务（标识或编号）。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Queue {
    pub(crate) after: Option<String>,
}

/// `schedule add` 什么时候到点。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Timing {
    /// `--at`：本地的钟点。
    At(LocalTime),
    /// `--daily`、`--every`。
    Repeat(When),
}

/// `send` 要打的字。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Text {
    /// 参数里给的，可能为空（只按键或回车）。
    Given(String),
    Stdin,
}

/// `wait` 等到什么时候。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Until {
    /// 不在干活：空闲、等回答，或者前台没有 agent。
    Stopped,
    /// 干过活又停下了。
    Done,
    Working,
    Idle,
    Blocked,
    /// shell 集成报告下一条命令运行完了。
    Command,
    /// 屏幕上（`lines` 给了时是最后这么多行里）有一行对上 `pattern`；`new` 时开始等的时候已经在
    /// 的行不算。`pattern` 已经确认能编译。
    Text {
        pattern: String,
        lines: Option<u32>,
        new: bool,
    },
    /// 屏幕上的字这么久没变。
    Quiet(Duration),
}

/// 解析参数，出错时返回说明。
pub(crate) fn parse(args: &[String]) -> Result<Command, String> {
    let mut words = Vec::new();
    // `--` 之后的第一个词在 `words` 里的位置：从这里起都是原样的字。
    let mut literal_from = None;
    let mut flags = Flags::default();
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--" => {
                literal_from.get_or_insert(words.len());
                words.extend(rest.by_ref().cloned());
            }
            "-h" | "--help" => flags.help = true,
            "-V" | "--version" => flags.version = true,
            "--json" => flags.json = true,
            "--enter" => flags.enter = true,
            "--wait" => flags.wait = true,
            "--paste" => flags.paste = true,
            "--new" => flags.new = true,
            "--key" => flags.keys.push(value(&mut rest, arg)?.to_owned()),
            "--lines" => flags.lines = Some(value(&mut rest, arg)?.parse().map_err(|_| "--lines takes a count")?),
            "--command" => {
                let count = rest.next_if(|next| is_command_count(next));
                flags.command = Some(count.map_or(Ok(1), |count| command_count(count))?);
            }
            option if option.starts_with("--command=") => {
                flags.command = Some(command_count(&option["--command=".len()..])?);
            }
            "--timeout" => flags.timeout = Some(seconds(value(&mut rest, arg)?, arg)?),
            "--for" => flags.until = Some(until(&mut rest)?),
            "--tab" | "--right" | "--down" => {
                let placement = match arg.as_str() {
                    "--tab" => Placement::Tab,
                    "--right" => Placement::Right,
                    _ => Placement::Down,
                };
                if flags.placement.replace(placement).is_some_and(|before| before != placement) {
                    return Err("give only one of --tab, --right and --down".into());
                }
            }
            "--near" => flags.near = Some(Selector::parse(value(&mut rest, arg)?)?),
            "--addr" => {
                let addr = value(&mut rest, arg)?;
                flags.addrs.push(addr.parse().map_err(|_| format!("--addr takes an IP address, not {addr}"))?);
            }
            "--device" => flags.device = Some(value(&mut rest, arg)?.to_owned()),
            "--system" => flags.system = Some(value(&mut rest, arg)?.to_owned()),
            "--all" => flags.all = true,
            "--default" => flags.default = true,
            "--yes" => flags.yes = true,
            "--duration" => {
                let millis = value(&mut rest, arg)?;
                flags.duration =
                    Some(millis.parse().ok().filter(|n| (1..=MAX_SWIPE_MS).contains(n)).ok_or_else(|| {
                        format!("--duration takes milliseconds from 1 to {MAX_SWIPE_MS}, not {millis}")
                    })?);
            }
            "--cwd" => flags.cwd = Some(value(&mut rest, arg)?.into()),
            "--focus" => flags.focus = true,
            "--prompt" => flags.prompt = Some(value(&mut rest, arg)?.to_owned()),
            "--agent" => flags.agent = Some(value(&mut rest, arg)?.to_owned()),
            "--no-worktree" => flags.no_worktree = true,
            "--start" => flags.start = true,
            "--worktree" => flags.worktree = true,
            "--auto-done" => flags.auto_done = true,
            "--auto" => flags.auto = true,
            "--model" => flags.model = Some(value(&mut rest, arg)?.to_owned()),
            "--effort" => flags.effort = Some(value(&mut rest, arg)?.to_owned()),
            "--skill" => flags.skills.push(value(&mut rest, arg)?.to_owned()),
            "--queue" => flags.queue = true,
            "--after" => flags.after = Some(value(&mut rest, arg)?.to_owned()),
            "--cron" => {
                let expr = value(&mut rest, arg)?;
                if !runode_todo::valid_cron(expr) {
                    return Err(format!(
                        "--cron takes five fields: minute hour day month weekday, like \"30 9 * * 1-5\", not {expr:?}"
                    ));
                }
                flags.cron = Some(expr.to_owned());
            }
            "--time-limit" => flags.time_limit = Some(minutes(value(&mut rest, arg)?, arg)?),
            "--run" => {
                let command = value(&mut rest, arg)?;
                if command.trim().is_empty() {
                    return Err("--run needs a command".into());
                }
                if command.chars().any(char::is_control) {
                    return Err("--run takes a one-line command; put longer ones in a script".into());
                }
                flags.run = Some(command.to_owned());
            }
            "--run-timeout" => {
                let minutes = value(&mut rest, arg)?;
                flags.run_timeout =
                    Some(minutes.parse().ok().filter(|n: &u32| (1..=MAX_RUN_TIMEOUT).contains(n)).ok_or_else(
                        || format!("--run-timeout takes minutes from 1 to {MAX_RUN_TIMEOUT}, not {minutes}"),
                    )?);
            }
            "--at" => {
                let at = value(&mut rest, arg)?;
                flags.at =
                    Some(LocalTime::parse(at).ok_or_else(|| format!("--at takes \"YYYY-MM-DD HH:MM\", not {at}"))?);
            }
            "--daily" => {
                let at = value(&mut rest, arg)?;
                flags.daily =
                    Some(runode_todo::parse_clock(at).ok_or_else(|| format!("--daily takes HH:MM, not {at}"))?);
            }
            "--days" => flags.days = Some(days(value(&mut rest, arg)?)?),
            "--every" => flags.every = Some(minutes(value(&mut rest, arg)?, arg)?),
            "--fold" | "--no-fold" => {
                let fold = arg == "--fold";
                if flags.fold.replace(fold).is_some_and(|before| before != fold) {
                    return Err("give only one of --fold and --no-fold".into());
                }
            }
            // 单独一个 `-` 是位置参数（`send` 从标准输入读）。
            option if option.starts_with('-') && option != "-" => return Err(format!("unknown option {option}")),
            _ => words.push(arg.clone()),
        }
    }
    // 逐项和合起来的总数（宿主同样用 `parse_key_list` 查）都在这里查：宿主拒绝按键时字已经打出去了。
    parse_key_list(&flags.keys).map_err(|err| format!("--key: {err}"))?;
    let topic = |word: Option<&String>| {
        word.map(|word| help::topic(word).ok_or_else(|| format!("no help for {word}"))).transpose()
    };
    if flags.help {
        return Ok(Command::Help(topic(words.first())?));
    }
    if flags.version {
        return Ok(Command::Version);
    }
    // tmux send-keys 的写法：`send` 最后单独一个 Enter 是按回车，agent 常这么写；放在 `--` 后面的才当字打。
    let enter_word =
        words.last().is_some_and(|word| word == "Enter") && literal_from.is_none_or(|from| from >= words.len());
    let Some((name, words)) = words.split_first() else {
        return Ok(Command::Help(None));
    };
    let session = |word: Option<&String>| word.map(|word| Selector::parse(word)).transpose();
    let command = match name.as_str() {
        "help" => {
            no_more(words, 1, name)?;
            Command::Help(topic(words.first())?)
        }
        "version" => Command::Version,
        "list" => {
            no_more(words, 0, name)?;
            Command::List { json: std::mem::take(&mut flags.json) }
        }
        "read" => {
            no_more(words, 1, name)?;
            let command = flags.command.take();
            if command.is_some() && flags.lines.is_some() {
                return Err("give only one of --lines and --command".into());
            }
            Command::Read { session: session(words.first())?, lines: flags.lines.take(), command }
        }
        "send" => {
            let (target, mut text) = words.split_first().ok_or("send needs a SESSION")?;
            if enter_word && let Some((_, typed)) = text.split_last() {
                text = typed;
                flags.enter = true;
            }
            let text = match text {
                // `--` 后面的 `-` 是要打的字，不是读 stdin。
                [dash] if dash == "-" && literal_from.is_none_or(|from| from > 2) => Text::Stdin,
                words => Text::Given(words.join(" ")),
            };
            if text == Text::Given(String::new()) && flags.keys.is_empty() && !flags.enter {
                return Err("send needs TEXT, --key or --enter".into());
            }
            // 不等就没有超时可言；不报错的话这个选项被悄悄丢掉，用户以为它起了作用。
            if flags.timeout.is_some() && !flags.wait {
                return Err("--timeout needs --wait".into());
            }
            Command::Send {
                session: Selector::parse(target)?,
                text,
                paste: std::mem::take(&mut flags.paste),
                keys: std::mem::take(&mut flags.keys),
                enter: std::mem::take(&mut flags.enter),
                wait: std::mem::take(&mut flags.wait),
                timeout: flags.timeout.take(),
            }
        }
        "wait" => {
            let target = only(words, name, "a SESSION")?;
            let mut until = flags.until.take().unwrap_or(Until::Stopped);
            if let Until::Text { lines, new, .. } = &mut until {
                *lines = flags.lines.take();
                *new = std::mem::take(&mut flags.new);
            }
            Command::Wait { session: Selector::parse(target)?, until, timeout: flags.timeout.take() }
        }
        "open" => {
            let placement = flags.placement.take().unwrap_or(Placement::Tab);
            let fold = flags.fold.take();
            // `--no-fold` 在新标签里无事可做，放行，免得脚本白白失败。
            if fold == Some(true) && placement == Placement::Tab {
                return Err("--fold needs --right or --down".into());
            }
            if fold == Some(true) && flags.focus {
                return Err("--fold and --focus cannot be used together".into());
            }
            Command::Open {
                placement,
                near: flags.near.take(),
                cwd: flags.cwd.take(),
                focus: std::mem::take(&mut flags.focus),
                fold,
                command: words.join(" "),
            }
        }
        "kill" => Command::Kill { session: Selector::parse(only(words, name, "a SESSION")?)? },
        "focus" => {
            no_more(words, 1, name)?;
            Command::Focus { session: session(words.first())? }
        }
        "move" => {
            no_more(words, 1, name)?;
            Command::Move {
                session: session(words.first())?,
                placement: flags.placement.take().unwrap_or(Placement::Tab),
                near: flags.near.take(),
                focus: std::mem::take(&mut flags.focus),
            }
        }
        "swap" => {
            no_more(words, 2, name)?;
            let [a, b] = words else { return Err("swap needs two SESSIONs".into()) };
            Command::Swap { a: Selector::parse(a)?, b: Selector::parse(b)?, focus: std::mem::take(&mut flags.focus) }
        }
        "engine" => {
            let (what, words) =
                words.split_first().ok_or_else(|| format!("engine needs {}", subcommand_list("engine", "or")))?;
            let name = format!("engine {what}");
            if what != "k3s" {
                no_more(words, 0, &name)?;
            }
            match what.as_str() {
                "status" => Command::EngineStatus { json: std::mem::take(&mut flags.json) },
                "enable" => Command::EngineEnable { current: std::mem::take(&mut flags.default) },
                "disable" => Command::EngineDisable,
                "start" => Command::EngineStart,
                "stop" => Command::EngineStop,
                "domains" => Command::EngineDomains,
                "delete" => Command::EngineDelete { yes: std::mem::take(&mut flags.yes) },
                "k3s" => match only(words, &name, "on or off")?.as_str() {
                    "on" => Command::EngineKubernetes { on: true },
                    "off" => Command::EngineKubernetes { on: false },
                    other => return Err(format!("engine k3s takes on or off, not {other}")),
                },
                other => return Err(format!("engine knows {}, not {other}", subcommand_list("engine", "and"))),
            }
        }
        "simulator"
            if matches!(words.first().map(String::as_str), Some("systems" | "models" | "create" | "download")) =>
        {
            simulator_setup(&words[0], &words[1..], &mut flags)?
        }
        "simulator" => {
            let (what, words) =
                words.split_first().ok_or_else(|| format!("simulator needs {}", subcommand_list("simulator", "or")))?;
            let name = format!("simulator {what}");
            // 这几条的位置参数就是哪一台，别的用 `--device`。
            if matches!(what.as_str(), "show" | "boot" | "shutdown" | "delete") && flags.device.is_some() {
                return Err(format!("{name} takes the DEVICE itself, without --device"));
            }
            let action = match what.as_str() {
                "list" => {
                    no_more(words, 0, &name)?;
                    None
                }
                "delete" => {
                    only(words, &name, "a DEVICE")?;
                    Some(SimulatorAction::Delete)
                }
                "show" | "shutdown" => {
                    no_more(words, 1, &name)?;
                    (what == "shutdown").then_some(SimulatorAction::Shutdown)
                }
                "boot" => {
                    only(words, &name, "a DEVICE")?;
                    Some(SimulatorAction::Boot)
                }
                "install" => Some(SimulatorAction::Install { path: only(words, &name, "a FILE")?.into() }),
                "launch" => Some(SimulatorAction::Launch { app: only(words, &name, "an APP")?.clone() }),
                "elements" => {
                    no_more(words, 0, &name)?;
                    None
                }
                "tap" => {
                    let [x, y] = pixels(words, &name, "X and Y")?;
                    Some(SimulatorAction::Tap { x, y })
                }
                "swipe" => {
                    let [x1, y1, x2, y2] = pixels(words, &name, "X1 Y1 X2 and Y2")?;
                    let duration_ms = flags.duration.take().unwrap_or(DEFAULT_SWIPE_MS);
                    Some(SimulatorAction::Swipe { from: (x1, y1), to: (x2, y2), duration_ms })
                }
                "type" if words.is_empty() => return Err("simulator type needs TEXT".into()),
                "type" => Some(SimulatorAction::Type { text: words.join(" ") }),
                "press" => {
                    let names = || list(BUTTONS.iter().map(|&(name, _)| name), "or");
                    let word = only(words, &name, "a BUTTON")?;
                    let button = BUTTONS.iter().find(|(name, _)| name == word);
                    let button = button.ok_or_else(|| format!("simulator press takes {}, not {word}", names()))?.1;
                    Some(SimulatorAction::Press { button })
                }
                "screenshot" => Some(SimulatorAction::Screenshot { path: only(words, &name, "a FILE")?.into() }),
                other => return Err(format!("simulator knows {}, not {other}", subcommand_list("simulator", "and"))),
            };
            let device = match what.as_str() {
                "show" | "boot" | "shutdown" | "delete" => words.first().cloned(),
                "list" => None,
                _ => flags.device.take(),
            };
            match (action, what.as_str()) {
                (Some(action), _) => Command::Simulator { device, action },
                (None, "list") => Command::SimulatorList { json: std::mem::take(&mut flags.json) },
                (None, "elements") => Command::SimulatorElements { device, json: std::mem::take(&mut flags.json) },
                (None, _) => Command::SimulatorShow { device },
            }
        }
        "remote" => {
            let (what, words) =
                words.split_first().ok_or_else(|| format!("remote needs {}", subcommand_list("remote", "or")))?;
            match what.as_str() {
                "pair" => {
                    no_more(words, 0, "remote pair")?;
                    Command::RemotePair { addrs: std::mem::take(&mut flags.addrs) }
                }
                "devices" => {
                    no_more(words, 0, "remote devices")?;
                    Command::RemoteDevices { json: std::mem::take(&mut flags.json) }
                }
                "revoke" => {
                    no_more(words, 1, "remote revoke")?;
                    // 空的前缀对得上每一台设备：`revoke "$DEVICE"` 里变量没设时不能撤销掉唯一的那台。
                    let device = words.first().filter(|device| !device.is_empty());
                    Command::RemoteRevoke { device: device.ok_or("remote revoke needs a DEVICE")?.clone() }
                }
                other => return Err(format!("remote knows {}, not {other}", subcommand_list("remote", "and"))),
            }
        }
        "service" => {
            let (what, words) =
                words.split_first().ok_or_else(|| format!("service needs {}", subcommand_list("service", "or")))?;
            // 不写拉起什么时是宿主。
            let kind = |words: &[String], name: &str| -> Result<Kind, String> {
                no_more(words, 1, name)?;
                let Some(word) = words.first() else { return Ok(Kind::Host) };
                Kind::ALL
                    .into_iter()
                    .find(|kind| kind.name() == word)
                    .ok_or_else(|| format!("{name} knows {}, not {word}", list(Kind::ALL.map(Kind::name), "and")))
            };
            match what.as_str() {
                "install" => Command::ServiceInstall { kind: kind(words, "service install")? },
                "uninstall" => Command::ServiceUninstall { kind: kind(words, "service uninstall")? },
                "status" => {
                    no_more(words, 0, "service status")?;
                    Command::ServiceStatus
                }
                "upgrade" => {
                    no_more(words, 0, "service upgrade")?;
                    Command::ServiceUpgrade
                }
                other => return Err(format!("service knows {}, not {other}", subcommand_list("service", "and"))),
            }
        }
        "skill" => {
            let (what, words) =
                words.split_first().ok_or_else(|| format!("skill needs {}", subcommand_list("skill", "or")))?;
            match what.as_str() {
                "install" => {
                    no_more(words, 0, "skill install")?;
                    Command::SkillInstall
                }
                other => return Err(format!("skill knows {}, not {other}", subcommand_list("skill", "and"))),
            }
        }
        "todo" => {
            let (what, words) =
                words.split_first().ok_or_else(|| format!("todo needs {}", subcommand_list("todo", "or")))?;
            match what.as_str() {
                "add" => {
                    if words.is_empty() {
                        return Err("todo add needs a TITLE".into());
                    }
                    let worktree = !std::mem::take(&mut flags.no_worktree);
                    let start = std::mem::take(&mut flags.start);
                    let queue = flags.queue();
                    if start && queue.is_some() {
                        return Err("give only one of --start and --queue or --after".into());
                    }
                    Command::TodoAdd { spec: flags.spec(words, worktree), start, queue }
                }
                "queue" | "unqueue" => {
                    let id = only(words, &format!("todo {what}"), "an ID")?.clone();
                    let queue = if what == "queue" {
                        flags.queue = true;
                        flags.queue()
                    } else {
                        None
                    };
                    Command::TodoQueue { id, queue }
                }
                "limit" => {
                    no_more(words, 1, "todo limit")?;
                    let limit = words
                        .first()
                        .map(|word| word.parse().map_err(|_| format!("todo limit takes a number, not {word}")))
                        .transpose()?;
                    Command::TodoLimit { limit }
                }
                "list" => {
                    no_more(words, 0, "todo list")?;
                    Command::TodoList { json: std::mem::take(&mut flags.json) }
                }
                "show" => {
                    let id = only(words, "todo show", "an ID")?.clone();
                    Command::TodoShow { id, json: std::mem::take(&mut flags.json) }
                }
                "done" | "start" | "rm" => {
                    let id = only(words, &format!("todo {what}"), "an ID")?.clone();
                    match what.as_str() {
                        "done" => Command::TodoDone { id },
                        "start" => Command::TodoStart { id },
                        _ => Command::TodoRemove { id },
                    }
                }
                "report" => {
                    let names = || list(Outcome::ALL.map(Outcome::name), "or");
                    let (word, text) = words.split_first().ok_or_else(|| format!("todo report needs {}", names()))?;
                    let outcome = Some(Outcome::from_name(word))
                        .filter(|outcome| *outcome != Outcome::Unknown)
                        .ok_or_else(|| format!("todo report takes {}, not {word}", names()))?;
                    let text = match text {
                        [dash] if dash == "-" && literal_from.is_none_or(|from| from > 3) => Text::Stdin,
                        words => Text::Given(words.join(" ")),
                    };
                    Command::TodoReport { outcome, text }
                }
                other => return Err(format!("todo knows {}, not {other}", subcommand_list("todo", "and"))),
            }
        }
        "schedule" => {
            let (what, words) =
                words.split_first().ok_or_else(|| format!("schedule needs {}", subcommand_list("schedule", "or")))?;
            match what.as_str() {
                "add" => {
                    if words.is_empty() {
                        return Err("schedule add needs a TITLE".into());
                    }
                    if flags.days.is_some() && flags.daily.is_none() {
                        return Err("--days needs --daily".into());
                    }
                    if flags.run_timeout.is_some() && flags.run.is_none() {
                        return Err("--run-timeout needs --run".into());
                    }
                    let timing = match (flags.at.take(), flags.daily.take(), flags.every.take(), flags.cron.take()) {
                        (Some(at), None, None, None) => Timing::At(at),
                        (None, Some((hour, minute)), None, None) => {
                            Timing::Repeat(When::Daily { hour, minute, days: flags.days.take().unwrap_or(0) })
                        }
                        (None, None, Some(minutes), None) => Timing::Repeat(When::Every { minutes }),
                        (None, None, None, Some(expr)) => Timing::Repeat(When::Cron { expr }),
                        _ => return Err("schedule add needs one of --at, --daily, --every and --cron".into()),
                    };
                    let worktree = std::mem::take(&mut flags.worktree);
                    Command::ScheduleAdd {
                        spec: flags.spec(words, worktree),
                        timing,
                        run: flags.run.take(),
                        run_timeout: flags.run_timeout.take(),
                    }
                }
                "list" => {
                    no_more(words, 0, "schedule list")?;
                    Command::ScheduleList { json: std::mem::take(&mut flags.json) }
                }
                "rm" => Command::ScheduleRemove { id: only(words, "schedule rm", "an ID")?.clone() },
                "pause" | "resume" => {
                    let id = only(words, &format!("schedule {what}"), "an ID")?.clone();
                    Command::SchedulePause { id, paused: what == "pause" }
                }
                "fire" => Command::ScheduleFire { id: only(words, "schedule fire", "an ID")?.clone() },
                "runs" => {
                    let id = only(words, "schedule runs", "an ID")?.clone();
                    Command::ScheduleRuns { id, json: std::mem::take(&mut flags.json) }
                }
                other => return Err(format!("schedule knows {}, not {other}", subcommand_list("schedule", "and"))),
            }
        }
        "completions" => {
            no_more(words, 1, name)?;
            let shell = match words.first().map(String::as_str) {
                Some("bash") => Shell::Bash,
                Some("fish") => Shell::Fish,
                Some("zsh") => Shell::Zsh,
                Some(other) => {
                    return Err(format!("completions knows {}, not {other}", subcommand_list("completions", "and")));
                }
                None => return Err(format!("completions needs a shell: {}", subcommand_list("completions", "or"))),
            };
            Command::Completions { shell }
        }
        other => return Err(format!("unknown command {other}")),
    };
    flags.unused().map_or(Ok(command), |flag| Err(format!("{name} does not take {flag}")))
}

/// `simulator` 里新建模拟器用的几条：`systems`、`models`、`create` 和 `download`，第一个词都是平台。
fn simulator_setup(what: &str, words: &[String], flags: &mut Flags) -> Result<Command, String> {
    let name = &format!("simulator {what}");
    let platforms = || list(PLATFORMS.iter().map(|&(name, _)| name), "or");
    let (word, rest) = words.split_first().ok_or_else(|| format!("{name} needs a PLATFORM: {}", platforms()))?;
    let platform = PLATFORMS.iter().find(|(name, _)| name == word);
    let platform = platform.ok_or_else(|| format!("{name} takes {}, not {word}", platforms()))?.1;
    let json = |flags: &mut Flags| std::mem::take(&mut flags.json);
    Ok(match what {
        "systems" => {
            no_more(rest, 0, name)?;
            Command::SimulatorSystems { platform, all: std::mem::take(&mut flags.all), json: json(flags) }
        }
        "models" => {
            no_more(rest, 0, name)?;
            Command::SimulatorModels { platform, system: flags.system.take(), json: json(flags) }
        }
        "create" => Command::SimulatorCreate {
            platform,
            name: only(rest, name, "a NAME")?.clone(),
            system: flags.system.take(),
            model: flags.model.take(),
        },
        _ => Command::SimulatorDownload { platform, system: only(rest, name, "a SYSTEM")?.clone() },
    })
}

/// 读到的选项。命令用掉的取走，剩下的就是这条命令不认的。
#[derive(Default)]
struct Flags {
    help: bool,
    version: bool,
    json: bool,
    enter: bool,
    wait: bool,
    paste: bool,
    new: bool,
    keys: Vec<String>,
    lines: Option<u32>,
    command: Option<u32>,
    timeout: Option<Duration>,
    until: Option<Until>,
    placement: Option<Placement>,
    near: Option<Selector>,
    cwd: Option<PathBuf>,
    focus: bool,
    fold: Option<bool>,
    addrs: Vec<IpAddr>,
    device: Option<String>,
    system: Option<String>,
    all: bool,
    default: bool,
    yes: bool,
    duration: Option<u32>,
    prompt: Option<String>,
    agent: Option<String>,
    no_worktree: bool,
    start: bool,
    worktree: bool,
    auto_done: bool,
    auto: bool,
    model: Option<String>,
    effort: Option<String>,
    skills: Vec<String>,
    time_limit: Option<u32>,
    queue: bool,
    after: Option<String>,
    cron: Option<String>,
    at: Option<LocalTime>,
    daily: Option<(u8, u8)>,
    days: Option<u8>,
    every: Option<u32>,
    run: Option<String>,
    run_timeout: Option<u32>,
}

impl Flags {
    /// 取走 `--queue`、`--after`；`--after` 也算排队。
    fn queue(&mut self) -> Option<Queue> {
        let after = self.after.take();
        (std::mem::take(&mut self.queue) || after.is_some()).then_some(Queue { after })
    }

    /// 取走任务的选项，`words` 是标题。
    fn spec(&mut self, words: &[String], worktree: bool) -> Spec {
        Spec {
            title: words.join(" "),
            prompt: self.prompt.take().unwrap_or_default(),
            cwd: self.cwd.take(),
            agent: self.agent.take(),
            model: self.model.take(),
            effort: self.effort.take(),
            worktree,
            skills: std::mem::take(&mut self.skills),
            auto: std::mem::take(&mut self.auto),
            auto_done: std::mem::take(&mut self.auto_done),
            time_limit: self.time_limit.take(),
        }
    }

    fn unused(&self) -> Option<&'static str> {
        [
            (self.json, "--json"),
            (self.enter, "--enter"),
            (self.wait, "--wait"),
            (self.paste, "--paste"),
            (self.new, "--new"),
            (!self.keys.is_empty(), "--key"),
            (self.lines.is_some(), "--lines"),
            (self.command.is_some(), "--command"),
            (self.timeout.is_some(), "--timeout"),
            (self.until.is_some(), "--for"),
            (self.placement.is_some(), "--tab, --right or --down"),
            (self.near.is_some(), "--near"),
            (self.cwd.is_some(), "--cwd"),
            (self.focus, "--focus"),
            (self.fold.is_some(), "--fold or --no-fold"),
            (!self.addrs.is_empty(), "--addr"),
            (self.device.is_some(), "--device"),
            (self.system.is_some(), "--system"),
            (self.all, "--all"),
            (self.default, "--default"),
            (self.yes, "--yes"),
            (self.duration.is_some(), "--duration"),
            (self.prompt.is_some(), "--prompt"),
            (self.agent.is_some(), "--agent"),
            (self.no_worktree, "--no-worktree"),
            (self.start, "--start"),
            (self.worktree, "--worktree"),
            (self.auto_done, "--auto-done"),
            (self.auto, "--auto"),
            (self.model.is_some(), "--model"),
            (self.effort.is_some(), "--effort"),
            (!self.skills.is_empty(), "--skill"),
            (self.time_limit.is_some(), "--time-limit"),
            (self.queue, "--queue"),
            (self.after.is_some(), "--after"),
            (self.cron.is_some(), "--cron"),
            (self.at.is_some(), "--at"),
            (self.daily.is_some(), "--daily"),
            (self.days.is_some(), "--days"),
            (self.every.is_some(), "--every"),
            (self.run.is_some(), "--run"),
            (self.run_timeout.is_some(), "--run-timeout"),
        ]
        .into_iter()
        .find_map(|(set, flag)| set.then_some(flag))
    }
}

fn value<'a>(rest: &mut impl Iterator<Item = &'a String>, option: &str) -> Result<&'a str, String> {
    rest.next().map(String::as_str).ok_or_else(|| format!("{option} needs a value"))
}

fn seconds(value: &str, option: &str) -> Result<Duration, String> {
    value
        .parse::<f64>()
        .ok()
        .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
        .ok_or_else(|| format!("{option} takes seconds, not {value}"))
}

fn minutes(value: &str, option: &str) -> Result<u32, String> {
    value.parse().ok().filter(|&n| n > 0).ok_or_else(|| format!("{option} takes minutes, not {value}"))
}

fn command_count(value: &str) -> Result<u32, String> {
    value.parse().ok().filter(|&n| n > 0).ok_or_else(|| format!("--command takes a count from 1, not {value}"))
}

/// `--for` 后面的写法；`text` 和 `quiet` 还要再取一个值。
fn until<'a>(rest: &mut impl Iterator<Item = &'a String>) -> Result<Until, String> {
    Ok(match value(rest, "--for")? {
        "stopped" => Until::Stopped,
        "done" => Until::Done,
        "working" => Until::Working,
        "idle" => Until::Idle,
        "blocked" => Until::Blocked,
        "command" => Until::Command,
        "text" => {
            let pattern = value(rest, "--for text")?;
            regex::Regex::new(pattern).map_err(|err| format!("--for text: {err}"))?;
            Until::Text { pattern: pattern.to_owned(), lines: None, new: false }
        }
        "quiet" => Until::Quiet(seconds(value(rest, "--for quiet")?, "--for quiet")?),
        other => {
            let kinds = UNTIL.iter().map(|&(kind, _)| match kind {
                "text" => "text REGEX",
                "quiet" => "quiet SECS",
                kind => kind,
            });
            return Err(format!("--for takes {}, not {other}", list(kinds, "or")));
        }
    })
}

fn days(text: &str) -> Result<u8, String> {
    runode_todo::parse_days(text).ok_or_else(|| format!("--days takes days like mon,wed or mon-fri, not {text}"))
}

fn no_more(words: &[String], most: usize, name: &str) -> Result<(), String> {
    match words.get(most) {
        Some(extra) => Err(format!("{name} does not take {extra}")),
        None => Ok(()),
    }
}

/// 命令 `name` 要的 `N` 个像素坐标，`what` 是它们的写法。
fn pixels<const N: usize>(words: &[String], name: &str, what: &str) -> Result<[u32; N], String> {
    let numbers: Vec<u32> = words
        .iter()
        .map(|word| word.parse().map_err(|_| format!("{name} takes pixels, not {word}")))
        .collect::<Result<_, _>>()?;
    numbers.try_into().map_err(|_| format!("{name} needs {what}"))
}

/// 命令 `name` 要的那一个位置参数；没有时报要的是 `what`，多了也报错。
fn only<'a>(words: &'a [String], name: &str, what: &str) -> Result<&'a String, String> {
    no_more(words, 1, name)?;
    words.first().ok_or_else(|| format!("{name} needs {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> Result<Command, String> {
        super::parse(&args.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    }

    fn id(prefix: &str) -> Selector {
        Selector::parse(prefix).unwrap()
    }

    fn send(session: &str, text: &str) -> Command {
        Command::Send {
            session: id(session),
            text: Text::Given(text.into()),
            paste: false,
            keys: Vec::new(),
            enter: false,
            wait: false,
            timeout: None,
        }
    }

    #[test]
    fn commands_and_their_options() {
        assert_eq!(parse(""), Ok(Command::Help(None)));
        assert_eq!(parse("help"), Ok(Command::Help(None)));
        assert_eq!(parse("help wait"), Ok(Command::Help(Some("wait"))));
        assert_eq!(parse("send ab12 --help"), Ok(Command::Help(Some("send"))));
        assert_eq!(parse("-h remote pair"), Ok(Command::Help(Some("remote"))));
        assert!(parse("help frob").unwrap_err().contains("no help for frob"));
        assert!(parse("help wait send").unwrap_err().contains("does not take send"));
        assert_eq!(parse("list --json"), Ok(Command::List { json: true }));
        assert_eq!(
            parse("--lines 5 read ab12"),
            Ok(Command::Read { session: Some(id("ab12")), lines: Some(5), command: None })
        );
        let Ok(Command::Send { enter, wait, timeout, .. }) =
            parse("send ab12 hello  world --enter --wait --timeout 1.5")
        else {
            panic!("not a send");
        };
        assert_eq!((enter, wait, timeout), (true, true, Some(Duration::from_millis(1500))));
        assert_eq!(parse("send ab12 hello  world"), Ok(send("ab12", "hello world")));
        assert!(matches!(parse("send ab12 -"), Ok(Command::Send { text: Text::Stdin, .. })));
        assert_eq!(parse("send ab12 -- -"), Ok(send("ab12", "-")));
        assert_eq!(parse("send ab12 -- --enter"), Ok(send("ab12", "--enter")));
        // 末尾单独的 Enter 照 tmux 当回车，`--` 后面的才是字。
        let entered = |text: &str| {
            let mut command = send("ab12", text);
            if let Command::Send { enter, .. } = &mut command {
                *enter = true;
            }
            Ok(command)
        };
        assert_eq!(parse("send ab12 make run Enter"), entered("make run"));
        assert_eq!(parse("send ab12 Enter"), entered(""));
        assert!(matches!(parse("send ab12 - Enter"), Ok(Command::Send { text: Text::Stdin, enter: true, .. })));
        assert_eq!(parse("send ab12 -- press Enter"), Ok(send("ab12", "press Enter")));
        assert_eq!(parse("send ab12 press -- Enter"), Ok(send("ab12", "press Enter")));
        assert_eq!(parse("send ab12 Enter now"), Ok(send("ab12", "Enter now")));
        assert_eq!(
            parse("wait ab12 --for done"),
            Ok(Command::Wait { session: id("ab12"), until: Until::Done, timeout: None })
        );
        assert_eq!(parse("wait ab12"), Ok(Command::Wait { session: id("ab12"), until: Until::Stopped, timeout: None }));
    }

    #[test]
    fn keys_and_paste() {
        assert_eq!(
            parse("send left --key ctrl-c --key down*3 --enter"),
            Ok(Command::Send {
                session: Selector::parse("left").unwrap(),
                text: Text::Given(String::new()),
                paste: false,
                keys: vec!["ctrl-c".into(), "down*3".into()],
                enter: true,
                wait: false,
                timeout: None,
            })
        );
        assert!(matches!(parse("send ab12 --paste some text"), Ok(Command::Send { paste: true, .. })));
        // 写错的键在发出去之前就报，算参数错误。
        assert!(parse("send ab12 --key ctrl-?").unwrap_err().contains("--key"));
        assert!(parse("send ab12 --key down*0").unwrap_err().contains("--key"));
        // 每项都合规、合起来超过 `MAX_KEYS` 下的也在发之前就报。
        let many = format!("send ab12 text{}", " --key a*1000".repeat(11));
        assert!(parse(&many).unwrap_err().contains("at most"));
        assert!(parse(&format!("send ab12 text{}", " --key a*1000".repeat(10))).is_ok());
        assert!(parse("send ab12").unwrap_err().contains("TEXT, --key or --enter"));
    }

    #[test]
    fn reading_a_command() {
        let read = |session: Option<&str>, command| Command::Read { session: session.map(id), lines: None, command };
        assert_eq!(parse("read --command"), Ok(read(None, Some(1))));
        assert_eq!(parse("read --command 2"), Ok(read(None, Some(2))));
        assert_eq!(parse("read ab12 --command 3"), Ok(read(Some("ab12"), Some(3))));
        assert_eq!(parse("read --command=2 ab12"), Ok(read(Some("ab12"), Some(2))));
        // 长的数字是会话标识的前缀，不是次数。
        assert_eq!(parse("read --command 12345678"), Ok(read(Some("12345678"), Some(1))));
        assert!(parse("read --command 0").unwrap_err().contains("--command"));
        assert!(parse("read --command --lines 3").unwrap_err().contains("only one"));
    }

    #[test]
    fn waiting_for_commands_text_and_quiet() {
        let wait = |until| Ok(Command::Wait { session: id("ab12"), until, timeout: None });
        assert_eq!(parse("wait ab12 --for command"), wait(Until::Command));
        assert_eq!(
            parse("wait ab12 --for text error|warn --lines 50 --new"),
            wait(Until::Text { pattern: "error|warn".into(), lines: Some(50), new: true })
        );
        assert_eq!(parse("wait ab12 --for quiet 2.5"), wait(Until::Quiet(Duration::from_millis(2500))));
        assert!(parse("wait ab12 --for text (").unwrap_err().contains("--for text"));
        assert!(parse("wait ab12 --for text").unwrap_err().contains("needs a value"));
        assert!(parse("wait ab12 --for quiet").unwrap_err().contains("needs a value"));
        assert!(parse("wait ab12 --for quiet soon").unwrap_err().contains("seconds"));
        assert!(parse("wait ab12 --for done --new").unwrap_err().contains("does not take --new"));
        assert!(parse("wait ab12 --lines 5").unwrap_err().contains("does not take --lines"));
    }

    #[test]
    fn window_commands() {
        assert_eq!(
            parse("open"),
            Ok(Command::Open {
                placement: Placement::Tab,
                near: None,
                cwd: None,
                focus: false,
                fold: None,
                command: String::new()
            })
        );
        assert_eq!(
            parse("open --right --near ab12 --cwd /tmp --focus -- claude --model opus"),
            Ok(Command::Open {
                placement: Placement::Right,
                near: Some(id("ab12")),
                cwd: Some("/tmp".into()),
                focus: true,
                fold: None,
                command: "claude --model opus".into(),
            })
        );
        assert_eq!(
            parse("open --down --fold"),
            Ok(Command::Open {
                placement: Placement::Down,
                near: None,
                cwd: None,
                focus: false,
                fold: Some(true),
                command: String::new()
            })
        );
        assert!(matches!(parse("open --down --no-fold"), Ok(Command::Open { fold: Some(false), .. })));
        assert!(parse("open --down --fold --no-fold").unwrap_err().contains("only one"));
        assert!(parse("open --fold").unwrap_err().contains("--right or --down"));
        assert!(matches!(parse("open --no-fold"), Ok(Command::Open { fold: Some(false), .. })));
        assert!(parse("open --right --fold --focus").unwrap_err().contains("cannot be used together"));
        assert!(parse("kill ab12 --fold").unwrap_err().contains("--fold"));
        assert_eq!(parse("kill ab12"), Ok(Command::Kill { session: id("ab12") }));
        assert_eq!(parse("focus"), Ok(Command::Focus { session: None }));
        assert!(parse("open --right --down").unwrap_err().contains("only one"));
        assert!(parse("kill").unwrap_err().contains("SESSION"));
        assert!(parse("focus --right").unwrap_err().contains("does not take"));
        assert_eq!(
            parse("move"),
            Ok(Command::Move { session: None, placement: Placement::Tab, near: None, focus: false })
        );
        assert_eq!(
            parse("move ab12 --down --near right --focus"),
            Ok(Command::Move {
                session: Some(id("ab12")),
                placement: Placement::Down,
                near: Some(Selector::Beside(runode_types::pane::Direction::Right)),
                focus: true,
            })
        );
        assert!(parse("move ab12 --fold").unwrap_err().contains("--fold"));
        assert_eq!(parse("swap self ab12"), Ok(Command::Swap { a: Selector::Own, b: id("ab12"), focus: false }));
        assert!(parse("swap ab12").unwrap_err().contains("two SESSIONs"));
    }

    #[test]
    fn remote_access_commands() {
        assert_eq!(parse("remote pair"), Ok(Command::RemotePair { addrs: Vec::new() }));
        assert_eq!(
            parse("remote pair --addr 127.0.0.1 --addr ::1"),
            Ok(Command::RemotePair { addrs: vec!["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()] })
        );
        assert_eq!(parse("remote devices --json"), Ok(Command::RemoteDevices { json: true }));
        assert_eq!(parse("remote revoke 0a1b"), Ok(Command::RemoteRevoke { device: "0a1b".into() }));
        assert_eq!(parse("service install"), Ok(Command::ServiceInstall { kind: Kind::Host }));
        assert_eq!(parse("service install app"), Ok(Command::ServiceInstall { kind: Kind::App }));
        assert_eq!(parse("service uninstall host"), Ok(Command::ServiceUninstall { kind: Kind::Host }));
        assert_eq!(parse("service status"), Ok(Command::ServiceStatus));
        assert_eq!(parse("service upgrade"), Ok(Command::ServiceUpgrade));
        assert!(parse("service upgrade host").unwrap_err().contains("does not take"));
        assert!(parse("service install both").unwrap_err().contains("host and app"));
        assert!(parse("service status app").unwrap_err().contains("does not take"));
        assert!(parse("service").is_err());
        assert_eq!(parse("skill install"), Ok(Command::SkillInstall));
        assert!(parse("skill install runode").unwrap_err().contains("does not take"));
        assert!(parse("skill").is_err());
        assert!(parse("remote").unwrap_err().contains("pair, devices or revoke"));
        assert!(parse("remote frob").unwrap_err().contains("not frob"));
        assert!(parse("remote revoke").unwrap_err().contains("DEVICE"));
        let empty = ["remote", "revoke", ""].map(str::to_owned);
        assert!(super::parse(&empty).unwrap_err().contains("DEVICE"));
        assert!(parse("remote pair --addr nowhere").unwrap_err().contains("IP address"));
        assert!(parse("remote devices --addr 127.0.0.1").unwrap_err().contains("does not take --addr"));
        assert!(parse("remote pair extra").unwrap_err().contains("does not take extra"));
    }

    #[test]
    fn todo_commands() {
        assert_eq!(
            parse("todo add fix the  login bug"),
            Ok(Command::TodoAdd {
                spec: Spec { title: "fix the login bug".into(), worktree: true, ..Spec::default() },
                start: false,
                queue: None,
            })
        );
        let queued = |args: &str| match parse(args) {
            Ok(Command::TodoAdd { queue, start: false, .. }) => Ok(queue),
            other => Err(format!("{other:?}")),
        };
        assert_eq!(queued("todo add x --queue"), Ok(Some(Queue { after: None })));
        assert_eq!(queued("todo add x --after 5"), Ok(Some(Queue { after: Some("5".into()) })));
        assert!(parse("todo add x --queue --start").unwrap_err().contains("only one of --start"));
        assert_eq!(
            parse("todo queue 6 --after #5"),
            Ok(Command::TodoQueue { id: "6".into(), queue: Some(Queue { after: Some("#5".into()) }) })
        );
        assert_eq!(parse("todo unqueue 6"), Ok(Command::TodoQueue { id: "6".into(), queue: None }));
        assert!(parse("todo unqueue 6 --after 5").unwrap_err().contains("does not take --after"));
        assert_eq!(parse("todo limit"), Ok(Command::TodoLimit { limit: None }));
        assert_eq!(parse("todo limit 3"), Ok(Command::TodoLimit { limit: Some(3) }));
        assert!(parse("todo limit many").unwrap_err().contains("number"));
        assert_eq!(
            parse("todo add --cwd app --agent codex --prompt why? --no-worktree --auto-done --start docs"),
            Ok(Command::TodoAdd {
                spec: Spec {
                    title: "docs".into(),
                    prompt: "why?".into(),
                    cwd: Some("app".into()),
                    agent: Some("codex".into()),
                    auto_done: true,
                    ..Spec::default()
                },
                start: true,
                queue: None,
            })
        );
        assert_eq!(
            parse("todo add --model opus --effort high --skill review --skill docs --auto docs"),
            Ok(Command::TodoAdd {
                spec: Spec {
                    title: "docs".into(),
                    model: Some("opus".into()),
                    effort: Some("high".into()),
                    worktree: true,
                    skills: vec!["review".into(), "docs".into()],
                    auto: true,
                    ..Spec::default()
                },
                start: false,
                queue: None,
            })
        );
        assert!(parse("todo list --model opus").unwrap_err().contains("does not take --model"));
        assert!(parse("todo done 5 --skill x").unwrap_err().contains("does not take --skill"));
        assert!(parse("open --auto").unwrap_err().contains("does not take --auto"));
        assert!(parse("todo list --auto-done").unwrap_err().contains("does not take --auto-done"));
        assert_eq!(parse("todo list --json"), Ok(Command::TodoList { json: true }));
        assert_eq!(parse("todo show 5"), Ok(Command::TodoShow { id: "5".into(), json: false }));
        assert_eq!(parse("todo show #5 --json"), Ok(Command::TodoShow { id: "#5".into(), json: true }));
        assert!(parse("todo show").unwrap_err().contains("ID"));
        assert_eq!(parse("todo done 0a1b2c3d"), Ok(Command::TodoDone { id: "0a1b2c3d".into() }));
        assert_eq!(parse("todo start 0a1b2c3d"), Ok(Command::TodoStart { id: "0a1b2c3d".into() }));
        assert_eq!(parse("todo rm 0a1b2c3d"), Ok(Command::TodoRemove { id: "0a1b2c3d".into() }));
        assert!(parse("todo start").unwrap_err().contains("ID"));
        assert!(
            parse("todo").unwrap_err().contains("add, list, show, start, done, rm, report, queue, unqueue or limit")
        );
        assert_eq!(
            parse("todo report ok fixed the  bug"),
            Ok(Command::TodoReport { outcome: Outcome::Ok, text: Text::Given("fixed the bug".into()) })
        );
        assert_eq!(
            parse("todo report silent -"),
            Ok(Command::TodoReport { outcome: Outcome::Silent, text: Text::Stdin })
        );
        assert_eq!(
            parse("todo report failed -- -"),
            Ok(Command::TodoReport { outcome: Outcome::Failed, text: Text::Given("-".into()) })
        );
        assert!(parse("todo report").unwrap_err().contains("ok, silent or failed"));
        assert!(parse("todo report unknown").unwrap_err().contains("not unknown"));
        assert!(parse("todo add").unwrap_err().contains("TITLE"));
        assert!(parse("todo done").unwrap_err().contains("ID"));
        assert!(parse("todo list --start").unwrap_err().contains("does not take --start"));
        assert!(parse("open --no-worktree").unwrap_err().contains("does not take --no-worktree"));
    }

    #[test]
    fn schedule_commands() {
        let add = |args: &[&str]| super::parse(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
        assert_eq!(
            add(&["schedule", "add", "daily", "report", "--at", "2026-10-13 14:00", "--worktree", "--auto-done"]),
            Ok(Command::ScheduleAdd {
                spec: Spec { title: "daily report".into(), worktree: true, auto_done: true, ..Spec::default() },
                timing: Timing::At(LocalTime { year: 2026, month: 10, day: 13, hour: 14, minute: 0 }),
                run: None,
                run_timeout: None,
            })
        );
        let run = |args: &[&str]| {
            add(args).map(|command| match command {
                Command::ScheduleAdd { run, run_timeout, .. } => (run, run_timeout),
                _ => unreachable!(),
            })
        };
        assert_eq!(
            run(&["schedule", "add", "r", "--every", "5", "--run", "./check.sh --ci", "--run-timeout", "30"]),
            Ok((Some("./check.sh --ci".into()), Some(30)))
        );
        assert_eq!(run(&["schedule", "add", "r", "--every", "5", "--run", "true"]), Ok((Some("true".into()), None)));
        assert!(parse("schedule add r --every 5 --run-timeout 5").unwrap_err().contains("--run-timeout needs --run"));
        assert!(run(&["schedule", "add", "r", "--every", "5", "--run", " "]).unwrap_err().contains("needs a command"));
        assert!(run(&["schedule", "add", "r", "--every", "5", "--run", "a\nb"]).unwrap_err().contains("one-line"));
        for minutes in ["0", "1441", "soon"] {
            let err = parse(&format!("schedule add r --every 5 --run true --run-timeout {minutes}")).unwrap_err();
            assert!(err.contains("1 to 1440"), "{minutes}: {err}");
        }
        assert!(parse("todo add r --run true").unwrap_err().contains("does not take --run"));
        let timing = |args: &str| match parse(args) {
            Ok(Command::ScheduleAdd { timing, spec: Spec { worktree: false, .. }, .. }) => Ok(timing),
            other => Err(format!("{other:?}")),
        };
        let daily = |days| Ok(Timing::Repeat(When::Daily { hour: 9, minute: 30, days }));
        assert_eq!(timing("schedule add r --daily 09:30"), daily(0));
        assert_eq!(timing("schedule add r --daily 9:30 --days mon-fri"), daily(0b011_1110));
        assert_eq!(timing("schedule add r --daily 09:30 --days sat,sun"), daily(0b100_0001));
        assert_eq!(timing("schedule add r --daily 09:30 --days fri-mon"), daily(0b110_0011));
        assert_eq!(timing("schedule add r --every 15"), Ok(Timing::Repeat(When::Every { minutes: 15 })));
        assert_eq!(
            add(&["schedule", "add", "r", "--cron", "30 9 * * 1-5"]).map(|command| match command {
                Command::ScheduleAdd { timing, .. } => timing,
                _ => unreachable!(),
            }),
            Ok(Timing::Repeat(When::Cron { expr: "30 9 * * 1-5".into() }))
        );
        assert!(add(&["schedule", "add", "r", "--cron", "every morning"]).unwrap_err().contains("five fields"));
        assert!(parse("schedule add r").unwrap_err().contains("one of --at, --daily, --every and --cron"));
        assert_eq!(
            parse("schedule pause 0a1b2c3d"),
            Ok(Command::SchedulePause { id: "0a1b2c3d".into(), paused: true })
        );
        assert_eq!(
            parse("schedule resume 0a1b2c3d"),
            Ok(Command::SchedulePause { id: "0a1b2c3d".into(), paused: false })
        );
        assert!(parse("schedule add r --every 5 --daily 09:00").unwrap_err().contains("one of"));
        assert!(parse("schedule add r --every 0").unwrap_err().contains("minutes"));
        assert!(parse("schedule add r --daily 25:00").unwrap_err().contains("HH:MM"));
        assert!(parse("schedule add r --at 2026-10-13").unwrap_err().contains("YYYY-MM-DD HH:MM"));
        assert!(parse("schedule add r --every 5 --days mon").unwrap_err().contains("--days needs --daily"));
        assert!(parse("schedule add r --daily 09:00 --days funday").unwrap_err().contains("--days"));
        assert!(parse("schedule add r --every 5 --no-worktree").unwrap_err().contains("does not take --no-worktree"));
        assert!(parse("todo add r --worktree").unwrap_err().contains("does not take --worktree"));
        assert_eq!(parse("schedule list --json"), Ok(Command::ScheduleList { json: true }));
        assert_eq!(parse("schedule rm 0a1b2c3d"), Ok(Command::ScheduleRemove { id: "0a1b2c3d".into() }));
        assert_eq!(parse("schedule fire 0a1b2c3d"), Ok(Command::ScheduleFire { id: "0a1b2c3d".into() }));
        assert!(parse("schedule fire").unwrap_err().contains("schedule fire needs an ID"));
        assert_eq!(
            parse("schedule runs 0a1b2c3d --json"),
            Ok(Command::ScheduleRuns { id: "0a1b2c3d".into(), json: true })
        );
        assert_eq!(parse("schedule runs 0a1b2c3d"), Ok(Command::ScheduleRuns { id: "0a1b2c3d".into(), json: false }));
        assert!(parse("schedule runs").unwrap_err().contains("schedule runs needs an ID"));
        assert!(parse("schedule runs a b").unwrap_err().contains("does not take b"));
        assert!(parse("schedule").unwrap_err().contains("add, list, rm, pause, resume, fire or runs"));
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(parse("frobnicate").unwrap_err().contains("unknown command"));
        assert_eq!(parse("completions fish"), Ok(Command::Completions { shell: Shell::Fish }));
        assert!(parse("completions").unwrap_err().contains("needs a shell"));
        assert!(parse("completions ksh").unwrap_err().contains("not ksh"));
        assert!(parse("list --bogus").unwrap_err().contains("unknown option"));
        assert!(parse("list --enter").unwrap_err().contains("does not take --enter"));
        assert!(parse("read a b").unwrap_err().contains("does not take b"));
        assert!(parse("send").unwrap_err().contains("SESSION"));
        assert!(parse("send ab12 hi --timeout 5").unwrap_err().contains("--timeout needs --wait"));
        assert!(parse("wait ab12 --for sleeping").unwrap_err().contains("--for"));
        assert!(parse("wait ab12 --timeout soon").unwrap_err().contains("--timeout"));
        assert!(parse("read --lines").unwrap_err().contains("needs a value"));
        // 认不出的会话写法也算参数错误。
        assert!(parse("read sideways").unwrap_err().contains("sideways"));
        assert!(parse("read tab:x").unwrap_err().contains("tab:x"));
    }
}
