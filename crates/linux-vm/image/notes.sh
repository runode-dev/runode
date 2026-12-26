#!/usr/bin/env bash
# 把做好的镜像里装了哪些软件包写成 Release 的说明（Markdown，写到标准输出）：版本、许可和源码在哪。里面有 GPL 的
# 程序，发布时要告诉别人源码在哪。
#
# 用法：crates/linux-vm/image/notes.sh <镜像.tar.xz>...
set -euo pipefail

alpine=3.25
aports="https://git.alpinelinux.org/aports"
cat <<MARKDOWN
The Linux images of Runode's own Docker engine: \`runode-vm\` for macOS, \`runode-wsl\` for Windows. Runode downloads the
one it needs when you turn the engine on.

\`runode-vm-guest\`, the program that runs the engine, is built from this repository. Everything else is unmodified
packages from Alpine Linux $alpine. Their build recipes and patches are in
[aports]($aports/log/?h=$alpine-stable), and the original sources at
<https://distfiles.alpinelinux.org/distfiles/v$alpine/>.
MARKDOWN
for image in "$@"; do
  printf '\n### %s\n\n| Source package | Version | License |\n| --- | --- | --- |\n' "$(basename "$image")"
  # 一行是「名字-版本 架构 {源码包} (许可) [installed]」，同一个源码包拆出来的几个包合成一行。
  tar -xJOf "$image" packages.txt |
    sed -E 's/^[^ ]+-([^- ]+-r[0-9]+) [^ ]+ \{([^}]+)\} \((.*)\) \[installed\]$/| \2 | \1 | \3 |/' | sort -u
done
