#!/usr/bin/env bash
# 把 build.sh 做好的两种架构的虚拟机镜像和 WSL 的根文件系统推到 app 下载它们的仓库。存进去的就是那个 tar.xz，不是能
# docker run 的镜像：app 按它的 SHA-256 取。推完核对不登录也取得到。
#
# 用法：VM_VERSION=<版本> crates/linux-vm/image/push.sh [仓库 ...]
# 默认推到 ghcr.io 和 docker.io。要有 oras，两边都先用 `oras login` 或 `docker login` 登录过。ghcr.io 上头一次推的是私有的，
# 要到网页上改成公开。
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
version="${VM_VERSION:?要推的版本}"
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
  # 标签、文件和架构。
  while read -r tag image arch; do
    oras push --no-tty --artifact-type "$type" --artifact-platform "linux/$arch" "${about[@]}" \
      "$repo:$tag" "$image:application/x-xz" </dev/null
  done <<END
$version-aarch64 runode-vm-$version-aarch64.tar.xz arm64
$version-x86_64 runode-vm-$version-x86_64.tar.xz amd64
$version-wsl-x86_64 runode-wsl-$version-x86_64.tar.xz amd64
END
  oras manifest index create --artifact-type "$type" "${about[@]}" "$repo:$version" "$version-aarch64" "$version-x86_64"
  for image in runode-*-"$version"-*.tar.xz; do
    digest="sha256:$(shasum -a 256 "$image" | cut -d' ' -f1)"
    oras blob fetch --descriptor --registry-config <(echo '{}') "$repo@$digest" >/dev/null ||
      { echo "不登录取不到 $repo 里的 $image" >&2 && exit 1; }
  done
  echo "已推送 $repo:$version"
done
