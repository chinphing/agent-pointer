//! DockerEnv：`EnvdBackedEnv<DockerControl>`——本地 Docker 控制面 + 共享 envd 数据面。
//!
//! - **控制面** [`DockerControl`]：`docker run/rm`、挂载、端口、指纹、VNC。
//! - **数据面** [`super::envd_env::EnvdEnv`]：与 Remote 共用（`SPEC_VERSION` ≥15 自启 root envd）。
//! - **外壳** [`super::envd_backed::EnvdBackedEnv`]：唯一 `Environment` 转发实现。
//!
//! 挂载用 `-v host:guest`；会话路径保持 guest 视角。envd 只绑 `127.0.0.1`。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use super::envd_backed::{EnvdBackedEnv, SandboxControl};
use super::envd_env::{EnvdEnv, EnvdEnvSpec};
use super::envd_fs::ENVD_PORT;
use super::{
    Capabilities, DesktopEndpoint, EnvKind, Environment, ExecOptions, PathMap,
};

/// 容器内 envd 挂载点（宿主二进制 bind 到此，只读）。
const GUEST_ENVD_BIN: &str = "/usr/local/bin/pointer-envd";

#[derive(Debug, Clone)]
pub struct DockerSpec {
    /// 容器名（每会话一个，销毁幂等）。
    pub container: String,
    /// 镜像（= 沙箱模板）。
    pub image: String,
    /// 挂载计划：宿主目录 → guest 路径。
    pub mounts: Vec<super::pathmap::Mount>,
    /// 容器内默认 cwd（`/data/workspaces`）；会话可覆盖为具体项目。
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
    /// 规格指纹：镜像 + 档位 + 挂载 + 工作目录。
    ///
    /// 容器名按会话固定，但规格会变（换镜像、换档位、换项目目录）。
    /// 复用时必须比对指纹，否则会拿旧镜像的容器继续用——表现为
    /// "改了配置没生效"。这是 OpenClaw 的 `configHash` 思路。
    pub fn fingerprint(&self) -> String {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        // 契约版本：改了入口脚本、注入的环境变量、挂载语义就 +1。
        // 不这么做的话，改完配置旧容器会被继续复用，表现为"改了没生效"。
        SPEC_VERSION.hash(&mut hasher);
        self.image.hash(&mut hasher);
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
const SPEC_VERSION: u32 = 15; // envd auto-start as root at container boot

/// 构造 `docker run` 参数。
///
/// `include_disk_limit` 单独拿出来，是因为 `--storage-opt size=` 只在
/// Linux + overlay2/xfs(pquota) 上支持，macOS 会直接报错——调用方需要能重试。
fn run_args(
    spec: &DockerSpec,
    fingerprint: &str,
    vnc_password: Option<&str>,
    include_disk_limit: bool,
    envd_host: &Path,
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
    // envd：宿主二进制 bind 进容器；端口只绑 loopback（`-isnotfc` 无鉴权）。
    args.push("-v".into());
    args.push(format!("{}:{GUEST_ENVD_BIN}:ro", envd_host.display()));
    args.push("-p".into());
    args.push(format!("127.0.0.1::{ENVD_PORT}"));
    if spec.tier == super::provider::Tier::Desktop {
        // 桌面观察 / 接管通道，都只绑 127.0.0.1 的宿主随机端口：
        //   5900 → x11vnc（系统屏幕共享直连）
        //   6080 → websockify（面板内 noVNC 走 WebSocket）
        args.push("-p".into());
        args.push("127.0.0.1::5900".into());
        args.push("-p".into());
        args.push("127.0.0.1::6080".into());
        if let Some(password) = vnc_password.filter(|p| !p.is_empty()) {
            args.push("-e".into());
            args.push(format!("POINTER_VNC_PASSWORD={password}"));
        }
    }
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
    args.push("--workdir".into());
    args.push(spec.workdir.display().to_string());
    args.push(spec.image.clone());
    // Keep image USER=pointer; elevate only to start envd (E2B-compatible: daemon
    // as root). Agent workload goes through envd Process as root. Binary is
    // bind-mounted at GUEST_ENVD_BIN before this CMD runs — no post-start exec.
    args.push("sh".into());
    args.push("-c".into());
    args.push(format!(
        "sudo -n {GUEST_ENVD_BIN} -isnotfc >/tmp/pointer-envd.log 2>&1 & exec sleep infinity"
    ));
    args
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
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.container])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        Ok(())
    }

    fn desktop_endpoint(&self) -> Option<DesktopEndpoint> {
        if self.tier != super::provider::Tier::Desktop {
            return None;
        }
        let port = published_port_for(&self.container, "5900/tcp")?;
        let vnc_url = format!("vnc://127.0.0.1:{port}");
        let ws_url = published_port_for(&self.container, "6080/tcp")
            .map(|p| format!("ws://127.0.0.1:{p}/websockify"));
        Some(DesktopEndpoint {
            vnc_url,
            ws_url,
            password: self.vnc_password.clone(),
        })
    }
}

/// 本地 Docker 后端 = Docker 控制面 + 共享 envd 数据面。
pub type DockerEnv = EnvdBackedEnv<DockerControl>;

impl DockerEnv {
    #[cfg(test)]
    pub(crate) fn fake_for_tests(container: &str) -> Self {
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
        let fingerprint = spec.fingerprint();
        if Self::container_fingerprint(&container).as_deref() != Some(fingerprint.as_str()) {
            return Ok(None);
        }
        let workspace_host = spec
            .mounts
            .iter()
            .find(|m| m.guest == Path::new(crate::env::mounts::GUEST_DATA))
            .map(|m| m.host.clone())
            .ok_or_else(|| anyhow!("docker: 挂载计划里没有 /data 对应的宿主目录"))?;
        log::info!(
            "docker: attach container={} host data={}",
            container,
            workspace_host.display()
        );
        let dataplane = connect_dataplane(&container, &spec)?;
        Ok(Some(EnvdBackedEnv::new(
            DockerControl {
                vnc_password: Self::container_vnc_password(&container),
                container,
                tier: spec.tier,
            },
            dataplane,
        )))
    }

    pub(crate) fn with_workdir(&self, workdir: PathBuf) -> Self {
        self.with_dataplane(self.dataplane().with_workspace_root(workdir))
    }

    pub fn create(spec: DockerSpec) -> Result<Self> {
        let workspace_host = spec
            .mounts
            .iter()
            .find(|m| m.guest == Path::new(crate::env::mounts::GUEST_DATA))
            .map(|m| m.host.clone())
            .ok_or_else(|| anyhow!("docker: 挂载计划里没有 /data 对应的宿主目录"))?;
        log::info!(
            "docker: create container={} host data={}",
            spec.container,
            workspace_host.display()
        );

        let fingerprint = spec.fingerprint();
        let reusable = Self::container_running(&spec.container)
            && Self::container_fingerprint(&spec.container).as_deref()
                == Some(fingerprint.as_str());

        let vnc_password = if spec.tier == super::provider::Tier::Desktop {
            if reusable {
                Self::container_vnc_password(&spec.container)
            } else {
                spec.vnc_password
                    .clone()
                    .or_else(|| Some(DockerSpec::random_vnc_password()))
            }
        } else {
            None
        };

        if !reusable {
            let envd_host = resolve_envd_host_binary()?;
            let _ = Command::new("docker")
                .args(["rm", "-f", &spec.container])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();

            let mut args = run_args(
                &spec,
                &fingerprint,
                vnc_password.as_deref(),
                true,
                &envd_host,
            );
            let mut out = Command::new("docker")
                .args(&args)
                .output()
                .context("启动 docker 失败（docker 是否可用？）")?;

            if !out.status.success() && spec.disk_mb.is_some() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
                if stderr.contains("storage-opt") || stderr.contains("storage option") {
                    log::warn!(
                        "docker: 当前平台不支持 --storage-opt size（磁盘限制不生效），已按不限磁盘创建容器"
                    );
                    let _ = Command::new("docker")
                        .args(["rm", "-f", &spec.container])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    args = run_args(
                        &spec,
                        &fingerprint,
                        vnc_password.as_deref(),
                        false,
                        &envd_host,
                    );
                    out = Command::new("docker")
                        .args(&args)
                        .output()
                        .context("启动 docker 失败（docker 是否可用？）")?;
                }
            }

            if !out.status.success() {
                bail!(
                    "docker run 失败: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
        }

        let dataplane = connect_dataplane(&spec.container, &spec)?;
        let env = EnvdBackedEnv::new(
            DockerControl {
                container: spec.container,
                tier: spec.tier,
                vnc_password,
            },
            dataplane,
        );
        if env.control().tier == super::provider::Tier::Desktop {
            env.wait_until_desktop_ready()?;
        }
        Ok(env)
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



    pub fn cleanup_orphans() {
        let out = Command::new("docker")
            .args([
                "ps",
                "-a",
                "--filter",
                "name=pointer-sbx-",
                "--filter",
                "status=exited",
                "--format",
                "{{.Names}}",
            ])
            .output();
        let Ok(out) = out else { return };
        if !out.status.success() {
            return;
        }
        for name in String::from_utf8_lossy(&out.stdout).lines() {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            log::info!("docker: 清理残留沙箱容器 {name}");
            let _ = Command::new("docker")
                .args(["rm", "-f", name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    fn container_fingerprint(name: &str) -> Option<String> {
        let out = Command::new("docker")
            .args([
                "inspect",
                "-f",
                "{{index .Config.Labels \"pointer.spec\"}}",
                name,
            ])
            .output()
            .ok()?;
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

    pub fn exists(container: &str) -> bool {
        matches!(
            Command::new("docker")
                .args(["inspect", "-f", "{{.Id}}", container])
                .output(),
            Ok(o) if o.status.success()
        )
    }

    fn container_running(name: &str) -> bool {
        let out = Command::new("docker")
            .args(["inspect", "-f", "{{.State.Running}}", name])
            .output();
        matches!(out, Ok(o) if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
    }

    fn container_vnc_password(name: &str) -> Option<String> {
        let out = Command::new("docker")
            .args([
                "inspect",
                "-f",
                "{{range .Config.Env}}{{println .}}{{end}}",
                name,
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .find_map(|line| line.trim().strip_prefix("POINTER_VNC_PASSWORD="))
            .map(str::to_string)
    }
}


/// 宿主上的 envd 二进制：优先 `POINTER_ENVD_BINARY`，否则在 cwd / 可执行文件旁 /
/// 仓库根附近找 `.dev-sandbox/envd-bin/envd-linux-*`（与 `dev-sandbox.sh` 产物一致）。
fn resolve_envd_host_binary() -> Result<PathBuf> {
    if let Ok(raw) = std::env::var("POINTER_ENVD_BINARY") {
        let path = PathBuf::from(raw.trim());
        if path.is_file() {
            log::info!("docker: envd binary from POINTER_ENVD_BINARY={}", path.display());
            return Ok(path);
        }
        bail!("POINTER_ENVD_BINARY 不是可读文件: {}", path.display());
    }
    let name = envd_binary_name()?;
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
        }
    }
    // cargo 开发态：crates/pointer-core → 仓库根。
    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));

    for root in roots {
        let mut dir = root;
        for _ in 0..10 {
            let candidate = dir.join(".dev-sandbox/envd-bin").join(name);
            if candidate.is_file() {
                log::info!("docker: envd binary={}", candidate.display());
                return Ok(candidate.canonicalize().unwrap_or(candidate));
            }
            let alt = dir.join("envd-bin").join(name);
            if alt.is_file() {
                log::info!("docker: envd binary={}", alt.display());
                return Ok(alt.canonicalize().unwrap_or(alt));
            }
            if !dir.pop() {
                break;
            }
        }
    }
    bail!(
        "找不到 envd 二进制（需要 {name}）。设置 POINTER_ENVD_BINARY，\
         或先执行 scripts/dev-sandbox.sh up 提取到 .dev-sandbox/envd-bin/"
    )
}

fn envd_binary_name() -> Result<&'static str> {
    match std::env::consts::ARCH {
        "aarch64" => Ok("envd-linux-arm64"),
        "x86_64" => Ok("envd-linux-amd64"),
        other => bail!("不支持的宿主架构，无法选择 envd 二进制: {other}"),
    }
}

fn published_port_for(container: &str, container_port: &str) -> Option<u16> {
    let out = Command::new("docker")
        .args(["port", container, container_port])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .next()?
        .trim()
        .rsplit(':')
        .next()?
        .trim()
        .parse()
        .ok()
}


fn tier_kind(tier: super::provider::Tier) -> EnvKind {
    match tier {
        super::provider::Tier::Local => EnvKind::Local,
        super::provider::Tier::Headless => EnvKind::Headless,
        super::provider::Tier::Desktop => EnvKind::Desktop,
    }
}

#[cfg(test)]
fn stub_dataplane(kind: EnvKind, capabilities: Capabilities) -> EnvdEnv {
    EnvdEnv::stub_for_tests(EnvdEnvSpec {
        envd_url: "http://127.0.0.1:9".into(),
        // 假容器约定 workspace 根为 `/data/workspaces`（见 prompt_workspace_root 测试）。
        workspace_root: PathBuf::from(crate::env::mounts::GUEST_WORKSPACES_ROOT),
        skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
        home_root: PathBuf::from(crate::env::mounts::GUEST_HOME),
        data_root: PathBuf::from(crate::env::mounts::GUEST_DATA),
        path_map: PathMap::new(Vec::new()),
        kind,
        capabilities,
        enforce_guest_map: true,
        default_env: BTreeMap::new(),
    })
}

fn connect_dataplane(container: &str, spec: &DockerSpec) -> Result<EnvdEnv> {
    let container = container.to_string();
    let workdir = spec.workdir.clone();
    let mounts = spec.mounts.clone();
    let tier = spec.tier;
    super::run_blocking(move || {
        let port = published_port_for(&container, &format!("{ENVD_PORT}/tcp")).ok_or_else(|| {
            anyhow!(
                "docker: 容器 {container} 未映射 envd 端口 {ENVD_PORT}（规格过旧？会在下次 create 重建）"
            )
        })?;
        let url = format!("http://127.0.0.1:{port}");
        log::info!("docker: connecting envd dataplane container={container} url={url}");
        let mut default_env = BTreeMap::new();
        if tier == super::provider::Tier::Desktop {
            default_env.insert("DISPLAY".into(), ":99".into());
        }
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
            data_root: PathBuf::from(crate::env::mounts::GUEST_DATA),
            path_map: PathMap::new(mounts),
            kind,
            capabilities,
            enforce_guest_map: true,
            default_env,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Environment;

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
            workdir: crate::env::mounts::GUEST_WORKSPACES_ROOT.into(),
            tier: crate::env::provider::Tier::Headless,
            cpus: Some(2.0),
            memory_mb: Some(4096),
            disk_mb: Some(10240),
            vnc_password: None,
        };
        let mut tighter = base.clone();
        tighter.memory_mb = Some(1024);
        assert_ne!(base.fingerprint(), tighter.fingerprint());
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
                "/host/data",
                crate::env::mounts::GUEST_DATA,
                false,
            )],
            workdir: crate::env::mounts::GUEST_WORKSPACES_ROOT.into(),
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
        let envd = std::env::temp_dir().join("pointer-envd-test-bin");
        let args = run_args(&spec, "abc123", None, true, &envd).join(" ");
        assert!(args.contains("-v /host/data:/data"), "{args}");
        assert!(args.contains("--cpus 2"), "{args}");
        assert!(args.contains("--memory 2048m"), "{args}");
        assert!(args.contains("--storage-opt size=8192m"), "{args}");
        assert!(args.contains("--label pointer.spec=abc123"), "{args}");
        assert!(
            args.contains(&format!("-v {}:{GUEST_ENVD_BIN}:ro", envd.display())),
            "{args}"
        );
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
        let envd = std::env::temp_dir().join("pointer-envd-test-bin");
        let args = run_args(&spec, "abc123", None, false, &envd).join(" ");
        assert!(!args.contains("--storage-opt"), "{args}");
        assert!(args.contains("--memory 2048m"), "{args}");
    }

    #[test]
    fn desktop_tier_publishes_vnc_with_password() {
        let mut spec = spec_for_args();
        spec.tier = super::super::provider::Tier::Desktop;
        let envd = std::env::temp_dir().join("pointer-envd-test-bin");
        let args = run_args(&spec, "h", Some("abcd2345"), true, &envd).join(" ");
        assert!(args.contains("-p 127.0.0.1::5900"), "{args}");
        assert!(args.contains("-p 127.0.0.1::6080"), "{args}");
        assert!(args.contains("-e POINTER_VNC_PASSWORD=abcd2345"), "{args}");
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
}
