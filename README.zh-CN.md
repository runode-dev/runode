<p align="center">
  <img src="apps/desktop/assets/icon.png" alt="Runode" width="128">
</p>

<h1 align="center">Runode</h1>

<p align="center">
  给 AI 编程 agent 准备的原生终端，支持 macOS、Windows 和 Linux
  <br>
  <a href="#安装">下载</a>
  ·
  <a href="#快速上手">快速上手</a>
  ·
  <a href="CONTRIBUTING.md">参与开发</a>
  ·
  <a href="README.md">English</a>
</p>

<p align="center">
  <img src="docs/screenshot.png" alt="Runode 窗口：Claude Code 在等回答，选项显示在侧栏的卡片上，Codex 已经干完，下方窗格是它跑的测试" width="900">
</p>

## 简介

同时开几个 Claude Code、Codex，最累的是来回切终端，看哪个干完了、哪个在等你回答。Runode 不用配置任何 hook，自己就能认出每个终端里跑的是哪个 agent、处在什么状态，需要你的时候提醒你。agent 也能反过来操作旁边的终端，自己跑测试、读输出。别的机器上的项目经 SSH 打开，终端、文件树和 Git 面板直接在那台机器上干活。出门在外，可以在手机上接着看。

Runode 用 [Ghostty](https://ghostty.org) 的 libghostty-vt 做终端仿真，用 [GPUI](https://www.gpui.rs) 绘制界面，全程 GPU 渲染。

## 特性

- **认得出 agent**：认出 Claude Code、Codex、Gemini CLI、Cursor、OpenCode、Amp 等二十多种 agent，在标签和侧栏上标出它在工作、在等你，还是干完了你还没看。agent 问带编号选项的问题时，在侧栏的「需要你」或看板卡片上直接点选项回答，不用切到那个终端。
- **提醒与跳转**：你没在看时发通知、出提示音；`⌘⇧A` 列出所有窗口里的 agent，`⌘⌥A` 直接跳到下一个需要你的。程序用 OSC 9、OSC 777 发的通知也转成系统通知。
- **从标签菜单起 agent**：新建标签的菜单列出工作区所在机器上装着的 agent，本机和 SSH 主机都行，点一下就在新标签里起它，`⌃⌘1` 到 `⌃⌘9` 按序号开。Windows 上还能挑 PowerShell、命令提示符或 Git Bash。
- **可编程**：自带 `runode` 命令行，能列出、读取、操作每个终端。agent 能用它在旁边的窗格跑命令、等结果、读输出，或者指挥另一个 agent。
  <br><img src="docs/agents.gif" alt="Claude Code 提问，在侧栏卡片上点选项回答；Codex 用 runode 在下方开窗格跑 cargo test 并总结结果" width="900">
- **项目和工作树**：侧栏先按机器、再按仓库把工作区归组，同一个仓库的各个工作树归在一个项目下。在项目组头上从新分支建工作树，关工作区时能连工作树一起删掉。
- **会话常驻**：打开 `terminal-host` 后，会话由独立的宿主进程持有，退出、重开、升级 app 都不断。不得不重开的窗格会接着 Claude Code 上次的对话。
- **SSH 远端主机**：新建工作区时选一台主机，Runode 调系统的 OpenSSH 连过去，需要时自动装好 runode，断线后自动接回。终端、文件树、Git 面板和预览都直接读写那台机器，macOS、Linux、Windows 都行。粘贴的截图和拖进来的文件先传到那台主机，点开 localhost 网址自动把端口转到本机。
- **配对另一台电脑**：和别的电脑上的 Runode 配对后，它的终端、文件、Git、端口转发和远程桌面都能像 SSH 主机一样用。
- **手机远程**：iOS 和 Android app 和电脑配对，连接用 TLS 1.3 加密。在同一个网络里直连；配对时网络选 0.0.0.0 后，不在同一个网络也能经 [iroh](https://iroh.computer) 按公钥连过来，能打洞就直连，打不通走中继。在手机上能看终端、回复 agent、新开 agent、把照片和视频发给它、跑命令、提交 git。
  <br><img src="docs/mobile.gif" alt="iOS app：首页显示 Claude Code 的提问，打开终端在手机上选一个选项，Claude 接着改完" width="300">
- **远程桌面**：在手机上，或在另一台电脑的 Runode 里经 SSH、配对，看到并操控整个屏幕。Mac、Windows 和 Linux 的电脑都能看，用硬件编码，延迟低。能切换显示器，电脑锁屏时用存着的密码解锁。
  <br><img src="docs/remote-desktop.gif" alt="iOS app 横屏显示 Mac 的屏幕：点按切到 Claude Code 的标签、打开看板，再回到终端" width="900">
- **Docker 和 Kubernetes**：一整页看容器、镜像、卷、Pod 和服务，启停、看日志、进去开终端，本机和 SSH 主机都行。Mac 和有 WSL 2 的 Windows 上没装 Docker 也能用：Runode 自带引擎，一键启用，有人用才启动，闲着就停下、不占内存。里面的容器不用发布端口，用 `web.runode.local` 这样的域名就能打开，http 和 https 都行。命令行是 `runode engine`。
- **手机模拟器**：本机或 SSH 主机上的 iOS、Android、鸿蒙模拟器直接开在终端旁边，在里面点按、打字、旋转。agent 用 `runode simulator` 操作它：开机、装 app、点按、读屏幕上的界面元素、截图。
- **语音输入**：在电脑和手机上都能说话输入到终端。默认用本地模型离线识别，也可以交给云端识别、用大模型润色。
- **看板**：给 agent 派活的看板。任务能排队、设时限，agent 报了结局就自动标完成。定时按设的时间或 cron 起 agent，也可以先跑一条检查命令、查到东西才开工；内置的模板能巡检 CI、评审新 PR、处理新 issue，开完 PR 等检查都过了才收尾。任务的 PR 合并后自动标完成。agent 也能用 `runode todo`、`runode schedule` 操作它。
  <br><img src="docs/kanban.gif" alt="看板：在对话框里新建任务并马上开始，挪到进行中，再到需要你、卡片上显示 agent 的选项，最后任务都完成" width="900">
- **浮动分屏**：分屏能浮到别的分屏上面、再停靠回去，能挪到别的标签或工作区，终端和远程桌面还能拖出去变成单独的窗口。
- **项目命令**：`⌘⇧R` 列出项目的 Makefile 目标、package.json scripts 和你自己加的命令，在旁边的分屏里跑，每个项目能给它们绑各自的快捷键。
- **项目面板**：文件树、带语法高亮且能编辑保存的文件预览，加上 Git 面板，能按块暂存、提交、切分支、推拉。提交说明可以让大模型写，diff 的一块改动点一下就交给当前终端里的 agent，GitHub Actions 页能看仓库的工作流运行。
  <br><img src="docs/panels.gif" alt="文件树、排好版的 Markdown 和高亮的 Rust 预览，以及 Git 面板暂存一块改动并提交" width="900">
- **状态栏**：agent 干活时不让电脑睡眠，显示内存占用和在监听的端口，能把 SSH 主机上的端口转到本机。
- **兼容 Ghostty**：直接读你现有的 Ghostty 配置和主题。支持 Kitty 图形协议，`kitten icat` 这类程序输出的图片在电脑和手机上都能看到。
- **原生**：Rust 写成，不是 Electron。界面有简体中文、繁体中文和英文，支持自动更新。

## 安装

macOS 上在终端里运行：

```sh
curl -fsSL https://raw.githubusercontent.com/runode-dev/runode/main/scripts/install.sh | sh
```

它会把 Runode.app 装进「应用程序」，并把 `runode` 命令行链接到 PATH 上能写的 bin 目录（`~/.local/bin`、`~/bin`、`/opt/homebrew/bin`、`/usr/local/bin` 里第一个，都不行就用 `~/.local/bin`）。也可以到[最新发布页](https://github.com/runode-dev/runode/releases/latest)手动下载对应芯片的 dmg。打开后把 Runode 拖进「应用程序」。安装包用 Developer ID 签名并经过 Apple 公证，之后会自动更新。

Windows（x86_64）到[最新发布页](https://github.com/runode-dev/runode/releases/latest)下载 `Runode-<版本>-windows-x86_64-setup.exe`，装到当前用户的目录，不需要管理员权限，会把命令行 `rn` 加进 PATH，之后同样自动更新。安装包用自签名证书签名，首次运行 SmartScreen 会警告。

Linux（x86_64 和 aarch64）上在图形界面的终端里跑同一个安装脚本，装的是 AppImage 格式的桌面 app，会加进应用菜单，之后自动更新；需要系统有 FUSE（`fuse3`）。想交给包管理器管理的，可以到[最新发布页](https://github.com/runode-dev/runode/releases/latest)下载 `.deb` 或 `.rpm`，它们不会自动更新，新版本要同样下载安装。在没有桌面的服务器上，安装脚本只装命令行和终端宿主。

历次版本见 [Releases](https://github.com/runode-dev/runode/releases)。iOS 和 Android app 都还没上架，需要[从源码构建](CONTRIBUTING.md)。

## 快速上手

装上 runode 的 skill，把用法教给你的 agent（Claude Code、Codex 等都能用），之后 app 会让它跟上新版：

```sh
runode skill install
```

也可以用 skills CLI 装：`npx skills add runode-dev/runode --skill runode -g`。

之后 agent 会在需要时自己操作旁边的终端。你也可以亲手用：

```sh
runode list                                    # 列出所有终端和里面的 agent
runode send right 'cargo test' --enter --wait  # 在右边的窗格跑测试，等它结束
runode read right --command                    # 读回这条命令的输出
runode remote pair                             # 显示二维码，和手机配对
```

完整用法见 `runode help`，Windows 上命令是 `rn`。配置文件在 `~/.runode/config.conf`。`runode completions bash|fish|zsh` 打印 `runode` 和 `rn` 的 Tab 补全脚本，装到哪见 `runode help completions`。

## 常见问题

**和 Ghostty 是什么关系？**
Runode 不是 Ghostty 的分支。它把 libghostty-vt 当作终端仿真的库来用，界面、分屏、agent 识别都是自己做的。

**支持哪些 agent？**
任何在终端里跑的 agent 都能用。其中二十多种能认出状态，包括 Claude Code、Codex、Gemini CLI、Cursor、OpenCode、Amp、GitHub Copilot、Kimi、Qwen Code 等。识别规则可以自己加。

**支持哪些平台？**
桌面 app 支持 macOS（Apple 芯片和 Intel）、Windows（x86_64）和 Linux（x86_64 和 aarch64，有 AppImage、deb 和 rpm），另有 iOS 和 Android app 做远程访问。没有桌面的 Linux 服务器上装命令行和终端宿主，可以用手机连上来，也可以在另一台电脑的 Runode 里当 SSH 主机打开。SSH 主机可以是 macOS、Linux 或 Windows，ARM64 也行。

## 参与开发

欢迎提 issue 和 PR。构建方法见 [CONTRIBUTING.md](CONTRIBUTING.md)，代码结构和约定见 [AGENTS.md](AGENTS.md)。

## 许可

[Apache-2.0](LICENSE)
