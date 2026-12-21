//! DockerEnv：`EnvdBackedEnv<DockerControl>`——本地 Docker 控制面 + 共享 envd 数据面。
//!
//! - **控制面** [`DockerControl`]：`docker run/rm`、挂载、端口、指纹、VNC。
//! - **数据面** [`super::envd_env::EnvdEnv`]：与 Remote 共用（`SPEC_VERSION` ≥15 自启 root envd）。
//! - **外壳** [`super::envd_backed::EnvdBackedEnv`]：唯一 `Environment` 转发实现。
//!
//! 挂载用 `-v host:guest`；会话路径保持 guest 视角。envd 只绑 `127.0.0.1`。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
#[cfg(test)]
use std::path::Path;
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use super::envd_backed::{EnvdBackedEnv, SandboxControl};
use super::envd_env::{EnvdEnv, EnvdEnvSpec};
use super::envd_fs::ENVD_PORT;
use super::{
    Capabilities, DesktopEndpoint, EnvKind, Environment, ExecOptions, PathMap,
};

/// 容器内 envd 路径：**镜像自带**（见 `docker/base.Dockerfile`），运行时不挂载。
const GUEST_ENVD_BIN: &str = "/usr/local/bin/pointer-envd";

#[derive(Debug, Clone)]
pub struct DockerSpec {
    /// 容器名（每会话一个，销毁幂等）。
    pub container: String,
    /// 镜像（= 沙箱模板）。
    pub image: String,
    /// 挂载计划：宿主目录 → guest 路径。
    pub mounts: Vec<super::pathmap::Mount>,
    /// 容器内默认 cwd（`~/.pointer/workspaces`）；会话可覆盖为具体项目。
    pub workdir: PathBuf,
    /// 档位：决定能力集（Headless 无桌面 / Container 有 Xvfb 桌面）。
    pub tier: super::provider::Tier,
    /// CPU 上限（`--cpus`）。`None` 用容器默认，即不限。
    pub cpus: Option<f32>,
    /// 内存上限 MB（`--memory`）。`None` 用容器默认，即不限。
    pub memory_mb: Option<u32>,
    /// 磁盘上限 MB（`--storage-opt size=`）。仅 Linux + overlay2/xfs 生效；
    /// 其他平台会记一次告警后忽略（见 `disk_limit_supported()`）。
    pub disk_mb: Option<u32>,
    /// 桌面 VNC 密码。`None` = 建容器时随机生成（容器档位）。
    pub vnc_password: Option<String>,
}

impl Default for DockerSpec {
    fn default() -> Self {
        Self {
            container: String::new(),
            image: String::new(),
            mounts: Vec::new(),
            workdir: PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE),
            tier: super::provider::Tier::Headless,
            cpus: None,
            memory_mb: None,
            disk_mb: None,
            vnc_password: None,
        }
    }
}

impl DockerSpec {
    /// 规格指纹：镜像**内容** + 档位 + 挂载 + 工作目录。
    ///
    /// 容器名按会话固定，但规格会变（换镜像、换档位、换项目目录）。
    /// 复用时必须比对指纹，否则会拿旧镜像的容器继续用——表现为
    /// "改了配置没生效"。这是 OpenClaw 的 `configHash` 思路。
    ///
    /// `image_id` 是 [`resolve_image_id`] 解析出的镜像 ID（`sha256:...`，内容寻址）。
    /// 镜像名（`:latest`）重建后**不变**，只 hash 名字的话「重建镜像 → 旧容器被复用
    /// → 用户看到的还是旧桌面」。ID 拿不到（镜像还没构建 / inspect 失败）时回落镜像名：
    /// 创建流程不因此报错，后面的 `docker run` 会给出明确错误。
    pub fn fingerprint(&self, image_id: Option<&str>) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        // 契约版本：改了入口脚本、注入的环境变量、挂载语义就 +1。
        // 不这么做的话，改完配置旧容器会被继续复用，表现为"改了没生效"。
        SPEC_VERSION.hash(&mut hasher);
        // 来源标记：区分「镜像 ID」和「镜像名」，避免两者偶然同串时算出同一个指纹。
        match image_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => {
                true.hash(&mut hasher);
                id.hash(&mut hasher);
            }
            None => {
                false.hash(&mut hasher);
                self.image.hash(&mut hasher);
            }
        }
        format!("{:?}", self.tier).hash(&mut hasher);
        self.workdir.hash(&mut hasher);
        // 配额变了也要重建：旧容器没有 --memory，复用等于配额不生效。
        self.cpus.map(|v| (v * 1000.0) as u32).hash(&mut hasher);
        self.memory_mb.hash(&mut hasher);
        self.disk_mb.hash(&mut hasher);
        for mount in &self.mounts {
            mount.host.hash(&mut hasher);
            mount.guest.hash(&mut hasher);
            mount.read_only.hash(&mut hasher);
        }
        format!("{:016x}", hasher.finish())
    }

    /// 8 位随机密码（去掉容易看错的 0/O/1/l）。
    pub fn random_vnc_password() -> String {
        use rand::Rng;
        const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
        let mut rng = rand::thread_rng();
        (0..8)
            .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
            .collect()
    }

    pub fn container_name_for(conversation_id: &str) -> String {
        let safe: String = conversation_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("pointer-sbx-{safe}")
    }

    /// Authenticated users share one container; anonymous stays conversation-scoped.
    pub fn container_name_for_identity(session_user_id: &str, conversation_id: &str) -> String {
        if session_user_id.trim().is_empty() {
            return Self::container_name_for(conversation_id);
        }
        let key = crate::user_key::user_key(session_user_id);
        format!("pointer-sbx-u-{key}")
    }
}

/// 容器规格版本。**改动容器契约就 +1**：入口脚本、注入的环境变量、挂载语义。
///
/// v1 → v2：容器档位增加 VNC 端口映射 + `POINTER_VNC_PASSWORD` 注入。
/// v2 → v3：home 挂载点 `/home/u` → `/home/pointer`；非 root 运行。
/// v3 → v4：增加 6080 端口映射（websockify / noVNC，面板内接管电脑）。
/// v4 → v5：桌面从"纯色空屏"改成底部 dock（plank）+ 常用程序快捷方式。
///   指纹只 hash 镜像**名字**（`:latest` 不变），所以必须靠版本号把老容器挤掉，
///   否则升级镜像后用户看到的还是旧桌面。
/// v5 → v6：浏览器包装脚本剥掉调用方塞的 `--no-sandbox`（非 root 下不需要，
///   带上只会弹"不受支持的参数"警告并拆掉沙箱）。
/// v6 → v7：x11vnc 改成把光标画进画面（-nocursorshape），
///   宿主鼠标不在画布上时也能看见指针位置。
/// v7 → v8：光标模式 arrow → most，画的是真实形状（输入框变工字形、
///   链接变手形），不再永远一个箭头。
/// v8 → v9：镜像改成分层构建（base → headless → desktop），desktop 档位镜像名
///   `pointer-sandbox-desktop:latest`，内容变了但名字没变，必须靠版本号让旧容器重建。
/// v9 → v10：文件 IO 改走容器内 envd（挂载二进制 + 映射 49983），与 RemoteEnv 共用客户端。
/// v14 → v15：envd 随容器自启（root via sudo），不再事后 `docker exec` 拉起。
/// v15 → v16：浏览器固定开 CDP（只在容器内 `127.0.0.1:9222`，宿主不发布），
///   并把宿主界面语言注入容器（`LANG` / `LANGUAGE` / `LC_ALL` / `POINTER_UI_LANG`）。
/// v17 → v18：x11vnc 加 `-xrandr`，接管面板才能让远端桌面分辨率跟随面板尺寸
///   （不加就永远固定 1920x1080，面板是竖长条时上下全是黑边）。
/// v18 → v19：envd 改由**镜像自带**（`docker/base.Dockerfile` 从 e2b-local 取二进制），
///   不再从宿主 bind 挂载——生产客户机上没有那个文件。旧容器里没有二进制，
///   必须靠版本号重建。
/// v19 → v20：容器契约有两处变化，老容器按旧参数建、必须重建：
///   - 容器内建不了 user namespace 时，创建参数加
///     `--security-opt seccomp=unconfined`（容器内 Chrome 的 setuid sandbox 要
///     `CLONE_NEWUSER`，被 Docker 默认 seccomp profile 拦掉就起不来）。老容器是按
///     旧参数建的，seccomp 限制对它们照样生效（envd 起来也没用，Chrome 照样崩）；
///   - 创建前把**可写**挂载的属主对齐到容器内用户（`users/<uid>/{home,data}` 是
///     服务端 root 建的，容器里 `USER=pointer` 写不了，entrypoint 直接 exit 1）。
///
/// 现在镜像**内容**（`docker image inspect` 的 ID）也进指纹（见
/// [`DockerSpec::fingerprint`]），重建镜像不必再 +1；这个常量只管容器契约。
const SPEC_VERSION: u32 = 20; // v18 起 x11vnc 带 -xrandr；v19 起 envd 由镜像自带；v20 起按需放开 seccomp + 可写挂载属主对齐

/// 构造 `docker run` 参数。
///
/// `include_disk_limit` 单独拿出来，是因为 `--storage-opt size=` 只在
/// Linux + overlay2/xfs(pquota) 上支持，macOS 会直接报错——调用方需要能重试。
///
/// `seccomp_unconfined` 同理由调用方探测决定（见 [`relax_seccomp_for_userns`]）：
/// Docker 默认 seccomp profile 会拦掉容器内带 `CLONE_NEWUSER` 的 unshare/clone，
/// Chrome 的 setuid sandbox 因此起不来。**只有探测证明容器内建不了 user namespace
/// 才放开**——默认 profile 是安全边界，不能无脑去掉。
///
/// 界面语言不在这里管：语言在构建镜像时定死（`docker/base.Dockerfile` 的 ENV），
/// 建容器时不传任何语言环境变量（见 `docker/build.sh` 的 `POINTER_SANDBOX_LANG`）。
fn run_args(
    spec: &DockerSpec,
    fingerprint: &str,
    vnc_password: Option<&str>,
    include_disk_limit: bool,
    seccomp_unconfined: bool,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        spec.container.clone(),
        "--label".into(),
        format!("pointer.spec={fingerprint}"),
    ];
    for mount in &spec.mounts {
        let mut bind = format!("{}:{}", mount.host.display(), mount.guest.display());
        if mount.read_only {
            bind.push_str(":ro");
        }
        args.push("-v".into());
        args.push(bind);
    }
    // envd 端口只绑 loopback（`-isnotfc` 无鉴权）；二进制由镜像自带，不挂载。
    args.push("-p".into());
    args.push(format!("127.0.0.1::{ENVD_PORT}"));
    if spec.tier == super::provider::Tier::Desktop {
        // 桌面观察 / 接管通道，都只绑 127.0.0.1 的宿主随机端口：
        //   5900 → x11vnc（系统屏幕共享直连）
        //   6080 → websockify（面板内 noVNC 走 WebSocket）
        // 浏览器 CDP 不发布：新版 Chrome 只绑容器内 127.0.0.1（见 docker/browser.sh），
        // 映射到宿主也连不上。
        args.push("-p".into());
        args.push("127.0.0.1::5900".into());
        args.push("-p".into());
        args.push("127.0.0.1::6080".into());
        if let Some(password) = vnc_password.filter(|p| !p.is_empty()) {
            args.push("-e".into());
            args.push(format!("POINTER_VNC_PASSWORD={password}"));
        }
    }
    // 界面语言不注入：语言由镜像构建时写死（ENV LANG / LC_ALL / LANGUAGE /
    // POINTER_UI_LANG），容器沿用镜像默认即可。
    // Skill trees under system/org are :ro — keep Python bytecode off those mounts.
    args.push("-e".into());
    args.push("PYTHONPYCACHEPREFIX=/home/pointer/.cache/pycache".into());
    // Same layout as terminal `apply_skill_dir_env` (guest paths).
    args.push("-e".into());
    args.push("SKILL_DIR=/home/pointer/.pointer/skills/org".into());
    args.push("-e".into());
    args.push("SKILL_USER_DIR=/home/pointer/.pointer/skills/user".into());
    if let Some(cpus) = spec.cpus {
        args.push("--cpus".into());
        args.push(format!("{cpus}"));
    }
    if let Some(mb) = spec.memory_mb {
        args.push("--memory".into());
        args.push(format!("{mb}m"));
    }
    if include_disk_limit {
        if let Some(mb) = spec.disk_mb {
            args.push("--storage-opt".into());
            args.push(format!("size={mb}m"));
        }
    }
    // 容器内建不了 user namespace 时放开 seccomp：Docker 默认 profile 会拒绝带
    // `CLONE_NEWUSER` 的 unshare/clone，容器里 Chrome 的 setuid sandbox 因此起不来
    // （`Failed to move to new namespace … errno = Operation not permitted`）。
    // 只有探测证明不支持才加（见 `relax_seccomp_for_userns`）。
    if seccomp_unconfined {
        args.push("--security-opt".into());
        args.push("seccomp=unconfined".into());
    }
    args.push("--workdir".into());
    args.push(spec.workdir.display().to_string());
    args.push(spec.image.clone());
    // Keep image USER=pointer; elevate only to start envd (E2B-compatible: daemon
    // as root). Agent workload goes through envd Process as root. The binary ships
    // in the image at GUEST_ENVD_BIN — no bind mount, no post-start exec.
    args.push("sh".into());
    args.push("-c".into());
    args.push(format!(
        "sudo -n {GUEST_ENVD_BIN} -isnotfc >/tmp/pointer-envd.log 2>&1 & exec sleep infinity"
    ));
    args
}

/// 容器**生命周期**类 docker 调用的墙钟上限。
///
/// 只覆盖控制面命令（`run` / `inspect` / `port` / `rm` / `ps`）：镜像由管理员
/// 预先构建，拉起容器 30 秒足够。引擎 wedged 时这些同步调用会永久阻塞，run 就
/// 永远停在 `running`（实测两个回合各卡了 7 分钟），所以必须有上限。
///
/// **`docker exec` 不走这里**——那是用户命令的运行时长，由 exec 自己的超时管。
const DOCKER_LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(30);

/// **整段**容器创建的总 deadline（从 `create` 进入开始计时）。
///
/// 与 [`DOCKER_LIFECYCLE_TIMEOUT`] 同值但含义不同：一个管单条命令，一个管整段创建。
/// 只按单条命令限时的话，引擎 wedged 时 `inspect` 30s → `rm` 30s → `run` 22s，
/// 加起来 82s 才落 failed；而用户的口径是「镜像由管理员预构建，拉起容器 30 秒足够」。
const DOCKER_CREATE_DEADLINE: Duration = Duration::from_secs(30);

/// 创建超时后清理半成品容器的预算，从总 deadline 里**预留**（不是追加），
/// 保证 `create` 整体仍在 30s 内返回。
const DOCKER_CREATE_CLEANUP_GRACE: Duration = Duration::from_secs(3);

/// 创建前的引擎探活上限。
///
/// 引擎「假活」（socket 能连、不回包）时，连 `docker version` 都不会返回；3 秒
/// 足够判死——健康引擎这条命令是几十毫秒。探活**独立于** [`DOCKER_CREATE_DEADLINE`]：
/// 探不通立刻失败，不让用户白等 30 秒。
const DOCKER_ENGINE_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 存活探测（`docker inspect .State.Running`）的结果缓存窗口。
///
/// 取环境的路径每次都会探一次活；缓存把「刚刚探过」的答案复用 5 秒，代价是
/// 最多晚 5 秒发现容器已死。只缓存「在跑」。
const DOCKER_ALIVE_CACHE_TTL: Duration = Duration::from_secs(5);

/// 执行一条容器生命周期类 docker 命令，超过 [`DOCKER_LIFECYCLE_TIMEOUT`] 即杀进程并报错。
fn docker_lifecycle(args: &[&str]) -> Result<std::process::Output> {
    run_docker_cmd("docker", args, DOCKER_LIFECYCLE_TIMEOUT)
}

/// 存活探测的缓存：容器名 → 上次探到「在跑」的时刻。
fn alive_probes() -> &'static std::sync::Mutex<HashMap<String, Instant>> {
    static PROBES: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Instant>>> =
        std::sync::OnceLock::new();
    PROBES.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// 容器没了（`rm` / 半成品清理）就把缓存丢掉，别让下一次探测读到旧答案。
fn forget_container_alive(container: &str) {
    if let Ok(mut probes) = alive_probes().lock() {
        probes.remove(container);
    }
}

/// 容器的三种状态：不存在 / 存在但已停止 / 运行中。
///
/// 只有这个三态能区分「该恢复」和「该重建」：`docker inspect` 对已停止的容器
/// 同样有输出，只看「存在 / 不存在」会把停止的容器当成可用环境，只看
/// `State.Running` 又会把可恢复的容器当垃圾删掉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContainerState {
    /// 容器记录都没有（被 `rm` / prune 清掉了）。
    Missing,
    /// 容器还在，但没在跑（`docker stop` / OOM / 宿主重启）。
    Stopped,
    /// 正在跑。
    Running,
}

/// 查容器状态（生产恒为 `program = "docker"`）。
pub(crate) fn container_state(program: &str, name: &str) -> ContainerState {
    container_state_with_program(program, name)
}

fn container_state_with_program(program: &str, name: &str) -> ContainerState {
    #[cfg(test)]
    if program == "docker" {
        // 测试替身（`DockerEnv::fake_for_tests` / `set_fake_container_running`）不进真 docker。
        if let Some(running) = fake_running_override(name) {
            return if running {
                ContainerState::Running
            } else {
                ContainerState::Stopped
            };
        }
    }
    let out = match run_docker_cmd(
        program,
        &["inspect", "-f", "{{.State.Running}}", name],
        DOCKER_LIFECYCLE_TIMEOUT,
    ) {
        Ok(out) if out.status.success() => out,
        // 查不到记录 / 引擎报错一律按「不存在」处理：调用方会走销毁重建那条既有路径。
        _ => return ContainerState::Missing,
    };
    if String::from_utf8_lossy(&out.stdout).trim() == "true" {
        ContainerState::Running
    } else {
        ContainerState::Stopped
    }
}

/// `docker inspect -f '{{.State.Running}}'`（`program` 只为测试替身留口）。
fn container_running_with_program(program: &str, name: &str) -> bool {
    container_state_with_program(program, name) == ContainerState::Running
}

/// 优雅停止容器（`docker stop -t 10`）：容器与容器层都留着，`docker start` 可秒级恢复。
///
/// **幂等**：已经停止 / 容器不存在时直接返回 `false`，不发命令也不报错——清扫每
/// 5 分钟跑一次，重复 stop 不能变成日志噪音。
///
/// 返回 `true` 表示这次真的发了 `docker stop` 且成功。
pub(crate) fn stop_container_with(program: &str, container: &str) -> bool {
    #[cfg(test)]
    if program == "docker" && fake_running_override(container).is_some() {
        // 测试替身：不碰真 docker，直接把它标成已停止。
        set_fake_container_running(container, false);
        return true;
    }
    if container_state_with_program(program, container) != ContainerState::Running {
        return false;
    }
    match run_docker_cmd(
        program,
        &["stop", "-t", "10", container],
        DOCKER_LIFECYCLE_TIMEOUT,
    ) {
        Ok(out) if out.status.success() => {
            forget_container_alive(container);
            true
        }
        Ok(out) => {
            log::warn!(
                "docker: 停止容器 {container} 失败（退出码 {:?}）：{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            false
        }
        Err(error) => {
            log::warn!("docker: 停止容器 {container} 失败：{error:#}");
            false
        }
    }
}

/// 带 [`DOCKER_ALIVE_CACHE_TTL`] 缓存的存活探测；`program` 只为测试替身留口。
fn container_running_cached_with(program: &str, name: &str) -> bool {
    let now = Instant::now();
    if let Ok(probes) = alive_probes().lock() {
        if let Some(probed_at) = probes.get(name) {
            if now.saturating_duration_since(*probed_at) < DOCKER_ALIVE_CACHE_TTL {
                return true;
            }
        }
    }
    let running = container_running_with_program(program, name);
    if let Ok(mut probes) = alive_probes().lock() {
        if running {
            probes.insert(name.to_string(), now);
        } else {
            probes.remove(name);
        }
    }
    running
}

/// `docker rm -f`：失败只告警，不阻塞调用方（销毁路径不该把调用链拖挂）。
///
/// `program` 只为测试替身留口（生产恒为 `"docker"`）。
pub(crate) fn remove_container_with(program: &str, container: &str) {
    if let Err(error) = run_docker_cmd(
        program,
        &["rm", "-f", container],
        DOCKER_LIFECYCLE_TIMEOUT,
    ) {
        log::warn!("docker: 删除容器 {container} 失败：{error:#}");
    }
    forget_container_alive(container);
}

/// 列出所有沙箱容器（名字 + `.State`，小写）。
///
/// `docker ps -a --filter name=pointer-sbx-` 是子串匹配，和启动清理同一口径。
/// 查询失败返回空表（只告警）：清扫失败不能反过来把进程拖垮。
pub(crate) fn list_sandbox_containers(program: &str) -> Vec<(String, String)> {
    let out = run_docker_cmd(
        program,
        &[
            "ps",
            "-a",
            "--filter",
            "name=pointer-sbx-",
            "--format",
            "{{.Names}}\t{{.State}}",
        ],
        DOCKER_LIFECYCLE_TIMEOUT,
    );
    let out = match out {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            log::warn!(
                "docker: 列出沙箱容器失败（退出码 {:?}）：{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return Vec::new();
        }
        Err(error) => {
            log::warn!("docker: 列出沙箱容器失败：{error:#}");
            return Vec::new();
        }
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            // 老版本 docker 不认 `\t` 时整行只有名字，状态留空（清扫会跳过它）。
            let (name, state) = line.split_once('\t').unwrap_or((line, ""));
            Some((
                name.trim().to_string(),
                state.trim().to_ascii_lowercase(),
            ))
        })
        .collect()
}

fn as_arg_refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// 带超时执行一条 docker 命令：超时 `kill` 子进程，返回可冒泡到 run 的错误。
///
/// 用 `spawn` + `try_wait` 轮询而不是 `output()`：只有拿到子进程句柄才杀得掉。
/// stdout / stderr 各用一个读线程排空，避免管道写满把子进程堵住。
///
/// `program` 只为测试替身留口（生产恒为 `"docker"`）；`timeout` 生产恒为
/// [`DOCKER_LIFECYCLE_TIMEOUT`]，测试传小值验证杀进程路径。
fn run_docker_cmd(program: &str, args: &[&str], timeout: Duration) -> Result<std::process::Output> {
    let label = docker_cmd_label(program, args);
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("启动 {label} 失败（docker 是否可用？）"))?;

    let read_stdout = child.stdout.take().map(spawn_pipe_reader);
    let read_stderr = child.stderr.take().map(spawn_pipe_reader);

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                bail!("{label} 状态查询失败：{error}");
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            // 读线程**不 join**：子进程（或它的孙进程）可能还占着管道，
            // join 会把这里的超时又变成一次阻塞。
            log::warn!("docker: 命令超时，已杀进程：{label}");
            return Err(DockerTimeout(docker_timeout_message(program, args, timeout)).into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let stdout = read_stdout.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = read_stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn spawn_pipe_reader(
    mut pipe: impl std::io::Read + Send + 'static,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
        buf
    })
}

/// 错误信息里的命令名：`docker inspect -f '{{...}}' name` 只留动词和容器名。
fn docker_cmd_label(program: &str, args: &[&str]) -> String {
    let verb = args.first().copied().unwrap_or_default();
    if verb.is_empty() {
        return program.to_string();
    }
    let target = if verb == "run" {
        // `docker run` 的目标是 `--name` 的值；末尾是容器内 CMD，抄进来只会是噪音。
        args.windows(2).find(|w| w[0] == "--name").map(|w| w[1])
    } else {
        args.iter()
            .skip(1).rfind(|a| !a.starts_with('-') && !a.contains('{') && !a.contains('='))
            .copied()
    };
    match target {
        Some(target) => format!("{program} {verb} {target}"),
        None => format!("{program} {verb}"),
    }
}

fn docker_timeout_message(program: &str, args: &[&str], timeout: Duration) -> String {
    // `docker run` 卡住的另一种可能：镜像没预拉取，正在拉。这条错误是给管理员看的。
    let hint = if args.first().copied() == Some("run") {
        "；镜像可能未预拉取（管理员应先构建/拉取镜像）"
    } else {
        ""
    };
    format!(
        "docker 命令超时（{timeout:?}）：{}{hint}（Docker 引擎无响应）",
        docker_cmd_label(program, args)
    )
}

/// 生命周期命令**超时**（区别于命令本身失败）。
///
/// 单独成型是为了让 `create` 能识别「这条命令吃光了创建总预算」，
/// 从而翻成面向用户的「容器创建超时」，而不是暴露单条命令的名字。
///
/// `pub(crate)` 是为了让 `env::bind_retry` 能按类型判断「这条错误值得重试」。
#[derive(Debug)]
pub(crate) struct DockerTimeout(pub(crate) String);

impl std::fmt::Display for DockerTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DockerTimeout {}

/// 容器创建的总预算：`create` 内所有控制面命令共享同一个 deadline。
struct CreateBudget {
    deadline: Instant,
    /// 生产恒为 `"docker"`；测试用它指向替身脚本。
    program: String,
}

impl CreateBudget {
    fn new(limit: Duration) -> Self {
        Self {
            deadline: Instant::now() + limit,
            program: "docker".to_string(),
        }
    }

    #[cfg(test)]
    fn with_program(limit: Duration, program: impl Into<String>) -> Self {
        Self {
            deadline: Instant::now() + limit,
            program: program.into(),
        }
    }

    /// 还能发给命令的时间（已扣掉给清理预留的那点）。
    fn remaining(&self) -> Duration {
        self.deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(DOCKER_CREATE_CLEANUP_GRACE)
    }

    /// 单条命令的可用时间：不超过单条上限，也不超过剩余预算。
    fn slice(&self, per_call: Duration) -> Duration {
        self.remaining().min(per_call)
    }

    /// 失败收尾（清理半成品）能用多少时间：预留的那点，且不超过真正剩下的时间。
    fn cleanup_slice(&self) -> Duration {
        self.deadline
            .saturating_duration_since(Instant::now())
            .min(DOCKER_CREATE_CLEANUP_GRACE)
    }
}

fn create_timeout_message(container: &str) -> String {
    format!(
        "容器创建超时（{:?}）：{container}（Docker 引擎无响应或镜像未预拉取）",
        DOCKER_CREATE_DEADLINE
    )
}

fn engine_unresponsive_message(timeout: Duration, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("Docker 引擎未响应（{timeout:?} 无响应）；请确认 Docker 已启动")
    } else {
        format!("Docker 引擎未响应（{timeout:?} 无响应）；请确认 Docker 已启动：{detail}")
    }
}

/// 引擎探活失败（假活 / 未启动 / CLI 不可用）。
///
/// 单独成型是为了让 `create_using` 区分「还没开始建就失败」和
/// [`DockerTimeout`]（后者要清理半成品容器）——探活失败时什么都没建，
/// 不能再花预算去 `rm -f`。
///
/// `pub(crate)` 是为了让 `env::bind_retry` 能按类型判断「这条错误值得重试」。
#[derive(Debug)]
pub(crate) struct DockerEngineUnresponsive(pub(crate) String);

impl std::fmt::Display for DockerEngineUnresponsive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DockerEngineUnresponsive {}

/// 容器创建**入口**的引擎探活：`docker version --format {{.Server.Version}}`。
///
/// 只在创建路径调一次（不是每条命令都探，避免给正常路径加延迟）。超时 / 非零退出 /
/// 空版本都算「引擎未响应」，错误里带上原始原因（stderr 或超时文案）。
///
/// 复用 [`run_docker_cmd`] 的超时与杀进程逻辑，不另起一套进程管理；
/// `timeout` 生产恒为 [`DOCKER_ENGINE_PROBE_TIMEOUT`]，测试传小值。
fn probe_engine(program: &str, timeout: Duration) -> Result<()> {
    let args = ["version", "--format", "{{.Server.Version}}"];
    let detail = match run_docker_cmd(program, &args, timeout) {
        Ok(out) if out.status.success() => {
            let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if version.is_empty() {
                "`docker version` 没有返回 Server 版本".to_string()
            } else {
                log::debug!("docker: 引擎探活通过 server={version}");
                return Ok(());
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if stderr.is_empty() {
                format!("`docker version` 退出码 {:?}", out.status.code())
            } else {
                stderr
            }
        }
        Err(error) => format!("{error:#}"),
    };
    Err(DockerEngineUnresponsive(engine_unresponsive_message(timeout, &detail)).into())
}

/// 解析镜像 ID（`sha256:...`）——内容寻址，镜像重建就变。
///
/// 创建 / 复用判定前读一次即可（每次创建一次，不是每次工具调用）。复用
/// [`run_docker_cmd`] 的超时与杀进程逻辑，不另起一套进程管理。
///
/// 取不到就返回 `None`（镜像还没构建、inspect 失败、创建预算已耗尽）：
/// 指纹回落镜像名字，创建流程**不**因此报错——后续 `docker run` 会给出
/// 「镜像不存在」这类明确错误，比在这里吞掉更好定位。
fn resolve_image_id(program: &str, image: &str, timeout: Duration) -> Option<String> {
    if timeout.is_zero() {
        log::info!("docker: 创建预算已耗尽，跳过镜像 ID 解析；指纹回落镜像名 {image}");
        return None;
    }
    let args = ["image", "inspect", "--format", "{{.Id}}", image];
    match run_docker_cmd(program, &args, timeout) {
        Ok(out) if out.status.success() => {
            let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if id.is_empty() {
                log::info!("docker: 镜像 {image} 的 ID 为空；指纹回落镜像名");
                None
            } else {
                log::info!("docker: 镜像 {image} → id {id}（参与容器指纹）");
                Some(id)
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            log::info!(
                "docker: 解析镜像 {image} 的 ID 失败（退出码 {:?}：{stderr}）；指纹回落镜像名",
                out.status.code()
            );
            None
        }
        Err(error) => {
            log::info!("docker: 解析镜像 {image} 的 ID 出错（{error:#}）；指纹回落镜像名");
            None
        }
    }
}

/// 挂载属主修正里**每条 docker 命令**的上限。
///
/// 解析容器内用户最多两条命令（`image inspect` + `run --entrypoint id`），合计
/// ≤10 秒：`docker run` 那条要起一个临时容器，镜像冷的时候能到几秒，不能让它把
/// 30 秒的创建预算吃光（剩下的要留给真正的 `docker run`）。
#[cfg(unix)]
const MOUNT_FIX_TIMEOUT: Duration = Duration::from_secs(5);

/// 「解析不出容器内用户」进程内只告警一次：容器反复重建时不要刷屏。
#[cfg(unix)]
static MOUNT_FIX_RESOLVE_WARNED: Once = Once::new();

/// 「属主修正失败」同样进程内只告警一次。
#[cfg(unix)]
static MOUNT_FIX_FAILED_WARNED: Once = Once::new();

/// 容器内用户的解析结果缓存：镜像（ID 优先）→ uid/gid。
///
/// 解析一次要进镜像跑 `id`，按镜像缓存，进程内只付一次。
#[cfg(unix)]
type ContainerUserCache = parking_lot::Mutex<BTreeMap<String, super::mount_perms::ContainerUser>>;

#[cfg(unix)]
fn container_user_cache() -> &'static ContainerUserCache {
    static CACHE: OnceLock<ContainerUserCache> = OnceLock::new();
    CACHE.get_or_init(|| parking_lot::Mutex::new(BTreeMap::new()))
}

/// 创建前把**可写**挂载的宿主目录修正为容器内用户可写。
///
/// 背景：容器 `USER=pointer`，而 `/home/pointer`（含其中的 `.pointer` 数据根）是服务端（root）建的
/// `root:root 755` → 容器里 `mkdir .config` 直接 Permission denied，entrypoint 的
/// `set -e` 让容器 exit 1，envd 起不来。修法就是创建前把属主对齐到镜像的 `USER`。
///
/// 只碰 `read_only == false` 的挂载；任何失败都只记日志，**不阻断** `docker run`：
/// 权限修不了时容器可能仍然起不来，但那是另一层问题（镜像里没有 sudo / 没有
/// NOPASSWD），日志要能把两者区分开。
///
/// 只在 Linux 生效（运行期判定，见函数体第一段）：Docker Desktop 的宿主 uid 与
/// 容器 uid 不是一一对应的，对它 `chmod a+rwX` 只会把用户自己的文件变成全局可写。
/// 代码在 unix 上照常编译，好让解析/缓存逻辑能在 macOS 上跑单测。
#[cfg(unix)]
fn ensure_writable_mounts(spec: &DockerSpec, image_id: Option<&str>, budget: &CreateBudget) {
    if !cfg!(target_os = "linux") {
        log::debug!("docker: 非 Linux 宿主（Docker Desktop）不修正挂载属主");
        return;
    }
    let mounts = super::mount_perms::writable_mounts(&spec.mounts);
    if mounts.is_empty() {
        return;
    }
    let timeout = budget.slice(MOUNT_FIX_TIMEOUT);
    if timeout.is_zero() {
        log::debug!("docker: 创建预算已耗尽，跳过挂载属主修正");
        return;
    }
    // 缓存键用镜像 ID：重建镜像后 ID 变，uid 要重新解析。
    let image_key = image_id.unwrap_or(spec.image.as_str());
    let resolved = resolve_container_user(&budget.program, &spec.image, image_key, timeout);
    let Some(user) = resolved else {
        MOUNT_FIX_RESOLVE_WARNED.call_once(|| {
            log::warn!(
                "docker: 解析不出镜像 {} 的容器内用户，跳过挂载属主修正\
                 （容器内用户可能写不了 /home/pointer 或其中的 .pointer）",
                spec.image
            );
        });
        return;
    };
    if user.uid == 0 {
        log::debug!(
            "docker: 镜像 {} 以 root 运行，不需要修正挂载属主",
            spec.image
        );
        return;
    }
    for host in mounts {
        let outcome = super::mount_perms::ensure_writable_tree(host, user);
        if outcome.changed() {
            log::info!(
                "docker: 挂载 {} 已修正为容器用户 uid={} gid={}（chown {} / chmod {}，扫描 {} 项）",
                host.display(),
                user.uid,
                user.gid,
                outcome.chowned,
                outcome.chmodded,
                outcome.visited
            );
        } else {
            log::debug!(
                "docker: 挂载 {} 对容器用户 uid={} 已可写（扫描 {} 项）",
                host.display(),
                user.uid,
                outcome.visited
            );
        }
        if outcome.failed > 0 {
            MOUNT_FIX_FAILED_WARNED.call_once(|| {
                log::warn!(
                    "docker: 挂载 {} 有 {} 项没能修正（服务端是否以 root 运行？）；\
                     容器仍可能因写不了 /home/pointer 或其中的 .pointer 而 exit 1——\
                     若如此请另查镜像里的 sudo / entrypoint",
                    host.display(),
                    outcome.failed
                );
            });
        }
    }
}

/// 非 unix 宿主（Windows）：没有 uid/gid，什么都不做。
#[cfg(not(unix))]
fn ensure_writable_mounts(_spec: &DockerSpec, _image_id: Option<&str>, _budget: &CreateBudget) {}

/// 镜像的容器内用户（uid/gid），按镜像缓存。
///
/// 只缓存**成功**结果：解析失败多半是瞬时的（引擎刚起、临时容器起不来），
/// 缓存下来会让整个进程生命周期都不再修正挂载——那比多起一次临时容器糟糕得多。
#[cfg(unix)]
fn resolve_container_user(
    program: &str,
    image: &str,
    image_key: &str,
    timeout: Duration,
) -> Option<super::mount_perms::ContainerUser> {
    if let Some(cached) = container_user_cache().lock().get(image_key).copied() {
        return Some(cached);
    }
    // 别在持锁时起容器：镜像冷的时候这条能跑几秒。
    let resolved = lookup_container_user(program, image, timeout)?;
    container_user_cache()
        .lock()
        .insert(image_key.to_string(), resolved);
    Some(resolved)
}

#[cfg(unix)]
fn lookup_container_user(
    program: &str,
    image: &str,
    timeout: Duration,
) -> Option<super::mount_perms::ContainerUser> {
    use super::mount_perms::{parse_id_output, parse_image_user, ContainerUser, ImageUser};

    let args = ["image", "inspect", "--format", "{{.Config.User}}", image];
    let out = run_docker_cmd(program, &args, timeout).ok()?;
    if !out.status.success() {
        log::info!(
            "docker: 读镜像 {image} 的 USER 失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return None;
    }
    match parse_image_user(&String::from_utf8_lossy(&out.stdout)) {
        ImageUser::Root => Some(ContainerUser { uid: 0, gid: 0 }),
        ImageUser::Numeric { uid, gid } => Some(ContainerUser { uid, gid }),
        ImageUser::Lookup(user) => {
            // 用户名 → uid/gid：进镜像跑一次 `id`。位置参数覆盖镜像 CMD，
            // 不会真的跑 entrypoint。
            let args = ["run", "--rm", "--entrypoint", "id", image, user.as_str()];
            let out = run_docker_cmd(program, &args, timeout).ok()?;
            if !out.status.success() {
                log::info!(
                    "docker: 镜像 {image} 里 `id {user}` 失败：{}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                return None;
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            let parsed = parse_id_output(&stdout);
            if parsed.is_none() {
                log::info!(
                    "docker: 镜像 {image} 的 `id {user}` 输出无法解析：{}",
                    stdout.trim()
                );
            }
            parsed
        }
    }
}

/// 容器内 user namespace 探测的上限。
///
/// 探测要起一个临时容器（`docker run --rm --entrypoint sh … -c 'unshare --user true'`），
/// 冷镜像能到几秒；上限 5 秒，超时按「不支持」处理，不吃 30 秒的创建预算。
#[cfg(unix)]
const USERNS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// 「探测没结论」进程内只告警一次。
#[cfg(unix)]
static USERNS_PROBE_WARNED: Once = Once::new();

/// user namespace 探测结果缓存：镜像（ID 优先）→ 容器内能否建 userns。
#[cfg(unix)]
type UsernsCache = parking_lot::Mutex<BTreeMap<String, bool>>;

#[cfg(unix)]
fn userns_cache() -> &'static UsernsCache {
    static CACHE: OnceLock<UsernsCache> = OnceLock::new();
    CACHE.get_or_init(|| parking_lot::Mutex::new(BTreeMap::new()))
}

/// 探测结论 → 是否要放开 seccomp。
///
/// 只有**明确支持**才保留 Docker 默认 seccomp profile；`None`（探测没结论）也放开：
/// 宁可多放开一层 syscall 过滤，也不要让容器里的 Chrome 起不来。
#[cfg(unix)]
fn seccomp_relaxation(probe: Option<bool>) -> bool {
    probe != Some(true)
}

/// 创建前判断要不要给容器加 `--security-opt seccomp=unconfined`。
///
/// 背景：容器里 Chrome 的 setuid sandbox 要建 user namespace。Ubuntu 宿主上
/// `kernel.apparmor_restrict_unprivileged_userns=1`，但**拦路的是 Docker 默认 seccomp
/// profile**（对带 `CLONE_NEWUSER` 的 unshare/clone 的限制），不是 AppArmor——现场
/// 实测 `apparmor=unconfined` 仍 EPERM，`seccomp=unconfined` 才 exit=0。
///
/// 探测必须**在容器内**做：宿主侧 `unshare --user true` 成功完全不能作为依据
/// （现场就是宿主 exit=0、容器 exit=1）。
///
/// 只在 Linux 生效：Docker Desktop 的 userns 本来就放行，不该无谓放宽。
#[cfg(unix)]
fn relax_seccomp_for_userns(
    spec: &DockerSpec,
    image_id: Option<&str>,
    budget: &CreateBudget,
) -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    let timeout = budget.slice(USERNS_PROBE_TIMEOUT);
    if timeout.is_zero() {
        log::debug!("docker: 创建预算已耗尽，跳过 user namespace 探测（按默认 seccomp 创建）");
        return false;
    }
    // 缓存键用镜像 ID：重建镜像后 ID 变，要重新探。
    let image_key = image_id.unwrap_or(spec.image.as_str());
    let probe = resolve_userns_support(&budget.program, &spec.image, image_key, timeout);
    if probe.is_none() {
        USERNS_PROBE_WARNED.call_once(|| {
            log::warn!(
                "docker: 容器内 user namespace 探测没有结论（超时或引擎报错），\
                 本次按「不支持」处理并放开 seccomp；下次创建会重试"
            );
        });
    }
    let relax = seccomp_relaxation(probe);
    if relax {
        log::info!(
            "docker: 容器 {} 加 --security-opt seccomp=unconfined\
             （容器内 Chrome 沙箱需要 CLONE_NEWUSER，默认 seccomp profile 拦住了）",
            spec.container
        );
    } else {
        log::debug!("docker: 容器内 user namespace 可用，按默认 seccomp 创建");
    }
    relax
}

/// 非 unix 宿主（Windows）：没有这条 docker 沙箱路径，不加标志。
#[cfg(not(unix))]
fn relax_seccomp_for_userns(
    _spec: &DockerSpec,
    _image_id: Option<&str>,
    _budget: &CreateBudget,
) -> bool {
    false
}

/// 探测结论，按镜像缓存（**只缓存有结论的结果**：超时 / 引擎报错下次重试）。
#[cfg(unix)]
fn resolve_userns_support(
    program: &str,
    image: &str,
    image_key: &str,
    timeout: Duration,
) -> Option<bool> {
    if let Some(cached) = userns_cache().lock().get(image_key).copied() {
        return Some(cached);
    }
    // 别在持锁时起容器：镜像冷的时候这条能跑几秒。
    let supported = probe_userns(program, image, timeout)?;
    userns_cache()
        .lock()
        .insert(image_key.to_string(), supported);
    Some(supported)
}

/// 在**容器内**跑 `unshare --user true`：退出码 0 = 能建 user namespace。
///
/// `None` 表示探测本身没跑通（超时 / 引擎报错）：调用方按「不支持」处理，但不缓存。
#[cfg(unix)]
fn probe_userns(program: &str, image: &str, timeout: Duration) -> Option<bool> {
    // `--entrypoint sh` + `-c` 绕过镜像 entrypoint：不会拉起 X / openbox / 浏览器。
    let args = [
        "run",
        "--rm",
        "--entrypoint",
        "sh",
        image,
        "-c",
        "unshare --user true",
    ];
    let out = match run_docker_cmd(program, &args, timeout) {
        Ok(out) => out,
        Err(err) => {
            log::info!("docker: 探测镜像 {image} 的 user namespace 失败（{err:#}）");
            return None;
        }
    };
    if out.status.success() {
        return Some(true);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    // 127 / "not found" = 镜像里没有 unshare（util-linux）。同样按「不支持」处理，
    // 但日志要和「被 seccomp 拒绝」区分开，否则查不到根因。
    if out.status.code() == Some(127) || stderr.contains("not found") {
        log::info!(
            "docker: 镜像 {image} 里没有 unshare（util-linux），无法探测 user namespace；按不支持处理"
        );
    } else {
        log::info!(
            "docker: 容器内无法创建 user namespace（exit={:?}：{}）；按不支持处理",
            out.status.code(),
            stderr.trim()
        );
    }
    Some(false)
}

/// `create` 内的一条生命周期命令：受总预算约束；超时一律报「容器创建超时」。
fn lifecycle_step(
    container: &str,
    budget: &CreateBudget,
    args: &[&str],
) -> Result<std::process::Output> {
    let slice = budget.slice(DOCKER_LIFECYCLE_TIMEOUT);
    if slice.is_zero() {
        return Err(DockerTimeout(create_timeout_message(container)).into());
    }
    run_docker_cmd(&budget.program, args, slice).map_err(|err| {
        if err.downcast_ref::<DockerTimeout>().is_some() {
            DockerTimeout(create_timeout_message(container)).into()
        } else {
            err
        }
    })
}

/// 指纹标签值 → 指纹（`<no value>` / 空 = 旧容器没打标签）。
fn fingerprint_of(out: &std::process::Output) -> Option<String> {
    if !out.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if value.is_empty() || value == "<no value>" {
        None
    } else {
        Some(value)
    }
}

/// 容器上的规格指纹标签（`program` 只为测试替身留口）。
fn container_fingerprint_with_program(program: &str, name: &str) -> Option<String> {
    run_docker_cmd(
        program,
        &[
            "inspect",
            "-f",
            "{{index .Config.Labels \"pointer.spec\"}}",
            name,
        ],
        DOCKER_LIFECYCLE_TIMEOUT,
    )
    .ok()
    .as_ref()
    .and_then(fingerprint_of)
}

/// 容器上的 VNC 密码（`POINTER_VNC_PASSWORD=` 那行；`program` 只为测试替身留口）。
fn container_vnc_password_with_program(program: &str, name: &str) -> Option<String> {
    run_docker_cmd(
        program,
        &[
            "inspect",
            "-f",
            "{{range .Config.Env}}{{println .}}{{end}}",
            name,
        ],
        DOCKER_LIFECYCLE_TIMEOUT,
    )
    .ok()
    .as_ref()
    .and_then(vnc_password_of)
}

fn vnc_password_of(out: &std::process::Output) -> Option<String> {
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|line| line.trim().strip_prefix("POINTER_VNC_PASSWORD="))
        .map(str::to_string)
}

/// Docker 控制面状态（容器名 / 档位 / VNC）。
#[derive(Clone)]
pub struct DockerControl {
    container: String,
    tier: super::provider::Tier,
    vnc_password: Option<String>,
}

impl std::fmt::Debug for DockerControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DockerControl")
            .field("container", &self.container)
            .field("tier", &self.tier)
            .finish()
    }
}

impl SandboxControl for DockerControl {
    fn destroy(&self) -> Result<()> {
        remove_container_with("docker", &self.container);
        Ok(())
    }

    /// 容器还在跑才算活：被 `docker stop` / OOM 杀掉后 `inspect` 仍能查到记录，
    /// 只查存在性会把死容器当成可用环境。
    fn is_alive(&self) -> bool {
        DockerEnv::container_running_cached(&self.container)
    }

    fn desktop_endpoint(&self) -> Option<DesktopEndpoint> {
        self.desktop_endpoint_with(|port| published_port_for(&self.container, port))
    }
}

impl DockerControl {
    /// 端点拼装与端口查询分开：测试可以喂假端口表，不必真跑 `docker port`。
    fn desktop_endpoint_with(
        &self,
        published: impl Fn(&str) -> Option<u16>,
    ) -> Option<DesktopEndpoint> {
        if self.tier != super::provider::Tier::Desktop {
            return None;
        }
        // 5900 是桌面的存在条件；6080 缺了只说明镜像旧，降级成 None。
        let port = published("5900/tcp")?;
        Some(DesktopEndpoint {
            vnc_url: format!("vnc://127.0.0.1:{port}"),
            ws_url: published("6080/tcp").map(|p| format!("ws://127.0.0.1:{p}/websockify")),
            password: self.vnc_password.clone(),
        })
    }
}

/// 本地 Docker 后端 = Docker 控制面 + 共享 envd 数据面。
pub type DockerEnv = EnvdBackedEnv<DockerControl>;

/// [`DockerEnv::create_reporting`] 的结果：上层据此判断要不要提示「运行环境已重建」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateOutcome {
    /// 之前没有这个容器，这次是首次创建。
    Created,
    /// 复用了规格一致的运行中容器（应用重启后认回），容器里的东西都还在。
    Reused,
    /// 之前有容器，但它被销毁后重建了（停了 / 规格变了 / 里面 envd 已死）。
    Rebuilt,
}

impl DockerEnv {
    #[cfg(test)]
    pub(crate) fn fake_for_tests(container: &str) -> Self {
        // 替身不连真实容器：默认按「在跑」登记，避免存活校验打到真实 docker。
        // 需要模拟被 stop / OOM 的用例用 [`set_fake_container_running`] 覆盖。
        set_fake_container_running(container, true);
        EnvdBackedEnv::new(
            DockerControl {
                container: container.to_string(),
                tier: super::provider::Tier::Desktop,
                vnc_password: None,
            },
            stub_dataplane(EnvKind::Desktop, Capabilities::desktop()),
        )
    }

    pub fn attach(spec: DockerSpec) -> Result<Option<Self>> {
        if spec.tier != super::provider::Tier::Desktop {
            return Ok(None);
        }
        let container = spec.container.clone();
        if !Self::container_running(&container) {
            return Ok(None);
        }
        // 镜像 ID 是内容寻址：重建镜像后 ID 变 → 指纹变 → 认不回旧容器。
        // 取不到（镜像被删 / inspect 失败）回落镜像名，交给创建路径处理。
        let image_id = resolve_image_id("docker", &spec.image, DOCKER_LIFECYCLE_TIMEOUT);
        let fingerprint = spec.fingerprint(image_id.as_deref());
        if Self::container_fingerprint(&container).as_deref() != Some(fingerprint.as_str()) {
            return Ok(None);
        }
        let workspace_host = crate::env::mounts::data_host_from_mounts(&spec.mounts)
            .context("docker: 挂载计划里没有 home 对应的宿主目录")?;
        log::info!(
            "docker: attach container={} host data={}",
            container,
            workspace_host.display()
        );
        let dataplane = connect_dataplane("docker", &container, &spec, DOCKER_LIFECYCLE_TIMEOUT)?;
        Ok(Some(EnvdBackedEnv::new(
            DockerControl {
                vnc_password: Self::container_vnc_password(&container),
                container,
                tier: spec.tier,
            },
            dataplane,
        )))
    }

    /// 恢复一个**已停止**的容器：`docker start` + 重连 envd（容器层里的东西都还在）。
    ///
    /// 返回 `Ok(None)` = 「没什么可恢复的」：容器不存在、还在跑、或规格指纹已经变了
    /// （换镜像 / 换档位 / 换挂载）。这几种情况调用方继续走
    /// [`Self::create_reporting`]，它会按需 `rm -f` 后重建。
    ///
    /// 返回 `Err` = 「本来可以恢复，但 `docker start` 或等 envd 就绪失败」：调用方据此
    /// 退回销毁重建，用户不会卡在死容器上。
    pub fn resume(spec: DockerSpec) -> Result<Option<Self>> {
        Self::resume_with("docker", spec, connect_dataplane)
    }

    /// [`Self::resume`] 的实现；`program` / `connect` 只为测试替身留口
    /// （生产恒为 `"docker"` + [`connect_dataplane`]）。
    fn resume_with(
        program: &str,
        spec: DockerSpec,
        connect: impl FnOnce(&str, &str, &DockerSpec, Duration) -> Result<EnvdEnv>,
    ) -> Result<Option<Self>> {
        let container = spec.container.clone();
        match container_state_with_program(program, &container) {
            ContainerState::Stopped => {}
            // 不存在（没得恢复）或还在跑（该走复用判定，不该从这里过）。
            ContainerState::Missing | ContainerState::Running => return Ok(None),
        }
        // 规格变了就别恢复：旧容器里是旧镜像 / 旧挂载，起来也不是用户要的环境。
        let image_id = resolve_image_id(program, &spec.image, DOCKER_LIFECYCLE_TIMEOUT);
        let fingerprint = spec.fingerprint(image_id.as_deref());
        if container_fingerprint_with_program(program, &container).as_deref()
            != Some(fingerprint.as_str())
        {
            log::info!("docker: 容器 {container} 的规格指纹不匹配，不恢复（交给重建路径）");
            return Ok(None);
        }
        log::info!("docker: 恢复已停止的容器 container={container}");
        let out = run_docker_cmd(program, &["start", &container], DOCKER_LIFECYCLE_TIMEOUT)
            .context("docker start")?;
        if !out.status.success() {
            bail!(
                "docker start 失败: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        forget_container_alive(&container);
        let dataplane = connect(program, &container, &spec, DOCKER_LIFECYCLE_TIMEOUT)?;
        let vnc_password = if spec.tier == super::provider::Tier::Desktop {
            container_vnc_password_with_program(program, &container)
        } else {
            None
        };
        let env = EnvdBackedEnv::new(
            DockerControl {
                container: container.clone(),
                tier: spec.tier,
                vnc_password,
            },
            dataplane,
        );
        if env.control().tier == super::provider::Tier::Desktop {
            if let Err(error) = env.wait_until_desktop_ready() {
                bail!("docker: 容器 {container} 已 start 但桌面没起来（{error:#}）");
            }
        }
        log::info!("docker: 容器 {container} 已恢复（docker start，未重建）");
        Ok(Some(env))
    }

    pub(crate) fn with_workdir(&self, workdir: PathBuf) -> Self {
        self.with_dataplane(self.dataplane().with_workspace_root(workdir))
    }

    /// 建容器（或复用规格一致的现有容器）。
    ///
    /// 入口先做一次引擎探活（[`DOCKER_ENGINE_PROBE_TIMEOUT`]）：引擎假活时立刻失败，
    /// 不让用户白等整个 [`DOCKER_CREATE_DEADLINE`]。
    ///
    /// 整段创建受 [`DOCKER_CREATE_DEADLINE`] 约束：引擎无响应时不会一条命令一条命令地
    /// 各等 30s，而是在总预算耗尽时立刻失败，并把半成品容器丢掉。
    pub fn create(spec: DockerSpec) -> Result<Self> {
        Ok(Self::create_reporting(spec)?.0)
    }

    /// 同 [`Self::create`]，并报告这次是「新建 / 复用 / 重建」。
    ///
    /// 回合开始的提示靠它区分：**只有重建**才该告诉用户「容器里的程序没了」；
    /// 首次创建、以及应用重启后认回原容器都不该弹。
    pub fn create_reporting(spec: DockerSpec) -> Result<(Self, CreateOutcome)> {
        Self::create_using(spec, CreateBudget::new(DOCKER_CREATE_DEADLINE))
    }

    /// 与 [`Self::create`] 同一路径，只是预算由调用方给（测试注入替身 docker 用）。
    fn create_using(spec: DockerSpec, budget: CreateBudget) -> Result<(Self, CreateOutcome)> {
        let container = spec.container.clone();
        // 先探引擎：假活时第一条控制面命令就会吃光总预算，用户干等 30 秒才看到
        // 「容器创建超时」。探不通直接返回（此时还没建任何东西，不需要清理）。
        probe_engine(&budget.program, DOCKER_ENGINE_PROBE_TIMEOUT)?;
        let created = Self::create_within(spec, &budget);
        if let Err(err) = &created {
            if err.downcast_ref::<DockerTimeout>().is_some() {
                Self::discard_partial_container(&container, &budget);
            }
        }
        created
    }

    /// 失败收尾：半成品 / 就绪失败的容器不能留着。
    ///
    /// 清理只拿总预算里**预留**的那点时间——否则又会 `rm` 等 30s，总时长翻倍。
    fn discard_partial_container(container: &str, budget: &CreateBudget) {
        let slice = budget.cleanup_slice();
        if slice.is_zero() {
            log::warn!("docker: 已无清理预算，跳过删除容器 {container}");
            return;
        }
        log::warn!("docker: 丢弃容器 {container}（预算 {slice:?}）");
        let _ = run_docker_cmd(&budget.program, &["rm", "-f", container], slice);
    }

    /// `create` 的本体：所有控制面命令共享 `budget`，任一条吃光预算即报「容器创建超时」。
    ///
    /// `may_rebuild` = 就绪失败时允许「销毁后重建一次」：只有**复用**来的容器才给
    /// 这个额度（容器在跑、里面 envd 已死是最常见的坏状态，重建能自愈）。重建本身
    /// 走 [`Self::create_within_inner`] 并关掉额度，深度恒为 1。
    fn create_within(spec: DockerSpec, budget: &CreateBudget) -> Result<(Self, CreateOutcome)> {
        Self::create_within_inner(spec, budget, true)
    }

    fn create_within_inner(
        spec: DockerSpec,
        budget: &CreateBudget,
        may_rebuild: bool,
    ) -> Result<(Self, CreateOutcome)> {
        let workspace_host = crate::env::mounts::data_host_from_mounts(&spec.mounts)
            .context("docker: 挂载计划里没有 home 对应的宿主目录")?;
        log::info!(
            "docker: create container={} host data={}",
            spec.container,
            workspace_host.display()
        );

        // 创建 / 复用判定前读一次镜像 ID（内容寻址：重建镜像 → ID 变 → 指纹变
        // → 复用判定失败 → `rm -f` 旧容器 + 用新镜像重建）。
        // 拿不到就回落镜像名，不在这里报错——`docker run` 会给出明确错误。
        let image_id = resolve_image_id(
            &budget.program,
            &spec.image,
            budget.slice(DOCKER_LIFECYCLE_TIMEOUT),
        );
        let fingerprint = spec.fingerprint(image_id.as_deref());
        let container = spec.container.as_str();
        let running = Self::container_running_within(container, budget)?;
        let existing_fingerprint = Self::container_fingerprint_within(container, budget)?;
        let reusable = running && existing_fingerprint.as_deref() == Some(fingerprint.as_str());
        // 不能复用、但容器记录还在（停了 / 规格变了）→ 这次是**重建**：容器层里
        // 装过的东西会没。容器根本不存在才是首次创建。
        let outcome = create_outcome(reusable, existing_fingerprint.is_some());

        let vnc_password = if spec.tier == super::provider::Tier::Desktop {
            if reusable {
                Self::container_vnc_password_within(container, budget)?
            } else {
                spec.vnc_password
                    .clone()
                    .or_else(|| Some(DockerSpec::random_vnc_password()))
            }
        } else {
            None
        };

        if !reusable {
            let _ = lifecycle_step(container, budget, &["rm", "-f", container]);

            // 容器以 `USER=pointer` 跑，bind 进来的 home 却是服务端（root）建的：
            // 容器里 `mkdir .config` 直接 Permission denied，entrypoint 的 `set -e`
            // 让容器 exit 1。创建前把可写挂载的属主对齐到容器用户（失败只记日志）。
            ensure_writable_mounts(&spec, image_id.as_deref(), budget);

            // 容器里 Chrome 的 setuid sandbox 要建 user namespace；Docker 默认 seccomp
            // profile 在 Ubuntu 上把它拦掉（"Failed to move to new namespace"）。
            // 探测（在容器内跑 `unshare --user true`）不支持才放开 seccomp。
            let seccomp_unconfined = relax_seccomp_for_userns(&spec, image_id.as_deref(), budget);

            // 界面语言由镜像构建时定死（docker/base.Dockerfile 的 ENV），这里不注入。
            let mut args = run_args(
                &spec,
                &fingerprint,
                vnc_password.as_deref(),
                true,
                seccomp_unconfined,
            );
            let mut out = lifecycle_step(container, budget, &as_arg_refs(&args))?;

            if !out.status.success() && spec.disk_mb.is_some() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
                if stderr.contains("storage-opt") || stderr.contains("storage option") {
                    log::warn!(
                        "docker: 当前平台不支持 --storage-opt size（磁盘限制不生效），已按不限磁盘创建容器"
                    );
                    let _ = lifecycle_step(container, budget, &["rm", "-f", container]);
                    args = run_args(
                        &spec,
                        &fingerprint,
                        vnc_password.as_deref(),
                        false,
                        seccomp_unconfined,
                    );
                    out = lifecycle_step(container, budget, &as_arg_refs(&args))?;
                }
            }

            if !out.status.success() {
                bail!(
                    "docker run 失败: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }

        // 端口查询也算创建的一部分：引擎 wedged 时 `docker port` 同样会挂住。
        let port_timeout = budget.slice(DOCKER_LIFECYCLE_TIMEOUT);
        if port_timeout.is_zero() {
            return Err(DockerTimeout(create_timeout_message(container)).into());
        }
        let dataplane =
            match connect_dataplane(&budget.program, &spec.container, &spec, port_timeout) {
                Ok(dataplane) => dataplane,
                Err(error) => {
                    return Self::recover_ready_failure(spec, budget, reusable, may_rebuild, error);
                }
            };
        let env = EnvdBackedEnv::new(
            DockerControl {
                container: spec.container.clone(),
                tier: spec.tier,
                vnc_password,
            },
            dataplane,
        );
        if env.control().tier == super::provider::Tier::Desktop {
            if let Err(error) = env.wait_until_desktop_ready() {
                return Self::recover_ready_failure(spec, budget, reusable, may_rebuild, error);
            }
        }
        Ok((env, outcome))
    }

    /// 容器已经建好（或复用）但数据面 / 桌面没就绪：先销毁，别留「在跑但用不了」的残骸。
    ///
    /// 复用来的容器多半是「容器还在、里面的 envd 已经死了」——销毁后按当前规格
    /// **重建一次**，这条路径能自愈，不用等人工 `docker rm`。新建的容器刚起就
    /// 起不来，重建没有意义，直接把原始错误抛给调用方。
    ///
    /// 重建受同一个总预算约束：预算不足时按超时失败，不会再多等一轮。
    fn recover_ready_failure(
        spec: DockerSpec,
        budget: &CreateBudget,
        reusable: bool,
        may_rebuild: bool,
        error: anyhow::Error,
    ) -> Result<(Self, CreateOutcome)> {
        let container = spec.container.clone();
        Self::discard_partial_container(&container, budget);
        if !(reusable && may_rebuild) {
            return Err(error);
        }
        log::warn!("docker: 复用容器 {container} 但就绪失败（{error:#}）→ 销毁后重建一次");
        // 复用来的容器被销毁重来：对用户就是「重建」，容器层里的东西已经没了。
        Self::create_within_inner(spec, budget, false)
            .map(|(env, _)| (env, CreateOutcome::Rebuilt))
    }

    fn published_port(&self, container_port: &str) -> Option<u16> {
        published_port_for(&self.control().container, container_port)
    }

    pub fn vnc_endpoint(&self) -> Option<String> {
        let port = self.published_port("5900/tcp")?;
        Some(format!("vnc://127.0.0.1:{port}"))
    }

    pub fn ws_endpoint(&self) -> Option<String> {
        let port = self.published_port("6080/tcp")?;
        Some(format!("ws://127.0.0.1:{port}/websockify"))
    }

    fn wait_until_desktop_ready(&self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let out = self.dataplane().exec(
                &["xdpyinfo".into()],
                ExecOptions::new()
                    .with_cwd("/")
                    .with_timeout(Duration::from_secs(3)),
            );
            if matches!(out, Ok(o) if o.success()) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "docker: 容器 {} 的 Xvfb 10 秒内没起来（DISPLAY=:99 不可用）",
                    self.control().container
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn container_name(&self) -> &str {
        &self.control().container
    }



    /// 清掉上次进程留下的沙箱容器：只认 `exited` / `created`。
    ///
    /// `running` 的容器必须保留——服务端重启后要复用（容器里是用户状态）。
    pub fn cleanup_orphans() {
        cleanup_orphans_with("docker", crate::env::sandbox_last_used::production());
    }

    fn container_fingerprint(name: &str) -> Option<String> {
        container_fingerprint_with_program("docker", name)
    }

    /// 预算版：超时以 [`DockerTimeout`] 冒泡，`create` 会翻成「容器创建超时」。
    fn container_fingerprint_within(name: &str, budget: &CreateBudget) -> Result<Option<String>> {
        let out = lifecycle_step(
            name,
            budget,
            &[
                "inspect",
                "-f",
                "{{index .Config.Labels \"pointer.spec\"}}",
                name,
            ],
        )?;
        Ok(fingerprint_of(&out))
    }

    pub fn exists(container: &str) -> bool {
        matches!(
            docker_lifecycle(&["inspect", "-f", "{{.Id}}", container]),
            Ok(o) if o.status.success()
        )
    }

    fn container_running(name: &str) -> bool {
        #[cfg(test)]
        if let Some(running) = fake_running_override(name) {
            return running;
        }
        container_running_with_program("docker", name)
    }

    /// 带 5 秒缓存的存活探测：`env_for_conversation` / `env_for_user` 每次取环境都会
    /// 问一次（约 30ms 一条 `docker inspect`），提示词构建、工具分派都走这条路。
    /// docker daemon 卡死时那条命令会一直阻塞到超时（30s），缓存把重复探测压成一次。
    ///
    /// 只缓存「在跑」：死容器必须立刻判死（否则会继续把命令打过去）；代价是最多晚
    /// 5 秒发现容器已死。
    fn container_running_cached(name: &str) -> bool {
        #[cfg(test)]
        if let Some(running) = fake_running_override(name) {
            // 测试替身不进缓存：否则同一个容器名的用例会互相污染。
            return running;
        }
        container_running_cached_with("docker", name)
    }

    fn container_running_within(name: &str, budget: &CreateBudget) -> Result<bool> {
        let out = lifecycle_step(name, budget, &["inspect", "-f", "{{.State.Running}}", name])?;
        Ok(out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true")
    }

    fn container_vnc_password(name: &str) -> Option<String> {
        container_vnc_password_with_program("docker", name)
    }

    fn container_vnc_password_within(name: &str, budget: &CreateBudget) -> Result<Option<String>> {
        let out = lifecycle_step(
            name,
            budget,
            &[
                "inspect",
                "-f",
                "{{range .Config.Env}}{{println .}}{{end}}",
                name,
            ],
        )?;
        Ok(vnc_password_of(&out))
    }
}

/// 这次 create 属于「首次创建 / 认回原容器 / 重建」哪一种。
///
/// `existed_before` 取自容器记录的规格标签：容器还在（哪怕停了 / 规格不符）就有值，
/// 容器根本不存在才是 `false`。
fn create_outcome(reusable: bool, existed_before: bool) -> CreateOutcome {
    match (reusable, existed_before) {
        (true, _) => CreateOutcome::Reused,
        (false, true) => CreateOutcome::Rebuilt,
        (false, false) => CreateOutcome::Created,
    }
}

/// 清理残留沙箱容器（`program` 只为测试替身留口，生产恒为 `"docker"`）。
///
/// 只处理 `exited` / `created`：`running` 的容器是服务端重启后要复用的会话状态。
/// **有使用记录的已停止容器也保留**——它们是「先停后删」里的可恢复容器，
/// `docker start` 秒级回来，容器层里的东西都还在；删容器只由磁盘压力触发。
/// 失败只告警，不阻塞调用方（启动路径不该因为清理失败而起不来）。
fn cleanup_orphans_with(program: &str, store: &crate::env::sandbox_last_used::LastUsedStore) {
    let out = run_docker_cmd(
        program,
        &[
            "ps",
            "-a",
            "--filter",
            "name=pointer-sbx-",
            "--filter",
            "status=exited",
            "--filter",
            "status=created",
            "--format",
            "{{.Names}}",
        ],
        DOCKER_LIFECYCLE_TIMEOUT,
    );
    let out = match out {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            log::warn!(
                "docker: 查询残留沙箱失败（退出码 {:?}）：{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return;
        }
        Err(error) => {
            log::warn!("docker: 查询残留沙箱失败：{error:#}");
            return;
        }
    };
    for name in String::from_utf8_lossy(&out.stdout).lines() {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        // 有使用记录的已停止容器是**可恢复**的（`docker start` 秒级回来），
        // 不能当垃圾清掉：删容器只在磁盘压力下发生（见 `session_env::reclaim_*`）。
        if store.last_used(name).is_some() {
            log::info!("docker: 保留已停止容器 {name}（有使用记录，可按需 docker start 恢复）");
            continue;
        }
        log::info!("docker: 清理残留沙箱容器 {name}");
        if let Err(error) =
            run_docker_cmd(program, &["rm", "-f", name], DOCKER_LIFECYCLE_TIMEOUT)
        {
            log::warn!("docker: 清理残留沙箱容器 {name} 失败：{error:#}");
        }
    }
}

fn published_port_for(container: &str, container_port: &str) -> Option<u16> {
    published_port_within("docker", container, container_port, DOCKER_LIFECYCLE_TIMEOUT)
        .ok()
        .flatten()
}

/// `Ok(None)` = 容器在但没映射这个端口；`Err` = 命令本身跑不起来 / 超时。
///
/// `program` 只为测试替身留口（生产恒为 `"docker"`）：就绪失败路径的单测不能
/// 真去问宿主上的 docker 要端口。
fn published_port_within(
    program: &str,
    container: &str,
    container_port: &str,
    timeout: Duration,
) -> Result<Option<u16>> {
    let out = run_docker_cmd(program, &["port", container, container_port], timeout)?;
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .next()
        .and_then(|line| line.trim().rsplit(':').next())
        .and_then(|port| port.trim().parse().ok()))
}


fn tier_kind(tier: super::provider::Tier) -> EnvKind {
    match tier {
        super::provider::Tier::Local => EnvKind::Local,
        super::provider::Tier::Headless => EnvKind::Headless,
        super::provider::Tier::Desktop => EnvKind::Desktop,
    }
}

/// 容器内命令的默认环境。
///
/// envd 以 root 启动，子进程沿用它的 `HOME=/root`，但命令实际以 `pointer`
/// 身份执行（文件属主是 pointer）。不显式给 HOME，`~` 就指向 /root，
/// 用户级缓存（npm / pip / git config）全会写到容器层，重建即丢。
///
/// 另外 envd 的 `Process/Start` 只用请求里的 `envs`，**不继承容器 ENV**：
/// 镜像里构建时写死的 `LANG` / `LC_ALL` / `LANGUAGE` / `POINTER_UI_LANG`
/// 必须由调用方透传进来，否则终端里的命令会退回 POSIX/C locale。
fn base_default_env(
    tier: super::provider::Tier,
    locale_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert("HOME".to_string(), crate::env::mounts::GUEST_HOME.to_string());
    env.insert("USER".to_string(), "pointer".to_string());
    env.insert("LOGNAME".to_string(), "pointer".to_string());
    if tier == super::provider::Tier::Desktop {
        env.insert("DISPLAY".to_string(), ":99".to_string());
    }
    for key in LOCALE_ENV_KEYS {
        if let Some(value) = locale_env.get(key).filter(|v| !v.is_empty()) {
            env.insert(key.to_string(), value.clone());
        }
    }
    env
}

const LOCALE_ENV_KEYS: [&str; 4] = ["LANG", "LC_ALL", "LANGUAGE", "POINTER_UI_LANG"];

/// 从 `docker inspect --format '{{range .Config.Env}}{{println .}}{{end}}'`
/// 的输出里挑出 locale 变量；空值不传（避免覆盖 envd 默认行为）。
fn parse_locale_env(stdout: &str) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for line in stdout.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        if LOCALE_ENV_KEYS.contains(&key) && !value.is_empty() {
            env.insert(key.to_string(), value.to_string());
        }
    }
    env
}

/// 读取容器 `Config.Env` 里的 locale（镜像构建时由 `POINTER_SANDBOX_LANG`
/// 写进 `ENV`）。失败只告警并返回空表：不能因为读不到语言变量就阻断连接。
fn container_locale_env(program: &str, name: &str, timeout: Duration) -> BTreeMap<String, String> {
    let out = match run_docker_cmd(
        program,
        &[
            "inspect",
            "-f",
            "{{range .Config.Env}}{{println .}}{{end}}",
            name,
        ],
        timeout,
    ) {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            log::warn!(
                "docker: 读取容器 {name} 的 locale 失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return BTreeMap::new();
        }
        Err(error) => {
            log::warn!("docker: 读取容器 {name} 的 locale 失败：{error:#}");
            return BTreeMap::new();
        }
    };
    parse_locale_env(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(test)]
fn stub_dataplane(kind: EnvKind, capabilities: Capabilities) -> EnvdEnv {
    EnvdEnv::stub_for_tests(EnvdEnvSpec {
        envd_url: "http://127.0.0.1:9".into(),
        // 假容器约定 workspace 根为 `~/.pointer/workspaces`（见 prompt_workspace_root 测试）。
        workspace_root: PathBuf::from(crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT),
        skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
        home_root: PathBuf::from(crate::env::mounts::GUEST_HOME),
        data_root: PathBuf::from(crate::workspace_resolve::SANDBOX_DATA_ROOT),
        path_map: PathMap::new(Vec::new()),
        kind,
        capabilities,
        enforce_guest_map: true,
        // 镜像固定为 Linux 沙箱，不必再探一次。
        guest_os_hint: Some("Linux"),
        default_env: BTreeMap::new(),
        guest_user: Some("pointer".to_string()),
    })
}

fn connect_dataplane(
    program: &str,
    container: &str,
    spec: &DockerSpec,
    port_timeout: Duration,
) -> Result<EnvdEnv> {
    let container = container.to_string();
    let program = program.to_string();
    let workdir = spec.workdir.clone();
    let mounts = spec.mounts.clone();
    let tier = spec.tier;
    super::run_blocking(move || {
        let port = published_port_within(
            &program,
            &container,
            &format!("{ENVD_PORT}/tcp"),
            port_timeout,
        )?
        .ok_or_else(|| {
            anyhow!(
                "docker: 容器 {container} 未映射 envd 端口 {ENVD_PORT}（规格过旧？会在下次 create 重建）"
            )
        })?;
        let url = format!("http://127.0.0.1:{port}");
        log::info!("docker: connecting envd dataplane container={container} url={url}");
        let locale_env = container_locale_env(&program, &container, port_timeout);
        if !locale_env.is_empty() {
            log::info!("docker: container locale env={locale_env:?}");
        }
        let default_env = base_default_env(tier, &locale_env);
        let kind = tier_kind(tier);
        let capabilities = match tier {
            super::provider::Tier::Desktop => Capabilities::desktop(),
            _ => Capabilities::headless(),
        };
        EnvdEnv::connect(EnvdEnvSpec {
            envd_url: url,
            workspace_root: workdir,
            skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
            home_root: PathBuf::from(crate::env::mounts::GUEST_HOME),
            data_root: PathBuf::from(crate::workspace_resolve::SANDBOX_DATA_ROOT),
            path_map: PathMap::new(mounts),
            kind,
            capabilities,
            enforce_guest_map: true,
            // 镜像固定为 Linux 沙箱，不必再探一次。
            guest_os_hint: Some("Linux"),
            default_env,
            guest_user: Some("pointer".to_string()),
        })
    })
}

/// 测试替身：容器存活判定的显式覆盖（按容器名）。
///
/// `fake_for_tests` 造的实例不会真的起容器，构造时按「在跑」登记；需要模拟
/// 「被 `docker stop` / OOM 杀掉」的用例调 [`set_fake_container_running`] 改成 false。
#[cfg(test)]
fn fake_running_overrides() -> &'static parking_lot::Mutex<BTreeMap<String, bool>> {
    static OVERRIDES: std::sync::OnceLock<parking_lot::Mutex<BTreeMap<String, bool>>> =
        std::sync::OnceLock::new();
    OVERRIDES.get_or_init(|| parking_lot::Mutex::new(BTreeMap::new()))
}

#[cfg(test)]
fn fake_running_override(container: &str) -> Option<bool> {
    fake_running_overrides().lock().get(container).copied()
}

#[cfg(test)]
pub(crate) fn set_fake_container_running(container: &str, running: bool) {
    fake_running_overrides()
        .lock()
        .insert(container.to_string(), running);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Environment;

    #[test]
    fn docker_guest_os_is_the_image_constant() {
        // Docker 镜像固定：不探测、不发起请求，直接给常量。
        let env = stub_dataplane(EnvKind::Headless, Capabilities::headless());
        assert_eq!(env.guest_os(), "Linux");
    }

    #[test]
    fn container_name_is_docker_safe() {
        let name = DockerSpec::container_name_for("9df6e0c2-f409-43b2-8e52-087c7479607d");
        assert_eq!(name, "pointer-sbx-9df6e0c2-f409-43b2-8e52-087c7479607d");
        let weird = DockerSpec::container_name_for("a/b:c d");
        assert!(!weird.contains('/') && !weird.contains(':') && !weird.contains(' '));
    }

    #[test]
    fn spec_fingerprint_covers_resource_limits() {
        let base = DockerSpec {
            container: "c1".into(),
            image: "img".into(),
            mounts: Vec::new(),
            workdir: crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT.into(),
            tier: crate::env::provider::Tier::Headless,
            cpus: Some(2.0),
            memory_mb: Some(4096),
            disk_mb: Some(10240),
            vnc_password: None,
        };
        let mut tighter = base.clone();
        tighter.memory_mb = Some(1024);
        assert_ne!(base.fingerprint(None), tighter.fingerprint(None));
    }

    /// 核心回归：镜像**名字**不变、内容重建（ID 变）→ 指纹必须变。
    ///
    /// 事故现场：改了 `docker/` 下的文件、重建 `pointer-sandbox-desktop:latest`
    /// 之后，指纹只 hash 名字所以没变 → 旧容器被复用 → 用户看到的还是旧桌面。
    #[test]
    fn image_id_changes_fingerprint_even_when_name_is_unchanged() {
        let spec = spec_for_args();
        let old = spec.fingerprint(Some("sha256:1111111111111111111111111111111111111111"));
        let rebuilt = spec.fingerprint(Some("sha256:2222222222222222222222222222222222222222"));
        assert_ne!(old, rebuilt, "同名字不同镜像 ID 必须算出不同指纹");
        assert_eq!(spec.image, spec_for_args().image, "前提：镜像名没变");
    }

    /// 同一镜像 ID 多次计算稳定（容器复用判定不能抖）。
    #[test]
    fn fingerprint_is_stable_for_the_same_image_id() {
        let spec = spec_for_args();
        let id = Some("sha256:3333333333333333333333333333333333333333");
        assert_eq!(spec.fingerprint(id), spec.fingerprint(id));
        assert_eq!(spec.fingerprint(id), spec_for_args().fingerprint(id));
    }

    /// ID 拿不到（镜像还没构建 / inspect 失败）回落镜像名：不 panic，且与
    /// 「有 ID」的指纹不同（不会误判成同一份内容）。
    #[test]
    fn fingerprint_falls_back_to_image_name_without_id() {
        let spec = spec_for_args();
        let by_name = spec.fingerprint(None);
        assert_eq!(by_name, spec.fingerprint(None), "回落路径也必须稳定");
        assert_eq!(by_name, spec.fingerprint(Some("   ")), "空 ID 视同拿不到");
        assert_ne!(
            by_name,
            spec.fingerprint(Some("sha256:4444444444444444444444444444444444444444")),
            "名字回落的指纹不能和有 ID 的指纹撞车"
        );

        // 回落时镜像名照旧参与哈希：换镜像名仍然要重建。
        let mut other = spec.clone();
        other.image = "pointer-sandbox-other:latest".into();
        assert_ne!(by_name, other.fingerprint(None));
    }

    /// `docker image inspect --format {{.Id}}` 的输出带换行：解析要 trim。
    #[test]
    #[cfg(unix)]
    fn resolve_image_id_trims_inspect_output() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(dir.path(), "echo 'sha256:abc123'");
        let id = resolve_image_id(
            docker.to_str().unwrap(),
            "pointer-sandbox-headless:latest",
            DOCKER_LIFECYCLE_TIMEOUT,
        );
        assert_eq!(id.as_deref(), Some("sha256:abc123"));
    }

    /// inspect 失败（镜像还没构建）→ `None`，不 panic、不冒错：创建流程继续，
    /// 由后续 `docker run` 报「镜像不存在」。
    #[test]
    #[cfg(unix)]
    fn resolve_image_id_returns_none_when_inspect_fails() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(
            dir.path(),
            "echo 'Error: No such image: pointer-sandbox-headless:latest' >&2\nexit 1",
        );
        assert!(
            resolve_image_id(
                docker.to_str().unwrap(),
                "pointer-sandbox-headless:latest",
                DOCKER_LIFECYCLE_TIMEOUT,
            )
            .is_none(),
            "inspect 失败必须回落（None），不能 panic 也不能冒错"
        );

        // 输出为空同样回落。
        let dir = tempfile::tempdir().unwrap();
        let empty = fake_docker_script(dir.path(), "exit 0");
        assert!(resolve_image_id(
            empty.to_str().unwrap(),
            "pointer-sandbox-headless:latest",
            DOCKER_LIFECYCLE_TIMEOUT,
        )
        .is_none());
    }

    /// 预算耗尽时不去 inspect（免得再等一次超时），直接回落镜像名。
    #[test]
    #[cfg(unix)]
    fn resolve_image_id_skips_inspect_when_budget_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!("echo \"$@\" >> '{}'\\nprintf 'sha256:never\\\\n'", calls.display()),
        );
        assert!(resolve_image_id(docker.to_str().unwrap(), "img:latest", Duration::ZERO).is_none());
        assert!(
            !calls.exists(),
            "预算为 0 时不该真的跑 docker image inspect"
        );
    }

    #[test]
    fn capabilities_follow_tier() {
        let headless = EnvdBackedEnv::new(
            DockerControl {
                container: "c".into(),
                tier: super::super::provider::Tier::Headless,
                vnc_password: None,
            },
            stub_dataplane(EnvKind::Headless, Capabilities::headless()),
        );
        assert_eq!(headless.kind(), EnvKind::Headless);
        assert!(!headless.capabilities().desktop);
        assert!(!headless.capabilities().snapshot);

        let container = EnvdBackedEnv::new(
            DockerControl {
                container: "c".into(),
                tier: super::super::provider::Tier::Desktop,
                vnc_password: None,
            },
            stub_dataplane(EnvKind::Desktop, Capabilities::desktop()),
        );
        assert_eq!(container.kind(), EnvKind::Desktop);
        assert!(container.capabilities().desktop);
        // snapshot 位以 Capabilities::desktop() 为准
        assert_eq!(
            container.capabilities().snapshot,
            Capabilities::desktop().snapshot
        );
        assert_eq!(
            DockerSpec::default().tier,
            super::super::provider::Tier::Headless
        );
    }

    #[test]
    fn vnc_password_is_random_and_unambiguous() {
        let a = DockerSpec::random_vnc_password();
        let b = DockerSpec::random_vnc_password();
        assert_eq!(a.len(), 8);
        assert_ne!(a, b);
        for ch in a.chars() {
            assert!(!matches!(ch, '0' | 'O' | '1' | 'l' | 'i'));
            assert!(ch.is_ascii_alphanumeric());
        }
    }

    fn spec_for_args() -> DockerSpec {
        DockerSpec {
            container: "pointer-args".into(),
            image: "pointer-sandbox-headless:latest".into(),
            mounts: vec![super::super::pathmap::Mount::new(
                "/host/home",
                crate::env::mounts::GUEST_HOME,
                false,
            )],
            workdir: crate::workspace_resolve::SANDBOX_WORKSPACES_ROOT.into(),
            tier: super::super::provider::Tier::Headless,
            cpus: Some(2.0),
            memory_mb: Some(2048),
            disk_mb: Some(8192),
            vnc_password: None,
        }
    }

    #[test]
    fn run_args_carry_limits_and_mounts() {
        let spec = spec_for_args();
        let args = run_args(&spec, "abc123", None, true, false).join(" ");
        assert!(args.contains("-v /host/home:/home/pointer"), "{args}");
        assert!(args.contains("--cpus 2"), "{args}");
        assert!(args.contains("--memory 2048m"), "{args}");
        assert!(args.contains("--storage-opt size=8192m"), "{args}");
        assert!(args.contains("--label pointer.spec=abc123"), "{args}");
        // envd 由镜像自带：不能再把宿主文件 bind 进容器（生产客户机上没有它）。
        assert!(!args.contains(&format!(":{GUEST_ENVD_BIN}:ro")), "{args}");
        assert!(args.contains(&format!("-p 127.0.0.1::{ENVD_PORT}")), "{args}");
        assert!(
            args.contains(&format!("sudo -n {GUEST_ENVD_BIN} -isnotfc")),
            "{args}"
        );
        assert!(args.contains("exec sleep infinity"), "{args}");
    }

    #[test]
    fn disk_limit_can_be_dropped_for_unsupported_platforms() {
        let spec = spec_for_args();
        let args = run_args(&spec, "abc123", None, false, false).join(" ");
        assert!(!args.contains("--storage-opt"), "{args}");
        assert!(args.contains("--memory 2048m"), "{args}");
    }

    #[test]
    fn desktop_tier_publishes_vnc_with_password() {
        let mut spec = spec_for_args();
        spec.tier = super::super::provider::Tier::Desktop;
        let args = run_args(&spec, "h", Some("abcd2345"), true, false).join(" ");
        assert!(args.contains("-p 127.0.0.1::5900"), "{args}");
        assert!(args.contains("-p 127.0.0.1::6080"), "{args}");
        assert!(args.contains("-e POINTER_VNC_PASSWORD=abcd2345"), "{args}");
    }

    /// CDP 不发布到宿主：新版 Chrome 只绑容器内 `127.0.0.1`，映射出去也连不上，
    /// 白占一个端口还容易让人以为宿主能直连浏览器。
    #[test]
    fn desktop_tier_does_not_publish_cdp() {
        let mut spec = spec_for_args();
        spec.tier = super::super::provider::Tier::Desktop;
        let args = run_args(&spec, "h", None, true, false).join(" ");
        assert!(!args.contains("9222"), "{args}");
        assert!(!args.contains("0.0.0.0:9222"), "{args}");

        // 无桌面档位没有浏览器，同样不该出现 9222。
        let headless = run_args(&spec_for_args(), "h", None, true, false).join(" ");
        assert!(!headless.contains("9222"), "{headless}");
    }

    /// 界面语言在构建镜像时定死（`docker/base.Dockerfile` 的 ENV），
    /// 建容器不传任何语言环境变量——免得宿主 locale 盖掉镜像默认语言。
    #[test]
    fn run_args_do_not_inject_locale_env() {
        let spec = spec_for_args();
        let args = run_args(&spec, "abc123", None, true, false).join(" ");
        for key in ["LANG=", "LC_ALL=", "LANGUAGE=", "POINTER_UI_LANG="] {
            assert!(!args.contains(key), "不该注入 {key}：{args}");
        }
    }

    /// 桌面端点由 5900 / 6080 的宿主随机端口拼出来。
    /// 命令以 pointer 身份跑，`HOME` 必须是它的 home，不能是 envd 的 /root。
    #[test]
    fn base_default_env_points_home_at_the_sandbox_user() {
        let locale = BTreeMap::new();
        let desktop = base_default_env(super::super::provider::Tier::Desktop, &locale);
        assert_eq!(desktop.get("HOME").map(String::as_str), Some("/home/pointer"));
        assert_eq!(desktop.get("USER").map(String::as_str), Some("pointer"));
        assert_eq!(desktop.get("DISPLAY").map(String::as_str), Some(":99"));

        let headless = base_default_env(super::super::provider::Tier::Headless, &locale);
        assert_eq!(headless.get("HOME").map(String::as_str), Some("/home/pointer"));
        assert!(!headless.contains_key("DISPLAY"), "无桌面档位不该有 DISPLAY");
    }

    /// envd 不继承容器 ENV：镜像构建时写死的 locale 必须显式透传进默认环境。
    #[test]
    fn base_default_env_passes_through_image_locale() {
        let mut locale = BTreeMap::new();
        locale.insert("LANG".into(), "zh_CN.UTF-8".into());
        locale.insert("LC_ALL".into(), "zh_CN.UTF-8".into());
        locale.insert("LANGUAGE".into(), "zh_CN".into());
        locale.insert("POINTER_UI_LANG".into(), "zh-CN".into());

        let env = base_default_env(super::super::provider::Tier::Headless, &locale);
        assert_eq!(env.get("LANG").map(String::as_str), Some("zh_CN.UTF-8"));
        assert_eq!(env.get("LC_ALL").map(String::as_str), Some("zh_CN.UTF-8"));
        assert_eq!(env.get("LANGUAGE").map(String::as_str), Some("zh_CN"));
        assert_eq!(env.get("POINTER_UI_LANG").map(String::as_str), Some("zh-CN"));
    }

    #[test]
    fn parse_locale_env_keeps_only_non_empty_locale_vars() {
        let parsed = parse_locale_env(
            "PATH=/usr/bin\nLANG=zh_CN.UTF-8\nLC_ALL=\nLANGUAGE=zh_CN\nPOINTER_UI_LANG=zh-CN\nHOME=/home/pointer\n",
        );
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed.get("LANG").map(String::as_str), Some("zh_CN.UTF-8"));
        assert_eq!(parsed.get("LANGUAGE").map(String::as_str), Some("zh_CN"));
        assert_eq!(parsed.get("POINTER_UI_LANG").map(String::as_str), Some("zh-CN"));
        assert!(!parsed.contains_key("LC_ALL"));
        assert!(!parsed.contains_key("PATH"));
    }

    #[test]
    #[cfg(unix)]
    fn container_locale_env_reads_docker_inspect_output() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(
            dir.path(),
            "printf 'PATH=/usr/bin\\nLANG=zh_CN.UTF-8\\nLC_ALL=zh_CN.UTF-8\\nLANGUAGE=zh_CN\\nPOINTER_UI_LANG=zh-CN\\n'",
        );
        let env = container_locale_env(
            docker.to_str().unwrap(),
            "pointer-sbx-test",
            DOCKER_LIFECYCLE_TIMEOUT,
        );
        assert_eq!(env.get("LANG").map(String::as_str), Some("zh_CN.UTF-8"));
        assert_eq!(env.get("LC_ALL").map(String::as_str), Some("zh_CN.UTF-8"));
        assert_eq!(env.get("LANGUAGE").map(String::as_str), Some("zh_CN"));
        assert_eq!(env.get("POINTER_UI_LANG").map(String::as_str), Some("zh-CN"));
    }

    #[test]
    fn desktop_endpoint_maps_vnc_and_ws() {
        let control = DockerControl {
            container: "c".into(),
            tier: super::super::provider::Tier::Desktop,
            vnc_password: Some("abcd2345".into()),
        };
        let endpoint = control
            .desktop_endpoint_with(|port| match port {
                "5900/tcp" => Some(5901),
                "6080/tcp" => Some(6081),
                _ => None,
            })
            .expect("desktop 档位应有端点");
        assert_eq!(endpoint.vnc_url, "vnc://127.0.0.1:5901");
        assert_eq!(endpoint.ws_url.as_deref(), Some("ws://127.0.0.1:6081/websockify"));

        // 老镜像没有 websockify：桌面仍可用，只是没有面板内通道。
        let legacy = control
            .desktop_endpoint_with(|port| match port {
                "5900/tcp" => Some(5901),
                _ => None,
            })
            .expect("desktop 档位应有端点");
        assert!(legacy.ws_url.is_none());
    }

    #[test]
    fn light_tier_has_no_desktop_endpoint() {
        let headless = EnvdBackedEnv::new(
            DockerControl {
                container: "c".into(),
                tier: super::super::provider::Tier::Headless,
                vnc_password: Some("abcd2345".into()),
            },
            stub_dataplane(EnvKind::Headless, Capabilities::headless()),
        );
        assert!(headless.desktop_endpoint().is_none());
    }

    /// 假 docker：`exec sleep 60` 模拟引擎 wedged——子进程永远不返回，
    /// 真 `kill` 也只有一个进程要杀（`exec` 替换掉 shell，不留孤儿）。
    #[cfg(unix)]
    fn fake_hung_docker(dir: &Path) -> PathBuf {
        fake_docker_script(dir, "exec sleep 60")
    }

    #[cfg(unix)]
    fn fake_docker_script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("docker");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// 生命周期上限就是 30s：用户拍的是「镜像预构建，拉起容器 30 秒足够」，
    /// 不能悄悄放宽成 180s 那种。
    #[test]
    fn lifecycle_timeout_is_thirty_seconds() {
        assert_eq!(DOCKER_LIFECYCLE_TIMEOUT, Duration::from_secs(30));
    }

    /// 真上限下的行为：挂死的 docker 在 30s 内被杀，错误带命令与超时值。
    ///
    /// 这是 run 卡在 `running` 的根因回归——之前 `Command::output()` 会永久阻塞。
    ///
    /// 真 30s 的杀进程路径由 [`create_fails_within_deadline_when_engine_hangs`] 覆盖
    /// （跑的就是真实常量），这里用小超时跑同一条代码路径，避免全量测试再多等 30s
    /// ——`env::local::tests::exec_*` 会被并行负载抖出假失败（既有问题）。
    #[test]
    #[cfg(unix)]
    fn hung_docker_command_fails_at_lifecycle_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_hung_docker(dir.path());

        let started = Instant::now();
        let err = run_docker_cmd(
            docker.to_str().unwrap(),
            &["inspect", "-f", "{{.State.Running}}", "pointer-sbx-hung"],
            Duration::from_secs(1),
        )
        .expect_err("挂死的 docker 必须超时失败");
        let elapsed = started.elapsed();

        assert!(
            elapsed >= Duration::from_secs(1),
            "不该比上限更早返回: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "超时后必须立刻返回，实际 {elapsed:?}"
        );
        let msg = format!("{err:#}");
        assert!(msg.contains("超时"), "{msg}");
        assert!(msg.contains("1s"), "错误里要有超时值: {msg}");
        assert!(
            msg.contains("docker inspect pointer-sbx-hung"),
            "错误里要有命令: {msg}"
        );
    }

    /// 快测版：同一条杀进程路径，用小超时跑，避免每次 `cargo test` 都等 30s。
    #[test]
    #[cfg(unix)]
    fn hung_docker_command_is_killed_promptly() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_hung_docker(dir.path());

        let started = Instant::now();
        let err = run_docker_cmd(
            docker.to_str().unwrap(),
            &["rm", "-f", "pointer-sbx-hung"],
            Duration::from_millis(300),
        )
        .expect_err("挂死的 docker 必须超时失败");
        assert!(started.elapsed() < Duration::from_secs(5), "{err:#}");
        let msg = format!("{err:#}");
        assert!(msg.contains("300ms"), "错误里要有超时值: {msg}");
        assert!(msg.contains("docker rm pointer-sbx-hung"), "{msg}");
    }

    /// 正常路径不受影响：命令照常返回 stdout / 退出码。
    #[test]
    #[cfg(unix)]
    fn docker_command_success_still_returns_output() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(dir.path(), "printf 'abc123\\n'");

        let out = run_docker_cmd(
            docker.to_str().unwrap(),
            &["inspect", "-f", "{{.Id}}", "pointer-sbx-ok"],
            DOCKER_LIFECYCLE_TIMEOUT,
        )
        .expect("正常命令不该失败");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "abc123");
    }

    /// `docker run` 超时要额外提示「镜像可能未预拉取」，其他命令不掺这句。
    #[test]
    fn timeout_message_hints_unpulled_image_only_for_run() {
        let run = docker_timeout_message(
            "docker",
            &["run", "-d", "--name", "pointer-sbx-x", "img:latest"],
            DOCKER_LIFECYCLE_TIMEOUT,
        );
        assert!(run.contains("docker run pointer-sbx-x"), "{run}");
        assert!(run.contains("镜像可能未预拉取"), "{run}");

        let inspect = docker_timeout_message(
            "docker",
            &["inspect", "-f", "{{.Id}}", "c1"],
            DOCKER_LIFECYCLE_TIMEOUT,
        );
        assert!(!inspect.contains("镜像"), "{inspect}");
        assert!(inspect.contains("docker inspect c1"), "{inspect}");
    }

    /// 错误里的命令名只留动词 + 容器名，不把 `-f` 模板整段抄进去。
    #[test]
    fn command_label_keeps_verb_and_target() {
        assert_eq!(
            docker_cmd_label("docker", &["inspect", "-f", "{{.Id}}", "pointer-sbx-a"]),
            "docker inspect pointer-sbx-a"
        );
        assert_eq!(
            docker_cmd_label(
                "docker",
                &[
                    "ps",
                    "-a",
                    "--filter",
                    "name=pointer-sbx-",
                    "--format",
                    "{{.Names}}"
                ]
            ),
            "docker ps"
        );
        assert_eq!(
            docker_cmd_label("docker", &["port", "c1", "5900/tcp"]),
            "docker port 5900/tcp"
        );
    }

    /// 单条命令拿不到满 30s：总预算里要先给清理留出时间；单条上限仍然生效。
    #[test]
    fn create_budget_reserves_cleanup_and_caps_slices() {
        let budget = CreateBudget::new(DOCKER_CREATE_DEADLINE);
        let slice = budget.slice(DOCKER_LIFECYCLE_TIMEOUT);
        assert!(
            slice <= DOCKER_CREATE_DEADLINE - DOCKER_CREATE_CLEANUP_GRACE,
            "单条命令不能吃掉清理预留: {slice:?}"
        );
        assert!(
            slice >= Duration::from_secs(25),
            "预算不该被莫名其妙扣没: {slice:?}"
        );
        assert!(budget.cleanup_slice() <= DOCKER_CREATE_CLEANUP_GRACE);
        // 单条上限照样生效（不能因为总预算大就把单条放宽）。
        assert_eq!(budget.slice(Duration::from_secs(1)), Duration::from_secs(1));
    }

    /// 预算内的正常命令：照常拿到 stdout / 退出码，不因为加了 deadline 就变味。
    #[test]
    #[cfg(unix)]
    fn budgeted_step_returns_output_for_fast_command() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(dir.path(), "printf 'true\\n'");
        let budget = CreateBudget::with_program(DOCKER_CREATE_DEADLINE, docker.to_str().unwrap());

        let out = lifecycle_step(
            "pointer-sbx-ok",
            &budget,
            &["inspect", "-f", "{{.State.Running}}", "pointer-sbx-ok"],
        )
        .expect("正常命令不该失败");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "true");
    }

    /// 引擎 wedged 时，**整段创建**在总 deadline 内失败。
    ///
    /// 回归：只按单条命令限时的话是 `inspect` 30s → `rm` 30s → `run` 22s，82s 才落 failed。
    /// 现在第一条命令就吃光总预算 → 立刻报「容器创建超时」，清理也只用预留的那点时间。
    ///
    /// 探活（`docker version`）放行，专测「探活通过后引擎在控制面命令上挂死」——
    /// 探活本身失败的情况由 [`create_fails_fast_when_engine_is_zombie`] 覆盖。
    #[test]
    #[cfg(unix)]
    fn create_fails_within_deadline_when_engine_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!(
                "if [ \"$1\" = \"version\" ]; then printf '27.0.0\\n'; exit 0; fi\n\
                 echo \"$@\" >> '{}'\nexec sleep 60",
                calls.display()
            ),
        );
        let mut spec = spec_for_args();
        spec.container = "pointer-sbx-create-hung".into();

        let started = Instant::now();
        let err = DockerEnv::create_using(
            spec,
            CreateBudget::with_program(DOCKER_CREATE_DEADLINE, docker.to_str().unwrap()),
        )
        .expect_err("引擎挂死时创建必须失败");
        let elapsed = started.elapsed();

        assert!(
            elapsed <= Duration::from_secs(35),
            "整段创建必须在 35s 内失败（之前是 82s），实际 {elapsed:?}"
        );
        assert!(
            elapsed >= Duration::from_secs(25),
            "失败得太早，不像撞上了总 deadline: {elapsed:?}"
        );
        let msg = format!("{err:#}");
        assert!(msg.contains("容器创建超时"), "{msg}");
        assert!(msg.contains("30s"), "错误里要有 deadline 值: {msg}");
        assert!(msg.contains("pointer-sbx-create-hung"), "{msg}");

        // 半成品容器要清理；清理自身也受预算约束，不会再多等 30s。
        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(
            log.lines()
                .any(|line| line.starts_with("rm -f pointer-sbx-create-hung")),
            "创建超时后应尝试清理容器，实际调用：{log}"
        );
    }

    /// 假 docker：状态文件代表「容器存在且在跑」；`rm` 删状态、`run -d` 建状态。
    ///
    /// `port` 一律失败 → `connect_dataplane` 报「未映射 envd 端口」（就绪失败里
    /// 最快的一条，不用等 envd `/health` 的 30s 轮询）。
    #[cfg(unix)]
    fn fake_docker_with_state(
        dir: &Path,
        calls: &Path,
        state: &Path,
        fingerprint: &str,
    ) -> PathBuf {
        let body = format!(
            "echo \"$@\" >> '{calls}'\n\
             case \"$1\" in\n\
               version) printf '27.0.0\\n'; exit 0 ;;\n\
               image) printf 'pointer\\n'; exit 0 ;;\n\
               inspect)\n\
                 case \"$3\" in\n\
                   *State.Running*) if [ -f '{state}' ]; then printf 'true\\n'; else printf 'false\\n'; fi; exit 0 ;;\n\
                   *Labels*) if [ -f '{state}' ]; then printf '{fp}\\n'; else printf '<no value>\\n'; fi; exit 0 ;;\n\
                 esac; exit 0 ;;\n\
               run)\n\
                 case \"$*\" in *' -d '*) touch '{state}' ;; esac;\n\
                 printf 'cid\\n'; exit 0 ;;\n\
               port) exit 1 ;;\n\
               rm) rm -f '{state}'; exit 0 ;;\n\
             esac\n\
             exit 0\n",
            calls = calls.display(),
            state = state.display(),
            fp = fingerprint,
        );
        fake_docker_script(dir, &body)
    }

    /// 新建的容器就绪失败 → 删掉，不留「在跑但用不了」的残骸。
    #[test]
    #[cfg(unix)]
    fn ready_failure_discards_the_new_container() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let state = dir.path().join("container.state");
        let mut spec = spec_for_args();
        spec.container = "pointer-sbx-ready-fail".into();
        // 镜像 ID 由替身固定给出 `pointer`：指纹要按它算，复用判定才可能命中。
        let fingerprint = spec.fingerprint(Some("pointer"));
        let docker =
            fake_docker_with_state(dir.path(), &calls, &state, &fingerprint);

        let err = DockerEnv::create_using(
            spec,
            CreateBudget::with_program(DOCKER_CREATE_DEADLINE, docker.to_str().unwrap()),
        )
        .expect_err("envd 端口没映射时创建必须失败");
        let msg = format!("{err:#}");
        assert!(msg.contains("未映射 envd 端口"), "{msg}");

        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        let rm_calls = log
            .lines()
            .filter(|line| line.starts_with("rm -f pointer-sbx-ready-fail"))
            .count();
        assert!(
            rm_calls >= 2,
            "创建前的旧容器清理 + 就绪失败后的销毁都要有，实际：{log}"
        );
        assert!(
            !state.exists(),
            "就绪失败后容器必须被删掉，实际状态文件还在"
        );
    }

    /// 复用容器但 envd 已死 → 销毁并**重建一次**（自愈），不会无限递归。
    #[test]
    #[cfg(unix)]
    fn reused_container_with_dead_envd_is_rebuilt_once() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let state = dir.path().join("container.state");
        // 预置状态：容器已经在跑，且规格指纹一致 → 走「复用」分支。
        std::fs::write(&state, "").unwrap();
        let mut spec = spec_for_args();
        spec.container = "pointer-sbx-reuse-dead".into();
        let fingerprint = spec.fingerprint(Some("pointer"));
        let docker =
            fake_docker_with_state(dir.path(), &calls, &state, &fingerprint);

        let err = DockerEnv::create_using(
            spec,
            CreateBudget::with_program(DOCKER_CREATE_DEADLINE, docker.to_str().unwrap()),
        )
        .expect_err("重建后 envd 仍然不可用时必须失败");
        let msg = format!("{err:#}");
        assert!(msg.contains("未映射 envd 端口"), "{msg}");

        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        let runs = log
            .lines()
            .filter(|line| line.starts_with("run -d "))
            .count();
        assert_eq!(runs, 1, "复用失败后应重建一次（只跑一次 docker run），实际：{log}");
        let rm_calls = log
            .lines()
            .filter(|line| line.starts_with("rm -f pointer-sbx-reuse-dead"))
            .count();
        assert!(rm_calls >= 2, "销毁复用容器 + 重建前的清理，实际：{log}");
        assert!(!state.exists(), "最终失败也要把重建出来的容器删掉");
    }

    /// 「重建」与「首次创建」必须分得开：前者要提示用户，后者不能弹。
    #[test]
    fn create_outcome_separates_rebuild_from_first_creation() {
        assert_eq!(create_outcome(true, false), CreateOutcome::Reused);
        assert_eq!(
            create_outcome(true, true),
            CreateOutcome::Reused,
            "复用命中的容器没被销毁，不算重建"
        );
        assert_eq!(
            create_outcome(false, true),
            CreateOutcome::Rebuilt,
            "容器本来在、这次被销毁重来"
        );
        assert_eq!(
            create_outcome(false, false),
            CreateOutcome::Created,
            "第一次建容器不能算重建（否则每个新会话都弹提示）"
        );
    }

    /// 启动清理只处理 `exited` / `created`，且**有使用记录的保留**（可恢复容器）。
    #[test]
    #[cfg(unix)]
    fn cleanup_orphans_keeps_resumable_stopped_containers() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!(
                "echo \"$@\" >> '{calls}'\n\
                 if [ \"$1\" = \"ps\" ]; then\n\
                   case \"$*\" in\n\
                     *status=running*) printf 'pointer-sbx-running\\n' ;;\n\
                     *) printf 'pointer-sbx-exited\\npointer-sbx-created\\n' ;;\n\
                   esac\n\
                   exit 0\n\
                 fi\n\
                 exit 0",
                calls = calls.display()
            ),
        );
        // `pointer-sbx-exited` 用过（可 docker start 恢复），`pointer-sbx-created`
        // 是建到一半的残骸（没有使用记录）。
        let store =
            crate::env::sandbox_last_used::LastUsedStore::at_path(dir.path().join("last-used.json"));
        store.touch_at("pointer-sbx-exited", crate::env::sandbox_last_used::now_unix());

        cleanup_orphans_with(docker.to_str().unwrap(), &store);

        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(
            log.lines().any(|line| line.starts_with("ps -a")
                && line.contains("status=exited")
                && line.contains("status=created")),
            "查询要同时覆盖 exited / created，实际：{log}"
        );
        assert!(
            !log.lines().any(|line| line == "rm -f pointer-sbx-exited"),
            "有使用记录的已停止容器要保留（可恢复），实际：{log}"
        );
        assert!(
            log.lines().any(|line| line == "rm -f pointer-sbx-created"),
            "建到一半的容器要清理，实际：{log}"
        );
        assert!(
            !log.lines().any(|line| line.contains("pointer-sbx-running")),
            "running 的容器不能删（服务端重启要复用），实际：{log}"
        );
    }

    /// 假 docker：`start` 成功时把 state 文件建起来（= 容器在跑），`rm` 删它。
    ///
    /// `start_ok = false` 模拟 `docker start` 失败（容器里 entrypoint 崩了等）。
    #[cfg(unix)]
    fn fake_docker_with_stopped_container(
        dir: &Path,
        calls: &Path,
        state: &Path,
        fingerprint: &str,
        start_ok: bool,
    ) -> PathBuf {
        let start_body = if start_ok {
            format!("touch '{}'; exit 0", state.display())
        } else {
            "echo 'Error response from daemon: start failed' >&2; exit 1".to_string()
        };
        let body = format!(
            "echo \"$@\" >> '{calls}'\n\
             case \"$1\" in\n\
               version) printf '27.0.0\\n'; exit 0 ;;\n\
               image) printf 'pointer\\n'; exit 0 ;;\n\
               inspect)\n\
                 case \"$3\" in\n\
                   *State.Running*) if [ -f '{state}' ]; then printf 'true\\n'; else printf 'false\\n'; fi; exit 0 ;;\n\
                   *Labels*) printf '{fp}\\n'; exit 0 ;;\n\
                 esac; exit 0 ;;\n\
               start) {start_body} ;;\n\
               run)\n\
                 case \"$*\" in *' -d '*) touch '{state}' ;; esac;\n\
                 printf 'cid\\n'; exit 0 ;;\n\
               port) exit 1 ;;\n\
               rm) rm -f '{state}'; exit 0 ;;\n\
             esac\n\
             exit 0\n",
            calls = calls.display(),
            state = state.display(),
            fp = fingerprint,
            start_body = start_body,
        );
        fake_docker_script(dir, &body)
    }

    /// 测试 3：容器已停止 → `docker start` 原地恢复，**不重建**（不 rm / 不 run）。
    #[test]
    #[cfg(unix)]
    fn resume_starts_stopped_container_without_recreate() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let state = dir.path().join("container.state");
        let mut spec = spec_for_args();
        spec.container = "pointer-sbx-resume".into();
        let fingerprint = spec.fingerprint(Some("pointer"));
        let docker =
            fake_docker_with_stopped_container(dir.path(), &calls, &state, &fingerprint, true);

        let resumed = DockerEnv::resume_with(
            docker.to_str().unwrap(),
            spec,
            |_program, _container, _spec, _timeout| {
                Ok(stub_dataplane(EnvKind::Headless, Capabilities::headless()))
            },
        )
        .expect("恢复路径本身不该报错");

        assert!(resumed.is_some(), "已停止的容器要能恢复");
        assert!(state.exists(), "docker start 之后容器应在跑");
        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(
            log.lines().any(|line| line == "start pointer-sbx-resume"),
            "恢复要走 docker start: {log}"
        );
        assert!(
            !log.lines().any(|line| line.starts_with("rm -f")),
            "恢复不能删容器: {log}"
        );
        assert!(
            !log.lines().any(|line| line.starts_with("run ")),
            "恢复不能重建容器: {log}"
        );
    }

    /// 测试 4：`docker start` 失败 → `resume` 报错，调用方退回销毁重建（rm -f + run）。
    #[test]
    #[cfg(unix)]
    fn resume_failure_falls_back_to_destroy_and_recreate() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let state = dir.path().join("container.state");
        let mut spec = spec_for_args();
        spec.container = "pointer-sbx-resume-fail".into();
        let fingerprint = spec.fingerprint(Some("pointer"));
        let docker =
            fake_docker_with_stopped_container(dir.path(), &calls, &state, &fingerprint, false);

        let error = DockerEnv::resume_with(
            docker.to_str().unwrap(),
            spec.clone(),
            |_program, _container, _spec, _timeout| {
                Ok(stub_dataplane(EnvKind::Headless, Capabilities::headless()))
            },
        )
        .expect_err("docker start 失败要冒泡给调用方");
        assert!(
            format!("{error:#}").contains("docker start 失败"),
            "{error:#}"
        );

        // 调用方的退回路径：按当前规格销毁重建（这里在「未映射 envd 端口」处失败，
        // 但 rm -f 与 run 都已经发出去，足以证明走的是重建而不是恢复）。
        let _ = DockerEnv::create_using(
            spec,
            CreateBudget::with_program(DOCKER_CREATE_DEADLINE, docker.to_str().unwrap()),
        );
        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(
            log.lines()
                .any(|line| line == "rm -f pointer-sbx-resume-fail"),
            "恢复失败要销毁旧容器: {log}"
        );
        assert!(
            log.lines().any(|line| line.starts_with("run ")),
            "恢复失败要按当前规格重建: {log}"
        );
    }

    /// 存活探测有 5 秒缓存：同一容器连续两次只打一次 `docker inspect`。
    ///
    /// 取环境（提示词构建 / 工具分派）每次都会探一次活；没有缓存时 docker daemon
    /// 卡死会把每一次调用都拖到 30s 超时。
    #[test]
    #[cfg(unix)]
    fn alive_probe_is_cached_for_five_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!(
                "echo \"$@\" >> '{calls}'\nprintf 'true\\n'",
                calls = calls.display()
            ),
        );
        let container = "pointer-sbx-alive-cache-unit";
        forget_container_alive(container);
        let program = docker.to_str().unwrap();

        assert!(container_running_cached_with(program, container));
        assert!(container_running_cached_with(program, container));

        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        assert_eq!(
            log.lines().filter(|line| line.contains("inspect")).count(),
            1,
            "5 秒内第二次探测应命中缓存，实际：{log}"
        );
        assert_eq!(DOCKER_ALIVE_CACHE_TTL, Duration::from_secs(5));
        forget_container_alive(container);
    }

    /// 死容器不进缓存：判死必须立刻生效，否则命令会继续打向已停止的容器。
    #[test]
    #[cfg(unix)]
    fn dead_container_is_not_cached() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!(
                "echo \"$@\" >> '{calls}'\nprintf 'false\\n'",
                calls = calls.display()
            ),
        );
        let container = "pointer-sbx-dead-cache-unit";
        forget_container_alive(container);
        let program = docker.to_str().unwrap();

        assert!(!container_running_cached_with(program, container));
        assert!(!container_running_cached_with(program, container));

        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        assert_eq!(
            log.lines().filter(|line| line.contains("inspect")).count(),
            2,
            "死容器不能进缓存，实际：{log}"
        );
        forget_container_alive(container);
    }

    /// 探活上限就是 3 秒：用户口径是「引擎假活 3 秒内报错」，不能悄悄放宽。
    #[test]
    fn engine_probe_timeout_is_three_seconds() {
        assert_eq!(DOCKER_ENGINE_PROBE_TIMEOUT, Duration::from_secs(3));
    }

    /// 健康引擎：`docker version` 给出 Server 版本，探活通过。
    #[test]
    #[cfg(unix)]
    fn probe_engine_passes_when_server_version_present() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(dir.path(), "printf '27.0.0\\n'");

        probe_engine(docker.to_str().unwrap(), DOCKER_ENGINE_PROBE_TIMEOUT)
            .expect("有 Server 版本就该通过");
    }

    /// 引擎没起来（CLI 在、daemon 不在）：报错要带原始 stderr，不吞原因。
    #[test]
    #[cfg(unix)]
    fn probe_engine_reports_daemon_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(
            dir.path(),
            "echo 'Cannot connect to the Docker daemon at unix:///var/run/docker.sock' >&2\nexit 1",
        );

        let err = probe_engine(docker.to_str().unwrap(), DOCKER_ENGINE_PROBE_TIMEOUT)
            .expect_err("daemon 不在时必须失败");
        let msg = format!("{err:#}");
        assert!(msg.contains("Docker 引擎未响应"), "{msg}");
        assert!(msg.contains("请确认 Docker 已启动"), "{msg}");
        assert!(
            msg.contains("Cannot connect to the Docker daemon"),
            "错误里要有原始原因: {msg}"
        );
    }

    /// 引擎假活：命令不返回，探活到上限立刻失败（小超时跑同一条代码路径）。
    #[test]
    #[cfg(unix)]
    fn probe_engine_fails_fast_when_engine_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_hung_docker(dir.path());

        let started = Instant::now();
        let err = probe_engine(docker.to_str().unwrap(), Duration::from_millis(300))
            .expect_err("挂死的引擎必须探活失败");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(5),
            "探活超时后必须立刻返回，实际 {elapsed:?}"
        );
        let msg = format!("{err:#}");
        assert!(msg.contains("Docker 引擎未响应"), "{msg}");
        assert!(msg.contains("300ms"), "错误里要有探活上限: {msg}");
    }

    /// 端到端回归：引擎假活时 `create` 在探活上限内失败，**不吃** 30 秒预算。
    ///
    /// 事故现场：引擎能连不回包，用户发一条消息干等 30 秒才看到「容器创建超时」。
    #[test]
    #[cfg(unix)]
    fn create_fails_fast_when_engine_is_zombie() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!("echo \"$@\" >> '{}'\nexec sleep 60", calls.display()),
        );
        let mut spec = spec_for_args();
        spec.container = "pointer-sbx-engine-zombie".into();

        let started = Instant::now();
        let err = DockerEnv::create_using(
            spec,
            CreateBudget::with_program(DOCKER_CREATE_DEADLINE, docker.to_str().unwrap()),
        )
        .expect_err("引擎假活时创建必须快速失败");
        let elapsed = started.elapsed();

        assert!(
            elapsed >= Duration::from_secs(2),
            "不该跳过探活直接失败: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "探活必须快速失败（远小于 30s 预算），实际 {elapsed:?}"
        );
        let msg = format!("{err:#}");
        assert!(msg.contains("Docker 引擎未响应"), "{msg}");
        assert!(msg.contains("请确认 Docker 已启动"), "{msg}");
        assert!(msg.contains("3s"), "错误里要有探活上限: {msg}");
        // 探活失败时还没建任何东西：不能再去 `rm -f`（那会再等一次超时）。
        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(
            !log.lines().any(|line| line.starts_with("rm -f")),
            "探活失败不该触发清理，实际调用：{log}"
        );
    }

    /// 假 docker：`image inspect` 给 `USER`，`run --entrypoint id` 给 uid/gid。
    #[cfg(unix)]
    fn fake_docker_with_user(dir: &Path, config_user: &str, id_output: &str) -> (PathBuf, PathBuf) {
        let calls = dir.join("calls.log");
        let body = format!(
            "echo \"$@\" >> '{calls}'\n\
             if [ \"$1\" = \"image\" ]; then printf '{config_user}\\n'; exit 0; fi\n\
             printf '{id_output}\\n'",
            calls = calls.display()
        );
        (fake_docker_script(dir, &body), calls)
    }

    /// 容器内用户从镜像解析：`USER pointer` → 进镜像跑一次 `id`。
    #[test]
    #[cfg(unix)]
    fn container_user_comes_from_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let (docker, calls) = fake_docker_with_user(
            dir.path(),
            "pointer",
            "uid=1000(pointer) gid=1000(pointer) groups=1000(pointer),27(sudo)",
        );
        let image = "pointer-sandbox-headless:latest";

        let user = resolve_container_user(
            docker.to_str().unwrap(),
            image,
            image,
            DOCKER_LIFECYCLE_TIMEOUT,
        )
        .expect("应该解析出容器内用户");

        assert_eq!((user.uid, user.gid), (1000, 1000));
        let log = std::fs::read_to_string(&calls).unwrap();
        assert!(
            log.contains(&format!(
                "image inspect --format {{{{.Config.User}}}} {image}"
            )),
            "{log}"
        );
        assert!(
            log.contains(&format!("run --rm --entrypoint id {image} pointer")),
            "{log}"
        );
    }

    /// `USER 1000:1000` 已经写死成数字：不必再起一个临时容器问 `id`。
    #[test]
    #[cfg(unix)]
    fn numeric_image_user_needs_no_id_run() {
        let dir = tempfile::tempdir().unwrap();
        let (docker, calls) = fake_docker_with_user(dir.path(), "1000:1000", "unused");
        let image = "pointer-sandbox-numeric:latest";

        let user = resolve_container_user(
            docker.to_str().unwrap(),
            image,
            image,
            DOCKER_LIFECYCLE_TIMEOUT,
        )
        .expect("数字 uid:gid 应直接可用");

        assert_eq!((user.uid, user.gid), (1000, 1000));
        let log = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(log.lines().count(), 1, "只该查一次 image config：{log}");
    }

    /// 解析结果按镜像缓存：容器反复重建也只付一次临时容器的钱。
    #[test]
    #[cfg(unix)]
    fn container_user_lookup_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let (docker, calls) =
            fake_docker_with_user(dir.path(), "pointer", "uid=1000(pointer) gid=1000(pointer)");
        // 进程级缓存：用独占的镜像名，别和别的用例串。
        let image = "pointer-sandbox-cache-test:latest";
        let program = docker.to_str().unwrap();

        let first = resolve_container_user(program, image, image, DOCKER_LIFECYCLE_TIMEOUT);
        let second = resolve_container_user(program, image, image, DOCKER_LIFECYCLE_TIMEOUT);

        assert_eq!(first, second);
        let log = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            log.lines().count(),
            2,
            "第二次应命中缓存（image inspect + id 各一次）：{log}"
        );
    }

    /// 非 Linux 宿主（Docker Desktop）一个字节都不改：宿主 uid 与容器 uid 不是
    /// 一一对应的，`chmod a+rwX` 只会把用户自己的文件变成全局可写。
    #[test]
    #[cfg(all(unix, not(target_os = "linux")))]
    fn mount_fix_is_inert_off_linux() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = tempfile::tempdir().unwrap();
        let host = dir.path().join("data");
        std::fs::create_dir(&host).unwrap();
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut spec = spec_for_args();
        spec.mounts = vec![super::super::pathmap::Mount::new(
            &host,
            crate::workspace_resolve::SANDBOX_DATA_ROOT,
            false,
        )];

        ensure_writable_mounts(&spec, None, &CreateBudget::new(DOCKER_CREATE_DEADLINE));

        assert_eq!(
            std::fs::symlink_metadata(&host).unwrap().mode() & 0o777,
            0o500,
            "非 Linux 不该动挂载权限"
        );
    }

    /// 探测结论 → 是否放开 seccomp：只有明确「支持」才保留 Docker 默认 profile。
    #[test]
    #[cfg(unix)]
    fn seccomp_relaxation_only_when_userns_is_unavailable() {
        assert!(
            !seccomp_relaxation(Some(true)),
            "能建 userns 就别动 seccomp"
        );
        assert!(seccomp_relaxation(Some(false)));
        assert!(
            seccomp_relaxation(None),
            "探测没结论也按不支持处理：宁多放开一层，也别让 Chrome 起不来"
        );
    }

    /// 探测必须**在容器内**跑：`docker run --rm --entrypoint sh <image> -c 'unshare --user true'`。
    /// 宿主侧的 `unshare` 结果不能当依据（现场就是宿主 0、容器 1）。
    #[test]
    #[cfg(unix)]
    fn userns_probe_runs_inside_the_container() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!("echo \"$@\" >> '{}'\nexit 0", calls.display()),
        );
        let image = "pointer-sandbox-headless:latest";

        let probe = probe_userns(docker.to_str().unwrap(), image, DOCKER_LIFECYCLE_TIMEOUT);

        assert_eq!(probe, Some(true));
        let log = std::fs::read_to_string(&calls).unwrap();
        assert!(
            log.contains(&format!(
                "run --rm --entrypoint sh {image} -c unshare --user true"
            )),
            "探测要在容器里跑 unshare，且绕开镜像 entrypoint：{log}"
        );
    }

    /// 退出码非 0（seccomp 拒绝 / 镜像里没有 unshare）→ 判定不支持。
    #[test]
    #[cfg(unix)]
    fn userns_probe_reads_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_docker_script(
            dir.path(),
            "echo 'unshare: unshare failed: Operation not permitted' >&2\nexit 1",
        );
        let probe = probe_userns(docker.to_str().unwrap(), "img", DOCKER_LIFECYCLE_TIMEOUT);
        assert_eq!(probe, Some(false));

        let missing = fake_docker_script(dir.path(), "echo 'unshare: not found' >&2\nexit 127");
        let probe = probe_userns(missing.to_str().unwrap(), "img", DOCKER_LIFECYCLE_TIMEOUT);
        assert_eq!(probe, Some(false), "没有 unshare 也按不支持处理");
    }

    /// 探测挂死 → 硬超时、无结论（不缓存），不能拖住容器创建。
    #[test]
    #[cfg(unix)]
    fn userns_probe_times_out_without_conclusion() {
        let dir = tempfile::tempdir().unwrap();
        let docker = fake_hung_docker(dir.path());

        let started = Instant::now();
        let probe = probe_userns(docker.to_str().unwrap(), "img", Duration::from_millis(300));

        assert_eq!(probe, None);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "探测必须按上限返回，实际 {:?}",
            started.elapsed()
        );
    }

    /// 结论按镜像缓存：同一镜像第二次不再起临时容器。
    #[test]
    #[cfg(unix)]
    fn userns_probe_result_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let docker = fake_docker_script(
            dir.path(),
            &format!("echo \"$@\" >> '{}'\nexit 1", calls.display()),
        );
        // 进程级缓存：用独占的镜像名，别和别的用例串。
        let image = "pointer-sandbox-userns-cache:latest";
        let program = docker.to_str().unwrap();

        let first = resolve_userns_support(program, image, image, DOCKER_LIFECYCLE_TIMEOUT);
        let second = resolve_userns_support(program, image, image, DOCKER_LIFECYCLE_TIMEOUT);

        assert_eq!(first, Some(false));
        assert_eq!(second, Some(false));
        let log = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(log.lines().count(), 1, "第二次应命中缓存：{log}");
    }

    /// 参数拼装：只有需要时才加 `--security-opt seccomp=unconfined`。
    #[test]
    fn run_args_add_seccomp_unconfined_only_when_probe_says_so() {
        let spec = spec_for_args();

        let relaxed = run_args(&spec, "abc123", None, true, true).join(" ");
        assert!(
            relaxed.contains("--security-opt seccomp=unconfined"),
            "{relaxed}"
        );

        let default = run_args(&spec, "abc123", None, true, false).join(" ");
        assert!(!default.contains("--security-opt"), "{default}");
    }

    /// 非 Linux（Docker Desktop）不加标志：那边 userns 本来就放行，不该无谓放宽 seccomp。
    #[test]
    #[cfg(all(unix, not(target_os = "linux")))]
    fn seccomp_relaxation_is_inert_off_linux() {
        let spec = spec_for_args();
        assert!(!relax_seccomp_for_userns(
            &spec,
            None,
            &CreateBudget::new(DOCKER_CREATE_DEADLINE)
        ));
    }
}
