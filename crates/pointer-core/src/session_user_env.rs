//! `SESSION_USER_ID`：同步紧作用域的线程槽 + 回合快照回落。
//!
//! 线程槽只由工具分发点 / `spawn_blocking` 闭包在**同步**作用域里重放；
//! 回合级身份由 `env::session_snapshot`（task-local）承载，跨 `await` 也成立。

use crate::scoped_env_slot::scoped_env_slot;

scoped_env_slot! {
    slot: SESSION_USER_ID,
    guard: SessionUserIdGuard,
    current: current_session_user_id,
    apply: apply_session_user_id,
    apply_to_command: apply_session_user_id_to_command,
    env_key: "SESSION_USER_ID",
    fallback: || crate::env::session_snapshot::current_user_id(),
}

/// 当前调用所属的会话身份（唯一入口）。
///
/// 顺序：工具上下文（`ToolContext` 显式声明）→ 同步紧作用域的线程槽 → 回合快照。
/// 返回 `None` 表示**确实没有身份**，调用方必须显式处理（报错或明确的空值语义），
/// 不要 `unwrap_or_default()` 静默落到匿名桶。
pub fn current_identity() -> Option<String> {
    crate::tools::context::current_tool_context()
        .map(|ctx| ctx.session_user_id().to_string())
        .or_else(current_session_user_id)
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
}
