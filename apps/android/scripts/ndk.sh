# 编原生库的脚本用 source 引进来的一段：定出用哪个 NDK，导出成 ANDROID_NDK_HOME，找不到就报错退出。没指定时取
# $ANDROID_HOME/ndk/ 下版本最新的那个。

if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
  if [[ -z "$sdk" ]]; then
    echo "找不到 Android SDK，设 ANDROID_HOME，或者用 ANDROID_NDK_HOME 直接指定 NDK" >&2
    exit 1
  fi
  if [[ -d "$sdk/ndk" ]]; then
    ANDROID_NDK_HOME="$(find "$sdk/ndk" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n 1)"
  fi
fi
if [[ -z "${ANDROID_NDK_HOME:-}" || ! -d "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" ]]; then
  echo "找不到 Android NDK${ANDROID_NDK_HOME:+（${ANDROID_NDK_HOME}）}，在 SDK Manager 里装上 NDK，或者用 ANDROID_NDK_HOME 指定" >&2
  exit 1
fi
export ANDROID_NDK_HOME
