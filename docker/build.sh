#!/usr/bin/env bash
#
# 构建沙箱镜像。
#
#   ./docker/build.sh                 # 全部（base → headless → desktop）
#   ./docker/build.sh base            # 只重建基础层
#   ./docker/build.sh headless        # 只重建执行环境层（base 用现有 tag）
#   ./docker/build.sh desktop         # 只重建桌面层（headless 用现有 tag）
#   POINTER_SANDBOX_VERSION=2026.12 ./docker/build.sh
#
# 版本进 tag：镜像名一变，Pointer 的规格指纹就变，已有容器会自动重建，
# 不需要再手动 bump SPEC_VERSION。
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

echo "version=${VERSION} apt_mirror=${APT_MIRROR} envd_image=${ENVD_IMAGE}"

build_base() {
    echo "==> ${BASE_IMAGE}"
    docker build \
        -f docker/base.Dockerfile \
        --build-arg "APT_MIRROR=${APT_MIRROR}" \
        --build-arg "ENVD_IMAGE=${ENVD_IMAGE}" \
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
