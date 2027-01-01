#
# L1 基础层：OS + 「工具调用」依赖。
#
# 只放 agent 的 terminal / file / 搜索工具默认假定存在的东西，以及版本控制，
# 外加容器内数据面 envd（从 e2b-local 镜像取二进制，运行时不再由宿主挂载）。
# 不放 python（L2）、不放 ffmpeg/字体/chromium（按场景的应用层）。
#
# 构建（一般由 docker/build.sh 调用）：
#   docker build -f docker/base.Dockerfile -t pointer-sandbox-base:2026.11 .
#
# git 用源码编译：Debian/Ubuntu 的 git 包硬依赖 perl（实测 107 MB，其中 perl 栈
# 50 MB），而 `apt-get remove perl` 会把 git 一起带走。源码编 NO_PERL 版 + strip
# 只要 23 MB，且 agent 用不到 git svn / send-email / instaweb / cvsserver。
#
ARG BASE_OS=ubuntu:24.04
ARG APT_MIRROR=mirrors.tuna.tsinghua.edu.cn
ARG GIT_VERSION=2.43.0

# ── envd 阶段：只借用 e2b-local 镜像里的静态二进制 ────────────────────────
# 容器内数据面 envd 由**镜像自带**，运行时不再从宿主 bind 挂载：生产客户机上
# 没有这个文件，以前会让普通用户发消息直接报「找不到 envd 二进制」。
# 这里只需要文件、不需要跑那个镜像，所以固定用**构建机**平台拉取（跨架构构建
# 也不走模拟），真正用哪一份由下面运行阶段按目标架构挑。
# 构建期需要能访问 ghcr.io；离线环境可以先 `docker pull` 到本机再指定 tag。
ARG ENVD_IMAGE=ghcr.io/superduck-ai/e2b-local:latest
FROM --platform=$BUILDPLATFORM ${ENVD_IMAGE} AS envd

# ── 构建阶段：只产出 /usr/local/{bin,libexec,share}/git* ──────────────────
FROM ${BASE_OS} AS gitbuild
ARG APT_MIRROR
ARG GIT_VERSION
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
        build-essential ca-certificates curl xz-utils \
        zlib1g-dev libssl-dev libcurl4-openssl-dev libexpat1-dev gettext \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
RUN curl -fsSL -o git.tar.xz \
        "https://${APT_MIRROR}/ubuntu/pool/main/g/git/git_${GIT_VERSION}.orig.tar.xz" \
 && tar xf git.tar.xz && mv "git-${GIT_VERSION}" git && cd git \
 && make -j"$(nproc)" NO_PERL=YesPlease NO_TCLTK=YesPlease NO_GETTEXT=YesPlease \
        NO_PYTHON=YesPlease prefix=/usr/local all >/dev/null \
 && make NO_PERL=YesPlease NO_TCLTK=YesPlease NO_GETTEXT=YesPlease \
        NO_PYTHON=YesPlease prefix=/usr/local INSTALL_STRIP='-s' install >/dev/null \
 && git --version

# ── 运行阶段 ─────────────────────────────────────────────────────────────
FROM ${BASE_OS}
ARG APT_MIRROR
# 镜像默认语言：构建时定死，建容器（docker run）不再传语言变量。
# docker/build.sh 从 POINTER_SANDBOX_LANG（缺省取构建机宿主语言）派生：
#   SANDBOX_LANG       主语言，写进 LANG / LC_ALL（如 zh_CN.UTF-8）
#   SANDBOX_LANGUAGES  要 locale-gen 的语言列表，逗号分隔（含主语言）
#   SANDBOX_LANGUAGE   LANGUAGE（如 zh_CN）
#   SANDBOX_UI_LANG    Chrome --lang 用的 BCP-47（如 zh-CN）
ARG SANDBOX_LANG=C.UTF-8
ARG SANDBOX_LANGUAGES=
ARG SANDBOX_LANGUAGE=
ARG SANDBOX_UI_LANG=
# 镜像默认时区：构建时定死进 /etc/localtime + TZ，建容器（docker run）不再传时区。
# docker/build.sh 从 POINTER_SANDBOX_TZ（缺省取构建机宿主时区，解析不出用 UTC）派生。
ARG SANDBOX_TZ=UTC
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
 && DEBIAN_FRONTEND=noninteractive apt-get -o Acquire::Retries=3 -o Acquire::http::Timeout=30 install -y --no-install-recommends \
        ca-certificates \
        curl \
        less \
        procps \
        ripgrep \
        jq \
        libgl1 \
        libgomp1 \
        libglib2.0-0 \
        file \
        unzip \
        tar \
        gzip \
        xz-utils \
        p7zip-full \
        unrar-free \
        sudo \
        locales \
        tzdata \
 && test -e "/usr/share/zoneinfo/${SANDBOX_TZ}" \
 && ln -sf "/usr/share/zoneinfo/${SANDBOX_TZ}" /etc/localtime \
 && echo "${SANDBOX_TZ}" > /etc/timezone \
 && rm -rf /var/lib/apt/lists/*

# 生成界面语言要用的 locale：容器创建时宿主语言会以 `LANG=zh_CN.UTF-8` 注入
# （见 crates/pointer-core/src/ui_locale.rs）。Ubuntu 基础镜像只有 C / C.utf8，
# 不生成的话 `locale`、`setlocale` 一路报 "Cannot set LC_ALL to default locale"，
# 一些按 locale 选编码的程序会退回 ASCII。
# 默认生成产品支持的两门界面语言（中文、英文）；构建时用 POINTER_SANDBOX_LANG
# 指定的语言（SANDBOX_LANG / SANDBOX_LANGUAGES）一并生成。其他语言的宿主靠
# Chrome 的 `--lang` 翻译，glibc 那边会退回 C（可接受，见交接说明）。
RUN set -eux; \
    langs="en_US.UTF-8 zh_CN.UTF-8"; \
    for l in ${SANDBOX_LANG} $(echo "${SANDBOX_LANGUAGES}" | tr ',' ' '); do \
        case "$l" in ""|C|C.UTF-8|POSIX) continue ;; esac; \
        case " ${langs} " in *" ${l} "*) continue ;; esac; \
        langs="${langs} ${l}"; \
    done; \
    locale-gen ${langs}

COPY --from=gitbuild /usr/local/bin/git /usr/local/bin/git
COPY --from=gitbuild /usr/local/libexec/git-core /usr/local/libexec/git-core
COPY --from=gitbuild /usr/local/share/git-core /usr/local/share/git-core

# envd（容器内数据面）：装到 CMD 约定的固定路径，随容器自启
# （CMD 见 crates/pointer-core/src/env/docker.rs）。
# 按**目标镜像**架构挑文件（`dpkg --print-architecture`，跨架构构建也对）；
# 用 bind mount 取而不是 COPY——另一架构那份 12 MB 不会留在层里。
RUN --mount=type=bind,from=envd,source=/app/envd-bin,target=/tmp/envd-bin \
    set -eux; \
    case "$(dpkg --print-architecture)" in \
        amd64) envd_arch=amd64 ;; \
        arm64) envd_arch=arm64 ;; \
        *) echo "unsupported arch: $(dpkg --print-architecture)"; exit 1 ;; \
    esac; \
    install -m 0755 "/tmp/envd-bin/envd-linux-${envd_arch}" /usr/local/bin/pointer-envd; \
    test -x /usr/local/bin/pointer-envd

# 非 root 运行（对齐 Cursor 云 agent 模型：uid 1000 + sudo）。
# 技能里需要装系统包时用 sudo，避免以 root 跑 agent。
# ubuntu:24.04 自带一个 uid 1000 的 `ubuntu` 用户，先删掉再建 pointer，
# 否则 `useradd -u 1000` 报 "UID 1000 is not unique"。
RUN userdel -r ubuntu 2>/dev/null || true; \
    useradd -m -u 1000 pointer \
 && echo 'pointer ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/pointer \
 && chmod 0440 /etc/sudoers.d/pointer \
 && mkdir -p /workspace /skills && chown -R pointer:pointer /workspace /skills

ENV LANG=${SANDBOX_LANG} \
    LC_ALL=${SANDBOX_LANG} \
    LANGUAGE=${SANDBOX_LANGUAGE} \
    POINTER_UI_LANG=${SANDBOX_UI_LANG} \
    TZ=${SANDBOX_TZ}
WORKDIR /workspace
USER pointer
