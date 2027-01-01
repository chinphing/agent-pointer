#
# L2 执行环境层：python。
#
# 只装 python 本体（解释器 + venv + pip）和中文渲染字体，**不装任何第三方 pip 包**
# ——技能依赖由各自的 venv 承担（服务器上 `setup.sh` 建好，随技能目录挂进沙箱）。
# 所以同一个镜像可以跑任意 python 技能。
#
# 构建：
#   docker build -f docker/runtime.Dockerfile \
#     --build-arg BASE_IMAGE=pointer-sandbox-base:2026.11 \
#     -t pointer-sandbox-headless:2026.11 .
#
# python 用**发行版自带的**（Ubuntu 24.04 → /usr/bin/python3.12）而不是 python.org
# 镜像：技能 venv 的 `bin/python3` 是指向 `/usr/bin/python3.x` 的符号链接，只有
# 路径和版本都对上，挂进沙箱才能用。
#
ARG BASE_IMAGE=pointer-sandbox-base:latest
FROM ${BASE_IMAGE}
USER root
ARG APT_MIRROR=mirrors.tuna.tsinghua.edu.cn

# envd 由 base 层装入（见 docker/base.Dockerfile）。这里缺了就说明用的 base 是
# 旧 tag：镜像起来后数据面连不上，所以让构建直接失败，而不是产出一个坏镜像。
RUN test -x /usr/local/bin/pointer-envd || { \
        echo "base 镜像里没有 envd：先 ./docker/build.sh base 重建基础层"; exit 1; }

# arm64 走 ports.ubuntu.com/ubuntu-ports，x86 走 archive/security；两者都要换源，
# 否则在 Apple Silicon 上构建会一直连境外源超时。
RUN sed -i "s|ports.ubuntu.com|${APT_MIRROR}|g; \
            s|archive.ubuntu.com|${APT_MIRROR}|g; \
            s|security.ubuntu.com|${APT_MIRROR}|g; \
            s|mirrors.tuna.tsinghua.edu.cn|${APT_MIRROR}|g; \
            s|mirrors.aliyun.com|${APT_MIRROR}|g; \
            s|deb.debian.org|${APT_MIRROR}|g" \
        /etc/apt/sources.list /etc/apt/sources.list.d/* 2>/dev/null || true; \
    apt-get -o Acquire::Retries=3 -o Acquire::http::Timeout=30 update \
 && apt-get -o Acquire::Retries=3 -o Acquire::http::Timeout=30 install -y --no-install-recommends \
        python3 \
        python3-venv \
        python3-pip \
        fontconfig \
        fonts-noto-cjk \
        fonts-noto-color-emoji \
        libreoffice \
        pandoc \
        ffmpeg \
        tesseract-ocr \
        imagemagick \
        poppler-utils \
 && rm -rf /var/lib/apt/lists/* \
 && python3 -V && command -v python3

# 字体回退：拉丁保持 DejaVu，中文缺字落到简体 SC，避免选中 TTC 的 JP face。
COPY docker/fonts.conf /etc/fonts/local.conf
RUN fc-cache -f \
 && fc-match 'sans-serif:charset=4e2d' | grep -qi 'Noto Sans CJK SC' \
 && fc-list | grep -qi 'Noto Color Emoji'

# Ubuntu 24.04 的 pip 是 externally-managed：直接 `pip install` 会被拒。
# 技能一律走自己的 venv（`python3 -m venv`），不受影响；需要装到系统环境时加
# `--break-system-packages`。

# Node 24：发行版的 `nodejs` 包只带运行时、不带 npm，而技能（如 agent-browser）
# 全靠 npm 装。这里装官方二进制到 `/usr/local`——它排在 `PATH` 前面，
# 覆盖 `/usr/bin/node`（18.x），npm/npx 随之自带。
ARG NODE_VERSION=24.22.3
ARG NODE_MIRROR=https://cdn.npmmirror.com/binaries/node
RUN set -eux; \
    case "$(dpkg --print-architecture)" in \
        amd64) node_arch=x64 ;; \
        arm64) node_arch=arm64 ;; \
        *) echo "unsupported arch $(dpkg --print-architecture)"; exit 1 ;; \
    esac; \
    url="${NODE_MIRROR}/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-${node_arch}.tar.xz"; \
    curl -fsSL --retry 3 --max-time 300 -o /tmp/node.tar.xz "$url"; \
    tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 --no-same-owner; \
    rm -f /tmp/node.tar.xz; \
    node -v; npm -v; npx -v

# npm 全局前缀放到用户可写目录（技能自带的 `setup.sh` 装的 CLI 落在这里），
# 并把它的 bin 排到 PATH 最前，后续 terminal 能直接调用；不写 /usr/local。
ENV NPM_CONFIG_PREFIX=/home/pointer/.pointer/npm-global
ENV PATH=/home/pointer/.pointer/npm-global/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
RUN mkdir -p /home/pointer/.pointer/npm-global/bin \
 && chown -R pointer:pointer /home/pointer/.pointer/npm-global

USER pointer
WORKDIR /workspace
