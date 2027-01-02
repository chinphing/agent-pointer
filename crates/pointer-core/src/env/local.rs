//! `local` 档位实现：宿主真实路径 + `std::fs` + `Command`。
//!
//! 这一层是**唯一**允许直接碰 `std::fs` / `Command::new` 的地方（设计文档 §4.4 验收）。

use anyhow::{anyhow, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use super::{
    Capabilities, ChildHandle, DirEntry, EnvKind, Environment, ExecOptions, ExecOutput,
    FileMetadata, PathMap, SpawnOptions, WalkEntry, WalkOptions,
};

/// 宿主本机环境。路径映射恒等。
#[derive(Debug, Clone)]
pub struct LocalEnv {
    workspace_root: PathBuf,
    skills_root: PathBuf,
    home_root: PathBuf,
    data_root: PathBuf,
    path_map: PathMap,
    capabilities: Capabilities,
    /// 本视图里 `skills/{system,org}` 是容器挂载点（沙箱档位下的宿主视图）。
    shared_skill_buckets_are_mount_points: bool,
}

impl LocalEnv {
    /// 用工作区构造，skills / home 取宿主默认值。
    ///
    /// home 必须走 [`crate::storage::host_home_dir`]（认 `POINTER_HOME` 覆盖），
    /// 不能用 `dirs::home_dir()`：后者会让「设置页选到的那棵树」和「真正落盘的树」
    /// 分成两棵。
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let home_root =
            crate::storage::host_home_dir().unwrap_or_else(|_| std::env::temp_dir());
        let skills_root = home_root.join(".pointer").join("skills");
        Self::with_roots(workspace_root, skills_root, home_root)
    }

    pub fn with_roots(
        workspace_root: impl Into<PathBuf>,
        skills_root: impl Into<PathBuf>,
        home_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            skills_root: skills_root.into(),
            home_root: home_root.into(),
            data_root: PathBuf::new(),
            path_map: PathMap::identity(),
            capabilities: Capabilities::local(),
            shared_skill_buckets_are_mount_points: false,
        }
    }

    /// 用户会话的本地环境。可见范围是这个用户的 home、data，以及用户选中的工作区。
    ///
    /// `home_root()` / `data_root()` 就是这两棵目录的宿主路径。路径表未命中即拒绝。
    ///
    /// `skills/{system,org}` 是指向 `{app_data}/skills` / `org-skills` 的软链。
    /// PathMap 会 `realpath` 跟出 home，因此必须把这两棵共享树挂进路径表，
    /// 否则设置页 / Local 档位扫技能会因越狱检查失败而看不到系统与企业技能。
    ///
    /// **local 档位不施加进程级沙箱**：`exec` / `spawn` / `pty` 直接在宿主上跑，
    /// 权限等同桌面端（设计见 `environment-sandbox.md` §3.4）。这里只保留文件工具的
    /// 路径收口（`PathMap`），终端不再受限。
    pub fn for_user(
        home: impl Into<PathBuf>,
        data: impl Into<PathBuf>,
        workspace: impl Into<PathBuf>,
    ) -> Self {
        let home = existing_canonical(home.into());
        let data = existing_canonical(data.into());
        let workspace = existing_canonical(workspace.into());
        let mut mounts = vec![
            super::Mount::new(&home, &home, false),
            super::Mount::new(&data, &data, false),
        ];
        if !path_is_under(&workspace, &home) && !path_is_under(&workspace, &data) {
            mounts.push(super::Mount::new(&workspace, &workspace, false));
        }
        // Symlink targets (Local) and Docker host mount-points both need the
        // shared trees visible: follow-symlink PathMap + guest bucket overlay.
        //
        // 顺序有意义：桶挂载与恒等挂载的 host 前缀相同（都是共享树根），
        // `longest_prefix` 平手取先出现的。桶挂载在前，`to_agent` 才会给出
        // `{home}/.pointer/skills/{system,org}/…` 而不是物理共享路径。
        // 恒等挂载必须留在后面：`to_host` 要把 canonicalize 之后的共享树
        // 映射回宿主路径，靠的就是它。
        overlay_shared_skill_bucket(
            &mut mounts,
            &home,
            "system",
            crate::skills::external::system_skills_dir,
        );
        overlay_shared_skill_bucket(
            &mut mounts,
            &home,
            "org",
            crate::skills::external::org_skills_cache_dir,
        );
        overlay_shared_connector_bucket(&mut mounts, &home);
        allow_shared_skill_roots(&mut mounts, &home, &data);
        allow_shared_connector_root(&mut mounts, &home, &data);
        Self {
            skills_root: home.join(".pointer").join("skills"),
            home_root: home,
            data_root: data,
            workspace_root: workspace,
            path_map: PathMap::new(mounts),
            capabilities: Capabilities {
                read_scope: super::ReadScope::User,
                write_scope: super::WriteScope::User,
                ..Capabilities::local()
            },
            // 宿主侧用户树的桶形态由**该用户**的档位决定：判定在调用方做（那里有用户
            // 身份），这里给安全默认（软链），调用方用
            // `with_shared_skill_buckets_as_mount_points` 覆写。
            shared_skill_buckets_are_mount_points: false,
        }
    }

    /// 声明本视图里共享技能桶是容器挂载点。
    ///
    /// 建布局与建视图必须是**同一个**形态：`open_local_layout` 用它把
    /// `ensure_user_layout` 收到的模式同步到视图上，避免宿主目录是挂载点、
    /// 能力位却说「看得见」。
    pub fn with_shared_skill_buckets_as_mount_points(mut self, yes: bool) -> Self {
        self.shared_skill_buckets_are_mount_points = yes;
        self
    }

    /// 覆盖能力集。测试与非 Host 权限档位（如「只允许工作区读写」）用它收口路径策略。
    pub fn with_capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// 整机恒等映射直接放行。用户会话先把路径收进 home/data，再执行。
    fn visible(&self, path: &Path) -> Result<PathBuf> {
        if self.path_map.is_host_passthrough() {
            return Ok(path.to_path_buf());
        }
        self.path_map
            .to_host(path)
            .with_context(|| format!("路径不在当前用户的 home 或 data 内: {}", path.display()))
    }

    fn copy_visible_file(&self, from: &Path, to: &Path) -> Result<()> {
        if let Some(parent) = to.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("无法创建目录: {}", parent.display()))?;
            }
        }
        std::fs::copy(from, to)
            .with_context(|| format!("复制失败: {} -> {}", from.display(), to.display()))?;
        Ok(())
    }

    fn prepare_process(
        &self,
        argv: &[String],
        cwd: Option<&Path>,
    ) -> Result<(Vec<String>, PathBuf)> {
        if self.path_map.is_host_passthrough() {
            let cwd = cwd
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.workspace_root.clone());
            return Ok((argv.to_vec(), cwd));
        }
        let requested = cwd
            .map(Path::to_path_buf)
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| self.workspace_root.clone());
        // cwd 仍要落在该用户的视图里（路径表未命中即拒绝）；argv 原样执行——
        // local 档位不再包沙箱，权限等同桌面端。
        let cwd = self.visible(&requested)?;
        Ok((argv.to_vec(), cwd))
    }

    /// 用户会话里的进程使用这份 home，避免读到操作系统用户的家目录。
    fn confined_env_pairs(&self) -> Vec<(String, String)> {
        if self.path_map.is_host_passthrough() {
            return Vec::new();
        }
        let pycache = self.home_root.join(".cache").join("pycache");
        if let Err(err) = std::fs::create_dir_all(&pycache) {
            log::warn!(
                "local env: ensure PYTHONPYCACHEPREFIX {}: {err}",
                pycache.display()
            );
        }
        let skills = self.home_root.join(".pointer").join("skills");
        let org = skills.join("org");
        let user = skills.join("user");
        // user is per-account writable; org/system are shared symlinks from layout.
        if let Err(err) = std::fs::create_dir_all(&user) {
            log::warn!("local env: ensure skill dir {}: {err}", user.display());
        }
        vec![
            ("HOME".into(), self.home_root.display().to_string()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            (
                "PYTHONPYCACHEPREFIX".into(),
                pycache.display().to_string(),
            ),
            ("SKILL_DIR".into(), org.display().to_string()),
            ("SKILL_USER_DIR".into(), user.display().to_string()),
        ]
    }
}

/// `local` 档位的常驻子进程：直接包一层 `std::process::Child`。
struct LocalChild {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: Option<std::process::ChildStdout>,
}

impl ChildHandle for LocalChild {
    fn id(&self) -> u32 {
        self.child.id()
    }

    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("子进程 stdin 已关闭"))?;
        stdin.write_all(data)?;
        stdin.flush()?;
        Ok(())
    }

    fn close_stdin(&mut self) -> Result<()> {
        self.stdin = None;
        Ok(())
    }

    fn reader(&mut self) -> Result<Box<dyn std::io::BufRead + Send>> {
        let stdout = self
            .stdout
            .take()
            .ok_or_else(|| anyhow!("子进程 stdout 已被取走"))?;
        Ok(Box::new(std::io::BufReader::new(stdout)))
    }

    fn try_wait(&mut self) -> Result<Option<i32>> {
        Ok(self.child.try_wait()?.map(|s| s.code().unwrap_or(-1)))
    }

    fn wait(&mut self) -> Result<i32> {
        Ok(self.child.wait()?.code().unwrap_or(-1))
    }

    fn kill(&mut self) -> Result<()> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(())
    }
}

/// 宿主 PTY 句柄（portable_pty）。
struct LocalPty {
    pid: u32,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    writer: Mutex<Box<dyn std::io::Write + Send>>,
    reader_taken: AtomicBool,
}

impl crate::env::PtyHandle for LocalPty {
    fn id(&self) -> u32 {
        self.pid
    }
    fn write(&self, data: &[u8]) -> Result<()> {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.write_all(data)?;
        writer.flush()?;
        Ok(())
    }
    fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        self.master
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .resize(portable_pty::PtySize {
                cols: cols.max(1),
                rows: rows.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })?;
        Ok(())
    }
    fn take_reader(&self) -> Result<Box<dyn std::io::Read + Send>> {
        if self.reader_taken.swap(true, Ordering::SeqCst) {
            anyhow::bail!("pty 输出流只能取一次");
        }
        let reader = self
            .master
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_clone_reader()?;
        Ok(reader)
    }
    fn try_wait(&self) -> Result<Option<i32>> {
        match self
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_wait()
        {
            Ok(Some(status)) => Ok(Some(status.exit_code() as i32)),
            Ok(None) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }
    fn kill(&self) -> Result<()> {
        self.child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kill()
            .map_err(|e| anyhow!("kill pty: {e}"))
    }
}

impl Environment for LocalEnv {
    fn kind(&self) -> EnvKind {
        EnvKind::Local
    }

    /// 宿主直跑：存储就是宿主文件系统本身，没有第二处。
    ///
    /// `LocalEnv::for_user` 也是 LocalEnv，同样为 true——它只是把作用域由 `path_map`
    /// 收窄到该用户的两棵树，字节仍然落在宿主上。
    fn uses_host_filesystem(&self) -> bool {
        true
    }

    fn shared_skill_buckets_are_mount_points(&self) -> bool {
        self.shared_skill_buckets_are_mount_points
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

    /// 整机直通（`LocalEnv::new`）用系统临时目录；用户会话（`for_user`）的写范围
    /// 收在 home / data 两棵树里，宿主临时目录不在路径表内（`write_file` 会越界拒绝），
    /// 所以落在 `data_root()/tmp`。
    fn scratch_dir(&self) -> PathBuf {
        if self.data_root.as_os_str().is_empty() {
            std::env::temp_dir()
        } else {
            self.data_root.join("tmp")
        }
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn path_map(&self) -> &PathMap {
        &self.path_map
    }

    fn exec(&self, argv: &[String], opts: ExecOptions) -> Result<ExecOutput> {
        let (argv, cwd) = self.prepare_process(argv, opts.cwd.as_deref())?;
        let mut opts = opts;
        opts.cwd = Some(cwd);
        for (key, value) in self.confined_env_pairs() {
            opts.env.entry(key).or_insert(value);
        }
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| anyhow!("exec 需要非空 argv"))?;
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(cwd) = &opts.cwd {
            cmd.current_dir(cwd);
        }
        for (key, value) in &opts.env {
            cmd.env(key, value);
        }
        for key in &opts.env_remove {
            cmd.env_remove(key);
        }
        // Windows 上不能弹控制台窗口（所有工具共用的语义）。
        crate::env::process::suppress_console_window(&mut cmd);
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if opts.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        let mut child = cmd
            .spawn()
            .with_context(|| format!("无法启动命令: {program}"))?;

        // 管道必须并发读，否则子进程写满缓冲区后永远不退出。
        let cap = opts.max_output_bytes;
        let out_handle = child
            .stdout
            .take()
            .map(|pipe| std::thread::spawn(move || super::process::copy_limited(pipe, cap)));
        let err_handle = child
            .stderr
            .take()
            .map(|pipe| std::thread::spawn(move || super::process::copy_limited(pipe, cap)));
        let stdin_handle = match (opts.stdin.clone(), child.stdin.take()) {
            (Some(data), Some(mut pipe)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            })),
            _ => None,
        };

        let (status, timed_out, cancelled) = super::process::wait_interruptible(
            &mut child,
            opts.timeout,
            opts.cancel_flag.as_deref(),
        )?;
        if let Some(handle) = stdin_handle {
            let _ = handle.join();
        }
        let (stdout, stdout_truncated) = out_handle.and_then(|h| h.join().ok()).unwrap_or_default();
        let (stderr, stderr_truncated) = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();
        Ok(ExecOutput {
            status,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            cancelled,
        })
    }

    fn spawn(&self, argv: &[String], opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
        let (argv, cwd) = self.prepare_process(argv, opts.cwd.as_deref())?;
        let program = argv
            .first()
            .ok_or_else(|| anyhow!("spawn 需要可执行文件"))?;
        let mut cmd = Command::new(program);
        cmd.args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(&cwd);
        for (k, v) in self.confined_env_pairs() {
            cmd.env(k, v);
        }
        for (k, v) in &opts.env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().with_context(|| format!("spawn {program}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        // stderr 在后台排空：不阻塞管道，也不会让子进程写 stderr 时拿到 EPIPE。
        if let Some(mut stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = std::io::Read::read(&mut stderr, &mut buf) {
                    if n == 0 {
                        break;
                    }
                }
            });
        }
        Ok(Box::new(LocalChild {
            child,
            stdin,
            stdout,
        }))
    }

    fn pty_open(&self, spec: crate::env::PtySpec) -> Result<Box<dyn crate::env::PtyHandle>> {
        // Win7 没有 ConPTY：不拦这一下，openpty 会 AV 掉进程（控制台面板必现）。
        crate::env::pty_support::ensure_pty_supported()?;
        use portable_pty::{native_pty_system, CommandBuilder, PtySize};
        let (argv, cwd) = self.prepare_process(&spec.argv, spec.cwd.as_deref())?;
        let mut spec = spec;
        spec.argv = argv;
        spec.cwd = Some(cwd);
        for pair in self.confined_env_pairs() {
            spec.env.push(pair);
        }
        let program = spec
            .argv
            .first()
            .ok_or_else(|| anyhow!("pty 需要可执行文件"))?;
        let pair = native_pty_system().openpty(PtySize {
            cols: spec.cols.max(1),
            rows: spec.rows.max(1),
            pixel_width: 0,
            pixel_height: 0,
        })?;
        let mut builder = CommandBuilder::new(program);
        for arg in &spec.argv[1..] {
            builder.arg(arg);
        }
        if let Some(cwd) = &spec.cwd {
            builder.cwd(cwd.clone());
        }
        for (k, v) in &spec.env {
            builder.env(k, v);
        }
        let child = pair.slave.spawn_command(builder)?;
        drop(pair.slave);
        let writer = pair.master.take_writer()?;
        Ok(Box::new(LocalPty {
            pid: child.process_id().unwrap_or(0),
            child: Mutex::new(child),
            master: Mutex::new(pair.master),
            writer: Mutex::new(writer),
            reader_taken: AtomicBool::new(false),
        }))
    }

    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        let path = self.visible(path)?;
        std::fs::read(&path).with_context(|| format!("读取失败: {}", path.display()))
    }

    /// 与现有 `file_write` 语义一致：父目录不存在时自动创建。
    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        let path = self.visible(path)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("无法创建目录: {}", parent.display()))?;
            }
        }
        std::fs::write(&path, data).with_context(|| format!("写入失败: {}", path.display()))
    }

    /// 写 + fsync：内容与目录项都要落到稳定存储，进程被 kill / 断电后还能读回。
    ///
    /// 目录项也要 sync：新文件先在页缓存里，父目录的元数据不落地，重启后文件可能
    /// 整个消失（内容 sync 了也没用）。目录 sync 失败只告警——文件内容已经落地，
    /// 这里不该把一次成功的写入变成失败。
    fn write_file_sync(&self, path: &Path, data: &[u8]) -> Result<()> {
        let path = self.visible(path)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("无法创建目录: {}", parent.display()))?;
            }
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .with_context(|| format!("写入失败: {}", path.display()))?;
        file.write_all(data)
            .with_context(|| format!("写入失败: {}", path.display()))?;
        file.sync_all()
            .with_context(|| format!("fsync 失败: {}", path.display()))?;
        drop(file);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            match std::fs::File::open(parent) {
                Ok(dir) => {
                    if let Err(err) = dir.sync_all() {
                        log::warn!("fsync 目录 {} 失败: {err}", parent.display());
                    }
                }
                Err(err) => log::warn!("打开目录 {} 失败: {err}", parent.display()),
            }
        }
        Ok(())
    }

    /// 原子创建：`create_new` 走 `O_EXCL`，目标已存在时内核直接拒绝，不会截断原文件。
    fn create_new(&self, path: &Path, data: &[u8]) -> Result<()> {
        let path = self.visible(path)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("无法创建目录: {}", parent.display()))?;
            }
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .with_context(|| format!("写入失败: {}", path.display()))?;
        file.write_all(data)
            .with_context(|| format!("写入失败: {}", path.display()))
    }

    /// 宿主复制保留权限位：随包技能里的脚本靠可执行位直接运行。
    fn copy_file(&self, from: &Path, to: &Path) -> Result<()> {
        let from = self.visible(from)?;
        let to = self.visible(to)?;
        self.copy_visible_file(&from, &to)
    }

    /// 源是宿主路径（不经 `visible` 收口），目标仍按当前环境的挂载表收口。
    fn copy_from_host_file(&self, from: &Path, to: &Path) -> Result<()> {
        let to = self.visible(to)?;
        self.copy_visible_file(from, &to)
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>> {
        let path = self.visible(path)?;
        let mut out = Vec::new();
        let entries = std::fs::read_dir(&path)
            .with_context(|| format!("无法列出目录: {}", path.display()))?;
        for entry in entries.flatten() {
            let file_type = entry.file_type().ok();
            let host_path = entry.path();
            // Non-identity overlays (e.g. shared org-skills → skills/org) must
            // return env/guest paths so later session IO stays inside the map.
            let env_path = if self.path_map.is_host_passthrough() {
                host_path.clone()
            } else {
                self.path_map.to_agent(&host_path).unwrap_or(host_path.clone())
            };
            out.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: env_path,
                is_dir: file_type.as_ref().is_some_and(|t| t.is_dir()),
                is_symlink: file_type.as_ref().is_some_and(|t| t.is_symlink()),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn metadata(&self, path: &Path) -> Result<FileMetadata> {
        let path = self.visible(path)?;
        let meta = std::fs::symlink_metadata(&path)
            .with_context(|| format!("读取元数据失败: {}", path.display()))?;
        let is_symlink = meta.file_type().is_symlink();
        // 符号链接按目标类型判定（与 `Path::is_file` / `is_dir` 一致）。
        let resolved = if is_symlink {
            std::fs::metadata(&path).ok()
        } else {
            None
        };
        let effective = resolved.as_ref().unwrap_or(&meta);
        Ok(FileMetadata {
            is_file: effective.is_file(),
            is_dir: effective.is_dir(),
            is_symlink,
            len: effective.len(),
            modified: effective.modified().ok(),
        })
    }

    fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        let path = self.visible(path)?;
        std::fs::canonicalize(&path).with_context(|| format!("无法解析路径: {}", path.display()))
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        let path = self.visible(path)?;
        std::fs::create_dir_all(&path).with_context(|| format!("无法创建目录: {}", path.display()))
    }

    fn read_to_string(&self, path: &Path) -> Result<String> {
        let path = self.visible(path)?;
        std::fs::read_to_string(&path).with_context(|| format!("读取失败: {}", path.display()))
    }

    fn open_reader(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
        let path = self.visible(path)?;
        let file =
            std::fs::File::open(&path).with_context(|| format!("读取失败: {}", path.display()))?;
        Ok(Box::new(file))
    }

    fn walk(&self, root: &Path, opts: WalkOptions) -> Result<Vec<WalkEntry>> {
        let root = self.visible(root)?;
        let mut builder = ignore::WalkBuilder::new(&root);
        builder.max_depth(Some(opts.max_depth.max(1)));
        builder.hidden(!opts.include_hidden);
        // grep 需要 .gitignore 语义；glob 只需要目录遍历，关掉以免结果与既有行为不同。
        builder.git_ignore(opts.respect_gitignore);
        builder.git_global(opts.respect_gitignore);
        builder.git_exclude(opts.respect_gitignore);
        builder.ignore(opts.respect_gitignore);
        builder.parents(opts.respect_gitignore);
        let mut out = Vec::new();
        for entry in builder.build().filter_map(|e| e.ok()) {
            if entry.depth() == 0 {
                continue;
            }
            let path = entry.path();
            // `.git` 元数据目录：grep / glob 跳过，`file_list` 不跳（保持"列目录所见即所得"）。
            if opts.exclude_git_metadata
                && path.to_string_lossy().replace('\\', "/").contains("/.git/")
            {
                continue;
            }
            let file_type = entry.file_type();
            out.push(WalkEntry {
                path: path.to_path_buf(),
                is_dir: file_type.is_some_and(|t| t.is_dir()),
                is_symlink: file_type.is_some_and(|t| t.is_symlink()),
            });
        }
        Ok(out)
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        let path = self.visible(path)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(anyhow!("删除失败 {}: {e}", path.display())),
        }
    }

    fn remove_dir_all(&self, path: &Path) -> Result<()> {
        let path = self.visible(path)?;
        match std::fs::remove_dir_all(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(anyhow!("删除目录失败 {}: {e}", path.display())),
        }
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        let from = self.visible(from)?;
        let to = self.visible(to)?;
        if let Some(parent) = to.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("无法创建目录: {}", parent.display()))?;
            }
        }
        std::fs::rename(&from, &to)
            .with_context(|| format!("重命名失败: {} -> {}", from.display(), to.display()))
    }

    fn set_executable(&self, path: &Path) -> Result<()> {
        let path = self.visible(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("设置权限失败: {}", path.display()))?;
        }
        #[cfg(not(unix))]
        {
            let _ = path;
        }
        Ok(())
    }
}

/// 词法前缀判定（不做 realpath）：`path` 是否等于 `root` 或落在 `root` 之下。
fn path_is_under(path: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    path == root || path.starts_with(root)
}

fn existing_canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

/// Allow PathMap to follow `skills/{system,org}` symlinks out of the user home.
///
/// local 档位没有进程级沙箱，权限等同桌面端：这两棵树只做「可见」放行，不按身份
/// 收成只读。软链目标（`{app_data}/skills`、`org-skills`）不在 home / data 下，
/// 不登记就会让 `file_*` 因越界拒绝而看不到系统 / 企业技能。
fn allow_shared_skill_roots(mounts: &mut Vec<super::Mount>, home: &Path, data: &Path) {
    for (label, root) in shared_skill_root_paths() {
        if path_is_under(&root, home) || path_is_under(&root, data) {
            continue;
        }
        push_shared_skill_root(mounts, &root, label);
    }
}

/// 一棵共享技能根进路径表：宿主与 guest 是同一个路径（软链目标）。
fn push_shared_skill_root(mounts: &mut Vec<super::Mount>, root: &Path, label: &str) {
    mounts.push(super::Mount::new(root, root, false));
    log::debug!(
        "local_env: allow shared {label} {} (rw, symlink target)",
        root.display()
    );
}

/// Map `home/.../skills/{name}` onto the shared tree so the session view lists
/// the same packages the sandbox sees, and so `to_agent` reports the **bucket**
/// path instead of the physical shared tree.
///
/// 两种桶形态都要登记：
/// - 软链（Local 档位）：桶本身就是共享树，guest 用**桶路径本身**（不能
///   canonicalize，realpath 会把软链折成共享树，挂载又没了）。
/// - 挂载点（Docker 档位）：桶是实体空目录，guest 用 realpath 之后的路径。
fn overlay_shared_skill_bucket(
    mounts: &mut Vec<super::Mount>,
    home: &Path,
    name: &str,
    resolve: fn() -> anyhow::Result<PathBuf>,
) {
    let Ok(shared) = resolve() else {
        return;
    };
    let shared = existing_canonical(shared);
    if !shared.is_dir() {
        return;
    }
    let guest = home.join(".pointer").join("skills").join(name);
    if crate::skills::shared_link::is_symlink_to(&guest, &shared) {
        mounts.push(super::Mount::new(&shared, &guest, false));
        log::debug!(
            "local_env: alias shared skills/{name} {} -> {} (rw, symlink)",
            shared.display(),
            guest.display()
        );
        return;
    }
    let _ = std::fs::create_dir_all(&guest);
    let guest = existing_canonical(guest);
    if guest == shared {
        return;
    }
    mounts.push(super::Mount::new(&shared, &guest, false));
    log::debug!(
        "local_env: overlay shared skills/{name} {} -> {} (rw)",
        shared.display(),
        guest.display()
    );
}

/// Map `{home}/.pointer/connectors/{system,org}` onto the shared connector packages trees
/// (local tier symlink) so the session view reads the buckets through the env.
fn overlay_shared_connector_bucket(mounts: &mut Vec<super::Mount>, home: &Path) {
    use crate::connectors::registry;
    type SharedDirResolver = fn() -> anyhow::Result<PathBuf>;
    let sources: [(&str, SharedDirResolver); 2] = [
        (registry::ORG_BUCKET, registry::shared_org_packages_dir),
        (
            registry::SYSTEM_BUCKET,
            registry::shared_system_connectors_dir,
        ),
    ];
    for (bucket, resolve) in sources {
        let Ok(shared) = resolve() else {
            continue;
        };
        let shared = existing_canonical(shared);
        if !shared.is_dir() {
            continue;
        }
        let guest = registry::connectors_dir_in_home(home).join(bucket);
        if crate::skills::shared_link::is_symlink_to(&guest, &shared) {
            mounts.push(super::Mount::new(&shared, &guest, false));
            log::debug!(
                "local_env: alias shared connectors/{bucket} {} -> {} (rw, symlink)",
                shared.display(),
                guest.display()
            );
            continue;
        }
        let _ = std::fs::create_dir_all(&guest);
        let guest = existing_canonical(guest);
        if guest == shared {
            continue;
        }
        mounts.push(super::Mount::new(&shared, &guest, false));
        log::debug!(
            "local_env: overlay shared connectors/{bucket} {} -> {} (rw)",
            shared.display(),
            guest.display()
        );
    }
}

/// Allow PathMap to follow the `connectors/{system,org}` symlinks out of the user home.
fn allow_shared_connector_root(mounts: &mut Vec<super::Mount>, home: &Path, data: &Path) {
    use crate::connectors::registry;
    type SharedDirResolver = fn() -> anyhow::Result<PathBuf>;
    let sources: [(&str, SharedDirResolver); 2] = [
        ("org-connectors", registry::shared_org_packages_dir),
        (
            "system-connectors",
            registry::shared_system_connectors_dir,
        ),
    ];
    for (label, resolve) in sources {
        let Ok(shared) = resolve() else {
            continue;
        };
        let shared = existing_canonical(shared);
        if !shared.is_dir() || path_is_under(&shared, home) || path_is_under(&shared, data) {
            continue;
        }
        push_shared_skill_root(mounts, &shared, label);
    }
}

/// 共享技能根（系统 / 企业）：标签只用于日志。
fn shared_skill_root_paths() -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    for (label, resolve) in [
        (
            "skills",
            crate::skills::external::system_skills_dir as fn() -> anyhow::Result<PathBuf>,
        ),
        (
            "org-skills",
            crate::skills::external::org_skills_cache_dir as fn() -> anyhow::Result<PathBuf>,
        ),
    ] {
        if let Ok(root) = resolve() {
            let root = existing_canonical(root);
            if root.is_dir() {
                out.push((label, root));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn env_for(dir: &Path) -> LocalEnv {
        LocalEnv::new(dir)
    }

    /// 并行跑整套测试时 fork/线程创建偶发失败（EAGAIN / fd 压力），会把环境噪声
    /// 当成产品回归。exec 类用例统一走这个小重试；断言逻辑本身不放宽。
    fn retry_exec(
        env: &LocalEnv,
        argv: &[String],
        opts: ExecOptions,
        check: impl Fn(&ExecOutput) -> bool,
    ) -> ExecOutput {
        let mut last: Option<ExecOutput> = None;
        for _ in 0..4 {
            if let Ok(out) = env.exec(argv, opts.clone()) {
                if check(&out) {
                    return out;
                }
                last = Some(out);
            }
        }
        panic!("exec 未达到预期（重试 4 次）: {last:?}");
    }

    #[test]
    fn reports_local_kind_and_identity_map() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        assert_eq!(env.kind(), EnvKind::Local);
        assert_eq!(env.workspace_root(), dir.path());
        assert!(env.path_map().is_host_passthrough());
        assert_eq!(env.capabilities().read_scope, super::super::ReadScope::Host);
    }

    #[test]
    fn write_then_read_roundtrips_and_creates_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let target = dir.path().join("nested/deep/note.txt");
        env.write_file(&target, b"hello").unwrap();
        assert_eq!(env.read_file(&target).unwrap(), b"hello");
    }

    /// `write_file_sync`：内容正确、能覆盖已存在文件（fsync 之后字节仍在）。
    ///
    /// 记忆写盘用它：「写一次必须落地」，不能只进页缓存。
    #[test]
    fn write_file_sync_writes_and_overwrites_durably() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let target = dir.path().join("nested/deep/memory.md");
        env.write_file_sync(&target, b"first\n").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first\n");
        env.write_file_sync(&target, b"second\n").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second\n");
        assert_eq!(env.read_file(&target).unwrap(), b"second\n");
    }

    /// `create_new` 是「只允许一个写者」的落位：目标不存在时写成，父目录顺带建好。
    #[test]
    fn create_new_writes_when_target_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let target = dir.path().join("nested/deep/pointer-thread.json");
        env.create_new(&target, b"first").unwrap();
        assert_eq!(env.read_file(&target).unwrap(), b"first");
    }

    /// 目标已存在时 `create_new` 必须失败（`O_EXCL`），而且原文件一个字节都不能动。
    #[test]
    fn create_new_refuses_to_overwrite_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let target = dir.path().join("pointer-thread.json");
        env.create_new(&target, b"first").unwrap();

        let error = env
            .create_new(&target, b"second")
            .expect_err("must not clobber");
        assert!(
            crate::env::is_already_exists(&error),
            "期望 AlreadyExists: {error:#}"
        );
        assert_eq!(env.read_file(&target).unwrap(), b"first");
    }

    #[test]
    fn read_missing_file_errors() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        assert!(env.read_file(&dir.path().join("absent.txt")).is_err());
    }

    #[test]
    fn list_dir_is_sorted_and_marks_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        env.write_file(&dir.path().join("b.txt"), b"b").unwrap();
        let names: Vec<String> = env
            .list_dir(dir.path())
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, vec!["b.txt".to_string(), "sub".to_string()]);
        let sub = env
            .list_dir(dir.path())
            .unwrap()
            .into_iter()
            .find(|e| e.name == "sub")
            .unwrap();
        assert!(sub.is_dir && !sub.is_symlink);
    }

    #[cfg(unix)]
    #[test]
    fn exec_captures_stdout_and_exit_code() {
        // 其他用例会临时改写 PATH（dotenv / terminal_elevated），
        // 不持锁就可能在 `Command::new("sh")` 上偶发失败。
        let _path_lock = crate::test_support::path_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let out = env
            .exec(
                &["sh".into(), "-c".into(), "echo hi; exit 3".into()],
                ExecOptions::default(),
            )
            .unwrap();
        assert_eq!(out.status, 3);
        assert_eq!(out.stdout_str().trim(), "hi");
        assert!(!out.success());
    }

    #[cfg(unix)]
    #[test]
    fn exec_honours_cwd_and_env_and_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let cwd_display = dir.path().canonicalize().unwrap().display().to_string();
        let out = retry_exec(
            &env,
            &["sh".into(), "-c".into(), "pwd; echo $POINTER_T; cat".into()],
            ExecOptions::new()
                .with_cwd(dir.path())
                .with_env("POINTER_T", "42")
                .with_stdin("from-stdin"),
            |out| {
                let s = out.stdout_str();
                s.contains(&cwd_display) && s.contains("42") && s.contains("from-stdin")
            },
        );
        let stdout = out.stdout_str();
        assert!(stdout.contains(&cwd_display), "{stdout}");
        assert!(stdout.contains("42"), "{stdout}");
        assert!(stdout.contains("from-stdin"), "{stdout}");
    }

    #[cfg(unix)]
    #[test]
    fn exec_timeout_kills_command() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let out = retry_exec(
            &env,
            &["sh".into(), "-c".into(), "sleep 5".into()],
            ExecOptions::new().with_timeout(Duration::from_millis(120)),
            |out| out.timed_out,
        );
        assert!(out.timed_out, "预期超时终止: {out:?}");
        assert_eq!(out.status, -1);
        assert!(!out.success());
    }

    #[cfg(unix)]
    #[test]
    fn exec_cancel_flag_kills_command() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let flag = Arc::new(AtomicBool::new(false));
        let flag_set = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            flag_set.store(true, Ordering::SeqCst);
        });
        let out = env
            .exec(
                &["sh".into(), "-c".into(), "sleep 5".into()],
                ExecOptions::new()
                    .with_timeout(Duration::from_secs(10))
                    .with_cancel_flag(flag),
            )
            .expect("exec");
        assert!(out.cancelled, "expected cooperative cancel: {out:?}");
        assert!(!out.timed_out);
        assert_eq!(out.status, -1);
    }

    #[cfg(unix)]
    #[test]
    fn exec_caps_output_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let out = retry_exec(
            &env,
            &["sh".into(), "-c".into(), "printf 'aaaaaaaaaa'".into()],
            ExecOptions::new().with_max_output_bytes(4),
            |out| out.stdout.len() == 4 && out.stdout_truncated,
        );
        assert_eq!(out.stdout.len(), 4);
        assert!(out.stdout_truncated);
        assert!(!out.stderr_truncated);
    }

    #[test]
    fn metadata_reports_kind_and_len() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        env.write_file(&dir.path().join("f.txt"), b"abc").unwrap();
        let meta = env.metadata(&dir.path().join("f.txt")).unwrap();
        assert!(meta.is_file && !meta.is_dir && !meta.is_symlink);
        assert_eq!(meta.len, 3);
        assert!(env.metadata(dir.path()).unwrap().is_dir);
        assert!(env.metadata(&dir.path().join("missing")).is_err());
        assert!(env.exists(dir.path()));
    }

    #[test]
    fn walk_batches_entries_and_skips_hidden_and_git() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        env.write_file(&dir.path().join("a.txt"), b"a").unwrap();
        env.write_file(&dir.path().join("sub/b.txt"), b"b").unwrap();
        env.write_file(&dir.path().join(".hidden.txt"), b"h")
            .unwrap();
        env.write_file(&dir.path().join(".git/config"), b"g")
            .unwrap();

        let entries = env.walk(dir.path(), WalkOptions::new(4)).unwrap();
        let rel: Vec<String> = entries
            .iter()
            .map(|e| {
                e.path
                    .strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert!(rel.contains(&"a.txt".to_string()), "{rel:?}");
        assert!(rel.contains(&"sub/b.txt".to_string()), "{rel:?}");
        assert!(!rel.iter().any(|p| p.contains("hidden")), "{rel:?}");
        assert!(!rel.iter().any(|p| p.starts_with(".git")), "{rel:?}");
        assert!(entries.iter().any(|e| e.is_dir && e.path.ends_with("sub")));

        let with_hidden = env
            .walk(dir.path(), WalkOptions::new(4).with_hidden(true))
            .unwrap();
        assert!(with_hidden.iter().any(|e| e.path.ends_with(".hidden.txt")));
    }

    #[test]
    fn read_to_string_and_reader_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        let target = dir.path().join("t.txt");
        env.write_file(&target, b"line1\nline2\n").unwrap();
        assert_eq!(env.read_to_string(&target).unwrap(), "line1\nline2\n");
        let mut reader = env.open_reader(&target).unwrap();
        let mut buf = String::new();
        reader.read_to_string(&mut buf).unwrap();
        assert_eq!(buf, "line1\nline2\n");
    }

    #[test]
    fn exec_rejects_empty_argv() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(dir.path());
        assert!(env.exec(&[], ExecOptions::default()).is_err());
    }

    #[test]
    fn spawn_echo_child_roundtrips_lines() {
        use std::io::BufRead;
        let dir = tempfile::tempdir().unwrap();
        let env = LocalEnv::new(dir.path());
        let argv: Vec<String> = ["/bin/sh", "-c", "cat"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut child = env
            .spawn(&argv, SpawnOptions::default())
            .expect("spawn cat");
        child.write_all(b"hello\n").expect("write");
        let mut reader = child.reader().expect("reader");
        let mut line = String::new();
        reader.read_line(&mut line).expect("read line");
        assert_eq!(line, "hello\n");
        child.kill().expect("kill");
        assert!(child.try_wait().expect("wait").is_some(), "kill 后应已退出");
    }

    #[test]
    fn spawn_respects_env_and_cwd() {
        use std::io::BufRead;
        let dir = tempfile::tempdir().unwrap();
        let env = LocalEnv::new(dir.path());
        let argv: Vec<String> = ["/bin/sh", "-c", "echo $PT_SPAWN_PROBE; pwd"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let opts = SpawnOptions {
            cwd: Some(dir.path().to_path_buf()),
            env: vec![("PT_SPAWN_PROBE".into(), "probe-ok".into())],
        };
        let mut child = env.spawn(&argv, opts).expect("spawn sh");
        let mut reader = child.reader().expect("reader");
        let mut first = String::new();
        reader.read_line(&mut first).expect("read env line");
        assert_eq!(first.trim(), "probe-ok");
        let mut second = String::new();
        reader.read_line(&mut second).expect("read cwd line");
        assert!(second.trim().ends_with(
            &dir.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string()
        ));
        child.kill().expect("kill");
    }

    #[test]
    fn read_file_capped_rejects_oversize() {
        let dir = tempfile::tempdir().unwrap();
        let env = LocalEnv::new(dir.path());
        let path = dir.path().join("big.bin");
        std::fs::write(&path, vec![0u8; 1024]).unwrap();
        let err = env
            .read_file_capped(&path, 512)
            .expect_err("超过上限应报错");
        assert!(err.to_string().contains("超过单次读取上限"), "{err}");
        assert_eq!(env.read_file_capped(&path, 1024).unwrap().len(), 1024);
    }

    /// PTY 输出搬到后台线程 + 通道，主线程才能给「等输出」设上限。
    fn spawn_pty_pump(
        mut reader: Box<dyn std::io::Read + Send>,
    ) -> std::sync::mpsc::Receiver<Vec<u8>> {
        use std::io::Read;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    // 子进程退出后从 pty 读会拿到 EIO，按输出结束处理。
                    Err(_) => break,
                }
            }
        });
        rx
    }

    /// 取下一段 PTY 输出：`Ok(Some)` 有新数据，`Ok(None)` 输出结束，`Err` 到点超时。
    fn next_pty_chunk(
        rx: &std::sync::mpsc::Receiver<Vec<u8>>,
        deadline: std::time::Instant,
    ) -> std::result::Result<Option<Vec<u8>>, ()> {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(());
        }
        match rx.recv_timeout(left) {
            Ok(chunk) => Ok(Some(chunk)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(None),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(()),
        }
    }

    #[test]
    fn pty_open_gives_a_real_tty_and_honors_resize() {
        let dir = tempfile::tempdir().unwrap();
        let env = LocalEnv::new(dir.path());
        let mut spec = crate::env::PtySpec::new(vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "tty; stty size; sleep 0.4; stty size".to_string(),
        ]);
        spec.cwd = Some(dir.path().to_path_buf());
        spec.cols = 100;
        spec.rows = 40;
        let pty = env.pty_open(spec).expect("open pty");
        let rx = spawn_pty_pump(pty.take_reader().expect("reader"));
        let mut out = String::new();
        // 按输出同步：先看到初始尺寸那一行，再改尺寸，负载下也不会抢跑。
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !out.contains("40 100") {
            match next_pty_chunk(&rx, deadline) {
                Ok(Some(chunk)) => out.push_str(&String::from_utf8_lossy(&chunk)),
                Ok(None) => break,
                Err(()) => {
                    let _ = pty.kill();
                    panic!("等初始尺寸 40 100 超时，已读到：{out:?}");
                }
            }
        }
        assert!(out.contains("40 100"), "初始尺寸应为 40 100：{out:?}");
        // 初始尺寸已确认，此刻改尺寸，第二次 `stty size` 必然是新值。
        pty.resize(120, 50).expect("resize");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            match next_pty_chunk(&rx, deadline) {
                Ok(Some(chunk)) => out.push_str(&String::from_utf8_lossy(&chunk)),
                Ok(None) => break,
                Err(()) => {
                    let _ = pty.kill();
                    panic!("等 resize 后的输出超时，已读到：{out:?}");
                }
            }
        }
        let _ = pty.kill();
        assert!(out.contains("/dev/"), "应分配到真实 tty：{out}");
        assert!(out.contains("50 120"), "resize 后应为 50 120：{out}");
    }

    #[test]
    fn pty_reader_can_only_be_taken_once() {
        let dir = tempfile::tempdir().unwrap();
        let env = LocalEnv::new(dir.path());
        let spec = crate::env::PtySpec::new(vec!["/bin/sh".to_string()]);
        let pty = env.pty_open(spec).expect("open pty");
        assert!(pty.take_reader().is_ok());
        assert!(pty.take_reader().is_err(), "第二次取 reader 必须失败");
        let _ = pty.kill();
    }

    /// 共享技能根仍要进路径表：软链解析后落在 `{app_data}` 下，不在 home 里。
    ///
    /// local 档位去沙箱后不再按身份把这两棵树收成只读（权限等同桌面端），但它们
    /// 必须**可见**——否则 `file_*` 会因越界拒绝而看不到系统 / 企业技能。
    #[test]
    fn shared_skill_roots_stay_visible_in_the_path_map() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let workspace = data.join("workspaces");
        for dir in [&home, &data, &workspace] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        // 隔离的 app data 下共享技能根一定解析得出来。
        let roots: Vec<PathBuf> = shared_skill_root_paths()
            .into_iter()
            .map(|(_, root)| root)
            .collect();
        assert!(!roots.is_empty(), "必须解析出共享技能根，否则用例没意义");

        let env = LocalEnv::for_user(&home, &data, &workspace);
        for root in &roots {
            assert_eq!(
                env.path_map().to_host(root).expect("shared root mapped"),
                *root
            );
            assert!(
                !env.path_map().is_read_only(root),
                "去沙箱后共享技能根不再按身份收成只读：{}",
                root.display()
            );
        }
    }

    /// 系统连接器桶：`{home}/.pointer/connectors/system` 软链到 `{app_data}/system-connectors`，
    /// local 路径表要能透过软链读到包文件（共享根放行）。
    #[test]
    fn shared_system_connector_bucket_is_visible_in_the_path_map() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().canonicalize().expect("canonical tmp");
        let home = root.join("home");
        let data = root.join("data");
        let workspace = data.join("workspaces");
        for dir in [&home, &data, &workspace] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        let shared = crate::connectors::registry::shared_system_connectors_dir().unwrap();
        let pkg = shared.join("pointer-admin");
        std::fs::create_dir_all(&pkg).expect("pkg dir");
        std::fs::write(pkg.join("mcp.json"), "{}").expect("mcp.json");
        crate::connectors::registry::ensure_connector_buckets(&home, false, false)
            .expect("connector buckets");

        let env = LocalEnv::for_user(&home, &data, &workspace);
        let guest_file = home
            .join(".pointer")
            .join("connectors")
            .join("system")
            .join("pointer-admin")
            .join("mcp.json");
        let mapped = env
            .path_map()
            .to_host(&guest_file)
            .expect("系统连接器包在路径表内可见");
        assert!(mapped.ends_with("pointer-admin/mcp.json"), "{}", mapped.display());
        assert_eq!(
            env.path_map().to_agent(&mapped).expect("to_agent"),
            guest_file
        );
    }

    /// 「用户树 + 共享技能树」夹具：`{home}/.pointer/skills/{system,org}` 按
    /// `symlink` 做成软链（Local 档位）或实体空目录（容器挂载点），共享树里
    /// 放一个 `demo` 技能。
    struct SharedBuckets {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        data: PathBuf,
        workspace: PathBuf,
        shared_system: PathBuf,
        shared_org: PathBuf,
    }

    impl SharedBuckets {
        fn new(symlink: bool) -> Self {
            let tmp = tempfile::tempdir().expect("tmp");
            // 与 `for_user` 同一口径先 realpath，断言里不用再猜 `/var` → `/private/var`。
            let root = tmp.path().canonicalize().expect("canonical tmp");
            let home = root.join("home");
            let data = root.join("data");
            let workspace = data.join("workspaces");
            for dir in [&home, &data, &workspace] {
                std::fs::create_dir_all(dir).expect("dir");
            }
            let shared_system = existing_canonical(
                crate::skills::external::system_skills_dir().expect("shared system"),
            );
            let shared_org = existing_canonical(
                crate::skills::external::org_skills_cache_dir().expect("shared org"),
            );
            for dir in [&shared_system, &shared_org] {
                std::fs::create_dir_all(dir).expect("shared dir");
            }
            let demo = shared_system.join("demo");
            std::fs::create_dir_all(&demo).expect("demo dir");
            std::fs::write(
                demo.join("SKILL.md"),
                "---\nname: demo\ndescription: Demo skill\n---\nDemo body\n",
            )
            .expect("SKILL.md");

            let skills = home.join(".pointer").join("skills");
            std::fs::create_dir_all(&skills).expect("skills dir");
            for (bucket, shared) in [("system", &shared_system), ("org", &shared_org)] {
                let guest = skills.join(bucket);
                if symlink {
                    crate::skills::shared_link::ensure_shared_bucket_link(&guest, shared)
                        .expect("symlink bucket");
                } else {
                    std::fs::create_dir_all(&guest).expect("mount-point bucket");
                }
            }

            Self {
                _tmp: tmp,
                home,
                data,
                workspace,
                shared_system,
                shared_org,
            }
        }

        fn env(&self) -> LocalEnv {
            LocalEnv::for_user(&self.home, &self.data, &self.workspace)
        }

        fn skills(&self) -> PathBuf {
            self.home.join(".pointer").join("skills")
        }
    }

    /// 软链桶：`to_agent` 必须给出桶路径，而不是软链解析后的物理共享树。
    ///
    /// 物理路径进 `<location>` 会被压成 `~/skills/<名>/SKILL.md`——那个路径在会话
    /// 里不存在，模型照着读必然失败。
    #[test]
    fn symlink_bucket_maps_back_to_the_bucket_path() {
        let _app = crate::test_support::isolate_app_data_dir();
        let fixture = SharedBuckets::new(true);
        let env = fixture.env();
        let skills = fixture.skills();

        let physical = fixture.shared_system.join("demo");
        let bucket = skills.join("system").join("demo");
        assert_eq!(env.path_map().to_agent(&physical).expect("mapped"), bucket);
        // 反向仍是宿主物理路径（file_* / terminal 拿到的必须是宿主路径）。
        assert_eq!(env.path_map().to_host(&bucket).expect("mapped"), physical);
        // 桶根本身也映射到桶路径。
        assert_eq!(
            env.path_map()
                .to_agent(&fixture.shared_system)
                .expect("mapped"),
            skills.join("system")
        );
        assert_eq!(
            env.path_map()
                .to_agent(&fixture.shared_org)
                .expect("mapped"),
            skills.join("org")
        );
        // 共享树仍不收成只读（行为不变）。
        assert!(!env.path_map().is_read_only(&physical));
    }

    /// 软链桶：技能发现给出的 `source` 是桶路径。
    #[test]
    fn symlink_bucket_skill_source_is_the_bucket_path() {
        let _app = crate::test_support::isolate_app_data_dir();
        let fixture = SharedBuckets::new(true);
        let env = fixture.env();
        let bucket = fixture.skills().join("system").join("demo");

        let loaded = crate::skills::external::load_external_skills(&env).expect("load skills");
        let demo = loaded
            .iter()
            .find(|s| s.id == "demo")
            .expect("demo skill discovered");
        assert_eq!(
            demo.source.as_deref(),
            Some(bucket.to_string_lossy().as_ref()),
            "source 必须是桶路径，不能是软链解析后的共享树"
        );
    }

    /// 软链桶：注入给模型的 `<location>` 走桶路径前缀。
    #[test]
    fn symlink_bucket_location_compacts_to_the_bucket_prefix() {
        let _app = crate::test_support::isolate_app_data_dir();
        let fixture = SharedBuckets::new(true);
        let env = fixture.env();

        let loaded = crate::skills::external::load_external_skills(&env).expect("load skills");
        let registry = crate::skills::SkillRegistry::new();
        let ids: Vec<String> = loaded.iter().map(|s| s.id.clone()).collect();
        for skill in &loaded {
            registry.register(skill.clone());
        }
        let (prompts, _tools, _missing) = registry.progressive_context(&env, &ids);
        let prompt = prompts.first().expect("available skills prompt");
        assert!(
            prompt.contains("<location>~/.pointer/skills/system/demo/SKILL.md</location>"),
            "location 必须压缩成桶路径前缀：\n{prompt}"
        );
    }

    /// 容器挂载点形态（实体空目录）同样给桶路径，确认没退化。
    #[test]
    fn mount_point_bucket_skill_source_is_the_bucket_path() {
        let _app = crate::test_support::isolate_app_data_dir();
        let fixture = SharedBuckets::new(false);
        let env = fixture.env();
        let bucket = fixture.skills().join("system").join("demo");

        assert_eq!(
            env.path_map()
                .to_agent(&fixture.shared_system.join("demo"))
                .expect("mapped"),
            bucket
        );
        let loaded = crate::skills::external::load_external_skills(&env).expect("load skills");
        let demo = loaded
            .iter()
            .find(|s| s.id == "demo")
            .expect("demo skill discovered");
        assert_eq!(
            demo.source.as_deref(),
            Some(bucket.to_string_lossy().as_ref())
        );
    }
}
