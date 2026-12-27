//! 用法说明：`runode help` 打印总览，`runode help COMMAND`、`runode COMMAND --help` 打印那条命令的
//! 一页。

/// `runode help` 打印的总览：只列命令，细节在各命令的页里。
pub(crate) const OVERVIEW: &str = "\
Drive the terminals of the running Runode app from the command line.

Usage: runode [COMMAND]

Without a command, runode opens its window. `rn` is a short name for runode:
`rn list` is `runode list`. Except remote, service and skill, commands talk
to the running Runode app; inside a Runode terminal they find it through
RUNODE_SOCKET, and RUNODE_SESSION names the terminal they run in. In a
terminal runode opened on an SSH host, they talk to the Runode on that host
and see only the terminals running there.

To teach your agents to use Runode, run `runode skill install`; the Runode
app updates the skill when it starts.

Commands:
  list         List the terminal sessions
  read         Print the text on a session's screen
  send         Type text and keys into a session
  wait         Wait for an agent, a command or some text on the screen
  open         Open a terminal in the app
  kill         End a session and close its pane
  focus        Show a session's pane and bring its window to the front
  move         Move a session's pane to another place in its window
  swap         Swap the panes of two sessions
  todo         Put tasks for agents on the task board and start them
  schedule     Start a task for an agent at set times
  engine       Run Docker and Kubernetes without installing either
  simulator    Run and operate iOS, Android and HarmonyOS simulators
  remote       Pair phones and computers for remote access and manage them
  service      Start Runode at login, and upgrade the running host
  skill        Install the agent skill that teaches agents to use Runode
  completions  Print a completion script for your shell
  help         Show this help, or the help of a command
  version      Show the version

Options:
  -h, --help     Show this help; after a command, the help of that command
  -V, --version  Show the version

Run `runode help COMMAND` for the options of a command, and `runode help
session` for how to name a session.

Exit status: 0 done, 1 failed, 2 bad arguments, 3 the session exited,
4 the command waited for failed, 124 timed out.
";

/// `runode help` 后面能接的词和对应的页：每条命令一页，另有一页讲怎么指定会话。
pub(crate) const PAGES: &[(&str, &str)] = &[
    ("list", LIST),
    ("read", READ),
    ("send", SEND),
    ("wait", WAIT),
    ("open", OPEN),
    ("kill", KILL),
    ("focus", FOCUS),
    ("move", MOVE),
    ("swap", SWAP),
    ("todo", TODO),
    ("schedule", SCHEDULE),
    ("engine", ENGINE),
    ("simulator", SIMULATOR),
    ("remote", REMOTE),
    ("service", SERVICE),
    ("skill", SKILL),
    ("completions", COMPLETIONS),
    ("session", SESSION),
];

/// `word` 是哪一页的名字。
pub(crate) fn topic(word: &str) -> Option<&'static str> {
    PAGES.iter().map(|&(name, _)| name).find(|&name| name == word)
}

/// 要打印的说明：没给话题是总览，给了是那一页。
pub(crate) fn text(topic: Option<&str>) -> &'static str {
    topic.and_then(|topic| PAGES.iter().find(|&&(name, _)| name == topic)).map_or(OVERVIEW, |&(_, page)| page)
}

const LIST: &str = "\
List the terminal sessions.

Usage: runode list [--json]

Options:
      --json  Print JSON with every detail instead of a table
  -h, --help  Show this help

Columns: * marks your own terminal, REL where a session sits next to yours,
FG the program in front, VIEW shown, hidden (another tab) or bg (in no window).
While the app is closed, places and VIEW follow the layout it left behind, so
shown does not mean on screen.
";

const READ: &str = "\
Print the text on a session's screen. A line the terminal wrapped comes back
as one line.

Usage: runode read [SESSION] [--lines N | --command [N]]

Arguments:
  [SESSION]  The session to read; defaults to your own. See `runode help
             session`

Options:
      --lines N      Print the last N screen rows, scrollback included
      --command [N]  Print the output of the Nth last command (default 1);
                     needs shell integration
  -h, --help         Show this help
";

const SEND: &str = "\
Type text and keys into a session.

Usage: runode send SESSION [TEXT...] [--paste] [--key KEY]... [--enter]
                   [--wait] [--timeout SECS]

Arguments:
  SESSION    The session to type into. See `runode help session`
  [TEXT...]  Words joined by spaces; `-` reads the text from stdin. A last
             word Enter presses Enter, as in tmux send-keys. A word that
             starts with a dash is taken for an option: put `--` before the
             text if any word of it does (echo -n) or it ends with the word
             Enter

Options:
      --paste         Paste TEXT instead of typing it
      --key KEY       Press KEY after the text, once per use. A KEY is ctrl-c,
                      alt-b, shift-tab, esc, enter, tab, up, pageup, f5 and
                      the like; 'down*3' (quoted for the shell) presses it
                      three times
      --enter         Press Enter at the end
      --wait          Wait after sending: for the agent like `wait --for done`
                      if one runs there (printing blocked if it starts asking
                      even before it was seen working, or if it was asking and
                      the screen shows a different question 10 seconds later;
                      failing if it shows no activity within 10 seconds), for
                      the command like `wait --for command` if Enter ran one
                      at a shell prompt with shell integration, else until the
                      screen is quiet for 2 seconds. It says which on stderr.
                      Waiting for a command refuses typed text with line
                      breaks: use --paste or join the commands with &&
      --timeout SECS  Stop waiting after SECS; only with --wait
  -h, --help          Show this help
";

const WAIT: &str = "\
Wait until an agent, a command or the screen reaches a state.

Usage: runode wait SESSION [--for UNTIL] [--timeout SECS]

Arguments:
  SESSION  The session to watch. See `runode help session`

Options:
      --for UNTIL     What to wait for, one of
                        stopped  the agent is not working: idle, asking you,
                                 or no agent (default)
                        done     the agent worked, then stopped
                        working, idle, blocked
                                 the agent is in that state
                        command  the next command at the shell prompt
                                 finished; prints exit N and fails with
                                 status 4 if N is not 0
                        text REGEX
                                 a line on the screen matches REGEX; prints
                                 the line
                        quiet SECS
                                 the screen did not change for SECS
      --lines N       With `--for text`: look only at the last N screen rows
      --new           With `--for text`: skip the lines already there. A line
                      that is cleared and printed again unchanged is not new
      --timeout SECS  Give up after SECS
  -h, --help          Show this help

Agent states print the state they reached. If Runode is upgraded meanwhile, the
wait goes on (except `--for command`, which fails).
";

const OPEN: &str = "\
Open a terminal in the app and print the new session's id.

Usage: runode open [--tab | --right | --down] [--near SESSION] [--cwd DIR]
                   [--focus] [--fold | --no-fold] [-- COMMAND...]

Arguments:
  [COMMAND...]  Typed into the new shell: the words are joined by spaces
                and typed as they are, so quotes your shell removed are
                gone. For a command that needs quotes, pass it as one
                argument with the quotes inside: -- 'codex \"what is wrong?\"'

Options:
      --tab           Open a new tab after the one SESSION is in (default)
      --right         Split SESSION's pane to the right
      --down          Split SESSION's pane downward
      --near SESSION  The session to open next to; defaults to your own, else
                      the front window's pane. See `runode help session`
      --cwd DIR       Start in DIR; defaults to SESSION's directory
      --focus         Switch to the new terminal; without it the app stays
                      where it is
      --fold          Open the split already folded to its title bar; needs
                      --right or --down and the cards window style, and
                      cannot be combined with --focus
      --no-fold       Keep the split unfolded. Without --fold or --no-fold, a
                      split opened from an agent's terminal is folded unless
                      the `agent-split-fold` setting is off
  -h, --help          Show this help

While the app is closed, `open` makes a new tab at the end of SESSION's
workspace whatever the placement, and does not switch to it.
";

const KILL: &str = "\
End a session and close its pane.

Usage: runode kill SESSION

Arguments:
  SESSION  The session to end. See `runode help session`

Options:
  -h, --help  Show this help
";

const FOCUS: &str = "\
Show a session's pane and bring its window to the front.

Usage: runode focus [SESSION]

Arguments:
  [SESSION]  The session to show; defaults to your own. See `runode help
             session`

Options:
  -h, --help  Show this help
";

const MOVE: &str = "\
Move a session's pane to another place in the same window: beside another
pane, or into a new tab.

Usage: runode move [SESSION] [--tab | --right | --down] [--near SESSION]
                   [--focus]

Arguments:
  [SESSION]  The session to move; defaults to your own. See `runode help
             session`

Options:
      --tab           Move it into a new tab after the one NEAR is in
                      (default)
      --right         Put it to the right of NEAR's pane
      --down          Put it below NEAR's pane
      --near SESSION  Where to move it; defaults to your own session, else
                      the front window's pane. Must be in the same window
      --focus         Switch to the moved terminal; without it the app stays
                      where it is
  -h, --help          Show this help
";

const SWAP: &str = "\
Swap the panes of two sessions in the same window; they may be in different
tabs.

Usage: runode swap SESSION OTHER [--focus]

Arguments:
  SESSION  One session; `self` for your own. See `runode help session`
  OTHER    The session to swap it with

Options:
      --focus  Switch to SESSION after the swap
  -h, --help   Show this help
";

const TODO: &str = "\
Put tasks for agents on Runode's task board. Starting a task opens a terminal
of its own (not in any window until you open it from the board) and runs the
agent there with the prompt; by default in a new git worktree and branch, so
it does not touch your checkout.

Usage: runode todo add TITLE... [--prompt TEXT] [--cwd DIR] [--agent CMD]
                       [--model MODEL] [--effort EFFORT] [--skill NAME]...
                       [--no-worktree] [--auto] [--auto-done]
                       [--time-limit MINUTES] [--start | --queue | --after ID]
       runode todo list [--json]
       runode todo show ID [--json]
       runode todo start ID
       runode todo done ID
       runode todo rm ID
       runode todo report OUTCOME [TEXT... | -]
       runode todo queue ID [--after ID]
       runode todo unqueue ID
       runode todo limit [N]

Commands:
  add    Add a task and print its id; with --start, also start it and print
         the id of the session its agent runs in
  queue  Let Runode start a task that has not started: in board order, when
         fewer agents are working than the limit, and with --after only once
         that task is done. If that task fails, this one is marked failed
         too. One that cannot start is tried again after 1 and 5 more
         minutes, then marked failed
  unqueue
         Take a task out of the queue; it waits in todo for you to start it
  limit  Print how many agents may work at once (0, the default, is no
         limit); with N, set it. Tasks you start yourself do not wait for
         it, but count
  list   List the tasks and their column on the board: todo (not started),
         in_progress (the agent is working), needs_you (the agent is asking,
         has stopped, or its terminal is gone) or done (marked by you, or
         by Runode with --auto-done)
  show   Print everything about one task: its column, prompt, worktree and
         branch, session, schedule and times; done tasks of any age too
  start  Start a task and print the id of its session; a task whose terminal
         is still running is not started again, one whose shell has exited
         starts in a new terminal. Making the worktree can take a while in a
         big repository
  done   Mark a task done. Once its terminal is gone or its shell has exited,
         the terminal, worktree and branch are removed, unless the worktree
         has uncommitted changes or the branch has unmerged commits
  rm     Remove a task; its terminal stays open while its shell runs
  report For the agent of a task, run in the task's own terminal: record how
         the task ended and a short result, shown on the board and by `show`.
         ok and silent let --auto-done mark it done (silent sends no phone
         notification); failed keeps it in needs_you and notifies the phone

Arguments:
  TITLE...  With `add`: the title, words joined by spaces; also the prompt
            unless --prompt is given
  ID        A task, as `runode todo list` shows: its number (5 or #5) or
            its id
  OUTCOME   With `report`: ok, silent (nothing worth telling) or failed
  TEXT...   With `report`: the result, words joined by spaces; `-` reads it
            from stdin

Options:
      --prompt TEXT  With `add`: the prompt for the agent
      --cwd DIR      With `add`: the directory to work in; defaults to the
                     current one
      --agent CMD    With `add`: the command the prompt is given to, such as
                     `codex --full-auto` (default claude)
      --model MODEL  With `add`: the model the agent uses, such as opus. The
                     agent must be one Runode knows (claude, codex, pi, ...),
                     not a whole command
      --effort EFFORT
                     With `add`: how hard the agent thinks, such as high; the
                     same agents as --model
      --skill NAME   With `add`: ask the agent to use this skill; once per
                     skill
      --no-worktree  With `add`: work in DIR itself, not in a new worktree.
                     Implied when DIR is not in a git repository
      --auto         With `add`: let the agent work without asking for
                     permission, for agents Runode knows how to tell
      --auto-done    With `add`: mark the task done once its agent has
                     worked and stopped, and end its terminal unless a
                     window shows it. Not while the agent asks a question
                     or after it exits; a question unanswered for 30
                     minutes marks the task failed instead
      --time-limit MINUTES
                     With `add`: mark the task failed if its agent is still
                     working or asking MINUTES after it starts, keeping the
                     bottom of its screen, and end its terminal unless a
                     window shows it
      --start        With `add`: start the task right away
      --queue        With `add`: queue the task (see `queue`)
      --after ID     With `add` and `queue`: queue the task to start once
                     task ID is done
      --json         With `list` and `show`: print JSON instead of text
  -h, --help         Show this help

Done tasks are listed for seven days; `show` finds them later too. Numbers
count up as tasks are added and are never given to another task.
";

const SCHEDULE: &str = "\
Start a task for an agent at set times: when a schedule is due, Runode adds a
task to the task board (see `runode help todo`) and queues it, so it starts at
once unless `runode todo limit` is reached. Times are this computer's local
time. A schedule missed while the computer slept or Runode was not running
fires once when it is back; one whose last task is still queued, working or
asking a question is skipped. A task that could not start is tried again after
1 and 5 more minutes and then marked failed, which no longer holds the schedule
back.

Usage: runode schedule add TITLE... (--at TIME | --daily HH:MM [--days DAYS] |
                           --every MINUTES | --cron EXPR) [--prompt TEXT]
                           [--cwd DIR] [--agent CMD] [--model MODEL]
                           [--effort EFFORT] [--skill NAME]... [--worktree]
                           [--auto] [--auto-done] [--time-limit MINUTES]
                           [--run CMD [--run-timeout MINUTES]]
       runode schedule list [--json]
       runode schedule rm ID
       runode schedule pause ID
       runode schedule resume ID
       runode schedule fire ID
       runode schedule runs ID [--json]

Commands:
  add     Add a schedule and print its id
  list    List the schedules with when they fire, the next time they will and
          how the last --run went (LAST: idle, fired or failed, and when;
          running while CMD runs); `runs ID` shows the runs before
  rm      Remove a schedule; the tasks it started stay
  pause   Stop a schedule from firing until it is resumed
  resume  Let a paused schedule fire again, counting from now: the times it
          missed while paused do not fire
  fire    Start the schedule once now, as if it were due: runs --run CMD
          first if it has one. When it fires next stays the same, and a
          paused schedule fires too. Refused while its last task is
          unfinished or its last command is still running
  runs    List the --run results of a schedule, newest first: when, and
          idle; fired, with the task it started; skipped, with the unfinished
          task that held it back, or none if the last command was still
          running; or failed, with the end of stderr. Only the latest 500 of
          a schedule are kept

Arguments:
  TITLE...  With `add`: the title of the tasks it starts, words joined by
            spaces; also the prompt unless --prompt is given
  ID        A schedule id, as `runode schedule list` shows

Options:
      --at TIME        With `add`: once, at TIME written \"YYYY-MM-DD HH:MM\"
      --daily HH:MM    With `add`: every day at HH:MM (24-hour clock)
      --days DAYS      With --daily: only on these days, like mon,wed,fri or
                       mon-fri
      --every MINUTES  With `add`: every MINUTES minutes
      --cron EXPR      With `add`: at the times a crontab line gives, as one
                       argument: minute hour day month weekday, each `*`, a
                       number, a range a-b or a list, with /STEP; weekday 0
                       or 7 is Sunday. \"30 9 * * 1-5\" is 9:30 on weekdays
      --prompt TEXT    With `add`: the prompt for the agent
      --cwd DIR        With `add`: the directory to work in; defaults to the
                       current one
      --agent CMD      With `add`: the command the prompt is given to
                       (default claude)
      --model MODEL, --effort EFFORT, --skill NAME, --auto,
      --time-limit MINUTES
                       With `add`: as for `runode todo add`
      --worktree       With `add`: give each task a new git worktree and
                       branch; DIR must be in a git repository
      --auto-done      With `add`: mark each task done once its agent has
                       worked and stopped (see `runode help todo`)
      --run CMD        With `add`: when due, first run CMD in DIR (see below)
                       and start a task only if it prints something; one
                       line, put anything longer in a script
      --run-timeout MINUTES
                       With --run: count the run as failed after MINUTES
                       (default 5, at most 1440)
      --json           With `list` and `runs`: print JSON instead of a table;
                       for `runs` it has the whole output
  -h, --help           Show this help

With --run, a due schedule first runs CMD in DIR without a terminal (`sh -c`,
`cmd /C` on Windows), so a check that finds nothing to do costs no agent and
no tokens. If CMD exits 0 and prints to stdout, a task is started with the
schedule's title, its prompt being --prompt followed by that output (or just
the output). If CMD exits 0 and prints nothing, nothing happens. A non-zero
exit, running past --run-timeout or printing more than 64 KiB counts as
failed. Write logs to stderr; Runode keeps the end of it, `list` shows how
the last run went and `runs ID` the ones before. The schedule is skipped while
its last task is unfinished or its last run is still going; `runs` lists the
skips too. CMD gets RUNODE_SCHEDULE (the schedule id, to
keep its state apart), RUNODE_SOCKET and the login shell's PATH with Runode's
directory added, so it can call runode. A CMD that never prints to stdout only
runs and never starts an agent. Keeping track across runs, such as not handing
out the same failure twice, is up to CMD. `schedule fire` first runs CMD too.
";

const ENGINE: &str = "\
Run Docker and Kubernetes on this computer without installing either: Runode
has an engine of its own, a small Linux in a virtual machine on macOS and in
WSL on Windows. It is off until you enable it. Once enabled it starts by itself
when docker or kubectl connects, and stops when nothing uses it, so it takes no
memory while idle.

Usage: runode engine status [--json]
       runode engine enable [--default]
       runode engine disable
       runode engine start
       runode engine stop
       runode engine k3s on|off
       runode engine domains
       runode engine delete --yes

Commands:
  status   Show whether the engine runs, its limits, the local domains of the
           running containers and what went wrong
  enable   Turn the engine on and wait until it is ready. Downloads what it
           needs the first time: the small Linux, and docker, its compose and
           buildx plugins and kubectl if you have none
  disable  Turn the engine off: it no longer starts when something connects.
           Keeps the images, containers, volumes and settings
  start    Start the engine now and wait until it is ready
  stop     Stop the containers and the engine. It starts again as soon as
           something connects
  k3s      Turn Kubernetes on, and wait until it is ready, or off. It is k3s,
           and runs the images you build with docker without pushing them
  domains  Make this computer trust the certificate of the local domains, so
           https opens without a warning. The system asks the user to agree on
           the screen, and this waits for the answer. On Windows the domains
           work only after this
  delete   Turn the engine off and delete everything in it: images, containers,
           volumes, the cluster and the downloads

Options:
      --default  With `enable`: also make it what docker uses by default
                 (done anyway if docker has no other engine to reach)
      --json     With `status`: print JSON instead
      --yes      With `delete`: really delete
  -h, --help     Show this help

docker and kubectl reach the engine through a context called runode, like in
`docker --context runode ps` and `kubectl --context runode get pods`. Ports that
containers publish, and NodePort and LoadBalancer services, open on localhost.

A running container that serves web pages also opens at http://NAME.runode.local
and a compose service at http://SERVICE.PROJECT.runode.local, both also over
https, on this computer only and without publishing a port. Published ports
answer at these names too, like db.runode.local:5432. Dev servers that turn
unknown hosts away, such as Vite, Rails and Django, have to allow .runode.local.

On macOS, paths under /Users, /Volumes and /tmp can be mounted into containers.
On Windows, paths on any drive can, like in `-v C:\\src:/src`. There the engine
needs WSL 2.5.1 or newer on an x86-64 computer, docker and kubectl can only
start it while Runode or its host runs, ports open for this computer only and
without UDP, and WSL decides how much of the computer the engine gets.
";

const SIMULATOR: &str = "\
Run and operate the iOS, Android and HarmonyOS simulators on this computer. iOS
needs Xcode, Android the SDK with its emulator, HarmonyOS DevEco Studio or its
command line tools. They run without a window of their own; `show` puts their
screen in the app.

Usage: runode simulator list [--json]
       runode simulator show [DEVICE]
       runode simulator boot DEVICE
       runode simulator shutdown [DEVICE]
       runode simulator create PLATFORM NAME [--model MODEL] [--system SYSTEM]
       runode simulator delete DEVICE
       runode simulator systems PLATFORM [--all] [--json]
       runode simulator models PLATFORM [--system SYSTEM] [--json]
       runode simulator download PLATFORM SYSTEM
       runode simulator install FILE [--device DEVICE]
       runode simulator launch APP [--device DEVICE]
       runode simulator elements [--json] [--device DEVICE]
       runode simulator tap X Y [--device DEVICE]
       runode simulator swipe X1 Y1 X2 Y2 [--duration MS] [--device DEVICE]
       runode simulator type TEXT... [--device DEVICE]
       runode simulator press BUTTON [--device DEVICE]
       runode simulator screenshot FILE [--device DEVICE]

Commands:
  list        List the simulators and whether they run. An unreachable one,
              out_of_reach in the JSON, runs too, but runode cannot operate it:
              another program opened it in a place of its own, or it is a watch
              or a TV
  show        Show a simulator's screen in the app's window, starting it if it
              is shut down
  boot        Start a simulator and wait until it can be used, which can take
              minutes the first time
  shutdown    Shut a simulator down
  create      Create a simulator, shut down, and print its id. Without --system
              it gets the newest one downloaded, without --model the newest
              model. On Android it needs the SDK's command line tools, and so do
              the next four
  delete      Delete a simulator that is shut down, with its apps and data.
              Takes its whole id or name, not a part
  systems     List the systems a new simulator can run: the downloaded ones,
              with --all also those that can be downloaded
  models      List the models a new simulator can be
  download    Download a system, several GB, and wait for it. If its licence is
              not accepted yet, prints it and asks, which only works in a
              terminal. Goes on if you interrupt the command; run it again to
              follow it
  install     Install an app: a .app or .ipa on iOS, an .apk on Android, a
              .hap on HarmonyOS
  launch      Open an installed app
  elements    Print the elements of the app or system dialog in front as a
              tree, one per line: what it is, its label in quotes, = and its
              value, # and its id, the X,Y of its middle (tap there), its
              WIDTHxHEIGHT, then disabled or focused. One that is scrolled
              away has its X,Y outside the screen
  tap         Tap a point
  swipe       Swipe from one point to another
  type        Type text into the field that has the focus
  press       Press a button of the phone
  screenshot  Save the screen as a PNG

Arguments:
  DEVICE   A simulator, as `runode simulator list` shows: its id or name, or a
           part that only one has. Not needed while exactly one is running
  PLATFORM ios, android or harmony
  SYSTEM   As `runode simulator systems` shows: its id, or its name if no other
           has it, like 'iOS 27.3'
  APP      The bundle id on iOS, the package name on Android, the bundle name
           on HarmonyOS
  X Y ...  Pixels of the screenshot, counted from its top left corner
  BUTTON   home, back (not on iOS), app-switcher, power, volume-up,
           volume-down, or rotate (a quarter turn counterclockwise)

Options:
      --device DEVICE  The simulator to use if several are running
      --model MODEL    With `create`: as `runode simulator models` shows, its
                       name or id
      --system SYSTEM  With `create` and `models`: one that is downloaded
      --all            With `systems`: also list what can be downloaded
      --duration MS    With `swipe`: how long it takes, 300 by default
      --json           With `list`, `elements`, `systems` and `models`: print
                       JSON instead; there an element has its depth in the
                       tree and its top left corner
  -h, --help           Show this help

On an iOS simulator, text other than plain ASCII goes through its clipboard,
and iOS may ask on its screen whether to allow the paste.
";

const REMOTE: &str = "\
Pair phones and computers for remote access and manage them.

Usage: runode remote pair [--addr ADDR]...
       runode remote devices [--json]
       runode remote revoke DEVICE

Commands:
  pair     Pair a phone or another computer: shows a QR code and its link,
           valid for 5 minutes, and waits for the device. Scan the code with
           the phone, or paste the link into Runode on the other computer.
           Sets remote-access = true in the config if it is off (Runode must
           be running to pick it up); once paired, offers to set
           terminal-host = true so remote access keeps running after you
           quit Runode. Devices on another network reach this computer over
           the internet only with remote-access-address = 0.0.0.0
  devices  List the paired devices, phones and computers
  revoke   Unpair a device; it is disconnected within seconds

Arguments:
  DEVICE  With `revoke`: a device id or a unique prefix of it, as `runode
          remote devices` shows

Options:
      --addr ADDR  With `pair`: also offer ADDR to the phone, once per use
                   (say 127.0.0.1 for a simulator on this Mac)
      --json       With `devices`: print JSON instead of a table
  -h, --help       Show this help
";

const SERVICE: &str = "\
Start Runode at login: a launchd LaunchAgent on macOS, a systemd user service
on Linux, a value under HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run on
Windows; the app is added to the login items on macOS 13 and later.
Installing a service you already have replaces its file. Neither
install nor uninstall stops a host that is already running, so its sessions
stay open.

Usage: runode service install [host|app]
       runode service uninstall [host|app]
       runode service status
       runode service upgrade

Commands:
  install    Install the login service and, for the host, start it now if it
             is not running
  uninstall  Remove the login service; a running host keeps running
  status     Show which login services are installed
  upgrade    After installing a new Runode, hand the sessions of the running
             host to a host of this build, so they stay open. A host run by
             the systemd service is replaced through the service, which keeps
             running. Not on Windows, and not while the app is open

Arguments:
  host  The terminal host without a window (`runode --host`), the default.
        Started this way it keeps running in the background even with no
        sessions, so a phone with remote-access = true can connect without
        the app open and task board schedules start on time
  app   The Runode app, opened at the next login (macOS and Windows)

Options:
  -h, --help  Show this help
";

const SKILL: &str = "\
Install the skill that teaches agents to use Runode, as built into this
version. It goes to ~/.agents/skills/runode, where agents such as Codex read
skills. Claude Code, Antigravity and Kiro look elsewhere: when they are
installed, their skills directory gets a link to it (a copy on Windows). A
link, file or skill of your own in that place is left alone. Installing again
replaces the files. When the Runode app starts, it brings a skill Runode
installed up to its own version. A copy installed with `npx skills add` is
taken over, and its entry is removed from the skills CLI lock file so that
`npx skills update` does not put the old one back.

Usage: runode skill install

Commands:
  install  Install the skill for the agents on this computer, for example on
           an SSH host where no Runode window opens

Options:
  -h, --help  Show this help
";

const COMPLETIONS: &str = "\
Print a completion script for your shell, for `runode` and `rn` alike.

Usage: runode completions bash|fish|zsh

The script asks runode for the candidates each time you press Tab, so it
completes the sessions, tasks and devices there are right now and follows
runode when it is upgraded. Install it with

  bash  echo 'eval \"$(runode completions bash)\"' >> ~/.bashrc
  fish  runode completions fish > ~/.config/fish/conf.d/runode.fish
  zsh   echo 'eval \"$(runode completions zsh)\"' >> ~/.zshrc
        (after the line that runs compinit)

Options:
  -h, --help  Show this help
";

const SESSION: &str = "\
How to name a session.

SESSION picks one terminal; it must match exactly one, else runode lists the
candidates. It is one of
  ID            a session id or any unique prefix of it, as `runode list` shows
  self, .       your own terminal
  left, right, up, down
                the pane next to yours in that direction; a pane floating
                over the others is nobody's neighbor
  next, prev    the next or previous pane in your tab, wrapping around
  pane:N        pane N of your tab (of the front window's tab outside Runode)
  tab:N, tab:N.M
                the focused pane of tab N in your workspace, or its pane M
  win:W/..., ws:K/...
                look in window W or workspace K instead: win:2, win:2/tab:1.2,
                ws:3/pane:1
  title:TEXT    the title contains TEXT, ignoring case
  agent:KIND[:STATE]
                runs that agent (claude, codex, ...), in that state
  cwd:DIR       works in DIR; a bare name matches the last part of the path
Windows, workspaces, tabs and panes count from 1 in the order the app shows
them; while the app is closed, in the layout it left behind.
";
