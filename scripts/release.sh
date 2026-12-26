#!/bin/bash
# 发版：写好中英双语的更新说明，改版本号、提交、打标签、推上去，之后由 release.yml 构建和发布。
# main 的 CI 没过时不发，还在跑就先等它跑完。
#
# 更新说明存成 docs/releases/vX.Y.Z.md，和版本号一起提交；release.yml 发 Release 时拿它当说明，
# 没有这个文件时（比如在 Actions 页面手动发版）退回 GitHub 自动生成的说明。
#
# 草稿按上个标签以来的 feat、fix、perf 提交生成：本机有 claude 命令时让它照上一版的说明归纳成中英
# 两段，没有时（或它失败时）中文列出提交标题、英文留 TODO。草稿在编辑器（$EDITOR，默认 vi）里打开，
# 改好保存退出；里面还有 TODO 时不往下走。
#
# 带 --beta 时发成 beta：说明第一行写上 `<!-- prerelease -->`，release.yml 见到它就发成预发布、不标
# latest，自动更新拿不到；测好了转正，连标题里的 Beta 一起去掉：
# `gh release edit vX.Y.Z --prerelease=false --latest --title "Runode X.Y.Z"`。
#
# 带 --yes 时不开编辑器、不问确认，直接发已经写好的 docs/releases/vX.Y.Z.md，没写好时不发；给 agent
# 这类没有终端可交互的用。问发不发时答了不发，草稿挪成 vX.Y.Z.draft.md，--yes 不会把它发出去，不带
# --yes 再运行时接着改它。
#
# 上个标签以来 apps/ios、protocol、types、remote 有改动时，推完标签顺手触发 TestFlight 工作流。
#
# 用法：release.sh [--beta] [--yes] [版本号]，版本号是 x.y.z，不给时补丁号加一。
set -euo pipefail

cd "$(dirname "$0")/.."

die() { echo "$*" >&2; exit 1; }

beta=
yes=
while [[ "${1:-}" == --* ]]; do
  case "$1" in
    --beta) beta=1 ;;
    --yes) yes=1 ;;
    *) die "不认识的选项 $1" ;;
  esac
  shift
done

current=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
if [[ -n "${1:-}" ]]; then
  version=${1#v}
else
  IFS=. read -r major minor patch <<<"$current"
  version="$major.$minor.$((patch + 1))"
fi
tag="v$version"
notes="docs/releases/$tag.md"
declined="docs/releases/$tag.draft.md"

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "版本号 $version 不是 x.y.z"
# 新版本要比现在的大，app 才会更新过去。
[[ "$current" != "$version" && "$(printf '%s\n%s\n' "$current" "$version" | sort -V | tail -1)" == "$version" ]] \
  || die "版本号 $version 不比现在的 $current 大"
[[ "$(git branch --show-current)" == main ]] || die "要在 main 上发版"
# 上次没发完留下的草稿不算改动。
[[ -z "$(git status --porcelain -- ":(exclude)$notes" ":(exclude)$declined")" ]] || die "工作区有没提交的改动"
git fetch -q --tags origin main
[[ "$(git rev-parse HEAD)" == "$(git rev-parse origin/main)" ]] || die "本地 main 和 origin/main 不一致，先同步"
! git rev-parse -q --verify "refs/tags/$tag" >/dev/null || die "标签 $tag 已经有了"
command -v gh >/dev/null || die "要装 gh：发版前要查 main 的 CI 和有没有发版在跑"
# CI 没过时不发：标签一推上去就收不回来，等发版工作流里的 CI 挂了才知道就晚了。管着 HEAD 的 CI 是哪一次：
# 只改 ci.yml 的 paths-ignore 里的文件（文档、iOS 端这类）的提交和发版提交不跑 CI，从 HEAD 往回到最近一个
# 要跑 CI 的提交 `need` 为止，这段里最新建出的那次运行就是；一次推几个提交时运行只建在推上去的那个上，
# 所以不能只找 `need` 自己的。刚推上去时运行还没建出来，等它出现；一直不出现（GitHub 漏了推送事件）时手动
# 触发一次。都等到了再等它跑完，所以推完提交直接运行这个脚本就行。
ignored=()
while read -r pattern; do
  ignored+=(":(exclude,glob)$pattern")
done < <(sed -n '/^  push:/,/^  [a-z_]*:$/s/^      - "\(.*\)"$/\1/p' .github/workflows/ci.yml)
[[ ${#ignored[@]} -gt 0 ]] || die "没从 ci.yml 读出 paths-ignore"
release_subject='^chore: 发布 v'
need=$(git log -1 --format=%H --invert-grep --grep="$release_subject" HEAD -- . "${ignored[@]}")
[[ -n "$need" ]] || die "找不到要跑 CI 的提交"
shas=$(git rev-list --invert-grep --grep="$release_subject" "$need^..HEAD" | sed 's/.*/"&"/' | paste -sd, -)
echo "等管着 HEAD 的 CI（${need:0:8} 起）建出运行……" >&2
run=
dispatched=
for ((waited = 0; waited <= 900; waited += 15)); do
  run=$(gh run list --workflow ci.yml --branch main --limit 50 --json databaseId,headSha \
    --jq "first(.[] | select(.headSha | IN($shas))) | .databaseId") || die "没能用 gh 查 main 的 CI"
  [[ -z "$run" ]] || break
  if [[ -z "$dispatched" && $waited -ge 300 ]]; then
    echo "五分钟了还没有运行，手动触发 main 的 CI" >&2
    gh workflow run ci.yml --ref main >/dev/null || die "手动触发 CI 失败：gh workflow run ci.yml --ref main"
    dispatched=1
  fi
  sleep 15
done
[[ -n "$run" ]] || die "等了十五分钟 main 的 CI 还没建出运行，看一下 GitHub Actions 的状态再发"
echo "等 main 的 CI 跑完（gh run view ${run}）……" >&2
gh run watch "$run" --exit-status >/dev/null 2>&1 || die "管着 HEAD 的 CI 没过（gh run view ${run}），修好再发"
# 发版工作流的并发组 `release` 里新来的会顶掉排着队的那次，推了标签却没有 Release，所以有发版在跑或排队时不推。
busy=$(gh run list --workflow release.yml --limit 20 --json status --jq '[.[] | select(.status != "completed")] | length') \
  || die "没能用 gh 查发版有没有在跑"
[[ "$busy" == 0 ]] || die "有 $busy 次发版在跑或排队，等它发完再发"

# 上个标签以来某一类提交的标题，去掉前缀，一行一条。
commits() {
  local range=HEAD last
  last=$(git describe --tags --match 'v[0-9]*' --abbrev=0 2>/dev/null) && range="$last..HEAD"
  git log --no-merges --format=%s "$range" | sed -n "s/^$1\(([^)]*)\)\{0,1\}!\{0,1\}: */- /p"
}

if [[ -z "$yes" && ! -f "$notes" && -f "$declined" ]]; then
  mv "$declined" "$notes"
fi
if [[ ! -f "$notes" ]]; then
  [[ -z "$yes" ]] || die "--yes 只发写好的更新说明，先写好 $notes"
  # 上一版的说明给 claude 当格式的样子，要在新文件建出来之前找。
  previous=$(ls docs/releases/v*.md 2>/dev/null | sort -V | tail -1)
  mkdir -p docs/releases
  zh=$(
    for group in "feat:新功能" "fix:修复" "perf:性能"; do
      lines=$(commits "${group%%:*}")
      if [[ -n "$lines" ]]; then printf '### %s\n\n%s\n\n' "${group#*:}" "$lines"; fi
    done
  )
  en="TODO：把上面的中文归纳好、译成英文，标题用 ### Features、### Fixes、### Performance。"
  draft=$(printf '## 中文\n\n%s\n\n## English\n\n%s\n' "${zh:-TODO：写这一版的改动。}" "$en")
  if command -v claude >/dev/null && [[ -n "$zh" ]]; then
    echo "让 claude 归纳更新说明……" >&2
    draft=$(
      {
        if [[ -n "$previous" ]]; then printf 'Previous release notes:\n\n%s\n\n' "$(cat "$previous")"; fi
        printf 'Commits since the previous release:\n\n%s\n' "$zh"
      } | claude -p --no-session-persistence \
        "Write the release notes for the next version of Runode (a terminal app for AI coding agents) from the commits on stdin. Follow the previous notes' format and level of detail: a '## 中文' section with '### 新功能', '### 修复', '### 性能' (only the groups that have entries), then a '## English' section with the same bullets in English under '### Features', '### Fixes', '### Performance'. Merge related commits into one bullet, say what users notice rather than how it was done, give big features a short bold name, leave out changes users cannot notice (tests, refactors, CI), write each bullet as one line with no nested lists, and keep each group short enough to skim by merging minor entries. Output only the Markdown."
    ) || {
      echo "claude 归纳失败，草稿只列提交标题" >&2
      draft=$(printf '## 中文\n\n%s\n\n## English\n\n%s\n' "$zh" "$en")
    }
  fi
  printf '%s\n' "$draft" >"$notes"
fi

[[ -n "$yes" ]] || ${EDITOR:-vi} "$notes"
! grep -q TODO "$notes" || die "$notes 里还有 TODO，改好后重新运行（草稿留着）"
grep -q '^## 中文' "$notes" && grep -q '^## English' "$notes" || die "$notes 要有「## 中文」和「## English」两段"
# 标记跟着这次的 --beta 走：草稿可能是上次按另一种发法留下的。
marker='<!-- prerelease -->'
body=$(grep -vxF "$marker" "$notes")
if [[ -n "$beta" ]]; then printf '%s\n%s\n' "$marker" "$body"; else printf '%s\n' "$body"; fi >"$notes"

cat "$notes"
if [[ -z "$yes" ]]; then
  read -rp "发布 ${tag}${beta:+ beta}？[y/N] " answer
  if [[ "$answer" != [yY] ]]; then
    mv "$notes" "$declined"
    die "没发，草稿挪到 ${declined}，再运行（不带 --yes）时接着改"
  fi
fi

# 这一版要发了，答过不发的草稿没用了；留着会让下一版检查工作区时以为有改动。
rm -f "$declined"
base=$(git rev-parse HEAD)
# 改了版本号以后哪一步失败（Cargo.lock 更新不了、提交时钩子或签名失败、打不了标签、推不上），都撤掉这次的
# 标签和提交、改回版本号，修好后直接重跑；更新说明留着当草稿。只在 HEAD 还是发版前的提交、或者它的上一个
# 是时撤，撤的也只有这里改过的文件。
rollback() {
  # 撤到一半再按 Ctrl-C 不重入：打断 git reset 会留下 index.lock，重入的那次就撤不成了。
  trap '' INT TERM
  git tag -d "$tag" >/dev/null 2>&1 || true
  rm -f Cargo.toml.bak
  if [[ "$(git rev-parse HEAD)" != "$base" && "$(git rev-parse -q --verify HEAD^)" != "$base" ]]; then
    die "$1，已删掉标签 ${tag}；HEAD 不是刚才的发版提交，没有撤提交，自己看一下 git log"
  fi
  # 提交没做成时 HEAD 还是 base，这一步只是把暂存的改动退出暂存区。
  git reset -q "$base" && git checkout -- Cargo.toml Cargo.lock \
    || die "$1，改回版本号也失败了，自己看一下 git status"
  die "$1，已撤回这次的标签、发版提交和版本号，草稿留在 ${notes}；修好后重新运行"
}
# 按 Ctrl-C 也一样撤（比如提交时等签名的口令）。推送前取消：推到一半被打断时远端可能已经收下，再撤就和远端对不上了。
trap 'rollback "被中断"' INT TERM
sed -i.bak '/^\[workspace.package\]/,/^\[/s/^version = ".*"/version = "'"$version"'"/' Cargo.toml \
  || rollback "改版本号失败"
rm Cargo.toml.bak
# 只更新 Cargo.lock 里 workspace 自己的包的版本，不动依赖。
cargo update --workspace || rollback "更新 Cargo.lock 失败"
git add Cargo.toml Cargo.lock "$notes" || rollback "暂存发版的改动失败"
# 手机端要不要跟着传 TestFlight：看上个标签以来手机端和它用到的 crate 动过没有，要在打标签前取。
prev=$(git describe --tags --match 'v[0-9]*' --abbrev=0 2>/dev/null || true)
phone_changed=
[[ -n "$prev" && -n "$(git diff --name-only "$prev" HEAD -- apps/ios crates/protocol crates/types crates/remote)" ]] && phone_changed=1
git commit -m "chore: 发布 $tag${beta:+ beta}" || rollback "提交失败"
git tag "$tag" || rollback "打标签失败"
trap - INT TERM
git push --atomic origin main "$tag" || rollback "推送失败"
echo "已推送 ${tag}，release.yml 接着构建和发布：gh run watch" >&2
# TestFlight 工作流不随标签触发；beta 版也传，TestFlight 本来就是测试通道。失败不回滚发版，提示手动跑。
if [[ -n "$phone_changed" ]]; then
  if gh workflow run testflight.yml >/dev/null; then
    echo "手机端有改动，已触发 testflight.yml：gh run list --workflow testflight.yml" >&2
  else
    echo "手机端有改动，但触发 testflight.yml 失败，手动跑：gh workflow run testflight.yml" >&2
  fi
fi
