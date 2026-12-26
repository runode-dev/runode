#!/usr/bin/env bash
# 做 runode 自带引擎的虚拟机镜像：先把里面的头一个进程（runode-vm-guest）编成静态的 Linux 程序，再在一个用完就删的
# Alpine 容器里装好软件包，打成 target/vm-image/runode-vm-<版本>-<架构>.tar.xz，里面是内核、initramfs、只读的
# 根文件系统，以及装了哪些软件包的清单。版本在旁边的 VERSION 里，内容一变就加一。
#
# 用法：crates/linux-vm/image/build.sh [aarch64|x86_64 ...]
# 默认做这台电脑的架构。要能用的 docker，哪台主机、什么架构的都行：软件包是按目标架构装的，不在里面跑。
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
version="$(cat "$here/VERSION")"
if (($# == 0)); then
  case "$(uname -m)" in
    arm64 | aarch64) set -- aarch64 ;;
    *) set -- x86_64 ;;
  esac
fi

cd "$repo"
# PATH 上另有 Homebrew 之类装的 cargo 时，也用 rust-toolchain.toml 定的那个工具链。
rustup target add "${@/%/-unknown-linux-musl}"
PATH="$(dirname "$(rustup which cargo)"):$PATH"
export PATH
# 静态的 musl 程序不用系统的链接器，在哪个系统上都用 Rust 自带的。
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld

out="${CARGO_TARGET_DIR:-$repo/target}/vm-image"
mkdir -p "$out"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
cp "$here/assemble.sh" "$here/packages" "$stage/"

for arch in "$@"; do
  cargo build --release -p runode-vm-guest --target "$arch-unknown-linux-musl"
  cp "${CARGO_TARGET_DIR:-target}/$arch-unknown-linux-musl/release/runode-vm-guest" "$stage/guest"
  archive="$out/runode-vm-$version-$arch.tar.xz"
  # 连的可能是别的主机上的 docker，文件都经标准输入输出走，不用挂载。
  COPYFILE_DISABLE=1 tar -C "$stage" -cf - assemble.sh packages guest |
    docker run --rm -i alpine:3.25 sh -c 'mkdir /in && tar -C /in -xf - && exec sh /in/assemble.sh "$1"' sh "$arch" >"$archive.part"
  mv "$archive.part" "$archive"
  echo "已生成 ${archive}（$(du -h "$archive" | cut -f1)），SHA-256 $(shasum -a 256 "$archive" | cut -d' ' -f1)"
done
