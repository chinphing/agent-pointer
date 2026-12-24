//! Test-only helpers shared across modules.
//!
//! The lib test binary runs every `#[cfg(test)]` module in **one process on many
//! threads**, so a test that mutates process-global state (env vars, the app data
//! dir, global settings) races every other test that reads the same global.
//! A lock scoped to a single `mod tests` cannot stop a *different* module from
//! clobbering the same variable — the locks below are deliberately shared.
//!
//! Roots (home, app data) are injected instead of mutated wherever a test needs
//! isolation — see `storage::TestPointerHome` / `set_test_app_data_dir`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// RAII 隔离：给用例一个**全新**的 app data 目录，`Drop` 时撤销覆盖。
///
/// `TEST_APP_DATA_DIR` 是进程级全局，`cargo test` 的 lib 用例又在**同一进程的多个
/// 线程**里跑。隔离分两层：
/// 1. `storage::data_dir()` 的测试侧兜底（`test_app_data_dir_fallback`）——没有用例
///    覆盖时也只会落到本进程的临时目录，**绝不**碰开发者真实 app data；
/// 2. 这个 guard —— 需要干净起点的用例（用户设置、会话库、任务板）拿独占的临时目录，
///    期间进程级锁保证别的用例排队，不会读到彼此写下的文件。
///
/// 真实目录为什么危险：桌面 App 正开着同一个 `conversations.db`，并发打开会让
/// `sqlite3_auto_extension` 里的 cjk 扩展取不到 fts5 指针
/// （`cannot get fts5_api pointer`），测试还会往真实设置里写。
///
/// **必须**在 `Drop` 里 clear：只设不恢复会把「已删除的临时路径」留给后续用例
/// （曾出现 `webhook_attachment` 单独跑通过、全量跑失败）。
pub(crate) struct AppDataDirGuard {
    dir: PathBuf,
    _tmp: tempfile::TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl AppDataDirGuard {
    /// 隔离后的 app data 根（`user-settings/`、`conversations.db` 都落在下面）。
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for AppDataDirGuard {
    fn drop(&mut self) {
        // 先撤销覆盖，再删目录、放锁（字段按声明顺序析构，`_lock` 最后放）。
        crate::storage::clear_test_app_data_dir();
    }
}

/// 拿一个全新的 app data 目录，返回的 guard 活到用例结束。
///
/// 加锁顺序：先取别的测试锁（env / PATH / 全局设置），再取这个 —— `dotenv::tests`
/// 就是 `env_test_guard()` 在前。反过来会和它们形成 ABBA 死锁。
pub(crate) fn isolate_app_data_dir() -> AppDataDirGuard {
    let lock = crate::storage::test_app_data_dir_lock();
    let dir = tempfile::tempdir().expect("temp data dir");
    crate::storage::set_test_app_data_dir(dir.path().to_path_buf());
    crate::user_ctx::clear_cache_for_tests();
    AppDataDirGuard {
        dir: dir.path().to_path_buf(),
        _tmp: dir,
        _lock: lock,
    }
}

/// 每次调用都不同的测试用户 id。
///
/// 沙箱容器按用户命名（`pointer-sbx-u-{user_key}`），用例之间共用固定 id 时会通过
/// **真实 docker** 互相污染：一个用例建出的容器会让另一个用例「容器不存在」的断言
/// 失败，清理时还会删掉别人正在用的容器（并行跑尤其明显），也会撞上开发机上残留的
/// 旧容器。唯一 id 让每个用例独占一个容器名。
pub(crate) fn unique_test_user_id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

/// Serializes tests that mutate **or read** `PATH`.
///
/// `PATH` decides whether `Command::new("git")` / `defaults` / `sh` resolve, so
/// a test that swaps it must not overlap with any test that spawns a process.
pub(crate) fn path_env_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 绑定一个**有归属**的会话环境，把 `root` 当作该用户的 home。
///
/// 阶段 2 之后「拿不到身份」一律 fail-closed：媒体路径要 `require_session()` +
/// `session_env_path` 才认，插件目录要 `current_env().home_root()`，用户设置要
/// `current_identity()`。所以凡是测试里要读写的文件，都必须先声明「它属于哪个
/// 用户树」——`root` 就是这个用户树。
///
/// 返回的两个 guard 是**线程局部**的，`Drop` 即恢复，不会污染并行跑的其它测试。
pub(crate) fn bind_user_home(
    uid: &str,
    root: &std::path::Path,
) -> (
    crate::env::EnvironmentGuard,
    crate::session_user_env::SessionUserIdGuard,
) {
    let scope = crate::env::SessionScope::id_for(uid, "").expect("scope id");
    // data 与 home 分开：`SessionEnv` 拒绝空的 data 根，也拒绝整机恒等映射。
    let data = root.join(".pointer-test-data");
    let session = crate::env::SessionEnv::open_roots(&scope, root, &data, root)
        .expect("test session environment");
    let env = crate::env::EnvironmentGuard::enter(session);
    let user = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
    (env, user)
}

/// Serializes tests that touch the process-global remembered model context
/// windows (`context_compression::clear_remembered_model_windows_for_test`).
///
/// The map is keyed by provider+model, but a `clear()` from a concurrent test
/// wipes entries another test just inserted, which silently falls back to the
/// configured budget.
pub(crate) fn remembered_model_window_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Serializes SQLite connection opens against the **same** database file.
///
/// `sqlite3_auto_extension` 注册的 `cjk_bigram` 扩展在 `sqlite3_open` 内部就要
/// `SELECT fts5(?1)` 读 schema。另一条连接同时在跑 `init_schema`（写锁）时，这次
/// prepare 会拿到 SQLITE_BUSY → fts5 指针为空 → 打开失败：
/// `automatic extension loading failed: cannot get fts5_api pointer`。
/// 生产里会话库只开一次（`GLOBAL`），只有测试进程会并发打开同一个库。
pub(crate) fn sqlite_open_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 测试用「guest 路径 → 宿主目录」环境：`/home/pointer` 挂到 `host_home`。
///
/// 与真实沙箱一样，文件读写都按 `PathMap` 翻译；把 guest 路径直接交给宿主
/// `LocalEnv` 会读不到（宿主上不存在 `/home/pointer`）。用来验证调用方拿的是
/// 会话环境，而不是进程级宿主直通环境。
pub(crate) struct GuestMappedEnv {
    map: crate::env::PathMap,
    host_home: PathBuf,
}

impl GuestMappedEnv {
    pub(crate) fn new(host_home: &Path) -> Self {
        let host_home = host_home
            .canonicalize()
            .unwrap_or_else(|_| host_home.to_path_buf());
        let map = crate::env::PathMap::new(vec![crate::env::Mount::new(
            &host_home,
            "/home/pointer",
            false,
        )]);
        Self { map, host_home }
    }

    pub(crate) fn workspace_guest(&self) -> &Path {
        Path::new("/home/pointer/.pointer/workspaces/demo")
    }

    /// 把这份环境包成会话环境，供 `EnvironmentGuard::enter` 绑定到线程。
    pub(crate) fn into_session(
        self,
        user_id: &str,
        conversation_id: &str,
    ) -> crate::env::SessionEnv {
        let home_host = self.host_home.clone();
        let scope = crate::env::SessionScope {
            id: crate::env::SessionScope::id_for(user_id, conversation_id)
                .expect("session scope id"),
            data_host: home_host.join(".pointer"),
            home_host,
        };
        let inner: std::sync::Arc<dyn crate::env::Environment> = std::sync::Arc::new(self);
        crate::env::SessionEnv::try_new(inner, scope).expect("guest session env")
    }
}

impl crate::env::Environment for GuestMappedEnv {
    fn kind(&self) -> crate::env::EnvKind {
        crate::env::EnvKind::Headless
    }
    fn workspace_root(&self) -> &Path {
        self.workspace_guest()
    }
    fn skills_root(&self) -> &Path {
        Path::new("/home/pointer/.pointer/skills")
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
        &self.map
    }
    fn exec(
        &self,
        _argv: &[String],
        _opts: crate::env::ExecOptions,
    ) -> anyhow::Result<crate::env::ExecOutput> {
        anyhow::bail!("guest env: exec not used")
    }
    fn spawn(
        &self,
        _argv: &[String],
        _opts: crate::env::SpawnOptions,
    ) -> anyhow::Result<Box<dyn crate::env::ChildHandle>> {
        anyhow::bail!("guest env: spawn not used")
    }
    fn read_file(&self, path: &Path) -> anyhow::Result<Vec<u8>> {
        Ok(std::fs::read(self.map.to_host(path)?)?)
    }
    fn write_file(&self, path: &Path, data: &[u8]) -> anyhow::Result<()> {
        let host = self.map.to_host(path)?;
        if let Some(parent) = host.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(host, data)?;
        Ok(())
    }
    fn create_new(&self, path: &Path, data: &[u8]) -> anyhow::Result<()> {
        let host = self.map.to_host(path)?;
        if let Some(parent) = host.parent() {
            std::fs::create_dir_all(parent)?;
        }
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(host)?;
        file.write_all(data)?;
        Ok(())
    }
    fn list_dir(&self, path: &Path) -> anyhow::Result<Vec<crate::env::DirEntry>> {
        let dir = self.map.to_host(path)?;
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let host = entry.path();
            let file_type = entry.file_type()?;
            entries.push(crate::env::DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: self.map.to_agent(&host)?,
                is_dir: file_type.is_dir(),
                is_symlink: file_type.is_symlink(),
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }
    fn metadata(&self, path: &Path) -> anyhow::Result<crate::env::FileMetadata> {
        let meta = std::fs::metadata(self.map.to_host(path)?)?;
        Ok(crate::env::FileMetadata {
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
            is_symlink: meta.file_type().is_symlink(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
    fn canonicalize(&self, path: &Path) -> anyhow::Result<PathBuf> {
        Ok(path.to_path_buf())
    }
    fn create_dir_all(&self, path: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(self.map.to_host(path)?)?;
        Ok(())
    }
    fn read_to_string(&self, path: &Path) -> anyhow::Result<String> {
        Ok(String::from_utf8(self.read_file(path)?)?)
    }
    fn open_reader(&self, path: &Path) -> anyhow::Result<Box<dyn std::io::Read + Send>> {
        Ok(Box::new(std::io::Cursor::new(self.read_file(path)?)))
    }
    fn walk(
        &self,
        _root: &Path,
        _opts: crate::env::WalkOptions,
    ) -> anyhow::Result<Vec<crate::env::WalkEntry>> {
        anyhow::bail!("guest env: walk not used")
    }
    fn remove_file(&self, path: &Path) -> anyhow::Result<()> {
        std::fs::remove_file(self.map.to_host(path)?)?;
        Ok(())
    }
    fn remove_dir_all(&self, path: &Path) -> anyhow::Result<()> {
        std::fs::remove_dir_all(self.map.to_host(path)?)?;
        Ok(())
    }
    fn set_executable(&self, _path: &Path) -> anyhow::Result<()> {
        Ok(())
    }
}

