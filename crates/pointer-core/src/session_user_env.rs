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
    fallback: crate::env::session_snapshot::current_user_id,
}

/// 当前调用所属的会话身份（唯一入口）。
///
/// 顺序：工具上下文（`ToolContext` 显式声明）→ 同步紧作用域的线程槽 → 回合快照。
/// 返回 `None` 表示**确实没有身份**，调用方必须显式处理（报错或明确的空值语义），
/// 不要 `unwrap_or_default()` 静默落到匿名桶。
pub fn current_identity() -> Option<String> {
    crate::tools::context::current_tool_context()
        .map(|ctx| ctx.session_user_id().trim().to_string())
        .filter(|uid| !uid.is_empty())
        .or_else(current_session_user_id)
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::session_snapshot::{self, SessionSnapshot};

    fn session(dir: &std::path::Path, scope: &str) -> crate::env::SessionEnv {
        crate::env::SessionEnv::open_roots(scope, dir, dir, dir).expect("session")
    }

    /// 另一个回合留在同一线程上的用户槽，不能顶掉本回合的快照。
    #[tokio::test]
    async fn stale_thread_slot_does_not_override_turn_user() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _stale = SessionUserIdGuard::enter("intruder".to_string());

        let snapshot = SessionSnapshot::new("conv-1", "alice", session(dir.path(), "alice"), dir.path());
        session_snapshot::run_scoped(snapshot, async {
            assert_eq!(
                current_session_user_id().as_deref(),
                Some("alice"),
                "读到的是 {:?}",
                current_session_user_id()
            );
            assert_eq!(current_identity().as_deref(), Some("alice"));
        })
        .await;
    }

    /// 没有回合快照时（设置页扫描 / spawn_blocking），线程槽仍是唯一来源。
    #[test]
    fn thread_slot_still_answers_without_a_turn() {
        let guard = SessionUserIdGuard::enter("bob".to_string());
        assert_eq!(current_session_user_id().as_deref(), Some("bob"));
        drop(guard);
        assert!(current_session_user_id().is_none());
    }

    /// ToolContext 里的用户为空串时，不能把后面的回合快照短路掉。
    #[tokio::test]
    async fn empty_tool_context_user_falls_back_to_snapshot() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session = session(dir.path(), "alice");
        let snapshot = SessionSnapshot::new("conv-1", "alice", session.clone(), dir.path());
        session_snapshot::run_scoped(snapshot, async {
            let ctx = crate::tools::context::ToolContext::new(
                "conv-1",
                "",
                session,
                dir.path(),
            );
            let _guard = crate::tools::context::ToolContextGuard::enter(ctx);
            assert_eq!(current_identity().as_deref(), Some("alice"));
        })
        .await;
    }
}
