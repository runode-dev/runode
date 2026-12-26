#!/usr/bin/env bash
# 把 build.sh 做好的两种架构的镜像推到 app 下载它们的仓库。存进去的就是那个 tar.xz，不是能 docker run 的镜像：app 按
# 它的 SHA-256 取。推完核对不登录也取得到。
#
# 用法：crates/linux-vm/image/push.sh [仓库 ...]
# 默认推到 ghcr.io 和 docker.io。要有 oras，两边都先用 `oras login` 或 `docker login` 登录过。ghcr.io 上头一次推的是私有的，
# 要到网页上改成公开。
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
version="$(cat "$here/VERSION")"
(($#)) || set -- ghcr.io/runode-dev/engine docker.io/runode/engine

# 要在镜像所在的目录里推：写了路径的，仓库里记的文件名也带着路径。
cd "${CARGO_TARGET_DIR:-$here/../../../target}/vm-image"
type=application/vnd.runode.engine
about=(
  --annotation "org.opencontainers.image.title=Runode engine"
  --annotation "org.opencontainers.image.description=The Linux that Runode's own Docker engine runs in. Not a container image: Runode downloads it when you turn the engine on."
  --annotation "org.opencontainers.image.version=$version"
  --annotation "org.opencontainers.image.source=https://github.com/runode-dev/runode"
  --annotation "org.opencontainers.image.documentation=https://github.com/runode-dev/runode/releases/tag/vm-$version"
)
for repo in "$@"; do
  for arch in aarch64/arm64 x86_64/amd64; do
    image="runode-vm-$version-${arch%/*}.tar.xz"
    oras push --no-tty --artifact-type "$type" --artifact-platform "linux/${arch#*/}" "${about[@]}" \
      "$repo:$version-${arch%/*}" "$image:application/x-xz"
  done
  oras manifest index create --artifact-type "$type" "${about[@]}" "$repo:$version" "$version-aarch64" "$version-x86_64"
  for arch in aarch64 x86_64; do
    digest="sha256:$(shasum -a 256 "runode-vm-$version-$arch.tar.xz" | cut -d' ' -f1)"
    oras blob fetch --descriptor --registry-config <(echo '{}') "$repo@$digest" >/dev/null ||
      { echo "不登录取不到 $repo 里的 $arch 那份" >&2 && exit 1; }
  done
  echo "已推送 $repo:$version"
done
