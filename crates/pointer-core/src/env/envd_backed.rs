//! EnvdBackedEnv：envd 族后端的统一外壳。
//!
//! 控制面（起停沙箱）实现 [`SandboxControl`]；数据面一律是 [`EnvdEnv`]。
//! 新增 Firecracker 等「拿到 envd_url 即可」的后端时，不必再抄一份
//! `impl Environment` 转发。

use std::path::{Path, PathBuf};

use anyhow::Result;

use super::envd_env::EnvdEnv;
use super::{
    ChildHandle, DesktopEndpoint, DirEntry, EnvKind, Environment, ExecOptions, ExecOutput,
    FileMetadata, PathMap, PtyHandle, PtySpec, SpawnOptions, WalkEntry, WalkOptions,
};

/// 沙箱控制面：起停与桌面端点。数据面不进这里。
pub trait SandboxControl: Send + Sync + 'static {
    fn destroy(&self) -> Result<()>;

    /// 控制面背后的沙箱是否还在运行。
    ///
    /// 默认 `true`：没有可探测的本地资源。Docker 控制面覆写成容器状态查询，
    /// 用来发现「容器被 stop / OOM 杀掉，缓存实例还指向它」。
    fn is_alive(&self) -> bool {
        true
    }

    fn desktop_endpoint(&self) -> Option<DesktopEndpoint> {
        None
    }
}

/// 控制面 + 共享 envd 数据面。Docker / Remote（及未来同类后端）共用这一份
/// [`Environment`] 实现。
pub struct EnvdBackedEnv<C: SandboxControl> {
    control: C,
    dataplane: EnvdEnv,
}

impl<C: SandboxControl> EnvdBackedEnv<C> {
    pub(crate) fn new(control: C, dataplane: EnvdEnv) -> Self {
        Self { control, dataplane }
    }

    pub(crate) fn control(&self) -> &C {
        &self.control
    }

    pub(crate) fn dataplane(&self) -> &EnvdEnv {
        &self.dataplane
    }

    pub fn destroy(&self) -> Result<()> {
        self.control.destroy()
    }

    /// 换工作区根，控制面不变（挂载未变时 Docker 复用容器）。
    pub(crate) fn with_dataplane(&self, dataplane: EnvdEnv) -> Self
    where
        C: Clone,
    {
        Self {
            control: self.control.clone(),
            dataplane,
        }
    }
}

impl<C: SandboxControl + std::fmt::Debug> std::fmt::Debug for EnvdBackedEnv<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvdBackedEnv")
            .field("control", &self.control)
            .field("dataplane", &self.dataplane)
            .finish()
    }
}

impl<C: SandboxControl> Environment for EnvdBackedEnv<C> {
    fn kind(&self) -> EnvKind {
        self.dataplane.kind()
    }
    /// 存活由控制面决定：数据面（envd）活着不代表容器还在。
    ///
    /// 这里是**便宜**检查（`docker inspect`，5 秒缓存）：执行前与拼提示词路径都走
    /// 它，不发网络请求。要连 envd 一起确认时用 [`Environment::is_alive_for_execution`]。
    fn is_alive_cheap(&self) -> bool {
        self.control.is_alive()
    }
    /// 执行路径：容器在跑 **且** envd `/health` 探得通（3 次阶梯，单次 3s）。
    fn is_alive_for_execution(&self) -> bool {
        self.control.is_alive() && self.dataplane.probe_health()
    }
    fn envd_url(&self) -> Option<&str> {
        Some(self.dataplane.envd_url())
    }
    /// 沙箱档位：提示词里的「命令环境」是 guest，不是宿主。
    fn guest_os(&self) -> Option<&str> {
        Some(self.dataplane.guest_os())
    }
    fn workspace_root(&self) -> &Path {
        self.dataplane.workspace_root()
    }
    fn skills_root(&self) -> &Path {
        self.dataplane.skills_root()
    }
    fn home_root(&self) -> &Path {
        self.dataplane.home_root()
    }
    fn data_root(&self) -> &Path {
        self.dataplane.data_root()
    }
    fn capabilities(&self) -> super::Capabilities {
        self.dataplane.capabilities()
    }
    fn path_map(&self) -> &PathMap {
        self.dataplane.path_map()
    }
    fn desktop_endpoint(&self) -> Option<DesktopEndpoint> {
        self.control.desktop_endpoint()
    }
    fn exec(&self, argv: &[String], opts: ExecOptions) -> Result<ExecOutput> {
        self.dataplane.exec(argv, opts)
    }
    fn spawn(&self, argv: &[String], opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
        self.dataplane.spawn(argv, opts)
    }
    fn pty_open(&self, spec: PtySpec) -> Result<Box<dyn PtyHandle>> {
        self.dataplane.pty_open(spec)
    }
    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        self.dataplane.read_file(path)
    }
    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.dataplane.write_file(path, data)
    }
    fn write_file_sync(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.dataplane.write_file_sync(path, data)
    }
    fn create_new(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.dataplane.create_new(path, data)
    }
    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>> {
        self.dataplane.list_dir(path)
    }
    fn metadata(&self, path: &Path) -> Result<FileMetadata> {
        self.dataplane.metadata(path)
    }
    fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        self.dataplane.canonicalize(path)
    }
    fn create_dir_all(&self, path: &Path) -> Result<()> {
        self.dataplane.create_dir_all(path)
    }
    fn read_to_string(&self, path: &Path) -> Result<String> {
        self.dataplane.read_to_string(path)
    }
    fn open_reader(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
        self.dataplane.open_reader(path)
    }
    fn walk(&self, root: &Path, opts: WalkOptions) -> Result<Vec<WalkEntry>> {
        self.dataplane.walk(root, opts)
    }
    fn remove_file(&self, path: &Path) -> Result<()> {
        self.dataplane.remove_file(path)
    }
    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        self.dataplane.remove_dir_all(path)
    }
    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        self.dataplane.rename(from, to)
    }
    fn set_executable(&self, path: &Path) -> Result<()> {
        self.dataplane.set_executable(path)
    }
}
