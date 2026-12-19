//! 容器档位的测试替身：`kind != Local` + `desktop` 能力，`exec` 返回预置输出。
//!
//! 只给守卫用例用：证明容器档位的工具入口（`launch_app` / `list_apps` /
//! `use_screen`）不会落到宿主平台层（AppKit / `platform::app_access`）。
//!
//! 除 `exec` / `kind` / `capabilities` / `guest_os` 外，其余 IO 一律转发给
//! 「拒绝执行」环境：用例真的走到文件系统或宿主，就说明它测的不是容器路径。

use crate::env::{
    Capabilities, ChildHandle, DirEntry, EnvKind, Environment, ExecOptions, ExecOutput,
    FileMetadata, PathMap, PtyHandle, PtySpec, SpawnOptions, WalkEntry, WalkOptions,
};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 镜像里两个真实存在的条目：`google-chrome`（声明 `StartupWMClass=google-chrome`，
/// `Exec` 指向 `/usr/bin/chromium`）与 `xterm`（声明 `StartupWMClass=XTerm`）。
const LIST_OUTPUT: &str =
    "google-chrome\tGoogle Chrome\t/usr/bin/chromium %U\tgoogle-chrome\nxterm\tXTerm\txterm\tXTerm\n";

/// `pid<TAB>comm<TAB>class<TAB>active<TAB>title`：Chromium 有一个可见窗口且是前台，
/// 窗口类名是 `chromium`——和 `google-chrome` 条目的声明对不上。
const WINDOW_OUTPUT: &str = "75\tchromium\tchromium\t1\tabout:blank - Chromium\n";

/// 容器虚拟屏尺寸（`xdotool getdisplaygeometry`）。
const DISPLAY_GEOMETRY: &str = "1280 800\n";

/// 容器内指针位置（`xdotool getmouselocation --shell`）。
const MOUSE_LOCATION: &str = "X=412\nY=233\nSCREEN=0\nWINDOW=0\n";

pub(crate) struct ContainerTestEnv {
    inner: Arc<dyn Environment>,
    map: PathMap,
    workspace: PathBuf,
    home: PathBuf,
    data: PathBuf,
    skills: PathBuf,
    /// 每次 `exec` 收到的 argv（按调用顺序）。鼠标轨迹类用例据此断言
    /// 容器里实际跑了哪些 `xdotool` 命令。
    calls: Arc<Mutex<Vec<Vec<String>>>>,
}

impl ContainerTestEnv {
    pub(crate) fn new() -> Self {
        Self {
            inner: crate::env::test_denied_env(),
            map: PathMap::identity(),
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            skills: PathBuf::from("/skills"),
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// 已执行的 `exec` 调用记录（共享句柄，可随时读取）。
    pub(crate) fn calls(&self) -> Arc<Mutex<Vec<Vec<String>>>> {
        self.calls.clone()
    }

    /// 登记成某个会话的执行环境（容器档位）。
    pub(crate) fn bind(conversation_id: &str) {
        crate::env::session_env::remember_env_for_test(conversation_id, Arc::new(Self::new()));
    }

    fn ok(stdout: &str) -> ExecOutput {
        ExecOutput {
            status: 0,
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
            cancelled: false,
        }
    }
}

impl Environment for ContainerTestEnv {
    fn kind(&self) -> EnvKind {
        EnvKind::Desktop
    }

    fn guest_os(&self) -> Option<&str> {
        Some("linux")
    }

    fn workspace_root(&self) -> &Path {
        &self.workspace
    }

    fn skills_root(&self) -> &Path {
        &self.skills
    }

    fn home_root(&self) -> &Path {
        &self.home
    }

    fn data_root(&self) -> &Path {
        &self.data
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::desktop()
    }

    fn path_map(&self) -> &PathMap {
        &self.map
    }

    /// 只认容器里那几条脚本：清单、窗口枚举、`setsid` 启动，以及 `SandboxControl`
    /// 的观察类调用（`xdotool getdisplaygeometry` / `getmouselocation`）。
    ///
    /// 按整条 argv 匹配而不是最后一段：`getmouselocation --shell` 的最后一段是
    /// `--shell`，只看最后一段会漏。
    fn exec(&self, argv: &[String], _opts: ExecOptions) -> Result<ExecOutput> {
        self.calls.lock().unwrap().push(argv.to_vec());
        let cmdline = argv.join(" ");
        if cmdline.contains("getdisplaygeometry") {
            return Ok(Self::ok(DISPLAY_GEOMETRY));
        }
        if cmdline.contains("getmouselocation") {
            return Ok(Self::ok(MOUSE_LOCATION));
        }
        if cmdline.contains(".desktop") {
            return Ok(Self::ok(LIST_OUTPUT));
        }
        if cmdline.contains("xdotool") {
            return Ok(Self::ok(WINDOW_OUTPUT));
        }
        Ok(Self::ok(""))
    }

    fn spawn(&self, argv: &[String], opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
        self.inner.spawn(argv, opts)
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        self.inner.read_file(path)
    }

    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.inner.write_file(path, data)
    }

    fn create_new(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.inner.create_new(path, data)
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>> {
        self.inner.list_dir(path)
    }

    fn metadata(&self, path: &Path) -> Result<FileMetadata> {
        self.inner.metadata(path)
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        self.inner.canonicalize(path)
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        self.inner.create_dir_all(path)
    }

    fn read_to_string(&self, path: &Path) -> Result<String> {
        self.inner.read_to_string(path)
    }

    fn open_reader(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
        self.inner.open_reader(path)
    }

    fn walk(&self, root: &Path, opts: WalkOptions) -> Result<Vec<WalkEntry>> {
        self.inner.walk(root, opts)
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        self.inner.remove_file(path)
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        self.inner.remove_dir_all(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        self.inner.rename(from, to)
    }

    fn set_executable(&self, path: &Path) -> Result<()> {
        self.inner.set_executable(path)
    }

    fn pty_open(&self, spec: PtySpec) -> Result<Box<dyn PtyHandle>> {
        self.inner.pty_open(spec)
    }
}
