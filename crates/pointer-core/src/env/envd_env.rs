//! EnvdEnv：envd 数据面（Docker / Remote 共用）。
//!
//! 控制面各自负责起沙箱（`docker run` 或 `POST /sandboxes`）；一旦拿到
//! `envd_url`，exec / spawn / pty / 文件 / 列目录 全部走这里——与后端无关。
//!
//! 协议要点见 `remote.rs` 模块头（Connect streaming、`/files`、PTY 字段层级）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};

use super::envd_fs::{EnvdFs, FILES_USER};
use super::pathmap::PathMap;
use super::{
    Capabilities, ChildHandle, DirEntry, EnvKind, Environment, ExecOptions, ExecOutput,
    FileMetadata, PtyHandle, PtySpec, SpawnOptions, WalkEntry, WalkOptions,
};

const START_EVENT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 3600;
const READY_WAIT: Duration = Duration::from_secs(30);

#[cfg(test)]
const BASE64: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::STANDARD;

/// 连接已就绪的 envd 所需参数。
#[derive(Debug, Clone)]
pub(crate) struct EnvdEnvSpec {
    pub envd_url: String,
    pub workspace_root: PathBuf,
    pub skills_root: PathBuf,
    pub home_root: PathBuf,
    pub data_root: PathBuf,
    pub path_map: PathMap,
    pub kind: EnvKind,
    pub capabilities: Capabilities,
    /// Docker 后端：绝对路径必须落在挂载 guest 前缀内。
    pub enforce_guest_map: bool,
    /// 已知的 guest OS 标签（Docker 镜像固定，直接给常量）；`None` = 需要探测。
    pub guest_os_hint: Option<&'static str>,
    /// 每次 exec/spawn/pty 合并的默认环境（如桌面 `DISPLAY=:99`）。
    pub default_env: BTreeMap<String, String>,
    /// envd Process / files 的执行用户；`None` = 沿用 envd 默认（root）。
    pub guest_user: Option<String>,
}

/// envd 数据面：一份实现，Docker / Remote 各包一层控制面。
#[derive(Clone)]
pub(crate) struct EnvdEnv {
    envd_url: String,
    http: reqwest::blocking::Client,
    files: EnvdFs,
    workspace_root: PathBuf,
    skills_root: PathBuf,
    home_root: PathBuf,
    data_root: PathBuf,
    path_map: PathMap,
    kind: EnvKind,
    capabilities: Capabilities,
    enforce_guest_map: bool,
    default_env: BTreeMap<String, String>,
    guest_user: Option<String>,
    has_rg: bool,
    has_timeout: bool,
    /// 已知的 guest OS 标签（Docker 常量）；`None` = 首次问的时候探测。
    guest_os_hint: Option<&'static str>,
    /// 探测结果缓存。每个会话一个实例，所以不用全局缓存；`Arc` 让
    /// `with_workspace_root` 换根后不必再探一次。
    guest_os: Arc<OnceLock<String>>,
}

impl std::fmt::Debug for EnvdEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvdEnv")
            .field("envd_url", &self.envd_url)
            .field("workspace_root", &self.workspace_root)
            .field("kind", &self.kind)
            .field("enforce_guest_map", &self.enforce_guest_map)
            .field("guest_user", &self.guest_user)
            .finish()
    }
}

impl EnvdEnv {
    /// 测活用 stub（不探测、不等待）。
    #[cfg(test)]
    pub(crate) fn stub_for_tests(spec: EnvdEnvSpec) -> Self {
        let files = EnvdFs::new(
            &spec.envd_url,
            spec.guest_user.as_deref().unwrap_or(FILES_USER),
        )
        .expect("stub EnvdFs");
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(1))
            .build()
            .expect("stub http");
        Self {
            envd_url: spec.envd_url.trim_end_matches('/').to_string(),
            http,
            files,
            workspace_root: spec.workspace_root,
            skills_root: spec.skills_root,
            home_root: spec.home_root,
            data_root: spec.data_root,
            path_map: spec.path_map,
            kind: spec.kind,
            capabilities: spec.capabilities,
            enforce_guest_map: spec.enforce_guest_map,
            default_env: spec.default_env,
            guest_user: spec.guest_user,
            has_rg: false,
            has_timeout: false,
            guest_os_hint: spec.guest_os_hint,
            guest_os: Arc::new(OnceLock::new()),
        }
    }

    /// 等 `/health`，探测 `rg` / `timeout`。
    pub(crate) fn connect(spec: EnvdEnvSpec) -> Result<Self> {
        let envd_url = spec.envd_url.trim_end_matches('/').to_string();
        let files = EnvdFs::new(
            &envd_url,
            spec.guest_user.as_deref().unwrap_or(FILES_USER),
        )?;
        files.wait_ready(READY_WAIT)?;
        // `reqwest::blocking` 的 ClientBuilder **默认带 30 秒总超时**
        // （`Timeout(Some(30s))`，作用于整个请求，含读 body）。Process/Start 是
        // server-streaming：命令静默超过 30 秒，body 读取就会报
        // `error decoding response body`，被当成进程退出 -1——命令其实还在跑。
        // 这里关掉总超时：连接阶段由 connect_timeout 管，一元请求各自带
        // `.timeout(30s)`，流式请求由墙钟/空闲/取消三道闸自己兜底。
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(None)
            .build()
            .context("build envd http client")?;
        let mut env = Self {
            envd_url,
            http,
            files,
            workspace_root: spec.workspace_root,
            skills_root: spec.skills_root,
            home_root: spec.home_root,
            data_root: spec.data_root,
            path_map: spec.path_map,
            kind: spec.kind,
            capabilities: spec.capabilities,
            enforce_guest_map: spec.enforce_guest_map,
            default_env: spec.default_env,
            guest_user: spec.guest_user,
            has_rg: false,
            has_timeout: false,
            guest_os_hint: spec.guest_os_hint,
            guest_os: Arc::new(OnceLock::new()),
        };
        env.has_rg = env
            .run_sh("command -v rg >/dev/null 2>&1")
            .map(|o| o.success())
            .unwrap_or(false);
        env.has_timeout = env
            .run_sh("command -v timeout >/dev/null 2>&1")
            .map(|o| o.success())
            .unwrap_or(false);
        log::info!(
            "envd dataplane ready url={} has_rg={} has_timeout={} enforce_map={}",
            env.envd_url,
            env.has_rg,
            env.has_timeout,
            env.enforce_guest_map
        );
        Ok(env)
    }

    pub(crate) fn envd_url(&self) -> &str {
        &self.envd_url
    }

    /// 探活 `/health`：3 次尝试，等待 1s / 3s / 10s，单次 3s 超时。
    ///
    /// 只给**执行路径**的存活判定用（[`super::Environment::is_alive_for_execution`]），
    /// 不在执行前调用——健康环境不该为自愈付探测时间。
    pub(crate) fn probe_health(&self) -> bool {
        super::self_heal::probe_health_with_retry(&self.envd_url).alive
    }

    /// 只换 envd 端点（自愈重建后旧环境实例原地换到新容器）。
    ///
    /// 布局（工作区 / 路径表 / 能力）不变，只重建连接用的 HTTP client 与文件客户端。
    pub(crate) fn with_envd_url(&self, envd_url: &str) -> Result<Self> {
        let envd_url = envd_url.trim_end_matches('/').to_string();
        let files = EnvdFs::new(
            &envd_url,
            self.guest_user.as_deref().unwrap_or(FILES_USER),
        )?;
        let http = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(None)
            .build()
            .context("build envd http client")?;
        Ok(Self {
            envd_url,
            http,
            files,
            workspace_root: self.workspace_root.clone(),
            skills_root: self.skills_root.clone(),
            home_root: self.home_root.clone(),
            data_root: self.data_root.clone(),
            path_map: self.path_map.clone(),
            kind: self.kind,
            capabilities: self.capabilities,
            enforce_guest_map: self.enforce_guest_map,
            default_env: self.default_env.clone(),
            guest_user: self.guest_user.clone(),
            has_rg: self.has_rg,
            has_timeout: self.has_timeout,
            guest_os_hint: self.guest_os_hint,
            guest_os: self.guest_os.clone(),
        })
    }

    /// 只换工作区根（挂载不变时 Docker 复用容器）。
    pub(crate) fn with_workspace_root(&self, workspace_root: PathBuf) -> Self {
        Self {
            envd_url: self.envd_url.clone(),
            http: self.http.clone(),
            files: self.files.clone(),
            workspace_root,
            skills_root: self.skills_root.clone(),
            home_root: self.home_root.clone(),
            data_root: self.data_root.clone(),
            path_map: self.path_map.clone(),
            kind: self.kind,
            capabilities: self.capabilities,
            enforce_guest_map: self.enforce_guest_map,
            default_env: self.default_env.clone(),
            guest_user: self.guest_user.clone(),
            has_rg: self.has_rg,
            has_timeout: self.has_timeout,
            guest_os_hint: self.guest_os_hint,
            guest_os: self.guest_os.clone(),
        }
    }

    /// guest 的 OS 标签：Docker 镜像固定给常量，其余探测一次后缓存。
    ///
    /// 探测失败（envd 还没起好 / `uname` 不在）按 **Linux** 处理，**不回落宿主**：
    /// envd 数据面只接 Linux 形态的沙箱，宿主 OS 与 guest 无关。回落宿主会让
    /// macOS 宿主上的远端 Linux 沙箱拿到 `- OS: macOS` 和 macOS 的 computer 提示。
    pub(crate) fn guest_os(&self) -> &str {
        self.guest_os.get_or_init(|| match self.guest_os_hint {
            Some(label) => label.to_string(),
            None => self.probe_guest_os(),
        })
    }

    fn probe_guest_os(&self) -> String {
        let argv = vec!["uname".to_string(), "-s".to_string()];
        let failure = match self.exec(&argv, ExecOptions::default()) {
            Ok(out) if out.success() => return super::normalize_os_name(out.stdout_str().trim()),
            Ok(out) => format!("uname exited {}", out.status),
            Err(err) => format!("{err:#}"),
        };
        // envd 远端沙箱只有 Linux 形态：探测失败按 Linux 处理。猜错的方向也得是
        // 安全的那个——给 Linux guest 一份 Linux 说明，最坏是命令细节不精确；
        // 给 Linux guest 一份宿主（如 macOS）说明，会让模型用错 shell / 快捷键。
        log::warn!("envd guest OS probe failed ({failure}); assuming Linux");
        "Linux".to_string()
    }

    pub(crate) fn prepare_dirs(&self) -> Result<()> {
        let script = format!(
            "mkdir -p {} {}",
            sh_quote(&self.workspace_root),
            sh_quote(&self.home_root)
        );
        let out = self.run_sh(&script)?;
        if !out.success() {
            bail!("prepare dirs failed: {}", out.stderr_str().trim());
        }
        Ok(())
    }

    /// 能执行 `true` 才算活着。
    pub(crate) fn probe_alive(&self) -> bool {
        self.exec(
            &["true".to_string()],
            ExecOptions::new()
                .with_cwd("/")
                .with_timeout(Duration::from_secs(5)),
        )
        .map(|o| o.success())
        .unwrap_or(false)
    }

    fn ensure_guest_mapped(&self, path: &Path) -> Result<()> {
        if !self.enforce_guest_map {
            return Ok(());
        }
        if !path.is_absolute() {
            bail!("envd 环境只接受绝对路径: {}", path.display());
        }
        if self.path_map.contains_guest(path) {
            return Ok(());
        }
        Err(anyhow!(
            "PATH_NOT_MAPPED: 环境路径不在任何挂载点内: {}",
            path.display()
        ))
    }

    fn merge_env<'a, I>(&self, env: I) -> BTreeMap<String, String>
    where
        I: IntoIterator<Item = (&'a String, &'a String)>,
    {
        let mut out = self.default_env.clone();
        for (k, v) in env {
            out.insert(k.clone(), v.clone());
        }
        out
    }

    /// 默认环境里是否已有非空变量（控制台 PTY 判断是否需要补 locale 兜底）。
    pub(crate) fn default_env_contains(&self, key: &str) -> bool {
        self.default_env
            .get(key)
            .is_some_and(|value| !value.is_empty())
    }

    fn basic_auth(&self) -> Option<String> {
        self.guest_user.as_deref().map(basic_auth_header)
    }

    fn process_post(&self, method: &str) -> reqwest::blocking::RequestBuilder {
        let req = self
            .http
            .post(format!("{}/process.Process/{method}", self.envd_url))
            .header("Connect-Protocol-Version", "1");
        add_auth(req, self.basic_auth().as_deref())
    }

    fn run_sh(&self, script: &str) -> Result<ExecOutput> {
        self.exec(
            &["/bin/sh".to_string(), "-c".to_string(), script.to_string()],
            ExecOptions::new().with_cwd("/"),
        )
    }

    /// 在指定目录里跑 shell。
    fn run_sh_in(&self, cwd: &Path, script: &str) -> Result<ExecOutput> {
        self.exec(
            &["/bin/sh".to_string(), "-c".to_string(), script.to_string()],
            ExecOptions::new().with_cwd(cwd),
        )
    }

    fn find_entries(
        &self,
        root: &Path,
        max_depth: usize,
        include_hidden: bool,
        exclude_git: bool,
    ) -> Result<Vec<WalkEntry>> {
        // 起点是 `.`（cwd = walk 根），见 [`find_entries_script`]：隐藏过滤必须相对
        // walk 根判定，否则祖先目录本身叫 `.pointer` 时整棵子树都被排掉。
        let script = find_entries_script(max_depth, include_hidden, exclude_git);
        let out = self.run_sh_in(root, &script)?;
        if !out.success() {
            bail!(
                "find {} failed: {}",
                root.display(),
                out.stderr_str().trim()
            );
        }
        Ok(parse_find_nul(&out.stdout)
            .into_iter()
            .filter_map(|(kind, rel)| {
                let path = join_walk_rel(root, &rel);
                match kind {
                    'd' => Some(WalkEntry {
                        path,
                        is_dir: true,
                        is_symlink: false,
                    }),
                    'l' => Some(WalkEntry {
                        path,
                        is_dir: false,
                        is_symlink: true,
                    }),
                    'f' => Some(WalkEntry {
                        path,
                        is_dir: false,
                        is_symlink: false,
                    }),
                    _ => None,
                }
            })
            .collect())
    }

    /// Kill / signal a guest pid via envd (`process.Process/SendSignal`).
    fn send_signal(&self, pid: u32, signal: &str) -> Result<()> {
        let http = self.http.clone();
        let url = format!("{}/process.Process/SendSignal", self.envd_url);
        let auth = self.basic_auth();
        let body = serde_json::to_vec(&json!({
            "process": { "pid": pid },
            "signal": signal
        }))?;
        super::run_blocking(move || {
            let req = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Connect-Protocol-Version", "1")
                .timeout(Duration::from_secs(30))
                .body(body);
            let resp = add_auth(req, auth.as_deref())
                .send()
                .map_err(|e| super::self_heal::transport_error("envd SendSignal 请求失败", e))?;
            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            let body = resp.bytes().unwrap_or_default().to_vec();
            bail!(
                "envd SendSignal 失败: HTTP {} {}",
                status.as_u16(),
                snippet(&body)
            )
        })
    }
}

impl Environment for EnvdEnv {
    fn kind(&self) -> EnvKind {
        self.kind
    }
    fn has_default_env(&self, key: &str) -> bool {
        self.default_env_contains(key)
    }
    fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }
    fn skills_root(&self) -> &Path {
        &self.skills_root
    }
    fn home_root(&self) -> &Path {
        &self.home_root
    }
    fn data_root(&self) -> &Path {
        &self.data_root
    }
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }
    fn path_map(&self) -> &PathMap {
        &self.path_map
    }

    fn exec(&self, argv: &[String], opts: ExecOptions) -> Result<ExecOutput> {
        super::run_blocking(|| {
        if opts
            .cancel_flag
            .as_ref()
            .is_some_and(|f| f.load(Ordering::SeqCst))
        {
            return Ok(ExecOutput {
                status: -1,
                stdout: Vec::new(),
                stderr: b"cancelled before exec".to_vec(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: true,
            });
        }
        if argv.is_empty() {
            bail!("exec: empty argv");
        }
        let cwd = opts
            .cwd
            .clone()
            .unwrap_or_else(|| self.workspace_root.clone());
        let cwd = path_to_str(&cwd)?;

        // stdin：envd 的 Start 不支持直接喂，落成临时文件再重定向。
        let mut stdin_file: Option<String> = None;
        if let Some(data) = opts.stdin.as_ref() {
            let name = format!("/tmp/.pointer-stdin-{}", unique_suffix());
            self.files.write_file(Path::new(&name), data)?;
            stdin_file = Some(name);
        }

        let wall = opts
            .timeout
            .unwrap_or_else(|| Duration::from_secs(DEFAULT_EXEC_TIMEOUT_SECS));
        // envd 不认 ProcessStartRequest.timeout（实测 sleep 5 + timeout 1 仍跑满 5s），
        // 只有沙箱内有 coreutils `timeout` 时才能自己兜底。
        let wall_guard = opts
            .timeout
            .filter(|_| self.has_timeout)
            .map(|d| d.as_secs().max(1));

        let wrap = !opts.env_remove.is_empty() || stdin_file.is_some() || wall_guard.is_some();
        let (cmd, args) = if wrap {
            let mut script = String::new();
            if !opts.env_remove.is_empty() {
                script.push_str("unset ");
                script.push_str(&opts.env_remove.join(" "));
                script.push_str("; ");
            }
            match wall_guard {
                // envd 不认 ProcessStartRequest.timeout（实测 sleep 5 + timeout 1 仍跑满 5s），
                // 所以在沙箱内用 coreutils `timeout -s KILL` 自己兜底。
                Some(secs) => script.push_str(&format!("exec timeout -s KILL {secs} \"$0\" \"$@\"")),
                None => script.push_str("exec \"$0\" \"$@\""),
            }
            if let Some(p) = stdin_file.as_ref() { script.push_str(&format!(" < {}", sh_quote(Path::new(p)))) }
            let mut a = vec!["-c".to_string(), script, argv[0].clone()];
            a.extend_from_slice(&argv[1..]);
            ("/bin/sh".to_string(), a)
        } else {
            (argv[0].clone(), argv[1..].to_vec())
        };

        let mut process = json!({
            "cmd": cmd,
            "args": args,
            "cwd": cwd,
            "timeout": wall.as_secs().max(1),
        });
        let merged = self.merge_env(opts.env.iter());
        if !merged.is_empty() {
            let mut envs = serde_json::Map::new();
            for (k, v) in &merged {
                envs.insert(k.clone(), Value::String(v.clone()));
            }
            process["envs"] = Value::Object(envs);
        }

        // Streaming Start（与 spawn 相同）：先拿 pid，再边读流边认 cancel_flag。
        // 旧路径一次读完 HTTP body，中途无法 SendSignal，停止后容器内进程会跑满 timeout。
        let payload = serde_json::to_vec(&json!({ "process": process }))?;
        let body = encode_connect_frame(&payload);
        let resp = self
            .process_post("Start")
            .header("Content-Type", "application/connect+json")
            .body(body)
            .send()
            .map_err(|e| super::self_heal::transport_error("envd exec request failed", e))?;

        let status = resp.status();
        if !status.is_success() {
            let bytes = resp.bytes().unwrap_or_default().to_vec();
            bail!(
                "envd exec failed: HTTP {} {}",
                status.as_u16(),
                snippet(&bytes)
            );
        }

        let (pid_tx, pid_rx) = channel::<Result<u32>>();
        let state = Arc::new(ExecStreamState::default());
        {
            let state = state.clone();
            let stream = std::io::BufReader::new(resp);
            std::thread::spawn(move || pump_exec_frames(stream, pid_tx, state));
        }

        let pid = match pid_rx.recv_timeout(START_EVENT_TIMEOUT) {
            Ok(Ok(pid)) => pid,
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!(
                "envd exec: {}s 内没收到 start 事件——网关没有把 Start 响应流式返回",
                START_EVENT_TIMEOUT.as_secs()
            ),
        };

        let started = std::time::Instant::now();
        let mut cancelled = false;
        let mut timed_out = false;
        let mut kill_at: Option<std::time::Instant> = None;
        loop {
            if let Some(code) = state.exit_code() {
                let cap = opts.max_output_bytes.unwrap_or(usize::MAX);
                let (stdout, stdout_truncated) = cap_bytes(state.take_stdout(), cap);
                let (stderr, stderr_truncated) = cap_bytes(state.take_stderr(), cap);
                let mut status = code;
                let mut timed_out = timed_out || state.guest_timed_out();
                // coreutils timeout → 124；SIGKILL → 137；流被掐断时常只剩 -1。
                if wall_guard.is_some()
                    && (status == 124 || status == 137 || (status == -1 && timed_out))
                {
                    timed_out = true;
                    status = -1;
                } else if !timed_out
                    && wall_guard.is_some()
                    && status == -1
                    && started.elapsed() >= wall
                {
                    // 墙钟杀后 connect 流常先断，end 事件丢失 → exit=-1 且无 timeout 字样。
                    timed_out = true;
                }
                return Ok(ExecOutput {
                    status,
                    stdout,
                    stderr,
                    stdout_truncated,
                    stderr_truncated,
                    timed_out,
                    cancelled,
                });
            }
            if kill_at.is_none()
                && opts
                    .cancel_flag
                    .as_ref()
                    .is_some_and(|f| f.load(Ordering::SeqCst))
            {
                log::info!("envd exec: cancel_flag set, SendSignal SIGKILL pid={pid}");
                if let Err(e) = self.send_signal(pid, "SIGNAL_SIGKILL") {
                    log::warn!("envd exec: cancel kill pid={pid} failed: {e:#}");
                }
                cancelled = true;
                kill_at = Some(std::time::Instant::now());
            }
            if kill_at.is_none() && started.elapsed() >= wall {
                log::info!("envd exec: wall timeout {:?}, SendSignal SIGKILL pid={pid}", wall);
                if let Err(e) = self.send_signal(pid, "SIGNAL_SIGKILL") {
                    log::warn!("envd exec: timeout kill pid={pid} failed: {e:#}");
                }
                timed_out = true;
                kill_at = Some(std::time::Instant::now());
            }
            // After kill, keep draining until end event (or brief grace).
            if kill_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
                log::warn!(
                    "envd exec: no end event after kill pid={pid}; returning early cancelled={cancelled} timed_out={timed_out}"
                );
                let cap = opts.max_output_bytes.unwrap_or(usize::MAX);
                let (stdout, stdout_truncated) = cap_bytes(state.take_stdout(), cap);
                let (stderr, stderr_truncated) = cap_bytes(state.take_stderr(), cap);
                return Ok(ExecOutput {
                    status: -1,
                    stdout,
                    stderr,
                    stdout_truncated,
                    stderr_truncated,
                    timed_out,
                    cancelled,
                });
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        })
    }

    fn spawn(&self, argv: &[String], opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
        super::run_blocking(|| {
        if argv.is_empty() {
            bail!("spawn: empty argv");
        }
        let cwd = opts
            .cwd
            .clone()
            .unwrap_or_else(|| self.workspace_root.clone());
        let cwd = path_to_str(&cwd)?;

        let mut process = json!({
            "cmd": argv[0],
            "args": argv[1..].to_vec(),
            "cwd": cwd,
        });
        let merged = self.merge_env(opts.env.iter().map(|(k, v)| (k, v)));
        if !merged.is_empty() {
            let mut envs = serde_json::Map::new();
            for (k, v) in &merged {
                envs.insert(k.clone(), Value::String(v.clone()));
            }
            process["envs"] = Value::Object(envs);
        }

        // Start 是 server-streaming：进程活着流就一直开着，所以这里**不设总超时**。
        let payload = serde_json::to_vec(&json!({ "process": process }))?;
        let resp = self
            .process_post("Start")
            .header("Content-Type", "application/connect+json")
            .body(encode_connect_frame(&payload))
            .send()
            .map_err(|e| super::self_heal::transport_error("envd spawn 请求失败", e))?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.bytes().unwrap_or_default().to_vec();
            bail!(
                "envd spawn 失败: HTTP {} {}",
                status.as_u16(),
                snippet(&body)
            );
        }

        // Start 是 server-streaming：pid 在第一个 `start` 事件里。
        // 交给后台线程读，主线程最多等 START_EVENT_TIMEOUT，避免网关不流式时挂死。
        let (tx, rx) = channel::<Vec<u8>>();
        let (pid_tx, pid_rx) = channel::<Result<u32>>();
        let exit = Arc::new(Mutex::new(None::<i32>));
        let alive = Arc::new(AtomicBool::new(true));
        {
            let exit = exit.clone();
            let alive = alive.clone();
            let stream = std::io::BufReader::new(resp);
            std::thread::spawn(move || pump_process_frames(stream, tx, pid_tx, exit, alive));
        }

        let pid = match pid_rx.recv_timeout(START_EVENT_TIMEOUT) {
            Ok(Ok(pid)) => pid,
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!(
                "envd spawn: {}s 内没收到 start 事件——网关没有把 Start 响应流式返回                 （e2b-local shim 会缓冲到进程结束；真 E2B / Cube 正常）",
                START_EVENT_TIMEOUT.as_secs()
            ),
        };

        Ok(Box::new(EnvdChild {
            http: self.http.clone(),
            envd_url: self.envd_url.clone(),
            auth: self.basic_auth(),
            pid,
            stdout_rx: rx,
            exit,
            alive,
        }) as Box<dyn ChildHandle>)

        })
    }

    fn pty_open(&self, spec: PtySpec) -> Result<Box<dyn PtyHandle>> {
        super::run_blocking(|| {
            if spec.argv.is_empty() {
                bail!("pty 需要可执行文件");
            }
            let mut process = json!({
                "cmd": spec.argv[0],
                "args": spec.argv[1..].to_vec(),
            });
            if let Some(cwd) = &spec.cwd {
                process["cwd"] = Value::String(cwd.display().to_string());
            }
            let merged = self.merge_env(spec.env.iter().map(|(k, v)| (k, v)));
            if !merged.is_empty() {
                let mut envs = serde_json::Map::new();
                for (k, v) in &merged {
                    envs.insert(k.clone(), Value::String(v.clone()));
                }
                process["envs"] = Value::Object(envs);
            }

            // pty 是 **StartRequest** 的字段，不在 ProcessConfig 里（放错层会被静默忽略）。
            let payload = serde_json::to_vec(&json!({
                "process": process,
                "pty": { "size": { "cols": spec.cols.max(1), "rows": spec.rows.max(1) } }
            }))?;
            let resp = self
                .process_post("Start")
                .header("Content-Type", "application/connect+json")
                .body(encode_connect_frame(&payload))
                .send()
                .map_err(|e| super::self_heal::transport_error("envd pty 请求失败", e))?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.bytes().unwrap_or_default().to_vec();
                bail!("envd pty 失败: HTTP {} {}", status.as_u16(), snippet(&body));
            }

            let (tx, rx) = channel::<Vec<u8>>();
            let (pid_tx, pid_rx) = channel::<Result<u32>>();
            let exit = Arc::new(Mutex::new(None::<i32>));
            let alive = Arc::new(AtomicBool::new(true));
            {
                let exit = exit.clone();
                let alive = alive.clone();
                let stream = std::io::BufReader::new(resp);
                std::thread::spawn(move || pump_process_frames(stream, tx, pid_tx, exit, alive));
            }
            let pid = match pid_rx.recv_timeout(START_EVENT_TIMEOUT) {
                Ok(Ok(pid)) => pid,
                Ok(Err(e)) => return Err(e),
                Err(_) => bail!(
                    "envd pty: {}s 内没收到 start 事件",
                    START_EVENT_TIMEOUT.as_secs()
                ),
            };
            Ok(Box::new(EnvdPty {
                http: self.http.clone(),
                envd_url: self.envd_url.clone(),
                auth: self.basic_auth(),
                pid,
                rx: Mutex::new(Some(rx)),
                exit,
                alive,
            }) as Box<dyn PtyHandle>)

        })
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        self.ensure_guest_mapped(path)?;
        self.files.read_file(path)
    }

    /// 复制链路（沙箱产物 → 用户卷附件目录）专用：跳过挂载表校验，只要求绝对路径。
    fn read_export_source(&self, path: &Path) -> Result<Vec<u8>> {
        if !path.is_absolute() {
            bail!("envd 环境只接受绝对路径: {}", path.display());
        }
        self.files.read_file(path)
    }

    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.ensure_guest_mapped(path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            self.create_dir_all(parent)?;
        }
        self.files.write_file(path, data)
    }

    /// 写 + `sync`：envd 的写接口只把字节交给容器里的页缓存，`sync` 才落到磁盘。
    ///
    /// 用不带参数的 `sync`（coreutils 必备命令），不赌 `sync -f` 的版本支持。
    fn write_file_sync(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.write_file(path, data)?;
        super::run_blocking(|| {
            let out = self.exec(
                &["/bin/sh".to_string(), "-c".to_string(), "sync".to_string()],
                ExecOptions::new().with_cwd("/"),
            )?;
            if !out.success() {
                anyhow::bail!(
                    "sync 失败（写入未落盘）{}: {}",
                    path.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Ok(())
        })
    }

    /// 原子创建：容器里没有 `O_EXCL` 的文件 API（envd 的写接口是整文件覆盖），
    /// 所以落到 shell 的 noclobber——`set -C` 之后 `>` 以 `O_EXCL` 打开，
    /// 目标已存在时重定向直接失败，`cat` 根本不会跑，原文件一个字节都不动。
    fn create_new(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.ensure_guest_mapped(path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            self.create_dir_all(parent)?;
        }
        super::run_blocking(|| {
            let out = self.exec(
                &[
                    "/bin/sh".to_string(),
                    "-c".to_string(),
                    noclobber_write_script(path),
                ],
                ExecOptions::new().with_cwd("/").with_stdin(data.to_vec()),
            )?;
            if out.success() {
                return Ok(());
            }
            // noclobber 的唯一「正常」失败就是目标已存在：统一翻成 AlreadyExists，
            // 让调用方能把「并发抢占」和真正的写失败分开。
            if self.metadata(path).is_ok() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("{} 已存在", path.display()),
                )
                .into());
            }
            bail!(
                "create_new {} failed: {}",
                path.display(),
                out.stderr_str().trim()
            )
        })
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>> {
        self.ensure_guest_mapped(path)?;
        super::run_blocking(|| {
            let mut entries = self.find_entries(path, 1, true, false)?;
            let mut out: Vec<DirEntry> = entries
                .drain(..)
                .map(|e| DirEntry {
                    name: e
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    path: e.path,
                    is_dir: e.is_dir,
                    is_symlink: e.is_symlink,
                })
                .collect();
            out.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(out)
        })
    }

    fn metadata(&self, path: &Path) -> Result<FileMetadata> {
        self.ensure_guest_mapped(path)?;
        super::run_blocking(|| {
            let script = format!("stat -c '%F|%s|%Y' -- {}", sh_quote(path));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "metadata {} failed: {}",
                    path.display(),
                    out.stderr_str().trim()
                );
            }
            let text = out.stdout_str();
            let line = text.lines().next().unwrap_or("");
            let mut parts = line.rsplitn(3, '|');
            let mtime = parts.next().unwrap_or("").trim().parse::<u64>().ok();
            let len = parts.next().unwrap_or("");
            let kind = parts.next().ok_or_else(|| {
                anyhow!("unexpected stat output for {}: {line}", path.display())
            })?;
            Ok(FileMetadata {
                is_file: kind.starts_with("regular"),
                is_dir: kind.starts_with("directory"),
                is_symlink: kind.contains("symbolic link"),
                len: len.trim().parse().unwrap_or(0),
                modified: mtime.map(|secs| {
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
                }),
            })
        })
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        self.ensure_guest_mapped(path)?;
        super::run_blocking(|| {
            let script = format!("realpath -- {}", sh_quote(path));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "canonicalize {} failed: {}",
                    path.display(),
                    out.stderr_str().trim()
                );
            }
            let resolved = PathBuf::from(out.stdout_str().trim());
            self.ensure_guest_mapped(&resolved)?;
            Ok(resolved)
        })
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        self.ensure_guest_mapped(path)?;
        super::run_blocking(|| {
            let script = format!("mkdir -p -- {}", sh_quote(path));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "create_dir_all {} failed: {}",
                    path.display(),
                    out.stderr_str().trim()
                );
            }
            Ok(())
        })
    }

    fn read_to_string(&self, path: &Path) -> Result<String> {
        let bytes = self.read_file(path)?;
        String::from_utf8(bytes)
            .map_err(|e| anyhow!("read_to_string {}: not UTF-8: {e}", path.display()))
    }

    fn open_reader(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
        self.ensure_guest_mapped(path)?;
        let meta = self.metadata(path)?;
        if meta.is_dir {
            bail!("无法打开目录作为文件: {}", path.display());
        }
        self.files.open_reader(path, meta.len)
    }

    fn walk(&self, root: &Path, opts: WalkOptions) -> Result<Vec<WalkEntry>> {
        self.ensure_guest_mapped(root)?;
        super::run_blocking(|| {
            if opts.respect_gitignore {
                let mut script = format!(
                    "rg --files --no-messages --max-depth {}",
                    opts.max_depth.max(1)
                );
                if opts.include_hidden {
                    script.push_str(" --hidden");
                }
                script.push_str(&format!(" -- {}", sh_quote(root)));
                match self.run_sh(&script) {
                    Ok(out) if out.success() || out.status == 1 => {
                        return Ok(out
                            .stdout_str()
                            .lines()
                            .filter(|l| !l.is_empty())
                            .map(|l| WalkEntry {
                                path: PathBuf::from(l),
                                is_dir: false,
                                is_symlink: false,
                            })
                            .collect());
                    }
                    Ok(out) => {
                        log::warn!(
                            "envd walk: rg 失败，回退 find root={} status={} stderr={}",
                            root.display(),
                            out.status,
                            out.stderr_str().trim()
                        );
                    }
                    Err(e) => {
                        log::warn!(
                            "envd walk: rg 不可用，回退 find root={}: {e:#}",
                            root.display()
                        );
                    }
                }
            }
            self.find_entries(
                root,
                opts.max_depth,
                opts.include_hidden,
                opts.exclude_git_metadata,
            )
        })
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        self.ensure_guest_mapped(path)?;
        super::run_blocking(|| {
            let script = format!("rm -f -- {}", sh_quote(path));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "remove_file {} failed: {}",
                    path.display(),
                    out.stderr_str().trim()
                );
            }
            Ok(())
        })
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        self.ensure_guest_mapped(path)?;
        super::run_blocking(|| {
            let script = format!("rm -rf -- {}", sh_quote(path));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "remove_dir_all {} failed: {}",
                    path.display(),
                    out.stderr_str().trim()
                );
            }
            Ok(())
        })
    }

    fn set_executable(&self, path: &Path) -> Result<()> {
        self.ensure_guest_mapped(path)?;
        super::run_blocking(|| {
            let script = format!("chmod 700 -- {}", sh_quote(path));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "set_executable {} failed: {}",
                    path.display(),
                    out.stderr_str().trim()
                );
            }
            Ok(())
        })
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        self.ensure_guest_mapped(from)?;
        self.ensure_guest_mapped(to)?;
        super::run_blocking(|| {
            let script = format!("mkdir -p -- {} && mv -f -- {} {}", sh_quote(to.parent().unwrap_or(to)), sh_quote(from), sh_quote(to));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "rename {} -> {} failed: {}",
                    from.display(),
                    to.display(),
                    out.stderr_str().trim()
                );
            }
            Ok(())
        })
    }

    /// 容器内复制保留权限位（技能脚本的可执行位不能丢）。
    fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
        self.ensure_guest_mapped(from)?;
        self.ensure_guest_mapped(to)?;
        super::run_blocking(|| {
            let script = format!("mkdir -p -- {} && cp -p -- {} {}", sh_quote(to.parent().unwrap_or(to)), sh_quote(from), sh_quote(to));
            let out = self.run_sh(&script)?;
            if !out.success() {
                bail!(
                    "copy_file {} -> {} failed: {}",
                    from.display(),
                    to.display(),
                    out.stderr_str().trim()
                );
            }
            Ok(())
        })
    }
}

// ---------------------------------------------------------------- 协议编解码

/// 从 Connect 流里读一帧：`(flags, body)`；流结束返回 `None`。
fn read_connect_frame(stream: &mut impl std::io::Read) -> Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 5];
    match stream.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(anyhow!("读 connect 帧头失败: {e}")),
    }
    let flags = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    let mut body = vec![0u8; len];
    stream
        .read_exact(&mut body)
        .map_err(|e| anyhow!("读 connect 帧体失败: {e}"))?;
    Ok(Some((flags, body)))
}

/// Streaming exec 状态：主线程轮询 cancel / wall，泵线程写 stdout/stderr/exit。
#[derive(Default)]
struct ExecStreamState {
    stdout: Mutex<Vec<u8>>,
    stderr: Mutex<Vec<u8>>,
    exit: Mutex<Option<i32>>,
    guest_timed_out: AtomicBool,
}

impl ExecStreamState {
    fn exit_code(&self) -> Option<i32> {
        *self.exit.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn guest_timed_out(&self) -> bool {
        self.guest_timed_out.load(Ordering::SeqCst)
    }
    fn take_stdout(&self) -> Vec<u8> {
        std::mem::take(&mut *self.stdout.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn take_stderr(&self) -> Vec<u8> {
        std::mem::take(&mut *self.stderr.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Exec 专用泵：累积 stdout/stderr，并解析 end（含 guest timeout 字样）。
fn pump_exec_frames(
    mut stream: std::io::BufReader<reqwest::blocking::Response>,
    pid_tx: std::sync::mpsc::Sender<Result<u32>>,
    state: Arc<ExecStreamState>,
) {
    let mut announced_pid = false;
    loop {
        match read_connect_frame(&mut stream) {
            Ok(Some((flags, body))) => {
                if flags & 0x02 != 0 {
                    break;
                }
                let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                if !announced_pid {
                    let pid = v
                        .pointer("/event/start/pid")
                        .or_else(|| v.pointer("/event/start/process/pid"))
                        .and_then(|p| p.as_u64());
                    if let Some(pid) = pid {
                        announced_pid = true;
                        let _ = pid_tx.send(Ok(pid as u32));
                    }
                }
                if let Some(b64) = v.pointer("/event/data/stdout").and_then(|s| s.as_str()) {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        if let Ok(mut out) = state.stdout.lock() {
                            out.extend_from_slice(&bytes);
                        }
                    }
                }
                if let Some(b64) = v.pointer("/event/data/stderr").and_then(|s| s.as_str()) {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        if let Ok(mut err) = state.stderr.lock() {
                            err.extend_from_slice(&bytes);
                        }
                    }
                }
                if let Some(end) = v.pointer("/event/end") {
                    let status = end.get("status").and_then(|x| x.as_str()).unwrap_or("");
                    let error = end.get("error").and_then(|x| x.as_str()).unwrap_or("");
                    if error.contains("timed out")
                        || error.contains("timeout")
                        || status.contains("timed out")
                        || status.contains("timeout")
                    {
                        state.guest_timed_out.store(true, Ordering::SeqCst);
                    }
                    let signaled = status.contains("signal")
                        || error.contains("signal")
                        || status.contains("killed")
                        || error.contains("killed");
                    let code = match end.get("exitCode").and_then(|c| c.as_i64()) {
                        Some(c) => c as i32,
                        None if signaled => -1,
                        None => 0,
                    };
                    if let Ok(mut exit) = state.exit.lock() {
                        *exit = Some(code);
                    }
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                if !announced_pid {
                    let _ = pid_tx.send(Err(anyhow!("读 connect 帧失败: {e}")));
                } else {
                    log::warn!("envd exec 流读取失败: {e}");
                }
                break;
            }
        }
    }
    if !announced_pid {
        let _ = pid_tx.send(Err(anyhow!("envd exec: 流结束但没收到 start 事件")));
    }
    if state.exit_code().is_none() {
        if let Ok(mut exit) = state.exit.lock() {
            *exit = Some(-1);
        }
    }
}

/// 后台泵：把 stdout 推进 channel，退出时写 exit code。
fn pump_process_frames(
    mut stream: std::io::BufReader<reqwest::blocking::Response>,
    tx: std::sync::mpsc::Sender<Vec<u8>>,
    pid_tx: std::sync::mpsc::Sender<Result<u32>>,
    exit: Arc<Mutex<Option<i32>>>,
    alive: Arc<AtomicBool>,
) {
    let mut announced_pid = false;
    loop {
        match read_connect_frame(&mut stream) {
            Ok(Some((flags, body))) => {
                if flags & 0x02 != 0 {
                    break;
                }
                let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                if !announced_pid {
                    // 实测 envd 发的是 `{"event":{"start":{"pid":N}}}`；
                    // 兼容个别版本多包一层 `process`。
                    let pid = v
                        .pointer("/event/start/pid")
                        .or_else(|| v.pointer("/event/start/process/pid"))
                        .and_then(|p| p.as_u64());
                    if let Some(pid) = pid {
                        announced_pid = true;
                        let _ = pid_tx.send(Ok(pid as u32));
                    }
                }
                // pty 会话的输出走 `data.pty`（不是 stdout），合并进同一路字节流。
                if let Some(b64) = v.pointer("/event/data/pty").and_then(|s| s.as_str()) {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        if !bytes.is_empty() && tx.send(bytes).is_err() {
                            break;
                        }
                    }
                }
                if let Some(b64) = v.pointer("/event/data/stdout").and_then(|s| s.as_str()) {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        if !bytes.is_empty() && tx.send(bytes).is_err() {
                            break;
                        }
                    }
                }
                // stderr 也并进同一路字节流：terminal 空闲计时要看到 stderr，
                // 否则「只有日志打到 stderr」的长命令会被误判为空闲超时。
                if let Some(b64) = v.pointer("/event/data/stderr").and_then(|s| s.as_str()) {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        if !bytes.is_empty() && tx.send(bytes).is_err() {
                            break;
                        }
                    }
                }
                if let Some(end) = v.pointer("/event/end") {
                    // envd 在退出码为 0 时**不写** `exitCode`；被信号杀死时也没有，
                    // 但 `status`/`error` 里带 signal/killed 字样。规则与 exec 保持一致。
                    let status = end.get("status").and_then(|x| x.as_str()).unwrap_or("");
                    let error = end.get("error").and_then(|x| x.as_str()).unwrap_or("");
                    let signaled = status.contains("signal")
                        || error.contains("signal")
                        || status.contains("killed");
                    let code = match end.get("exitCode").and_then(|c| c.as_i64()) {
                        Some(c) => c as i32,
                        None if signaled => -1,
                        None => 0,
                    };
                    *exit.lock().unwrap() = Some(code);
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                if !announced_pid {
                    let _ = pid_tx.send(Err(anyhow!("读 connect 帧失败: {e}")));
                } else {
                    log::warn!("envd spawn 流读取失败: {e}");
                }
                break;
            }
        }
    }
    if !announced_pid {
        let _ = pid_tx.send(Err(anyhow!("envd spawn: 流结束但没收到 start 事件")));
    }
    alive.store(false, Ordering::SeqCst);
    if exit.lock().unwrap().is_none() {
        *exit.lock().unwrap() = Some(-1);
    }
}

/// `ChildHandle` 的 channel 读端。
struct ChannelReader {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
    closed: bool,
}

impl std::io::Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.buf.len() {
            if self.closed {
                return Ok(0);
            }
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => {
                    self.closed = true;
                    return Ok(0);
                }
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// 远端常驻子进程。
///
/// 协议（官方 E2B）：
/// - 启动：`Process/Start`（server streaming，不设总超时）；
/// - 写 stdin：`Process/SendInput`，body `{"process":{...},"input":{"stdin":"<base64>"}}`；
/// - 关 stdin：`Process/CloseStdin`（仅非 PTY）；
/// - 收尾：`Process/SendSignal`，`signal: "SIGNAL_SIGKILL"`。
struct EnvdChild {
    http: reqwest::blocking::Client,
    envd_url: String,
    auth: Option<String>,
    pid: u32,
    stdout_rx: Receiver<Vec<u8>>,
    exit: Arc<Mutex<Option<i32>>>,
    alive: Arc<AtomicBool>,
}

/// 沙箱内交互式终端：pty 由 envd 分配，输入走 `input.pty`，resize 走 `Process.Update`。
struct EnvdPty {
    http: reqwest::blocking::Client,
    envd_url: String,
    auth: Option<String>,
    pid: u32,
    rx: Mutex<Option<Receiver<Vec<u8>>>>,
    exit: Arc<Mutex<Option<i32>>>,
    alive: Arc<AtomicBool>,
}

impl EnvdPty {
    fn unary(&self, method: &str, body: Value) -> Result<()> {
        // May be called from async registry tools / UI resize; never touch
        // reqwest::blocking on a tokio worker.
        let http = self.http.clone();
        let url = format!("{}/process.Process/{}", self.envd_url, method);
        let auth = self.auth.clone();
        let body = serde_json::to_vec(&body)?;
        let method = method.to_string();
        super::run_blocking(move || {
            let req = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Connect-Protocol-Version", "1")
                .timeout(Duration::from_secs(30))
                .body(body);
            let resp = add_auth(req, auth.as_deref())
                .send()
                .map_err(|e| {
                    super::self_heal::transport_error(&format!("envd pty {method} 请求失败"), e)
                })?;
            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            let body = resp.bytes().unwrap_or_default().to_vec();
            bail!(
                "envd pty {method} 失败: HTTP {} {}",
                status.as_u16(),
                snippet(&body)
            )
        })
    }
}

impl PtyHandle for EnvdPty {
    fn id(&self) -> u32 {
        self.pid
    }
    fn write(&self, data: &[u8]) -> Result<()> {
        if !self.alive.load(Ordering::SeqCst) {
            bail!("pty 已退出，无法写入");
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        self.unary(
            "SendInput",
            json!({ "process": { "pid": self.pid }, "input": { "pty": encoded } }),
        )
    }
    fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.unary(
            "Update",
            json!({
                "process": { "pid": self.pid },
                "pty": { "size": { "cols": cols.max(1), "rows": rows.max(1) } }
            }),
        )
    }
    fn take_reader(&self) -> Result<Box<dyn std::io::Read + Send>> {
        let rx = self
            .rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| anyhow!("pty 输出流只能取一次"))?;
        Ok(Box::new(ChannelReader {
            rx,
            buf: Vec::new(),
            pos: 0,
            closed: false,
        }))
    }
    fn try_wait(&self) -> Result<Option<i32>> {
        Ok(*self.exit.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn kill(&self) -> Result<()> {
        self.unary(
            "SendSignal",
            json!({ "process": { "pid": self.pid }, "signal": "SIGNAL_SIGKILL" }),
        )
    }
}

impl EnvdChild {
    fn unary(&self, method: &str, body: Value) -> Result<()> {
        // MCP / hooks / terminal may call ChildHandle from an async worker.
        let http = self.http.clone();
        let url = format!("{}/process.Process/{}", self.envd_url, method);
        let auth = self.auth.clone();
        let body = serde_json::to_vec(&body)?;
        let method = method.to_string();
        super::run_blocking(move || {
            let req = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Connect-Protocol-Version", "1")
                .timeout(Duration::from_secs(30))
                .body(body);
            let resp = add_auth(req, auth.as_deref())
                .send()
                .map_err(|e| super::self_heal::transport_error(&format!("envd {method} 请求失败"), e))?;
            let status = resp.status();
            if status.is_success() {
                return Ok(());
            }
            let body = resp.bytes().unwrap_or_default().to_vec();
            let text = snippet(&body);
            if status.as_u16() == 501 || text.contains("unimplemented") {
                bail!(
                    "网关未实现 process.Process/{method}（HTTP {} {}）：常驻进程需要真 E2B 或 CubeSandbox，e2b-local shim 不支持",
                    status.as_u16(),
                    text
                );
            }
            bail!("envd {method} 失败: HTTP {} {}", status.as_u16(), text)
        })
    }
}

impl ChildHandle for EnvdChild {
    fn id(&self) -> u32 {
        self.pid
    }

    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        if !self.alive.load(Ordering::SeqCst) {
            bail!("子进程已退出，无法写入 stdin");
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        self.unary(
            "SendInput",
            json!({ "process": { "pid": self.pid }, "input": { "stdin": encoded } }),
        )
    }

    fn close_stdin(&mut self) -> Result<()> {
        self.unary("CloseStdin", json!({ "process": { "pid": self.pid } }))
    }

    fn reader(&mut self) -> Result<Box<dyn std::io::BufRead + Send>> {
        // 每个句柄只能取一次：把 channel 读端交出去。
        let rx = std::mem::replace(&mut self.stdout_rx, {
            let (_tx, rx) = channel();
            rx
        });
        Ok(Box::new(std::io::BufReader::new(ChannelReader {
            rx,
            buf: Vec::new(),
            pos: 0,
            closed: false,
        })))
    }

    fn try_wait(&mut self) -> Result<Option<i32>> {
        Ok(*self.exit.lock().unwrap())
    }

    fn wait(&mut self) -> Result<i32> {
        loop {
            if let Some(code) = *self.exit.lock().unwrap() {
                return Ok(code);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn kill(&mut self) -> Result<()> {
        self.unary(
            "SendSignal",
            json!({ "process": { "pid": self.pid }, "signal": "SIGNAL_SIGKILL" }),
        )?;
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn basic_auth_header(user: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:"));
    format!("Basic {encoded}")
}

fn add_auth(
    req: reqwest::blocking::RequestBuilder,
    auth: Option<&str>,
) -> reqwest::blocking::RequestBuilder {
    match auth {
        Some(auth) => req.header("Authorization", auth),
        None => req,
    }
}

/// Connect 请求帧：`[0x00][len:4BE][payload]`。
pub(crate) fn encode_connect_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// 解 Connect 响应帧，返回 `(flags, body)`；遇到 `flags & 0x02`（流结束）后停止。
#[cfg(test)]
pub(crate) fn decode_connect_frames(raw: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + 5 <= raw.len() {
        let flags = raw[i];
        let len = u32::from_be_bytes([raw[i + 1], raw[i + 2], raw[i + 3], raw[i + 4]]) as usize;
        let start = i + 5;
        if start + len > raw.len() {
            break;
        }
        out.push((flags, raw[start..start + len].to_vec()));
        i = start + len;
        if flags & 0x02 != 0 {
            break;
        }
    }
    out
}

#[derive(Debug, Default, PartialEq, Eq)]
#[cfg(test)]
pub(crate) struct ParsedExec {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// `None` = 流里没有 end 事件（进程没跑起来 / 连接被掐断）。
    pub exit_code: Option<i32>,
    pub timed_out: bool,
}

#[cfg(test)]
pub(crate) fn parse_exec_frames(raw: &[u8]) -> ParsedExec {
    let mut out = ParsedExec::default();
    for (flags, body) in decode_connect_frames(raw) {
        if flags & 0x02 != 0 {
            break;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        let Some(event) = v.get("event") else {
            continue;
        };
        if let Some(data) = event.get("data") {
            if let Some(s) = data.get("stdout").and_then(|x| x.as_str()) {
                if let Ok(bytes) = BASE64.decode(s) {
                    out.stdout.extend_from_slice(&bytes);
                }
            }
            if let Some(s) = data.get("stderr").and_then(|x| x.as_str()) {
                if let Ok(bytes) = BASE64.decode(s) {
                    out.stderr.extend_from_slice(&bytes);
                }
            }
        }
        if let Some(end) = event.get("end") {
            let code = end.get("exitCode").and_then(|x| x.as_i64()).map(|v| v as i32);
            let status = end.get("status").and_then(|x| x.as_str()).unwrap_or("");
            let error = end.get("error").and_then(|x| x.as_str()).unwrap_or("");
            if error.contains("timed out")
                || error.contains("timeout")
                || status.contains("timed out")
                || status.contains("timeout")
            {
                out.timed_out = true;
            }
            let signaled = status.contains("signal")
                || error.contains("signal")
                || status.contains("killed")
                || error.contains("killed");
            out.exit_code = Some(match code {
                Some(c) => c,
                None if signaled => -1,
                None => 0,
            });
        }
    }
    out
}

/// `find` 遍历脚本：**起点是 `.`**，调用方必须把 cwd 设成 walk 根。
///
/// `-path` / `-name` 匹配的是 find 打印出来的路径。用绝对起点时
/// `! -path '*/.*'` 会把「祖先目录本身是隐藏名」的整棵子树一起排掉——容器里技能树
/// 在 `/home/pointer/.pointer/...` 下，于是 `file_glob` 恒为 0 条（`file_list` 走
/// `include_hidden = true`、`file_grep` 走 rg，都不受影响，问题只在这里暴露）。
///
/// `%P` 是相对起点的路径，配合 [`join_walk_rel`] 还原成环境内绝对路径。
fn find_entries_script(max_depth: usize, include_hidden: bool, exclude_git: bool) -> String {
    let mut script = format!("find . -mindepth 1 -maxdepth {}", max_depth.max(1));
    if !include_hidden {
        script.push_str(" ! -path '*/.*'");
    }
    if exclude_git {
        script.push_str(" ! -path '*/.git/*' ! -name .git");
    }
    script.push_str(" -printf '%y\\0%P\\0'");
    script
}

/// `%P`（相对 walk 根）→ 环境内绝对路径。
fn join_walk_rel(root: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    }
}

/// 解析 `find -printf '%y\0%P\0'` 的输出（相对 walk 根）。
fn parse_find_nul(raw: &[u8]) -> Vec<(char, PathBuf)> {
    let mut parts = raw.split(|b| *b == 0);
    let mut out = Vec::new();
    while let Some(kind) = parts.next() {
        if kind.is_empty() {
            break;
        }
        let Some(path) = parts.next() else { break };
        if path.is_empty() {
            break;
        }
        let kind = String::from_utf8_lossy(kind).chars().next().unwrap_or('?');
        out.push((kind, PathBuf::from(String::from_utf8_lossy(path).into_owned())));
    }
    out
}

fn cap_bytes(mut data: Vec<u8>, cap: usize) -> (Vec<u8>, bool) {
    if data.len() > cap {
        data.truncate(cap);
        (data, true)
    } else {
        (data, false)
    }
}

fn snippet(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    let clipped: String = trimmed.chars().take(400).collect();
    if trimmed.chars().count() > 400 {
        format!("{clipped}…")
    } else {
        clipped
    }
}

fn path_to_str(path: &Path) -> Result<String> {
    if !path.is_absolute() {
        bail!("envd 环境只接受绝对路径: {}", path.display());
    }
    Ok(path.to_string_lossy().into_owned())
}

fn sh_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// 容器内原子写的 shell 脚本：`set -C`（noclobber）让 `>` 以 `O_EXCL` 打开。
///
/// 目标已存在时重定向失败、`cat` 不执行，原文件不会被截断；这里刻意不带
/// `|| true` 之类的回落——「已经有人占了」就是要让调用方看到失败。
fn noclobber_write_script(path: &Path) -> String {
    format!("set -C; cat > {}", sh_quote(path))
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{}", std::process::id(), nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_auth_header_encodes_guest_user() {
        assert_eq!(basic_auth_header("pointer"), "Basic cG9pbnRlcjo=");
        assert_eq!(basic_auth_header("root"), "Basic cm9vdDo=");
    }

    #[test]
    fn default_env_contains_ignores_missing_and_empty_values() {
        let mut default_env = BTreeMap::new();
        default_env.insert("LANG".to_string(), "zh_CN.UTF-8".to_string());
        default_env.insert("LC_ALL".to_string(), String::new());
        let env = EnvdEnv::stub_for_tests(EnvdEnvSpec {
            envd_url: "http://127.0.0.1:9".into(),
            workspace_root: PathBuf::from("/home/pointer/.pointer/workspaces"),
            skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
            home_root: PathBuf::from("/home/pointer"),
            data_root: PathBuf::from("/home/pointer/.pointer"),
            path_map: PathMap::new(Vec::new()),
            kind: EnvKind::Headless,
            capabilities: Capabilities::headless(),
            enforce_guest_map: false,
            guest_os_hint: None,
            default_env,
            guest_user: None,
        });
        assert!(env.default_env_contains("LANG"));
        assert!(!env.default_env_contains("LC_ALL"));
        assert!(!env.default_env_contains("LANGUAGE"));
    }

    /// 回归：探测 guest OS 失败必须兜底成 **Linux**，不能回落宿主。
    ///
    /// 场景是 macOS 宿主 + 远端 Linux 沙箱：`uname` 探测失败（envd 未就绪 / 网络
    /// 抖动）时旧实现报宿主 `macOS`，环境段写 `- OS: macOS`、computer 加载 macOS
    /// 的窗口 / 快捷键提示，实际却是 Linux 容器。stub 的 envd 端口不可连，
    /// 走的正是探测失败那条路。
    #[test]
    fn guest_os_probe_failure_falls_back_to_linux() {
        let env = EnvdEnv::stub_for_tests(EnvdEnvSpec {
            envd_url: "http://127.0.0.1:9".into(),
            workspace_root: PathBuf::from("/home/pointer/.pointer/workspaces"),
            skills_root: PathBuf::from("/home/pointer/.pointer/skills"),
            home_root: PathBuf::from("/home/pointer"),
            data_root: PathBuf::from("/home/pointer/.pointer"),
            path_map: PathMap::new(Vec::new()),
            kind: EnvKind::Headless,
            capabilities: Capabilities::headless(),
            enforce_guest_map: false,
            // 远端镜像不固定：强制走探测，而不是拿常量短路。
            guest_os_hint: None,
            default_env: BTreeMap::new(),
            guest_user: None,
        });
        assert_eq!(env.guest_os(), "Linux");
    }

    /// 回归：`find` 必须以 walk 根为起点（`.` + cwd），隐藏过滤才会相对 walk 根判定。
    ///
    /// 旧实现把**绝对路径**当起点，`! -path '*/.*'` 匹配的是绝对路径：祖先目录
    /// 叫 `.pointer` 时（容器技能树 `/home/pointer/.pointer/...`）整棵子树被排掉，
    /// `file_glob` 恒返回 0 条（`file_list` 走 include_hidden=true、`file_grep` 走 rg，
    /// 都不经过这条过滤，所以只有 glob 暴露）。
    #[test]
    fn find_entries_script_starts_at_walk_root() {
        let script = find_entries_script(8, false, true);
        assert!(
            script.starts_with("find . -mindepth 1 -maxdepth 8"),
            "find 起点必须是 `.`（cwd = walk 根）: {script}"
        );
        assert!(script.contains("! -path '*/.*'"), "{script}");
        assert!(
            script.contains("! -path '*/.git/*' ! -name .git"),
            "{script}"
        );
        // `%P` 是相对起点的路径；`%p` 是绝对路径，回到「绝对路径参与匹配」的老问题。
        assert!(script.contains("-printf '%y\\0%P\\0'"), "{script}");

        // `file_list`（include_hidden = true，不跳 .git）不带任何路径过滤。
        let all = find_entries_script(2, true, false);
        assert!(all.starts_with("find . -mindepth 1 -maxdepth 2"), "{all}");
        assert!(!all.contains("-path"), "{all}");
    }

    /// `%P` 是相对 walk 根的路径，输出给调用方的必须是环境内绝对路径。
    #[test]
    fn walk_entries_are_absolute_guest_paths() {
        assert_eq!(
            join_walk_rel(
                Path::new("/home/pointer/.pointer/skills"),
                Path::new("system/find-skills/SKILL.md")
            ),
            PathBuf::from("/home/pointer/.pointer/skills/system/find-skills/SKILL.md")
        );
        assert_eq!(
            join_walk_rel(Path::new("/"), Path::new("home")),
            PathBuf::from("/home")
        );
    }

    #[test]
    fn connect_frame_roundtrip() {
        let payload = br#"{"process":{"cmd":"true"}}"#;
        let framed = encode_connect_frame(payload);
        assert_eq!(framed[0], 0);
        assert_eq!(
            u32::from_be_bytes([framed[1], framed[2], framed[3], framed[4]]) as usize,
            payload.len()
        );
        let frames = decode_connect_frames(&framed);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1, payload);
    }

    #[test]
    fn decode_stops_at_end_of_stream() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&encode_connect_frame(b"a"));
        raw.push(0x02);
        raw.extend_from_slice(&2u32.to_be_bytes());
        raw.extend_from_slice(b"{}");
        raw.extend_from_slice(&encode_connect_frame(b"b"));
        let frames = decode_connect_frames(&raw);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1].0, 0x02);
    }

    #[test]
    fn decode_ignores_truncated_tail() {
        let mut raw = encode_connect_frame(b"abc");
        raw.extend_from_slice(&[0, 0, 0, 0]); // 只有 4 字节头
        let frames = decode_connect_frames(&raw);
        assert_eq!(frames.len(), 1);
    }

    fn frames_for(events: &[&str]) -> Vec<u8> {
        let mut raw = Vec::new();
        for e in events {
            raw.extend_from_slice(&encode_connect_frame(e.as_bytes()));
        }
        raw.push(0x02);
        raw.extend_from_slice(&2u32.to_be_bytes());
        raw.extend_from_slice(b"{}");
        raw
    }

    #[test]
    fn parse_exec_collects_base64_stdout_and_stderr() {
        // "out\n" / "err\n" 的 base64
        let raw = frames_for(&[
            r#"{"event":{"start":{"pid":13}}}"#,
            r#"{"event":{"data":{"stdout":"b3V0Cg=="}}}"#,
            r#"{"event":{"data":{"stderr":"ZXJyCg=="}}}"#,
            r#"{"event":{"end":{"exitCode":7,"exited":true,"status":"exit status 7","error":"exit status 7"}}}"#,
        ]);
        let parsed = parse_exec_frames(&raw);
        assert_eq!(parsed.stdout, b"out\n");
        assert_eq!(parsed.stderr, b"err\n");
        assert_eq!(parsed.exit_code, Some(7));
        assert!(!parsed.timed_out);
    }

    #[test]
    fn parse_exec_treats_missing_exit_code_as_zero() {
        let raw = frames_for(&[
            r#"{"event":{"start":{"pid":1}}}"#,
            r#"{"event":{"end":{"exited":true,"status":"exit status 0"}}}"#,
        ]);
        assert_eq!(parse_exec_frames(&raw).exit_code, Some(0));
    }

    #[test]
    fn parse_exec_maps_signal_to_minus_one() {
        let raw = frames_for(&[r#"{"event":{"end":{"exited":false,"status":"signal: killed"}}}"#]);
        assert_eq!(parse_exec_frames(&raw).exit_code, Some(-1));
    }

    #[test]
    fn parse_exec_flags_timeout() {
        let raw = frames_for(&[r#"{"event":{"end":{"status":"process timed out"}}}"#]);
        let parsed = parse_exec_frames(&raw);
        assert!(parsed.timed_out);
        assert_eq!(parsed.exit_code, Some(0));
    }

    #[test]
    fn parse_exec_without_end_event_has_no_exit_code() {
        let raw = encode_connect_frame(br#"{"event":{"start":{"pid":1}}}"#);
        assert_eq!(parse_exec_frames(&raw).exit_code, None);
    }

    #[test]
    fn find_output_parses_type_and_path_pairs() {
        let raw = b"d\0/home/pointer/.pointer/workspaces/sub\0f\0/home/pointer/.pointer/workspaces/sub/a.txt\0l\0/home/pointer/.pointer/workspaces/link\0";
        let parsed = parse_find_nul(raw);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], ('d', PathBuf::from("/home/pointer/.pointer/workspaces/sub")));
        assert_eq!(parsed[1], ('f', PathBuf::from("/home/pointer/.pointer/workspaces/sub/a.txt")));
        assert_eq!(parsed[2], ('l', PathBuf::from("/home/pointer/.pointer/workspaces/link")));
    }

    #[test]
    fn find_output_ignores_empty_tail() {
        assert!(parse_find_nul(b"").is_empty());
        assert_eq!(parse_find_nul(b"f\0/a\0").len(), 1);
    }

    #[test]
    fn cap_bytes_marks_truncation() {
        let (data, truncated) = cap_bytes(b"abcdef".to_vec(), 3);
        assert_eq!(data, b"abc");
        assert!(truncated);
        let (data, truncated) = cap_bytes(b"ab".to_vec(), 3);
        assert_eq!(data, b"ab");
        assert!(!truncated);
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(sh_quote(Path::new("/a b/c")), "'/a b/c'");
        assert_eq!(sh_quote(Path::new("/a'b")), "'/a'\\''b'");
    }

    /// 容器档位的 `create_new` 必须走 shell 的 noclobber：普通 `>` 会截断已有文件，
    /// 而 envd 的写接口只能整文件覆盖。
    #[test]
    fn noclobber_write_script_uses_shell_noclobber() {
        let script = noclobber_write_script(Path::new("/home/pointer/.pointer/worktrees/a b/pointer-thread.json"));
        assert!(script.contains("set -C"), "{script}");
        assert!(
            script.contains("cat > '/home/pointer/.pointer/worktrees/a b/pointer-thread.json'"),
            "{script}"
        );
        // 不许带回落：目标已存在就是要让调用方看到失败。
        assert!(!script.contains("||"), "{script}");
    }

    #[test]
    fn relative_paths_are_rejected() {
        assert!(path_to_str(Path::new("relative/x")).is_err());
        assert!(path_to_str(Path::new("/abs/x")).is_ok());
    }

    #[test]
    fn read_connect_frame_parses_frames() {
        let mut raw = Vec::new();
        raw.extend(encode_connect_frame(
            br#"{"event":{"start":{"process":{"pid":7}}}}"#,
        ));
        raw.extend(encode_connect_frame(br#"{"event":{"end":{"exitCode":3}}}"#));
        let mut cur = std::io::Cursor::new(raw);
        let (flags, body) = read_connect_frame(&mut cur).unwrap().expect("frame 1");
        assert_eq!(flags, 0);
        assert!(String::from_utf8_lossy(&body).contains("\"pid\":7"));
        let (_, body2) = read_connect_frame(&mut cur).unwrap().expect("frame 2");
        assert!(String::from_utf8_lossy(&body2).contains("exitCode"));
        assert!(read_connect_frame(&mut cur).unwrap().is_none(), "EOF 返回 None");
    }

}
