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

use std::sync::{Mutex, MutexGuard};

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

