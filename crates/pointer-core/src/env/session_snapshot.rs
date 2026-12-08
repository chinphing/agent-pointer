//! 回合级会话快照（tokio task-local）。
//!
//! 一个「回合」是跨数百个 `await` 的长 future。此前身份与环境靠三个 thread-local
//! 单槽 + RAII guard 在**整回合**持有：tokio 把 future 挪到别的 worker 线程后，
//! guard 与读取点就分离了 —— 单槽被并发回合覆盖，`Drop` 又把 `previous` 写回
//! **错误的线程**，于是线程上留下别人的身份（现场表现：`user=local` ×615、
//! `sandbox path has no session environment` ×80）。
//!
//! 现在的分层：
//!
//! - **回合级**：本模块的不可变快照，挂在**自己的 task** 上。task-local 跟着 task
//!   走，跨 `await`、跨线程都成立；回合结束由 `scope` 出栈，不存在「在别的线程
//!   `Drop`」的问题。
//! - **同步紧作用域**（工具调用、`spawn_blocking` 闭包）：仍然重放 thread-local
//!   （`tools::context::ToolContextGuard` / `dispatch/terminal.rs`），因为那段代码
//!   是同步的、作用域是紧的，thread-local 语义正好。
//!
//! 读取顺序统一为「线程紧作用域 > 回合快照」：紧作用域里的绑定比回合快照更具体。
//!
//! 快照本身**不可变**：`install` 只在回合解析完身份与环境后调用一次；重复安装
//! 返回 `false`（例如重试回合会拿到新的 `scope`，不会污染上一份）。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use super::{Environment, SessionEnv};

/// 一个回合所需的全部会话资源。
///
/// 路径一律是**执行侧**的形态：沙箱档位是容器里的 `~/.pointer/workspaces…`，
/// local 档位是宿主路径。调用方不要再自己按部署档位猜。
#[derive(Clone)]
pub struct SessionSnapshot {
    conversation_id: String,
    session_user_id: String,
    session: SessionEnv,
    workspace_root: PathBuf,
}

impl std::fmt::Debug for SessionSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionSnapshot")
            .field("conversation_id", &self.conversation_id)
            .field("session_user_id", &self.session_user_id)
            .field("scope", &self.session.scope().id)
            .field("kind", &self.session.kind())
            .field("workspace_root", &self.workspace_root)
            .finish()
    }
}

impl SessionSnapshot {
    pub fn new(
        conversation_id: impl Into<String>,
        session_user_id: impl Into<String>,
        session: SessionEnv,
        workspace_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            session_user_id: session_user_id.into(),
            session,
            workspace_root: workspace_root.into(),
        }
    }

    /// 用会话环境自带的工作区根构造（回合解析后最常见的形态）。
    pub fn from_session(
        conversation_id: impl Into<String>,
        session_user_id: impl Into<String>,
        session: SessionEnv,
    ) -> Self {
        let workspace_root = session.workspace_root().to_path_buf();
        Self::new(conversation_id, session_user_id, session, workspace_root)
    }

    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn session_user_id(&self) -> &str {
        &self.session_user_id
    }

    pub fn session(&self) -> &SessionEnv {
        &self.session
    }

    pub fn env(&self) -> Arc<dyn Environment> {
        self.session.environment()
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }
}

tokio::task_local! {
    /// 每回合一个空槽；`install` 之后固定。`OnceLock` 让「安装一次」成为类型契约。
    static TURN_SNAPSHOT: Arc<OnceLock<Arc<SessionSnapshot>>>;
}

/// 在「一个回合」的作用域里运行 `future`。
///
/// 回合入口（`chat_service::session_inner::run_chat_inner`）必须用它包住整段
/// 回合逻辑；回合内部解析出身份与环境后调用 [`install`]。
pub async fn run_turn<F, T>(future: F) -> T
where
    F: Future<Output = T>,
{
    TURN_SNAPSHOT.scope(Arc::new(OnceLock::new()), future).await
}

/// 直接带着快照运行 `future`（测试与后台任务用；等价于 `run_turn` + `install`）。
pub async fn run_scoped<F, T>(snapshot: SessionSnapshot, future: F) -> T
where
    F: Future<Output = T>,
{
    let cell = Arc::new(OnceLock::new());
    let _ = cell.set(Arc::new(snapshot));
    TURN_SNAPSHOT.scope(cell, future).await
}

/// 安装本回合的快照。返回 `false` 表示当前 task 不在回合作用域里，或已经安装过。
///
/// 不在作用域里时**不做任何降级**：调用方要么在 `run_turn` 里，要么保持无快照
/// （读取侧会显式 fail-closed，而不是借用线程上的残留）。
pub fn install(snapshot: SessionSnapshot) -> bool {
    TURN_SNAPSHOT
        .try_with(|cell| cell.set(Arc::new(snapshot)).is_ok())
        .unwrap_or(false)
}

/// 当前回合的快照；不在回合作用域里或尚未安装时返回 `None`。
pub fn current() -> Option<Arc<SessionSnapshot>> {
    TURN_SNAPSHOT
        .try_with(|cell| cell.get().cloned())
        .ok()
        .flatten()
}

/// 当前回合的标记：快照对象的地址，回合内稳定、跨回合不同。
///
/// 用来判定「线程槽里的值是不是本回合写的」。没有快照（设置页扫描、
/// `spawn_blocking` 闭包）时返回 `0`，此时线程槽就是该作用域唯一的来源。
pub fn token() -> usize {
    current().map(|snapshot| Arc::as_ptr(&snapshot) as usize).unwrap_or(0)
}

/// 当前回合的会话身份（uid）。
pub fn current_user_id() -> Option<String> {
    current().map(|snapshot| snapshot.session_user_id().to_string())
}

/// 当前回合的工作区根（执行侧形态）。
pub fn current_workspace_root() -> Option<PathBuf> {
    current().map(|snapshot| snapshot.workspace_root().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::SessionScope;

    fn snapshot(uid: &str, root: &Path) -> SessionSnapshot {
        let scope = SessionScope::id_for(uid, "").expect("scope");
        let session = SessionEnv::open_roots(&scope, root, root, root).expect("session env");
        SessionSnapshot::from_session("conv-1", uid, session)
    }

    #[tokio::test]
    async fn snapshot_follows_the_task_across_yields() {
        let dir = tempfile::tempdir().unwrap();
        let seen = run_scoped(snapshot("alice", dir.path()), async {
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
            current_user_id()
        })
        .await;
        assert_eq!(seen.as_deref(), Some("alice"));
    }

    #[tokio::test]
    async fn snapshot_is_absent_outside_the_scope() {
        assert!(current().is_none());
        let dir = tempfile::tempdir().unwrap();
        run_scoped(snapshot("alice", dir.path()), async {}).await;
        assert!(current().is_none(), "回合结束后不应留下快照");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_turns_keep_their_own_snapshot() {
        let a_dir = tempfile::tempdir().unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let a = tokio::spawn(run_scoped(snapshot("alice", a_dir.path()), async {
            for _ in 0..32 {
                tokio::task::yield_now().await;
            }
            current_user_id()
        }));
        let b = tokio::spawn(run_scoped(snapshot("bob", b_dir.path()), async {
            for _ in 0..32 {
                tokio::task::yield_now().await;
            }
            current_user_id()
        }));
        assert_eq!(a.await.unwrap().as_deref(), Some("alice"));
        assert_eq!(b.await.unwrap().as_deref(), Some("bob"));
    }
}
