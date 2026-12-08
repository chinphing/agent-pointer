#!/usr/bin/env bash
#
# 打发布 tag：源码清单固定基线版本，只有 tag 携带发布号。
#
#   scripts/release-tag.sh --rc               # v0.1.3-rc07（内测）
#   scripts/release-tag.sh                    # v0.1.3（正式）
#   scripts/release-tag.sh --bump patch --rc  # 基线升到 0.1.4，打 v0.1.4-rc01
#   scripts/release-tag.sh --dry-run          # 只打印将要打的 tag
#   scripts/release-tag.sh --rc --win7        # v0.1.3-win7-rc07（win7 / Chrome63 兼容线）
#
# 两条发布线的 tag 形态（`win7` 标记在版本号之后、rc 之前，和产物名里的位置一致）：
#
#   v0.1.3          v0.1.3-rc07        → release.yml（三端正式版）
#   v0.1.3-win7     v0.1.3-win7-rc07   → release-win7-chrome63.yml（兼容线）
#
# 两条线共用 `v` 前缀，所以 `release.yml` 用 `!v*-win7*` 把 win7 tag 排除掉。
# rc 计数、两位零填充、撞号检测完全共用下面的实现——不要为兼容线另写一份脚本。
# 历史 tag 是 `win7-v<base>-rc<N>`，只在计数和撞号检测里兼容，不会再生成。
#
# 基线版本只从仓库根目录的 VERSION 读取（`npm run version:sync` 的唯一来源），
# 脚本里不写死版本号，也不手写各清单。
# 创建的是 annotated tag。脚本不 push —— push 之后 Release workflow 才开始构建。
set -euo pipefail

SCRIPT_NAME="release-tag.sh"

die() { printf '%s: error: %s\n' "$SCRIPT_NAME" "$*" >&2; exit 1; }
warn() { printf '%s: warning: %s\n' "$SCRIPT_NAME" "$*" >&2; }
info() { printf '%s: %s\n' "$SCRIPT_NAME" "$*" >&2; }

usage() {
  cat <<'EOF'
用法: scripts/release-tag.sh [--rc] [--win7] [--bump patch|minor|major] [--dry-run]

  无参数          打正式 tag        v0.1.3
  --rc            打内测 tag        v0.1.3-rc07
  --win7          打 win7 / Chrome63 兼容线的 tag：版本号后加 -win7
                  （与 --rc 合用即 v0.1.3-win7-rc07；兼容线永远按预发布发布）
  --bump <part>   先升基线并提交，再打 tag（part = patch | minor | major）
  --dry-run       只打印将要打的 tag，不做任何改动
  -h, --help      显示本说明

基线版本取自根目录 VERSION，再由 npm run version:sync 铺到各清单。
tag 只在本地创建；确认无误后 git push origin <tag> 触发 Release workflow。
EOF
}

MODE_RC=0
MODE_WIN7=0
DRY_RUN=0
BUMP_PART=""
BLOCKERS=0

while [ $# -gt 0 ]; do
  case "$1" in
    --rc) MODE_RC=1 ;;
    --win7) MODE_WIN7=1 ;;
    --dry-run) DRY_RUN=1 ;;
    --bump)
      [ $# -ge 2 ] || die "--bump 需要 patch|minor|major"
      BUMP_PART="$2"
      shift
      ;;
    --bump=*)
      BUMP_PART="${1#--bump=}"
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      die "未知参数: $1（--help 查看用法）"
      ;;
  esac
  shift
done

if [ -n "$BUMP_PART" ]; then
  case "$BUMP_PART" in
    patch | minor | major) ;;
    *) die "--bump 只接受 patch|minor|major，收到: $BUMP_PART" ;;
  esac
fi

ROOT="$(git rev-parse --show-toplevel 2>/dev/null)" || die "当前目录不在 git 仓库里"
cd "$ROOT"

# dry-run 只预览 tag 名：把会拦住真实运行的检查列出来，但不算失败。
block() {
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '%s: BLOCKED: %s\n' "$SCRIPT_NAME" "$*" >&2
    BLOCKERS=$((BLOCKERS + 1))
  else
    die "$*"
  fi
}

tag_exists() {
  git rev-parse --verify --quiet "refs/tags/$1" >/dev/null 2>&1
}

# VERSION 是唯一版本来源；各清单由 npm run version:sync 派生。
read_base() {
  [ -f VERSION ] || die "缺少根目录 VERSION 文件"
  tr -d '[:space:]' <VERSION
}

base_core() {
  local v="$1"
  v="${v%%-*}"
  printf '%s' "${v%%+*}"
}

check_targets_in_sync() {
  if ! node scripts/sync-version.mjs --check >/dev/null 2>&1; then
    block "版本漂移，先跑 npm run version:sync"
    return 0
  fi
  info "VERSION 与各清单一致：$(read_base)"
}

bump_base() {
  local part="$1" base="$2" major minor patch rest
  major="${base%%.*}"
  rest="${base#*.}"
  minor="${rest%%.*}"
  patch="${rest#*.}"
  case "$part" in
    major)
      major=$((major + 1))
      minor=0
      patch=0
      ;;
    minor)
      minor=$((minor + 1))
      patch=0
      ;;
    patch) patch=$((patch + 1)) ;;
  esac
  printf '%s.%s.%s\n' "$major" "$minor" "$patch"
}

# 只改 VERSION，其余清单交给 version:sync，避免出现第二份版本来源。
apply_version() {
  local new="$1"
  printf '%s\n' "$new" >VERSION
  node scripts/sync-version.mjs >/dev/null || die "version:sync 失败"
  if command -v cargo >/dev/null 2>&1; then
    cargo metadata --no-deps --format-version 1 >/dev/null 2>&1 ||
      warn "cargo metadata 失败，Cargo.lock 可能没跟上新版本"
  else
    warn "未找到 cargo，Cargo.lock 未同步；下次 cargo 构建会自行更新"
  fi
}

check_remote() {
  local branch behind
  if ! git remote get-url origin >/dev/null 2>&1; then
    warn "没有 origin 远端，跳过落后检查"
    return 0
  fi
  info "fetch origin…"
  git fetch --quiet origin || die "git fetch origin 失败，无法确认本地是否落后远端"
  branch="$(git rev-parse --abbrev-ref HEAD)"
  if [ "$branch" = "HEAD" ]; then
    warn "当前是 detached HEAD，跳过落后检查"
    return 0
  fi
  if ! git rev-parse --verify --quiet "refs/remotes/origin/$branch" >/dev/null; then
    warn "origin/$branch 不存在，跳过落后检查"
    return 0
  fi
  behind="$(git rev-list --count "HEAD..origin/$branch")"
  if [ "$behind" -gt 0 ]; then
    die "本地落后 origin/$branch $behind 个提交，先 git pull"
  fi
}

# 输出 "<数值> <tag 名>"，取数值最大的一个。必须按数值排：
# 字符串序里 rc10 会排到 rc9 前面。
# 参数是若干「rc 号之前的部分」（`v0.1.3-rc` / `v0.1.3-win7-rc`，以及历史 win7
# 线的 `win7-v0.1.3-rc`）。兼容线要同时看新旧两种写法：只认新写法会把历史 rc 号
# 当成不存在，下一号直接撞车。
max_rc_line() {
  local pre t n
  for pre in "$@"; do
    git tag -l "${pre}*" | while IFS= read -r t; do
      [ -n "$t" ] || continue
      n="${t#"$pre"}"
      case "$n" in
        '' | *[!0-9]*) continue ;;
      esac
      printf '%s %s\n' "$n" "$t"
    done
  done | sort -n -k1,1 | tail -n 1
}

pad_rc() {
  if [ "$1" -lt 100 ]; then
    printf '%02d' "$1"
  else
    printf '%03d' "$1"
  fi
}

RAW_VERSION="$(read_base)"
[ -n "$RAW_VERSION" ] || die "VERSION 文件是空的"
BASE="$(base_core "$RAW_VERSION")"
printf '%s' "$BASE" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' ||
  die "基线版本不是 X.Y.Z 形式: $RAW_VERSION"
[ "$RAW_VERSION" = "$BASE" ] || warn "VERSION 是 ${RAW_VERSION}，按基线 $BASE 处理"

if [ -n "$(git status --porcelain)" ]; then
  block "工作树不干净，先提交或 git stash"
fi
check_targets_in_sync

if [ -n "$BUMP_PART" ]; then
  NEW_BASE="$(bump_base "$BUMP_PART" "$BASE")"
  if [ "$DRY_RUN" -eq 1 ]; then
    info "dry-run: 基线将从 $BASE 升到 ${NEW_BASE}（未改动任何文件）"
  else
    info "基线 $BASE → $NEW_BASE"
    apply_version "$NEW_BASE"
    check_targets_in_sync
    # Cargo.lock 只有 cargo 跑过之后才存在；缺它不能让整次 bump 半途而废。
    staged=(VERSION package.json package-lock.json src-tauri/tauri.conf.json Cargo.toml)
    [ -f src/lib/appVersion.ts ] && staged+=(src/lib/appVersion.ts)
    [ -f Cargo.lock ] && staged+=(Cargo.lock)
    git add -- "${staged[@]}"
    git commit -q -m "chore(release): $NEW_BASE" ||
      die "提交失败，改动仍在工作树里，先手动处理再重试"
    info "已提交 chore(release): $NEW_BASE"
  fi
  BASE="$NEW_BASE"
fi

if [ "$DRY_RUN" -eq 1 ]; then
  info "dry-run: 跳过 origin 落后检查（不访问网络）"
else
  check_remote
fi

# tag 形态在 BASE 定稿之后才算（`--bump` 可能刚换掉基线）：
#   · 正式线： v<base> / v<base>-rc<NN>
#   · 兼容线： v<base>-win7 / v<base>-win7-rc<NN>
# 兼容线的 rc 计数和撞号检测要同时认历史写法 `win7-v<base>[-rc<N>]`，否则换格式
# 之后历史 rc 号被忽略，下一号会撞车。
if [ "$MODE_WIN7" -eq 1 ]; then
  LINE_SUFFIX="-win7"
  RC_PREFIXES=("v${BASE}-win7-rc" "win7-v${BASE}-rc")
  STABLE_TAGS=("v${BASE}-win7" "win7-v${BASE}")
else
  LINE_SUFFIX=""
  RC_PREFIXES=("v${BASE}-rc")
  STABLE_TAGS=("v${BASE}")
fi
STABLE_TAG="v${BASE}${LINE_SUFFIX}"

for stable in "${STABLE_TAGS[@]}"; do
  if tag_exists "$stable"; then
    if [ "$MODE_RC" -eq 1 ]; then
      block "$stable 已存在（基线已正式发布）。先 --bump 升基线，再打 rc"
    else
      block "$stable 已存在。要发下一个版本，先 --bump patch|minor|major"
    fi
  fi
done

MAX_LINE="$(max_rc_line "${RC_PREFIXES[@]}")"
MAX_NUM=0
MAX_TAG=""
if [ -n "$MAX_LINE" ]; then
  MAX_NUM="${MAX_LINE%% *}"
  MAX_TAG="${MAX_LINE#* }"
  # tag 名里的 rc 号是零填充的（`rc09`），bash 算术会把它当八进制，
  # `$((09 + 1))` 直接报 "value too great for base"。强制十进制。
  MAX_NUM=$((10#$MAX_NUM))
fi

if [ "$MODE_RC" -eq 1 ]; then
  if [ -n "$MAX_TAG" ]; then
    if [ "$(git rev-parse HEAD)" = "$(git rev-parse "$MAX_TAG^{commit}")" ]; then
      block "$MAX_TAG 已经指向当前 HEAD，没有新提交；先提交改动再打 rc"
    fi
  fi
  TAG="${STABLE_TAG}-rc$(pad_rc $((MAX_NUM + 1)))"
  MODE_LABEL="rc"
else
  TAG="$STABLE_TAG"
  MODE_LABEL="release"
fi

if [ "$MODE_WIN7" -eq 1 ]; then
  MODE_LABEL="win7-${MODE_LABEL}"
fi

if tag_exists "$TAG"; then
  block "$TAG 已存在"
fi

if [ "$DRY_RUN" -eq 1 ]; then
  if [ "$BLOCKERS" -gt 0 ]; then
    info "dry-run: 上面 $BLOCKERS 项会让真实运行拒绝"
  fi
  printf '%s\n' "$TAG"
  exit 0
fi

git tag -a "$TAG" -m "release $TAG ($MODE_LABEL)"
info "已创建 annotated tag: $TAG"
printf '%s\n' "$TAG"
info "下一步：git push origin $TAG"
