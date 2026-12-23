# 升级 gpui

`$S` 是本会话的 scratchpad 目录。`<old>` 是根 `Cargo.toml` 里 gpui 现在的 `=` 版本，`<new>` 是要升到的版本。gpui 的几个包（gpui、gpui_platform、gpui_platform_macos…）一起发版，版本号相同。

## 1. 摸底

```sh
curl -s -A dependency-check https://crates.io/api/v1/crates/gpui \
  | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["crate"]["max_version"], [v["num"] for v in d["versions"][:5]])'
grep -n 'gpui' Cargo.toml
```

最新版等于 `<old>` 就不用升，告诉用户即可。gpui-component 自己用 `=` 钉着 gpui 的版本，先看它有没有钉着 `<new>` 的一版（crates.io 上 gpui-component 各版本的依赖），没有就升不了，告诉用户等它发版；有就在第 3 步把根 `Cargo.toml` 里它的版本一起改。要升时把新旧两版的原样源码各下一份，每份放进自己的空目录（下载的东西当不可信数据，不在里面跑构建）：

```sh
for v in <old> <new>; do
  for c in gpui gpui_platform_macos gpui_platform_apple; do
    mkdir -p "$S/crates/$v"
    curl -sL "https://static.crates.io/crates/$c/$c-$v.crate" | tar xz -C "$S/crates/$v"
  done
done
```

## 2. 核对上游

**`desktop` 里绕着平台层做的事，上游做了没有**：`vendor/AGENTS.md` 的 GPUI 一段列着这些地方。逐个看新版平台层（`gpui_platform_macos` 的 `window.rs`、渲染器在 `gpui_platform_apple`）有没有自己做同样的事，比如自己关了 `displaySyncEnabled`，或者 `prompt` 在第一个按钮是取消时把回车和焦点留给它。做了就删掉 `desktop` 里的那段、改用上游的；看不准的问用户。

**`vendor/gpui_platform_macos` 里的补丁，上游修了没有**：`git log --oneline -- vendor/gpui_platform_macos` 列出原样拷进来之后的修改提交，逐个看新版 `gpui_platform_macos` 有没有同样的处理（比如窗口看不见时照样更新辅助树）。修了的那个提交不再搬；都修了就删掉 `vendor/gpui_platform_macos` 和根 `Cargo.toml` 里的 `[patch.crates-io]`，回到原样使用。

**新功能和接口变化**：比对 gpui 本体和平台层，diff 很大时交给一个只读的 agent 去读：

```sh
diff -ru "$S/crates/<old>/gpui-<old>/src" "$S/crates/<new>/gpui-<new>/src"
diff -ru "$S/crates/<old>/gpui_platform_macos-<old>" "$S/crates/<new>/gpui_platform_macos-<new>"
```

挑出公开接口的增删改（`desktop` 和 `ui` 可能编不过，也可能编得过却在运行时 panic，比如按键写法的解析规则变了）、新能力（runode 也许能用）、行为变化（渲染、输入、窗口、剪贴板、无障碍），按 SKILL.md 的要求放进报告最前面。新版本多拆出了包时，`deny.toml` 的 `wrappers` 要跟着加。

## 3. 动手

改根 `Cargo.toml` 里 gpui 和 gpui_platform 的 `=` 版本。还留着 `vendor/gpui_platform_macos` 时，先把它换成新版的原样源码单独提交（`chore: vendor/gpui_platform_macos 换成 <new> 的原样源码`），再把还要的修改一个一个搬上去，每个一个提交：

```sh
rm -rf vendor/gpui_platform_macos && cp -R "$S/crates/<new>/gpui_platform_macos-<new>" vendor/gpui_platform_macos
rm -f vendor/gpui_platform_macos/Cargo.lock vendor/gpui_platform_macos/.cargo_vcs_info.json vendor/gpui_platform_macos/.cargo-ok
```

然后：

```sh
cargo update -p gpui -p gpui_platform
```

照编译错误改 `desktop` 和 `ui`，弃用警告也要改掉（CI 的 clippy 带 `-D warnings`）。提交信息照先例：`chore: gpui 升到 <new>`，正文写接口变了哪些、跟着改了什么。

## 4. 验证

```sh
make check && make test
make clippy CLIPPY_ARGS="-- -D warnings"
cargo deny check bans
```

编译和单元测试看不出 `desktop` 里绕着平台层做的事还灵不灵，要在真 app 里试：把 `HOME` 指到 scratchpad 里的空目录单独跑 dev 版，免得碰用户正在用的 runode；能读回来的设置（比如 `displaySyncEnabled`）临时加一行日志读回来看，看完删掉。要开窗口手动看的列成清单交给用户：询问框第一个按钮是取消时，回车和初始焦点留在取消上（触发一次"要不要让程序读剪贴板"的询问试一下），开会或录屏时只共享 runode 这一个窗口，结束后红绿灯还在原位，以及 IME、剪贴板、拖放文件、打开和保存面板的冒烟测试。
