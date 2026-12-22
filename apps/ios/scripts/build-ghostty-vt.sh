#!/usr/bin/env bash
# 从仓库里的 vendor/ghostty 子模块编出 libghostty-vt 的 xcframework，放到 apps/ios/Frameworks/；它的头文件和
# module map 放到 RunodeKit/Sources/GhosttyVt/include/。
#
# 走 ghostty 自己的 -Demit-xcframework=true：它在 macOS 上按各个 Apple 平台分别配置目标、
# 编出静态库再用 xcodebuild 打包，iOS 切片（ios-arm64、ios-arm64-simulator）只在检测到 iOS SDK
# 时才编。不能用平铺的 -Dtarget=<ios> 加 --sysroot：simdutf 的 NEON 内联函数在通用基线上编不过，
# --sysroot 也会漏进 ghostty 构建中途要跑的本机工具。桌面那边 libghostty-vt-sys 的构建脚本走的
# 是同一条路。
#
# 用法：apps/ios/scripts/build-ghostty-vt.sh [--if-missing] [Debug|ReleaseSafe|ReleaseFast|ReleaseSmall]
# 默认 ReleaseFast；带 --if-missing 时库和头文件都在就不编。zig 找不到时用 ZIG 环境变量指定。
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ios_dir="$(cd "$script_dir/.." && pwd)"
out_dir="$ios_dir/Frameworks"
headers_dir="$ios_dir/RunodeKit/Sources/GhosttyVt/include"

if [[ "${1:-}" == --if-missing ]]; then
  if [[ -d "$out_dir/ghostty-vt.xcframework" && -d "$headers_dir" ]]; then
    exit 0
  fi
  shift
fi

optimize="${1:-ReleaseFast}"
case "$optimize" in
  Debug | ReleaseSafe | ReleaseFast | ReleaseSmall) ;;
  *)
    echo "optimize 只能是 Debug、ReleaseSafe、ReleaseFast、ReleaseSmall：$optimize" >&2
    exit 2
    ;;
esac

repo_dir="$(cd "$ios_dir/../.." && pwd)"
ghostty_dir="$repo_dir/vendor/ghostty"
build_dir="$ios_dir/build/ghostty-vt"

zig="${ZIG:-$(command -v zig || true)}"
if [[ -z "$zig" && -x /opt/homebrew/bin/zig ]]; then
  zig=/opt/homebrew/bin/zig
fi
if [[ -z "$zig" ]]; then
  echo "找不到 zig，装上它或者用 ZIG=/path/to/zig 指定" >&2
  exit 1
fi
if [[ ! -f "$ghostty_dir/build.zig" ]]; then
  echo "vendor/ghostty 是空的，先 git submodule update --init vendor/ghostty" >&2
  exit 1
fi

mkdir -p "$build_dir"
# 缓存和安装目录都放在 apps/ios/build 下，不往子模块里写东西。
(
  cd "$ghostty_dir"
  "$zig" build \
    -Demit-lib-vt=true \
    -Demit-xcframework=true \
    -Dapp-runtime=none \
    "-Doptimize=$optimize" \
    -Dcpu=baseline \
    --prefix "$build_dir/install" \
    --cache-dir "$build_dir/zig-cache"
)

xcframework="$build_dir/install/lib/ghostty-vt.xcframework"
for slice in ios-arm64 ios-arm64-simulator; do
  if [[ ! -d "$xcframework/$slice" ]]; then
    echo "xcframework 里没有 ${slice}：ghostty 只在检测到 iOS SDK 时编 iOS 切片，到 Xcode 的设置里装上 iOS 平台" >&2
    exit 1
  fi
done

# Xcode 链静态库的 xcframework 时把各家的 Headers 都拷进同一个 include 目录，iroh 的 module map 在那里的
# 根上、umbrella 管着整个目录，ghostty 的头文件进去就招来一串 incomplete-umbrella 警告。所以 xcframework
# 只装库，头文件和 module map 放进 RunodeKit 里只有头文件的 C target（SwiftPM 要它在包目录里），由它把
# include 目录交给依赖它的 target；各切片的头文件相同，取一份。
mkdir -p "$out_dir"
rm -rf "$out_dir/ghostty-vt.xcframework" "$headers_dir"
cp -R "$xcframework/ios-arm64/Headers" "$headers_dir"
libraries=()
for lib in "$xcframework"/*/*.a; do
  libraries+=(-library "$lib")
done
xcodebuild -create-xcframework "${libraries[@]}" -output "$out_dir/ghostty-vt.xcframework" >/dev/null
echo "已生成 $out_dir/ghostty-vt.xcframework 和 ${headers_dir}（ghostty $(git -C "$ghostty_dir" rev-parse --short HEAD)，${optimize}）"
