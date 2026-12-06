//! `local` 档位实现：宿主真实路径 + `std::fs` + `Command`。
//!
//! 这一层是**唯一**允许直接碰 `std::fs` / `Command::new` 的地方（设计文档 §4.4 验收）。

use anyhow::{anyhow, Context, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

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
    /// 本视图里共享技能根（系统 / 企业）是否可写。
    ///
    /// 与容器档位同一个判定（[`crate::env::mounts::skill_overlays_writable_for`]）：
    /// admin 可写、普通用户只读。由调用方按身份判定后传入，这里不读线程局部——
    /// 环境构造可能发生在请求作用域之外。`LocalEnv::new` 的整机恒等映射恒为 false
    /// （它本来就不做路径限制）。
    shared_skill_roots_writable: bool,
}

impl LocalEnv {
    /// 用工作区构造，skills / home 取宿主默认值。
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        let home_root = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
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
            shared_skill_roots_writable: false,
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
    /// `shared_skill_roots_writable` 决定这两棵树的权限，与容器档位**同一个判定**
    /// （admin 可写、普通用户只读）。判定在调用方做（那里有用户身份），这里只收结果：
    /// 构造可能发生在请求作用域之外，深层函数不依赖线程局部。
    pub fn for_user(
        home: impl Into<PathBuf>,
        data: impl Into<PathBuf>,
        workspace: impl Into<PathBuf>,
        shared_skill_roots_writable: bool,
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
        // shared trees visible: follow-symlink PathMap + optional guest overlay
        // when the session bucket is still a real directory.
        allow_shared_skill_roots(&mut mounts, &home, &data, shared_skill_roots_writable);
        overlay_shared_skill_bucket(
            &mut mounts,
            &home,
            "system",
            crate::skills::external::system_skills_dir,
            shared_skill_roots_writable,
        );
        overlay_shared_skill_bucket(
            &mut mounts,
            &home,
            "org",
            crate::skills::external::org_skills_cache_dir,
            shared_skill_roots_writable,
        );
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
            // 宿主侧用户树的桶形态由档位决定：沙箱档位下这两棵目录是容器挂载点。
            // 判据只在这里（与 `ensure_user_layout` 的入参同源），构造方可以再覆写。
            shared_skill_buckets_are_mount_points: super::host_view_skill_bucket_mode()
                .is_mount_point(),
            shared_skill_roots_writable,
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
        let cwd = self.visible(&requested)?;
        let argv = confine_argv(
            &self.home_root,
            &self.data_root,
            &self.workspace_root,
            &cwd,
            argv,
            self.shared_skill_roots_writable,
        )?;
        Ok((argv, cwd))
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
        if let Some(parent) = to.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("无法创建目录: {}", parent.display()))?;
            }
        }
        std::fs::copy(&from, &to)
            .with_context(|| format!("复制失败: {} -> {}", from.display(), to.display()))?;
        Ok(())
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

/// 把用户会话的命令包进只含 home 与 data 的视图。没有可用沙箱时拒绝执行。
fn path_is_under(path: &Path, root: &Path) -> bool {
    if root.as_os_str().is_empty() {
        return false;
    }
    path == root || path.starts_with(root)
}

/// 共享技能根进 bwrap：admin → `--bind`（可写），其他用户 → `--ro-bind`（只读）。
///
/// 判定只有一个来源（调用方按身份算好后传 `writable`），这里不再判身份。
/// 已经在 home / data 里的根不重复绑定（那两棵树整棵已绑）。
fn push_shared_skill_binds(
    wrapped: &mut Vec<String>,
    roots: &[PathBuf],
    home: &Path,
    data: &Path,
    writable: bool,
) {
    for root in roots {
        if path_is_under(root, home) || path_is_under(root, data) {
            continue;
        }
        wrapped.push(if writable { "--bind".into() } else { "--ro-bind".into() });
        wrapped.push(root.display().to_string());
        wrapped.push(root.display().to_string());
    }
}

/// 两个平台的沙箱规则共用这一个判定：`shared_roots_writable` 来自
/// [`crate::env::mounts::skill_overlays_writable_for`]（admin 可写、普通用户只读），
/// 与容器挂载表同源，不能一个平台可写、另一个只读。
fn confine_argv(
    home: &Path,
    data: &Path,
    workspace: &Path,
    cwd: &Path,
    argv: &[String],
    shared_roots_writable: bool,
) -> Result<Vec<String>> {
    if argv.is_empty() {
        bail_empty_exec()?;
    }
    if cfg!(target_os = "linux") {
        if let Err(block) = bwrap_status() {
            return Err(sandbox_unavailable(block));
        }
        let mut wrapped = vec!["bwrap".to_string(), "--die-with-parent".to_string()];
        for spec in ["/usr", "/lib", "/lib64", "/bin", "/sbin", "/etc", "/opt"] {
            let path = Path::new(spec);
            if path.is_dir() {
                wrapped.push("--ro-bind".into());
                wrapped.push(spec.into());
                wrapped.push(spec.into());
            }
        }
        wrapped.extend([
            "--dev".into(),
            "/dev".into(),
            "--proc".into(),
            "/proc".into(),
            "--tmpfs".into(),
            "/tmp".into(),
            "--bind".into(),
            home.display().to_string(),
            home.display().to_string(),
            "--bind".into(),
            data.display().to_string(),
            data.display().to_string(),
        ]);
        if !path_is_under(workspace, home) && !path_is_under(workspace, data) {
            wrapped.extend([
                "--bind".into(),
                workspace.display().to_string(),
                workspace.display().to_string(),
            ]);
        }
        // 共享技能根（系统 / 企业）与容器挂载表同一个判定：admin 可写、其他用户只读。
        // 以前这两棵树完全没进沙箱（连读都失败），与 macOS profile 不一致。
        let shared_roots: Vec<PathBuf> = shared_skill_root_paths()
            .into_iter()
            .map(|(_, root)| root)
            .collect();
        push_shared_skill_binds(&mut wrapped, &shared_roots, home, data, shared_roots_writable);
        wrapped.extend(["--chdir".into(), cwd.display().to_string(), "--".into()]);
        wrapped.extend(argv.iter().cloned());
        log::info!("local env: confined exec via bwrap cwd={}", cwd.display());
        return Ok(wrapped);
    }
    if cfg!(target_os = "macos") {
        if let Err(block) = macos_sandbox_status() {
            return Err(sandbox_unavailable(block));
        }
        let profile = macos_profile(home, data, workspace, shared_roots_writable);
        let mut wrapped = vec!["sandbox-exec".to_string(), "-p".into(), profile];
        wrapped.extend(argv.iter().cloned());
        log::info!(
            "local env: confined exec via sandbox-exec cwd={}",
            cwd.display()
        );
        return Ok(wrapped);
    }
    Err(sandbox_unavailable(SandboxBlock::UnsupportedPlatform))
}

/// 沙箱不可用时抛给用户的错误：具体原因 + 可直接复制的修复命令。
///
/// fail-closed 不变——没有沙箱就不执行；这里只负责把「为什么」说清楚，
/// 不再用「当前平台没有可用的目录沙箱」把「没装 bwrap」和「平台不支持」混为一谈。
fn sandbox_unavailable(block: SandboxBlock) -> anyhow::Error {
    anyhow!("{}", block.message())
}

/// 目录沙箱不可用的**具体原因**。
///
/// 探测以前只返回 bool，原因在探测内部就丢了：服务器没装 `bubblewrap` 时，
/// 用户只看到「当前平台没有可用的目录沙箱」，很容易误以为是平台不支持。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SandboxBlock {
    /// 系统里找不到这个程序。
    NotInstalled { program: &'static str },
    /// 程序在，但探测命令跑不通（user namespace 被禁、权限不足……）。
    ProbeFailed { program: &'static str, detail: String },
    /// 当前平台没有对应的目录沙箱机制（Windows）。
    UnsupportedPlatform,
}

impl SandboxBlock {
    /// 面向用户的完整说明：为什么不可用、怎么修。
    ///
    /// 文案里只出现系统命令与配置项，不出现内部字段名 / 函数名；命令可以直接复制执行。
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotInstalled { program: "bwrap" } => LINUX_BWRAP_MISSING.to_string(),
            Self::ProbeFailed { program: "bwrap", detail } => {
                format!("{LINUX_BWRAP_PROBE_FAILED}\n\n探测结果: {detail}")
            }
            Self::NotInstalled {
                program: "sandbox-exec",
            } => MACOS_SANDBOX_UNAVAILABLE.to_string(),
            Self::ProbeFailed {
                program: "sandbox-exec",
                detail,
            } => format!("{MACOS_SANDBOX_UNAVAILABLE}\n\n探测结果: {detail}"),
            Self::NotInstalled { program } => format!(
                "用户会话里的命令需要目录沙箱才能执行，但系统里没有安装 {program}，命令只能被拒绝。"
            ),
            Self::ProbeFailed { program, detail } => {
                format!("目录沙箱程序 {program} 存在但无法正常运行，命令无法在隔离视图里执行。\n\n探测结果: {detail}")
            }
            Self::UnsupportedPlatform => WINDOWS_SANDBOX_UNSUPPORTED.to_string(),
        }
    }
}

/// Linux 没装 bubblewrap：点名缺什么，给两条常见发行版的安装命令。
const LINUX_BWRAP_MISSING: &str = concat!(
    "用户会话里的命令需要目录沙箱才能执行，但系统里没有安装 bubblewrap（bwrap）。\n",
    "local 档位靠它隔离文件系统视图；没有它，命令只能被拒绝。\n",
    "\n",
    "安装（Debian / Ubuntu）:\n",
    "  apt-get install -y bubblewrap\n",
    "安装（Fedora / RHEL）:\n",
    "  dnf install -y bubblewrap\n",
    "\n",
    "装好之后不用重启服务：30 秒内会自动重新探测并生效。\n",
    "只用 headless / desktop 档位的话，可以忽略这条。"
);

/// Linux 装了但跑不通：Ubuntu 23.10 起默认禁止非特权用户命名空间，bwrap 起不来。
const LINUX_BWRAP_PROBE_FAILED: &str = concat!(
    "目录沙箱 bubblewrap 已安装，但无法创建用户命名空间，命令无法在隔离视图里执行。\n",
    "常见原因是内核或 AppArmor 限制非特权用户命名空间（Ubuntu 23.10 及以后默认如此）。\n",
    "\n",
    "以 root 运行不受这个限制；需要以普通用户运行时，放开限制后重试:\n",
    "  sysctl -w kernel.apparmor_restrict_unprivileged_userns=0\n",
    "（写进 /etc/sysctl.d/ 可持久化；改完 30 秒内会自动重新探测）"
);

/// macOS 的 sandbox-exec 不可用：系统自带，通常不是没装。
const MACOS_SANDBOX_UNAVAILABLE: &str = concat!(
    "用户会话里的命令需要目录沙箱才能执行，但 macOS 的 sandbox-exec 不可用。\n",
    "它由系统自带，通常不是没安装，而是系统版本或权限限制导致跑不起来。\n",
    "\n",
    "可以先自己确认一下:\n",
    "  /usr/bin/sandbox-exec -p '(version 1)(allow default)' /usr/bin/true\n",
    "返回非 0 就说明这台机器上无法执行沙箱命令。"
);

/// Windows：没有对应的目录沙箱机制。
const WINDOWS_SANDBOX_UNSUPPORTED: &str = concat!(
    "Windows 的用户会话暂不支持目录沙箱，local 档位无法执行命令。\n",
    "请改用 headless 或 desktop 档位，例如:\n",
    "  [environment]\n",
    "  provider = \"headless\"\n",
    "（headless 还需要配 [environment] sandbox_url；也可以在 [environment.accounts] 里按账号指定档位）"
);

/// 探测结果：可用，或不可用 + 原因。
type SandboxStatus = std::result::Result<(), SandboxBlock>;

/// 探测失败的退避窗口：窗口内复用上次的失败结论，窗口外重新探测。
///
/// 探测要真跑一条子进程，失败后立刻重试只会白跑命令；但也不能像以前那样
/// 把失败永久缓存住——受限环境解除、命令超时恢复之后，进程内必须还能重新探测。
const SANDBOX_PROBE_BACKOFF: Duration = Duration::from_secs(30);

/// 沙箱可用性探测缓存：**只缓存成功**，失败只做短退避。
///
/// 失败时连同原因一起缓存：退避窗口内重复报错直接复用上次的原因，
/// 不会每次报错都重跑探测命令。
struct SandboxProbe {
    state: Mutex<ProbeState>,
}

struct ProbeState {
    /// 探测成功即置 true 并永久复用。
    usable: bool,
    /// 上次失败的原因；`None` 表示还没失败过（或已经成功）。
    block: Option<SandboxBlock>,
    /// 上次失败时刻；`None` 表示还没失败过（或已经成功）。
    last_failure: Option<Instant>,
}

impl SandboxProbe {
    const fn new() -> Self {
        Self {
            state: Mutex::new(ProbeState {
                usable: false,
                block: None,
                last_failure: None,
            }),
        }
    }

    fn check(&self, probe: impl FnOnce() -> SandboxStatus) -> SandboxStatus {
        self.check_with_backoff(SANDBOX_PROBE_BACKOFF, probe)
    }

    /// 持锁探测 = 单飞：并发首次调用排队，后到者直接读缓存结果，
    /// 不会各探一次得出不同结论。
    fn check_with_backoff(
        &self,
        backoff: Duration,
        probe: impl FnOnce() -> SandboxStatus,
    ) -> SandboxStatus {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.usable {
            return Ok(());
        }
        if let (Some(failed_at), Some(block)) = (state.last_failure, state.block.clone()) {
            if failed_at.elapsed() < backoff {
                return Err(block);
            }
        }
        match probe() {
            Ok(()) => {
                state.usable = true;
                state.block = None;
                state.last_failure = None;
                Ok(())
            }
            Err(block) => {
                state.last_failure = Some(Instant::now());
                state.block = Some(block.clone());
                Err(block)
            }
        }
    }
}

/// bwrap 装了不等于能用：Ubuntu 24.04 默认禁止非特权用户命名空间，这时 bwrap
/// 以退出码 1 收场且没有 stdout，每条命令都变成看不懂的失败。
/// 真跑一条最简命令，跑通才算可用；**只缓存成功**，失败退避一段时间后重试。
fn bwrap_status() -> SandboxStatus {
    static PROBE: SandboxProbe = SandboxProbe::new();
    PROBE.check(|| {
        if !command_on_path("bwrap") {
            return Err(SandboxBlock::NotInstalled { program: "bwrap" });
        }
        probe_sandbox(&[
            "bwrap",
            "--ro-bind",
            "/",
            "/",
            "--",
            "/bin/sh",
            "-c",
            "exit 0",
        ])
        .map_err(|detail| {
            log::warn!("local env: bwrap 存在但无法建用户命名空间，按没有可用沙箱处理");
            SandboxBlock::ProbeFailed {
                program: "bwrap",
                detail,
            }
        })
    })
}

/// 同上，macOS 的 `sandbox-exec` 也要真跑一次才算可用。
fn macos_sandbox_status() -> SandboxStatus {
    static PROBE: SandboxProbe = SandboxProbe::new();
    PROBE.check(|| {
        if !command_on_path("sandbox-exec") {
            return Err(SandboxBlock::NotInstalled {
                program: "sandbox-exec",
            });
        }
        probe_sandbox(&[
            "sandbox-exec",
            "-p",
            "(version 1)(allow default)",
            "/usr/bin/true",
        ])
        .map_err(|detail| {
            log::warn!("local env: sandbox-exec 存在但跑不通，按没有可用沙箱处理");
            SandboxBlock::ProbeFailed {
                program: "sandbox-exec",
                detail,
            }
        })
    })
}

/// 真跑一条最简命令，退出码 0 才算沙箱可用。
///
/// 失败时返回可直接写进报错的原因：启动不了的错误，或者「退出码 N: 第一行 stderr」。
fn probe_sandbox(argv: &[&str]) -> std::result::Result<(), String> {
    let Some((program, args)) = argv.split_first() else {
        return Err("探测命令为空".to_string());
    };
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("无法启动 {program}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let code = match output.status.code() {
        Some(code) => format!("退出码 {code}"),
        None => "被信号终止".to_string(),
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => Err(format!("{code}: {line}")),
        None => Err(format!("{code}（没有错误输出）")),
    }
}

/// 当前平台是否有**真正可用**的目录沙箱（探测过，不是只看装没装）。
///
/// 要真跑外部脚本的用例先问这个；不可用时跳过并打印原因，绝不无沙箱直跑。
#[cfg(test)]
pub(crate) fn sandbox_exec_available() -> bool {
    if cfg!(target_os = "linux") {
        return bwrap_status().is_ok();
    }
    if cfg!(target_os = "macos") {
        return macos_sandbox_status().is_ok();
    }
    false
}

/// 本机 local 档位的目录沙箱状态：可用返回机制名，不可用返回带修复命令的原因。
///
/// 启动自检用（服务端只打印告警，不阻断启动）；只探测，不改沙箱行为。
pub fn local_sandbox_status() -> std::result::Result<&'static str, String> {
    if cfg!(target_os = "linux") {
        return bwrap_status()
            .map(|()| "bubblewrap（bwrap）")
            .map_err(|block| block.message());
    }
    if cfg!(target_os = "macos") {
        return macos_sandbox_status()
            .map(|()| "sandbox-exec")
            .map_err(|block| block.message());
    }
    Err(SandboxBlock::UnsupportedPlatform.message())
}

fn existing_canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

/// Allow PathMap to follow `skills/{system,org}` symlinks out of the user home.
///
/// `writable` 与容器档位同源（admin → rw）：只读时挂载位为 `read_only`。
fn allow_shared_skill_roots(
    mounts: &mut Vec<super::Mount>,
    home: &Path,
    data: &Path,
    writable: bool,
) {
    for (label, root) in shared_skill_root_paths() {
        if path_is_under(&root, home) || path_is_under(&root, data) {
            continue;
        }
        push_shared_skill_root(mounts, &root, label, writable);
    }
}

/// 一棵共享技能根进路径表：宿主与 guest 是同一个路径（软链目标）。
///
/// 权限由 `writable` 决定，不在这里再判身份——判定只有一个来源
/// （[`crate::env::mounts::skill_overlays_writable_for`]）。
fn push_shared_skill_root(
    mounts: &mut Vec<super::Mount>,
    root: &Path,
    label: &str,
    writable: bool,
) {
    mounts.push(super::Mount::new(root, root, !writable));
    log::info!(
        "local_env: allow shared {label} {} ({}, symlink target)",
        root.display(),
        if writable { "rw" } else { "ro" }
    );
}

/// When `home/.../skills/{name}` is still a real directory (Docker overlay mount
/// point that cannot be replaced with a symlink), map the shared tree onto it
/// so settings LocalEnv lists the same packages the sandbox sees.
fn overlay_shared_skill_bucket(
    mounts: &mut Vec<super::Mount>,
    home: &Path,
    name: &str,
    resolve: fn() -> anyhow::Result<PathBuf>,
    writable: bool,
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
        return;
    }
    let _ = std::fs::create_dir_all(&guest);
    let guest = existing_canonical(guest);
    if guest == shared {
        return;
    }
    mounts.push(super::Mount::new(&shared, &guest, !writable));
    log::info!(
        "local_env: overlay shared skills/{name} {} -> {} ({})",
        shared.display(),
        guest.display(),
        if writable { "rw" } else { "ro" }
    );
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

fn bail_empty_exec() -> Result<Vec<String>> {
    anyhow::bail!("exec 需要非空 argv")
}

fn command_on_path(name: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    let sep = if cfg!(windows) { ';' } else { ':' };
    path.split(sep).any(|dir| {
        if dir.is_empty() {
            return false;
        }
        Path::new(dir).join(name).is_file()
    })
}

fn macos_profile(
    home: &Path,
    data: &Path,
    workspace: &Path,
    shared_roots_writable: bool,
) -> String {
    let roots: Vec<PathBuf> = shared_skill_root_paths()
        .into_iter()
        .map(|(_, root)| root)
        .collect();
    macos_profile_with_roots(home, data, workspace, &roots, shared_roots_writable)
}

/// [`macos_profile`] 的纯函数形态：共享技能根由调用方给出，便于单测。
///
/// `shared_roots_writable` 与容器档位同一个判定：admin 时共享技能根进
/// **可写**段，其他用户进只读段（`shared_ro`）。绝不能一处可写、另一处只读。
fn macos_profile_with_roots(
    home: &Path,
    data: &Path,
    workspace: &Path,
    shared_roots: &[PathBuf],
    shared_roots_writable: bool,
) -> String {
    let home_text = home.display().to_string();
    let data_text = data.display().to_string();
    let extra = if path_is_under(workspace, home) || path_is_under(workspace, data) {
        String::new()
    } else {
        format!("\n    (subpath \"{}\")", workspace.display())
    };
    // Symlink targets for shared skills live under app_data, outside home/data.
    let mut shared_ro = String::new();
    let mut shared_rw = String::new();
    for root in shared_roots {
        if path_is_under(root, home) || path_is_under(root, data) {
            continue;
        }
        let line = format!("\n    (subpath \"{}\")", root.display());
        if shared_roots_writable {
            shared_rw.push_str(&line);
        } else {
            shared_ro.push_str(&line);
        }
    }
    // `(literal "/")` 只放行根目录这一项，用来解析 `/var`、`/tmp`、`/etc` 这些符号链接。
    // `/var` 只给元数据：`/usr/bin/git` 要能发现 `/var/select/developer_dir` 不存在，
    // 再读到 `/var/db/xcode_select_link`。不放行 `/var/folders` 的内容。
    // `/dev/null` 需要读写，git 会打开它。
    format!(
        r#"(version 1)
(deny default)
(allow process*)
(allow signal)
(allow sysctl-read)
(allow file-read* (literal "/"))
(allow file-read-metadata
    (subpath "/var")
    (subpath "/private/var")
    (subpath "/etc")
    (subpath "/tmp"))
(allow file-read*
    (subpath "/usr")
    (subpath "/bin")
    (subpath "/sbin")
    (subpath "/System")
    (subpath "/Library")
    (subpath "/opt")
    (subpath "/dev")
    (subpath "/private/etc")
    (subpath "/etc")
    (subpath "/.vol")
    (subpath "/private/var/select")
    (subpath "/var/select")
    (literal "/var/db/xcode_select_link")
    (literal "/private/var/db/xcode_select_link"){shared_ro})
(allow file-read* file-write*
    (subpath "{home_text}")
    (subpath "{data_text}"){extra}{shared_rw}
    (subpath "/private/tmp")
    (subpath "/tmp")
    (literal "/dev/null"))
(allow file-ioctl)
(allow network*)
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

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
    fn probe_sandbox_requires_zero_exit() {
        // 探测只认退出码 0：跑不通的程序必须判为不可用，不能当成"装了就能用"。
        assert!(probe_sandbox(&["/bin/sh", "-c", "exit 0"]).is_ok());
        assert!(probe_sandbox(&["/bin/sh", "-c", "exit 1"]).is_err());
        assert!(probe_sandbox(&["/nonexistent/probe-binary"]).is_err());
    }

    /// 探测失败要带回原因（退出码 / 启动错误），否则报错又退回一句笼统的话。
    #[test]
    fn probe_sandbox_reports_why_it_failed() {
        let detail = probe_sandbox(&["/bin/sh", "-c", "exit 3"]).expect_err("退出码 3 必须判失败");
        assert!(detail.contains("退出码 3"), "要带上实际退出码: {detail}");

        let detail =
            probe_sandbox(&["/nonexistent/probe-binary"]).expect_err("启动不了必须判失败");
        assert!(
            detail.contains("probe-binary"),
            "要指出启动失败的程序: {detail}"
        );
    }

    /// 探测失败不能永久缓存：第一次失败后，第二次调用必须重新探测。
    #[test]
    fn sandbox_probe_retries_after_failure() {
        let probe = SandboxProbe::new();
        let calls = AtomicUsize::new(0);

        assert!(probe
            .check_with_backoff(Duration::ZERO, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(SandboxBlock::UnsupportedPlatform)
            })
            .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        assert!(
            probe
                .check_with_backoff(Duration::ZERO, || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
                .is_ok(),
            "第二次调用必须重新探测，不能沿用第一次的失败结论"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // 成功之后才缓存：后续调用不再跑探测。
        assert!(probe
            .check_with_backoff(Duration::ZERO, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(SandboxBlock::UnsupportedPlatform)
            })
            .is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "成功结论要缓存");
    }

    /// 失败退避窗口内不重复跑探测命令，而且复用**同一个原因**。
    #[test]
    fn sandbox_probe_backoff_suppresses_retry() {
        let probe = SandboxProbe::new();
        let calls = AtomicUsize::new(0);
        let backoff = Duration::from_secs(60);

        let first = probe
            .check_with_backoff(backoff, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(SandboxBlock::ProbeFailed {
                    program: "bwrap",
                    detail: "退出码 1: 权限不足".into(),
                })
            })
            .expect_err("第一次必须判失败");
        let cached = probe
            .check_with_backoff(backoff, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .expect_err("退避窗口内沿用上次结论");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "退避窗口内不重试");
        assert_eq!(cached, first, "退避窗口内复用同一个失败原因");
    }

    /// 并发首次调用单飞：只探测一次，各线程结论一致。
    #[test]
    fn sandbox_probe_is_single_flight() {
        let probe = SandboxProbe::new();
        let calls = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    assert!(probe
                        .check(|| {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .is_ok());
                });
            }
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1, "并发首次调用只探测一次");
    }

    /// 四种不可用原因的文案：各说各的，且带上可以直接复制的修复命令。
    #[test]
    fn sandbox_block_messages_name_the_cause_and_the_fix() {
        let missing = SandboxBlock::NotInstalled { program: "bwrap" }.message();
        assert!(missing.contains("bubblewrap"), "{missing}");
        assert!(missing.contains("apt-get install -y bubblewrap"), "{missing}");
        assert!(missing.contains("dnf install -y bubblewrap"), "{missing}");
        assert!(missing.contains("30 秒"), "要说明多久自动生效: {missing}");
        assert!(
            !missing.contains("当前平台没有可用的目录沙箱"),
            "不能再退回笼统说法: {missing}"
        );

        let blocked = SandboxBlock::ProbeFailed {
            program: "bwrap",
            detail: "退出码 1: bwrap: setting up uid map: Permission denied".into(),
        }
        .message();
        assert!(
            blocked.contains("kernel.apparmor_restrict_unprivileged_userns=0"),
            "{blocked}"
        );
        assert!(
            blocked.contains("退出码 1"),
            "要带上探测的实际错误: {blocked}"
        );
        assert!(blocked.contains("root"), "要说明 root 不受限制: {blocked}");

        let macos = SandboxBlock::NotInstalled {
            program: "sandbox-exec",
        }
        .message();
        assert!(macos.contains("sandbox-exec"), "{macos}");
        assert!(
            !macos.contains("apt-get"),
            "macOS 不该给 Linux 的安装命令: {macos}"
        );

        let windows = SandboxBlock::UnsupportedPlatform.message();
        assert!(windows.contains("Windows"), "{windows}");
        assert!(windows.contains("headless"), "要给出可用档位: {windows}");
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

    /// 共享技能根的权限跟着**判定结果**走：admin（`true`）可写、其他用户只读。
    ///
    /// 判定本身在调用方做（`skill_overlays_writable_for`），这里只锁「结果怎么落到
    /// 路径表」——两边必须同源，否则会出现「容器可写、local 只读」的不一致。
    #[test]
    fn shared_skill_roots_follow_the_admin_verdict() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let workspace = data.join("workspaces");
        for dir in [&home, &data, &workspace] {
            std::fs::create_dir_all(dir).expect("dir");
        }
        // 隔离的 app data 下系统技能根一定解析得出来（`system_skills_dir` 会建出来）。
        let roots: Vec<PathBuf> = shared_skill_root_paths()
            .into_iter()
            .map(|(_, root)| root)
            .collect();
        assert!(!roots.is_empty(), "必须解析出系统技能根，否则用例没意义");

        for (writable, expect_read_only) in [(true, false), (false, true)] {
            let env = LocalEnv::for_user(&home, &data, &workspace, writable);
            for root in &roots {
                assert_eq!(
                    env.path_map().is_read_only(root),
                    expect_read_only,
                    "共享技能根 {} 在 writable={writable} 时 read_only 应为 {expect_read_only}",
                    root.display()
                );
                // 子路径跟根同一档：真正写入落在根下面。
                assert_eq!(
                    env.path_map().is_read_only(&root.join("some-skill")),
                    expect_read_only
                );
                // 权限变了也必须仍然解析得出去（软链目标要跟得出来）。
                assert_eq!(
                    env.path_map().to_host(root).expect("shared root mapped"),
                    *root
                );
            }
        }
    }

    /// macOS 沙箱 profile：admin 时共享技能根进**可写**段，其他用户进只读段。
    ///
    /// 两个 profile 都必须放行这棵树（否则技能脚本连读都读不到），区别只在位置：
    /// 可写段是 `(allow file-read* file-write* ...)`，只读段在它之前。
    #[test]
    fn macos_profile_puts_shared_roots_in_the_writable_section_for_admin() {
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let shared = tmp.path().join("app-data/skills");
        std::fs::create_dir_all(&shared).expect("shared");
        let roots = vec![shared.clone()];
        let line = format!("(subpath \"{}\")", shared.display());

        let writable = macos_profile_with_roots(&home, &data, tmp.path(), &roots, true);
        let read_only = macos_profile_with_roots(&home, &data, tmp.path(), &roots, false);

        assert_eq!(writable.matches(&line).count(), 1, "{writable}");
        assert_eq!(read_only.matches(&line).count(), 1, "{read_only}");

        let rw_marker = "(allow file-read* file-write*";
        let rw_block = writable.find(rw_marker).expect("writable block");
        assert!(
            writable.find(&line).expect("shared line") > rw_block,
            "admin：共享技能根必须在可写段里\n{writable}"
        );
        let rw_block = read_only.find(rw_marker).expect("writable block");
        assert!(
            read_only.find(&line).expect("shared line") < rw_block,
            "非 admin：共享技能根必须在只读段里\n{read_only}"
        );
    }

    /// Linux 沙箱与 macOS 用同一个判定：admin `--bind`，其他用户 `--ro-bind`。
    ///
    /// 在 home / data 里的根不重复绑定（整棵树已经绑过）。
    #[test]
    fn linux_sandbox_binds_shared_roots_with_the_same_verdict() {
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let shared = tmp.path().join("app-data/skills");
        let inside_home = home.join(".pointer").join("skills").join("user");
        let roots = vec![shared.clone(), inside_home];
        let host = shared.display().to_string();

        let mut writable = Vec::new();
        push_shared_skill_binds(&mut writable, &roots, &home, &data, true);
        assert_eq!(writable, vec!["--bind".to_string(), host.clone(), host.clone()]);

        let mut read_only = Vec::new();
        push_shared_skill_binds(&mut read_only, &roots, &home, &data, false);
        assert_eq!(read_only, vec!["--ro-bind".to_string(), host.clone(), host]);
    }
}
