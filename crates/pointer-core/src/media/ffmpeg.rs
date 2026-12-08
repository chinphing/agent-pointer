use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
// Windows 走进程内 PATH 扫描，不构造 Command，因此只在非 Windows 平台导入。
#[cfg(not(windows))]
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use crate::env::Environment;

/// 探测工具可用性的上限：一次出站不能卡在探测上，超时按「不可用」处理。
const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns true when both ffmpeg and ffprobe resolve and respond to `-version`.
pub fn ffmpeg_available(env: &Arc<dyn Environment>) -> bool {
    matches!(probe_ffmpeg_tools(env).status, FfmpegToolStatus::Ready)
}

pub fn resolve_ffmpeg(env: &Arc<dyn Environment>) -> Option<PathBuf> {
    resolve_tool(env, "ffmpeg")
}

pub fn resolve_ffprobe(env: &Arc<dyn Environment>) -> Option<PathBuf> {
    resolve_tool(env, "ffprobe")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FfmpegToolStatus {
    Ready,
    NotFound,
    Partial,
    NotExecutable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FfmpegToolProbe {
    pub status: FfmpegToolStatus,
    pub ffmpeg_available: bool,
    pub ffprobe_available: bool,
    pub ffmpeg_path: Option<String>,
    pub ffprobe_path: Option<String>,
    pub detail: Option<String>,
}

pub fn probe_ffmpeg_tools(env: &Arc<dyn Environment>) -> FfmpegToolProbe {
    let ffmpeg_path = resolve_tool(env, "ffmpeg");
    let ffprobe_path = resolve_tool(env, "ffprobe");
    let ffmpeg_found = ffmpeg_path.is_some();
    let ffprobe_found = ffprobe_path.is_some();

    if !ffmpeg_found && !ffprobe_found {
        return FfmpegToolProbe {
            status: FfmpegToolStatus::NotFound,
            ffmpeg_available: false,
            ffprobe_available: false,
            ffmpeg_path: None,
            ffprobe_path: None,
            detail: Some("未找到 ffmpeg 与 ffprobe 可执行文件".into()),
        };
    }

    if !ffmpeg_found || !ffprobe_found {
        let missing = if !ffmpeg_found { "ffmpeg" } else { "ffprobe" };
        return FfmpegToolProbe {
            status: FfmpegToolStatus::Partial,
            ffmpeg_available: false,
            ffprobe_available: false,
            ffmpeg_path: ffmpeg_path.as_ref().map(|p| path_display(p.as_path())),
            ffprobe_path: ffprobe_path.as_ref().map(|p| path_display(p.as_path())),
            detail: Some(format!("仅找到部分组件，缺少 {missing}")),
        };
    }

    let ffmpeg_path = ffmpeg_path.expect("ffmpeg path");
    let ffprobe_path = ffprobe_path.expect("ffprobe path");
    let ffmpeg_ok = tool_responds_to_version(env, &ffmpeg_path);
    let ffprobe_ok = tool_responds_to_version(env, &ffprobe_path);
    if !ffmpeg_ok || !ffprobe_ok {
        let broken = if !ffmpeg_ok { "ffmpeg" } else { "ffprobe" };
        return FfmpegToolProbe {
            status: FfmpegToolStatus::NotExecutable,
            ffmpeg_available: false,
            ffprobe_available: false,
            ffmpeg_path: Some(path_display(ffmpeg_path.as_path())),
            ffprobe_path: Some(path_display(ffprobe_path.as_path())),
            detail: Some(format!("{broken} 已找到但执行失败（权限、架构或安装损坏）")),
        };
    }

    FfmpegToolProbe {
        status: FfmpegToolStatus::Ready,
        ffmpeg_available: true,
        ffprobe_available: true,
        ffmpeg_path: Some(path_display(ffmpeg_path.as_path())),
        ffprobe_path: Some(path_display(ffprobe_path.as_path())),
        detail: None,
    }
}

fn path_display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn tool_responds_to_version(env: &Arc<dyn Environment>, path: &Path) -> bool {
    // 走 exec：local 用绝对路径，headless 用工具名在沙箱里解析。
    let program = path.to_string_lossy().into_owned();
    crate::media::exec::run(env, &program, &["-version".to_string()])
        .map(|o| o.success())
        .unwrap_or(false)
}

fn resolve_tool(env: &Arc<dyn Environment>, name: &str) -> Option<PathBuf> {
    // headless/desktop：媒体工具装在沙箱镜像里，返回名字让 `exec` 走沙箱 PATH；
    // 在宿主上扫出来的绝对路径在沙箱里并不存在。
    //
    // 但「返回名字」不等于「真能跑」：镜像默认不装 ffmpeg，一律 `Some` 会让上层
    // 白白把整段字节搬进容器再跑一次注定失败的 exec。名字只能由**环境自己**回答，
    // 所以这里真探一次（结果按实例缓存），探不到就是 `None`。
    if env.kind() != crate::env::EnvKind::Local {
        return probe_tool_available(env, name).then(|| PathBuf::from(name));
    }
    for dir in extra_search_dirs() {
        let candidate = dir.join(tool_filename(name));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(path) = resolve_via_path_lookup(name) {
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// 非 Local 档位的工具可用性：**按环境实例**探测一次并缓存。
///
/// 为什么按实例身份而不是 `kind() + data_root`：同一档位下的不同沙箱可能一个装了
/// ffmpeg（媒体类技能自己装）一个没装，按档位共享缓存会把结论串味。`Weak` 让实例
/// 释放后条目失效——地址被复用也不会误命中，死弱引用拿不到实例。
static TOOL_AVAILABILITY: OnceLock<Mutex<Vec<ToolAvailability>>> = OnceLock::new();

struct ToolAvailability {
    env: Weak<dyn Environment>,
    tools: HashMap<String, bool>,
}

fn probe_tool_available(env: &Arc<dyn Environment>, name: &str) -> bool {
    let cache = TOOL_AVAILABILITY.get_or_init(|| Mutex::new(Vec::new()));
    let weak = Arc::downgrade(env);

    // 持锁只做查表：探测在锁外跑，一个卡住的环境不能拖住别的会话。
    {
        let mut entries = cache.lock().unwrap_or_else(|poison| poison.into_inner());
        // 实例已释放的条目没意义，顺手清掉（否则地址复用后可能命中旧结论）。
        entries.retain(|entry| entry.env.strong_count() > 0);
        if let Some(entry) = entries.iter().find(|entry| Weak::ptr_eq(&entry.env, &weak)) {
            if let Some(hit) = entry.tools.get(name) {
                return *hit;
            }
        }
    }

    let available = probe_tool_in_env(env, name);
    let mut entries = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    entries.retain(|entry| entry.env.strong_count() > 0);
    match entries
        .iter_mut()
        .find(|entry| Weak::ptr_eq(&entry.env, &weak))
    {
        Some(entry) => {
            entry.tools.insert(name.to_string(), available);
        }
        None => entries.push(ToolAvailability {
            env: weak,
            tools: HashMap::from([(name.to_string(), available)]),
        }),
    }
    available
}

/// 用**环境自己的** exec 问 PATH：`command -v` 是 POSIX shell 内建，与
/// `EnvdEnv` 探测 `rg` / `timeout` 同一手法（沙箱 guest 一律有 `/bin/sh`），
/// 不新造通道、不碰宿主 PATH。
fn probe_tool_in_env(env: &Arc<dyn Environment>, name: &str) -> bool {
    let argv = [
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!("command -v {name}"),
    ];
    match env.exec(
        &argv,
        crate::env::ExecOptions::new()
            .with_cwd("/")
            .with_timeout(TOOL_PROBE_TIMEOUT),
    ) {
        Ok(out) => out.success(),
        Err(e) => {
            log::debug!(
                "tool probe: {name} unavailable in {:?} env: {e}",
                env.kind()
            );
            false
        }
    }
}

fn tool_filename(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Walk `PATH` in-process (Windows-friendly: avoids spawning `where.exe` on every settings open).
///
/// 只服务 Local 档位：沙箱里的 PATH 只有沙箱自己能回答，走 [`probe_tool_available`]。
fn resolve_via_path_lookup(name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let path_env = std::env::var("PATH")
            .or_else(|_| std::env::var("Path"))
            .unwrap_or_default();
        for dir in path_env.split(';') {
            let dir = dir.trim();
            if dir.is_empty() {
                continue;
            }
            let candidate = PathBuf::from(dir).join(tool_filename(name));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        return None;
    }
    #[cfg(not(windows))]
    {
        let output = Command::new("which").arg(name).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().next()?.trim();
        if line.is_empty() {
            None
        } else {
            Some(PathBuf::from(line))
        }
    }
}

fn extra_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    #[cfg(unix)]
    {
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    #[cfg(windows)]
    {
        if let Ok(pf) = std::env::var("ProgramFiles") {
            dirs.push(PathBuf::from(pf).join("ffmpeg").join("bin"));
        }
        if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
            dirs.push(PathBuf::from(pf86).join("ffmpeg").join("bin"));
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Arc<dyn Environment> {
        crate::env::host_env()
    }

    /// 探测替身：只回答「容器里有没有这个工具」，其余 IO 一律拒绝。
    ///
    /// 真实 [`Environment`] 有二十来个方法，这里不值得整套伪造——探测只需要
    /// `kind` 与 `exec`；别的方法被调到说明被测代码越界了，报错即可。
    struct FakeEnv {
        kind: crate::env::EnvKind,
        reply: ProbeReply,
        execs: Mutex<Vec<Vec<String>>>,
    }

    #[derive(Clone, Copy)]
    enum ProbeReply {
        /// `command -v` 命中（退出码 0）。
        Found,
        /// `command -v` 未命中（退出码 1）——镜像里没装。
        Missing,
        /// exec 本身失败（通道断了 / 超时被终止）。
        Failed,
    }

    impl FakeEnv {
        fn sandbox(reply: ProbeReply) -> Arc<Self> {
            Arc::new(Self {
                kind: crate::env::EnvKind::Headless,
                reply,
                execs: Mutex::new(Vec::new()),
            })
        }

        fn local() -> Arc<Self> {
            Arc::new(Self {
                kind: crate::env::EnvKind::Local,
                reply: ProbeReply::Found,
                execs: Mutex::new(Vec::new()),
            })
        }

        fn as_env(self: &Arc<Self>) -> Arc<dyn Environment> {
            self.clone()
        }

        fn execs(&self) -> Vec<Vec<String>> {
            self.execs.lock().expect("execs").clone()
        }
    }

    fn denied(op: &str) -> anyhow::Error {
        anyhow::anyhow!("fake env: {op} 不该被调用")
    }

    impl Environment for FakeEnv {
        fn kind(&self) -> crate::env::EnvKind {
            self.kind
        }
        fn workspace_root(&self) -> &Path {
            Path::new("/home/pointer/.pointer/workspaces")
        }
        fn skills_root(&self) -> &Path {
            Path::new("/skills")
        }
        fn home_root(&self) -> &Path {
            Path::new("/home/pointer")
        }
        fn data_root(&self) -> &Path {
            Path::new("/home/pointer/.pointer")
        }
        fn capabilities(&self) -> crate::env::Capabilities {
            crate::env::Capabilities::headless()
        }
        fn path_map(&self) -> &crate::env::PathMap {
            static MAP: OnceLock<crate::env::PathMap> = OnceLock::new();
            MAP.get_or_init(crate::env::PathMap::identity)
        }
        fn exec(
            &self,
            argv: &[String],
            _opts: crate::env::ExecOptions,
        ) -> anyhow::Result<crate::env::ExecOutput> {
            self.execs.lock().expect("execs").push(argv.to_vec());
            match self.reply {
                ProbeReply::Failed => anyhow::bail!("fake env: exec 通道不可用"),
                ProbeReply::Found | ProbeReply::Missing => Ok(crate::env::ExecOutput {
                    status: if matches!(self.reply, ProbeReply::Found) {
                        0
                    } else {
                        1
                    },
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    timed_out: false,
                    cancelled: false,
                }),
            }
        }
        fn spawn(
            &self,
            _argv: &[String],
            _opts: crate::env::SpawnOptions,
        ) -> anyhow::Result<Box<dyn crate::env::ChildHandle>> {
            Err(denied("spawn"))
        }
        fn read_file(&self, _path: &Path) -> anyhow::Result<Vec<u8>> {
            Err(denied("read_file"))
        }
        fn write_file(&self, _path: &Path, _data: &[u8]) -> anyhow::Result<()> {
            Err(denied("write_file"))
        }
        fn create_new(&self, _path: &Path, _data: &[u8]) -> anyhow::Result<()> {
            Err(denied("create_new"))
        }
        fn list_dir(&self, _path: &Path) -> anyhow::Result<Vec<crate::env::DirEntry>> {
            Err(denied("list_dir"))
        }
        fn metadata(&self, _path: &Path) -> anyhow::Result<crate::env::FileMetadata> {
            Err(denied("metadata"))
        }
        fn canonicalize(&self, _path: &Path) -> anyhow::Result<PathBuf> {
            Err(denied("canonicalize"))
        }
        fn create_dir_all(&self, _path: &Path) -> anyhow::Result<()> {
            Err(denied("create_dir_all"))
        }
        fn read_to_string(&self, _path: &Path) -> anyhow::Result<String> {
            Err(denied("read_to_string"))
        }
        fn open_reader(&self, _path: &Path) -> anyhow::Result<Box<dyn std::io::Read + Send>> {
            Err(denied("open_reader"))
        }
        fn walk(
            &self,
            _root: &Path,
            _opts: crate::env::WalkOptions,
        ) -> anyhow::Result<Vec<crate::env::WalkEntry>> {
            Err(denied("walk"))
        }
        fn remove_file(&self, _path: &Path) -> anyhow::Result<()> {
            Err(denied("remove_file"))
        }
        fn remove_dir_all(&self, _path: &Path) -> anyhow::Result<()> {
            Err(denied("remove_dir_all"))
        }
        fn set_executable(&self, _path: &Path) -> anyhow::Result<()> {
            Err(denied("set_executable"))
        }
    }

    #[test]
    fn probe_returns_structured_status() {
        let probe = probe_ffmpeg_tools(&host());
        match probe.status {
            FfmpegToolStatus::Ready => {
                assert!(probe.ffmpeg_available);
                assert!(probe.ffprobe_available);
            }
            FfmpegToolStatus::NotFound => {
                assert!(!probe.ffmpeg_available);
            }
            FfmpegToolStatus::Partial | FfmpegToolStatus::NotExecutable => {
                assert!(!probe.ffmpeg_available);
                assert!(probe.detail.is_some());
            }
        }
    }

    /// 沙箱里没有 ffmpeg：`resolve_*` 必须说 `None`（改造前一律 `Some("ffmpeg")`，
    /// 上层据此白搬字节再跑一次注定失败的 exec）。
    #[test]
    fn sandbox_env_without_tool_resolves_none() {
        let fake = FakeEnv::sandbox(ProbeReply::Missing);
        let env = fake.as_env();
        assert!(resolve_ffmpeg(&env).is_none());
        assert!(resolve_ffprobe(&env).is_none());
        assert!(resolve_ffmpeg(&env).is_none(), "重复调用仍是 None");
        assert_eq!(
            fake.execs().len(),
            2,
            "ffmpeg / ffprobe 各探一次，重复调用走缓存不再探"
        );
        assert_eq!(
            fake.execs()[0],
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "command -v ffmpeg".to_string()
            ],
            "探测走环境自己的 exec，不碰宿主 PATH"
        );
    }

    /// 沙箱里装了 ffmpeg（媒体类技能自己装）：仍然返回工具名，让 exec 在 guest 里解析。
    #[test]
    fn sandbox_env_with_tool_resolves_name_and_caches() {
        let fake = FakeEnv::sandbox(ProbeReply::Found);
        let env = fake.as_env();
        assert_eq!(resolve_ffmpeg(&env), Some(PathBuf::from("ffmpeg")));
        assert_eq!(resolve_ffmpeg(&env), Some(PathBuf::from("ffmpeg")));
        assert_eq!(fake.execs().len(), 1, "同一个实例只探一次");
    }

    /// 探测本身失败（exec 通道不可用 / 超时）按「不可用」处理，不向上冒错。
    #[test]
    fn sandbox_env_probe_failure_counts_as_unavailable() {
        let fake = FakeEnv::sandbox(ProbeReply::Failed);
        assert!(resolve_ffmpeg(&fake.as_env()).is_none());
    }

    /// 缓存按实例分：装了 ffmpeg 的沙箱不能把结论漏给没装的沙箱。
    #[test]
    fn availability_cache_is_per_env_instance() {
        let with_tool = FakeEnv::sandbox(ProbeReply::Found);
        let without_tool = FakeEnv::sandbox(ProbeReply::Missing);
        assert!(resolve_ffmpeg(&with_tool.as_env()).is_some());
        assert!(resolve_ffmpeg(&without_tool.as_env()).is_none());
        assert!(resolve_ffmpeg(&with_tool.as_env()).is_some());
    }

    /// Local 档位行为不变：走宿主常见安装目录 / `which`，不用环境 exec 探测。
    #[test]
    fn local_env_resolution_never_probes_the_env() {
        let fake = FakeEnv::local();
        let _ = resolve_ffmpeg(&fake.as_env());
        assert!(
            fake.execs().is_empty(),
            "Local 档位不该用环境 exec 探测，实际 {:?}",
            fake.execs()
        );
    }
}
