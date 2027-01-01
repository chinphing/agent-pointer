#!/usr/bin/env bash
#
# 构建沙箱镜像。
#
#   ./docker/build.sh                 # 全部（base → headless → desktop）
#   ./docker/build.sh base            # 只重建基础层
#   ./docker/build.sh headless        # 只重建执行环境层（base 用现有 tag）
#   ./docker/build.sh desktop         # 只重建桌面层（headless 用现有 tag）
#   POINTER_SANDBOX_VERSION=2026.12 ./docker/build.sh
#   POINTER_SANDBOX_LANG=zh_CN.UTF-8 ./docker/build.sh        # 固定镜像默认语言（中文）
#   POINTER_SANDBOX_LANG=zh_CN.UTF-8,en_US.UTF-8 ./docker/build.sh  # 多语言：第一个为默认
#   POINTER_SANDBOX_TZ=Asia/Shanghai ./docker/build.sh        # 固定镜像时区（默认取构建机宿主时区）
#
# 版本进 tag：镜像名一变，Pointer 的规格指纹就变，已有容器会自动重建，
# 不需要再手动 bump SPEC_VERSION。
#
# 界面语言在**构建时**定死进镜像 ENV（LANG / LC_ALL / LANGUAGE / POINTER_UI_LANG），
# 建容器（docker run）时不传任何语言变量。POINTER_SANDBOX_LANG 不指定时取构建机
# 宿主语言（macOS 看 AppleLocale，其余看 LC_ALL / LC_MESSAGES / LANG），解析不出
# （C / POSIX）就固定中文 zh_CN.UTF-8。值写 POSIX locale（zh_CN.UTF-8 /
# en_US.UTF-8，也接受 zh-CN / en-US 简写），逗号分隔可给多个，第一个是默认语言，
# 其余一并 locale-gen。
#
# 时区同样在**构建时**定死进镜像（/etc/localtime + TZ），建容器时不传 TZ。
# POINTER_SANDBOX_TZ 不指定时取构建机宿主时区（读 /etc/localtime → /etc/timezone），
# 解析不出就固定 UTC。值写 IANA 时区名（如 Asia/Shanghai）。
set -euo pipefail

# base 层要从 e2b-local 镜像里取 envd 二进制（`RUN --mount=type=bind,from=envd`），
# 需要 BuildKit；desktop 层的 `--build-context` 本来就依赖它，这里显式打开。
export DOCKER_BUILDKIT=1

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="${POINTER_SANDBOX_VERSION:-$(date +%Y.%m)}"
BASE_IMAGE="pointer-sandbox-base:${VERSION}"
HEADLESS_IMAGE="pointer-sandbox-headless:${VERSION}"
DESKTOP_IMAGE="pointer-sandbox-desktop:${VERSION}"
APT_MIRROR="${APT_MIRROR:-mirrors.tuna.tsinghua.edu.cn}"
# 容器内 envd 由镜像自带：base 层从这个镜像里取对应架构的静态二进制。
# 离线环境可以先 `docker pull` 到本机，再用 ENVD_IMAGE=<本地 tag> 覆盖。
ENVD_IMAGE="${ENVD_IMAGE:-ghcr.io/superduck-ai/e2b-local:latest}"

# 构建机宿主时区：优先读 /etc/localtime 符号链接里的 IANA 名（macOS 是
# /var/db/timezone/zoneinfo/Asia/Shanghai，Linux 常见 /usr/share/zoneinfo/...），
# 否则读 /etc/timezone；都取不到返回非 0，由调用方兜底 UTC。
host_timezone() {
    local link="" tz=""
    if [ -L /etc/localtime ]; then
        link="$(readlink /etc/localtime 2>/dev/null || true)"
        case "$link" in
            */zoneinfo/*)
                tz="${link#*/zoneinfo/}"
                tz="${tz#posix/}"
                if [ -n "$tz" ]; then
                    printf '%s' "$tz"
                    return 0
                fi
                ;;
        esac
    fi
    if [ -r /etc/timezone ]; then
        tz="$(head -n 1 /etc/timezone 2>/dev/null | tr -d '[:space:]')"
        if [ -n "$tz" ]; then
            printf '%s' "$tz"
            return 0
        fi
    fi
    return 1
}

# 构建机宿主语言：macOS 读 AppleLocale（zh_CN / en_US），其余看 LC_ALL /
# LC_MESSAGES / LANG；去掉字符集和修饰符，C / POSIX 跳过。
host_locale() {
    local raw="" candidate
    if [ "$(uname -s)" = "Darwin" ] && command -v defaults >/dev/null 2>&1; then
        raw="$(defaults read -g AppleLocale 2>/dev/null || true)"
    fi
    for candidate in "$raw" "${LC_ALL:-}" "${LC_MESSAGES:-}" "${LANG:-}"; do
        candidate="${candidate%%.*}"
        candidate="${candidate%%@*}"
        case "$candidate" in
            ""|C|POSIX) continue ;;
        esac
        printf '%s' "$candidate"
        return 0
    done
}

# 显式指定优先，否则取宿主语言，解析不出就固定中文。
if [ -n "${POINTER_SANDBOX_LANG:-}" ]; then
    SANDBOX_LANG_RAW="${POINTER_SANDBOX_LANG}"
else
    SANDBOX_LANG_RAW="$(host_locale)"
    SANDBOX_LANG_RAW="${SANDBOX_LANG_RAW:-zh_CN.UTF-8}"
fi

# 显式指定优先，否则取宿主时区，解析不出就固定 UTC。
if [ -n "${POINTER_SANDBOX_TZ:-}" ]; then
    SANDBOX_TZ="${POINTER_SANDBOX_TZ}"
else
    SANDBOX_TZ="$(host_timezone || true)"
    SANDBOX_TZ="${SANDBOX_TZ:-UTC}"
fi
case "$SANDBOX_TZ" in
    ""|*[!A-Za-z0-9_+./-]*)
        echo "非法时区：${SANDBOX_TZ}（应为 IANA 时区名，如 Asia/Shanghai）" >&2
        exit 2
        ;;
esac

echo "version=${VERSION} apt_mirror=${APT_MIRROR} envd_image=${ENVD_IMAGE} lang=${SANDBOX_LANG_RAW} tz=${SANDBOX_TZ}"

# zh-CN / zh_CN → zh_CN.UTF-8；带字符集的原样返回（只规范化语言段，字符集里的 UTF-8 不动）。
normalize_locale() {
    local l="$1" base charset
    l="$(printf '%s' "$l" | tr -d '[:space:]')"
    [ -n "$l" ] || return 0
    base="${l%%.*}"
    base="${base//-/_}"
    case "$l" in
        *.*) charset=".${l#*.}" ;;
        *) charset=".UTF-8" ;;
    esac
    printf '%s' "${base}${charset}"
}

build_base() {
    local extra_args=()
    if [ -n "${SANDBOX_LANG_RAW}" ]; then
        local primary="" list="" l posix
        local langs=()
        IFS=',' read -r -a langs <<< "${SANDBOX_LANG_RAW}"
        for l in "${langs[@]}"; do
            l="$(normalize_locale "$l")"
            [ -n "$l" ] || continue
            if [ -z "$primary" ]; then
                primary="$l"
                list="$l"
            else
                list="${list},${l}"
            fi
        done
        if [ -n "$primary" ]; then
            posix="${primary%%.*}"
            extra_args+=(
                --build-arg "SANDBOX_LANG=${primary}"
                --build-arg "SANDBOX_LANGUAGES=${list}"
                --build-arg "SANDBOX_LANGUAGE=${posix}"
                --build-arg "SANDBOX_UI_LANG=${posix//_/-}"
            )
        fi
    fi
    echo "==> ${BASE_IMAGE}"
    docker build \
        -f docker/base.Dockerfile \
        --build-arg "APT_MIRROR=${APT_MIRROR}" \
        --build-arg "ENVD_IMAGE=${ENVD_IMAGE}" \
        --build-arg "SANDBOX_TZ=${SANDBOX_TZ}" \
        ${extra_args[@]+"${extra_args[@]}"} \
        -t "${BASE_IMAGE}" -t pointer-sandbox-base:latest .
}

build_headless() {
    echo "==> ${HEADLESS_IMAGE}（from ${BASE_IMAGE}）"
    docker build \
        -f docker/runtime.Dockerfile \
        --build-arg "BASE_IMAGE=${BASE_IMAGE}" \
        --build-arg "APT_MIRROR=${APT_MIRROR}" \
        -t "${HEADLESS_IMAGE}" -t pointer-sandbox-headless:latest .
}

# Chrome deb：构建容器到 dl.google.com 的 TLS 经常失败，改在宿主预下载，
# 再用命名构建上下文喂给镜像（`COPY --from=chrome`）。
CHROME_CACHE="${POINTER_CHROME_CACHE:-${TMPDIR:-/tmp}/pointer-chrome-deb}"

chrome_deb() {
    case "$(uname -m)" in
        arm64|aarch64) _arch=arm64 ;;
        *)             _arch=amd64 ;;
    esac
    mkdir -p "${CHROME_CACHE}"
    local deb="${CHROME_CACHE}/google-chrome.deb"
    if [ ! -s "${deb}" ]; then
        echo "下载 Chrome deb（${_arch}）→ ${deb}" >&2
        curl -fL --retry 5 --retry-delay 3 --retry-all-errors \
            -o "${deb}.part" \
            "https://dl.google.com/linux/direct/google-chrome-stable_current_${_arch}.deb"
        mv "${deb}.part" "${deb}"
    fi
    echo "${CHROME_CACHE}"
}

build_desktop() {
    local ctx
    ctx="$(chrome_deb)"
    echo "==> ${DESKTOP_IMAGE}（from ${HEADLESS_IMAGE}）"
    docker build \
        -f docker/desktop.Dockerfile \
        --build-arg "BASE_IMAGE=${HEADLESS_IMAGE}" \
        --build-arg "APT_MIRROR=${APT_MIRROR}" \
        --build-context "chrome=${ctx}" \
        -t "${DESKTOP_IMAGE}" \
        -t pointer-sandbox-desktop:latest .
}

targets=("$@")
[ ${#targets[@]} -eq 0 ] && targets=(base headless desktop)

for t in "${targets[@]}"; do
    case "$t" in
        base)     build_base ;;
        headless) build_headless ;;
        desktop)  build_desktop ;;
        all)      build_base; build_headless; build_desktop ;;
        *) echo "未知目标：$t（可选 base / headless / desktop / all）" >&2; exit 2 ;;
    esac
done

echo
docker images --format '{{.Repository}}:{{.Tag}}\t{{.Size}}' \
    | grep -E "pointer-sandbox-(base|headless|desktop):${VERSION}|pointer-sandbox-(headless|desktop):latest" || true
