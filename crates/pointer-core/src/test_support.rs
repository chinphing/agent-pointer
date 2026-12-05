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

