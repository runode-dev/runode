#!/usr/bin/env bash
# 照 PUBLISHED 的写法列出做好的镜像，一行一份：文件名、字节数、SHA-256，和外面说话的写法是第几版（`wire::VERSION`）。
#
# 用法：crates/linux-vm/image/list.sh <镜像.tar.xz>...
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
wire="$(sed -n 's/^pub const VERSION: u32 = \([0-9]*\);$/\1/p' "$here/../src/wire.rs")"
for image in "$@"; do
  echo "$(basename "$image") $(($(wc -c <"$image"))) $(shasum -a 256 "$image" | cut -d' ' -f1) $wire"
done
