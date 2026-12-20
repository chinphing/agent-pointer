//! 会话级执行上下文（`SessionCtx`）：一次执行只有一个环境，且**显式持有**。
//!
//! 设计来源：`docs/zh-CN/design/session-environment-context.md` §4.2 / §4.3。
//!
//! 与 [`crate::env::current_env`] 的区别：那个是「查」，这里是「传」。工具分发点
//! （[`crate::tools::ToolRegistry::invoke`]）构造一次，随调用传给工具实现；工具
//! 子树内不再向线程局部或回合快照要环境。拿不到上下文就报错，不按部署档位回落。
//!
//! 本模块同时承载**唯一的构造点** [`ctx_for_entry`]：只服务 `MEDIA:` 交付链这类
//! 没有 ctx 参数的入口。工具执行路径必须用分发点给出的 `&SessionCtx`，不得调用它。
//! 阶段 3F-2 删除隐式绑定时一并删除。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;

use crate::env::{Capabilities, Environment, EnvKind, ReadScope, WriteScope};
use crate::user_ctx::UserCtx;

/// 会话级上下文：每回合 / 每请求构造。
///
/// 只承载「这一次执行属于谁、用哪个环境、工作区在哪」。文件与命令一律经
/// [`Self::io`] 走 [`Environment`]，不存在 `Ctx::Host` 分支——宿主只是环境的一种实现。
///
/// 嵌套委托：用户身份与环境来自 [`UserCtx`]，会话只加 `conversation_id` / 工作区。
/// **不重复持 `user_id`**——从 `user` 取（设计稿 4.2）。
#[derive(Clone)]
pub struct SessionCtx {
    user: Arc<UserCtx>,
    conversation_id: String,
    workspace: PathBuf,
}

impl std::fmt::Debug for SessionCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCtx")
            .field("user_id", &self.user.user_id())
            .field("conversation_id", &self.conversation_id)
            .field("env_kind", &self.user.kind())
            .field("workspace", &self.workspace)
            .finish()
    }
}

impl SessionCtx {
    /// 用显式给出的环境构造。
    ///
    /// 环境由调用方（工具分发点 / 过渡期解析）确定，这里只搬进 [`UserCtx`]：**不**去
    /// 按用户缓存里另找一个环境，否则调用方给的环境和实际用的可能不是同一个。
    pub fn new(
        env: Arc<dyn Environment>,
        user_id: impl Into<String>,
        conversation_id: impl Into<String>,
        workspace: impl Into<PathBuf>,
    ) -> Self {
        Self {
            user: Arc::new(UserCtx::new(env, user_id)),
            conversation_id: conversation_id.into(),
            workspace: workspace.into(),
        }
    }

    /// 用已建好的用户上下文构造（登录预热 / 按用户缓存命中时用）。
    pub fn from_user(
        user: Arc<UserCtx>,
        conversation_id: impl Into<String>,
        workspace: impl Into<PathBuf>,
    ) -> Self {
        Self {
            user,
            conversation_id: conversation_id.into(),
            workspace: workspace.into(),
        }
    }

    /// 用户级上下文（用户技能 / 用户插件 / 用户 MCP 这类资源用它）。
    pub fn user(&self) -> &UserCtx {
        self.user.as_ref()
    }

    /// 需要跨 `await` 持有用户上下文时用。
    pub fn user_arc(&self) -> Arc<UserCtx> {
        self.user.clone()
    }

    /// 文件与命令操作的唯一入口。
    pub fn io(&self) -> &dyn Environment {
        self.user.io()
    }

    /// 需要持有环境句柄（跨 `await` / 放进 `spawn_blocking`）时用。
    pub fn io_arc(&self) -> Arc<dyn Environment> {
        self.user.io_arc()
    }

    pub fn user_id(&self) -> &str {
        self.user.user_id()
    }

    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn home_root(&self) -> &Path {
        self.user.home_root()
    }

    pub fn data_root(&self) -> &Path {
        self.user.data_root()
    }

    pub fn kind(&self) -> EnvKind {
        self.user.kind()
    }

    pub fn capabilities(&self) -> Capabilities {
        self.user.capabilities()
    }

    pub fn read_scope(&self) -> ReadScope {
        self.user.read_scope()
    }

    pub fn write_scope(&self) -> WriteScope {
        self.user.write_scope()
    }
}

// ---------------------------------------------------------------------------
// 构造点（3F-1）：`tools/` 之外的入口没有显式 ctx 可传。
//
// 归属链是**显式**的（工具上下文 → 回合快照 → 与线程身份一致的线程绑定 → 该会话
// 的环境缓存），不是按部署档位兜底；拿不到就报错，**不再有「宿主兜底」这一档**。
//
// 只服务 `MEDIA:` 交付链（`media/media_marker.rs`）这类没有 ctx 参数的入口；
// 工具执行路径必须用分发点给出的 `&SessionCtx`。3F-2 删除本函数。
// ---------------------------------------------------------------------------

/// 为一条路径构造会话上下文；拿不到就报错。
pub fn ctx_for_entry(path: &Path) -> Result<SessionCtx> {
    let tool_ctx = crate::tools::context::current_tool_context();
    let snapshot = crate::env::session_snapshot::current();
    let session_user_id = tool_ctx
        .as_ref()
        .map(|ctx| ctx.session_user_id().to_string())
        .or_else(|| snapshot.as_ref().map(|s| s.session_user_id().to_string()))
        .or_else(crate::session_user_env::current_session_user_id)
        .unwrap_or_default();
    let conversation_id = tool_ctx
        .as_ref()
        .map(|ctx| ctx.conversation_id().to_string())
        .or_else(|| snapshot.as_ref().map(|s| s.conversation_id().to_string()))
        .unwrap_or_default();
    // 有工具上下文 / 回合快照时，环境由它们直接给出，不需要再核对线程绑定。
    if let Some(session) = tool_ctx
        .as_ref()
        .map(|ctx| ctx.session())
        .or_else(|| snapshot.as_ref().map(|s| s.session().clone()))
    {
        if crate::env::session_env::session_env_matches_user(&session, &session_user_id) {
            let workspace = snapshot
                .as_ref()
                .map(|s| s.workspace_root().to_path_buf())
                .unwrap_or_else(|| session.workspace_root().to_path_buf());
            return Ok(SessionCtx::new(
                session.environment(),
                session_user_id,
                conversation_id,
                workspace,
            ));
        }
        log::info!(
            "session ctx: bound session scope={} does not match user={session_user_id}, ignoring it",
            session.scope().id
        );
    }
    // 阻塞边界（`spawn_blocking`）只重放了线程局部：只有拿到身份时才认它。
    let thread_identified = !session_user_id.trim().is_empty();
    if thread_identified {
        if let Some(session) = crate::env::current_session() {
            if crate::env::session_env::env_matches_session_user(
                session.environment().as_ref(),
                &session_user_id,
            ) {
                return Ok(SessionCtx::new(
                    session.environment(),
                    session_user_id,
                    conversation_id,
                    session.workspace_root(),
                ));
            }
            log::info!(
                "session ctx: thread-local env does not match user={session_user_id}, ignoring it"
            );
        }
    }
    if let Some(session) = crate::env::session_env::bound_session(&conversation_id) {
        if crate::env::session_env::env_matches_session_user(
            session.environment().as_ref(),
            &session_user_id,
        ) {
            log::info!(
                "session ctx: using session environment conversation={conversation_id} path={}",
                path.display()
            );
            return Ok(SessionCtx::new(
                session.environment(),
                session_user_id,
                conversation_id,
                session.workspace_root(),
            ));
        }
    }
    if crate::workspace_resolve::looks_like_sandbox_guest_path(&path.to_string_lossy()) {
        log::warn!(
            "session ctx: sandbox path has no session environment conversation={conversation_id} path={}",
            path.display()
        );
        anyhow::bail!("工作区在沙箱内（{}），但当前没有会话环境", path.display())
    }
    log::warn!(
        "session ctx: host path has no session environment user={session_user_id} conversation={conversation_id} path={}",
        path.display()
    );
    anyhow::bail!("文件工具缺少当前用户的执行环境")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::SessionEnv;

    #[test]
    fn ctx_exposes_environment_and_identity() {
        let dir = tempfile::tempdir().unwrap();
        let session =
            SessionEnv::open_roots("c:conv-1", dir.path(), dir.path(), dir.path()).unwrap();
        let ctx = SessionCtx::new(session.environment(), "user-1", "conv-1", dir.path());
        assert_eq!(ctx.user_id(), "user-1");
        assert_eq!(ctx.conversation_id(), "conv-1");
        // `LocalEnv` 构造时规范化路径（macOS `/var` → `/private/var`）。
        assert_eq!(
            ctx.workspace().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        assert_eq!(ctx.kind(), EnvKind::Local);
        // 会话环境（`LocalEnv::for_user`）的能力集是 User 范围：读写在用户目录内，
        // 不是整机恒等映射。工具层据此裁剪可写根。
        assert_eq!(ctx.read_scope(), ReadScope::User);
        assert_eq!(ctx.write_scope(), WriteScope::User);
        // `io()` 与 `io_arc()` 指向同一个环境实例
        assert!(Arc::ptr_eq(&ctx.io_arc(), &ctx.io_arc()));
        assert_eq!(ctx.io().kind(), ctx.kind());
    }

    #[test]
    fn ctx_home_root_comes_from_environment() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let data = dir.path().join("data");
        let workspace = dir.path().join("ws");
        let session = SessionEnv::open_roots("c:conv-2", &home, &data, &workspace).unwrap();
        let ctx = SessionCtx::new(session.environment(), "u", "c", &workspace);
        assert_eq!(ctx.home_root(), session.home_root());
        assert_eq!(ctx.data_root(), session.data_root());
    }

    /// 会话层嵌套用户层：身份与环境都从 `UserCtx` 取，会话只加会话信息。
    #[test]
    fn ctx_nests_user_ctx() {
        let dir = tempfile::tempdir().unwrap();
        let session = SessionEnv::open_roots("c:conv-3", dir.path(), dir.path(), dir.path())
            .expect("session env");
        let user = Arc::new(UserCtx::new(session.environment(), "user-3"));
        let ctx = SessionCtx::from_user(user.clone(), "conv-3", dir.path());
        assert!(Arc::ptr_eq(&ctx.user_arc(), &user));
        assert_eq!(ctx.user_id(), "user-3");
        assert_eq!(ctx.conversation_id(), "conv-3");
        assert_eq!(ctx.io().kind(), user.kind());
        assert!(Arc::ptr_eq(&ctx.io_arc(), &user.io_arc()));
        assert_eq!(ctx.home_root(), user.home_root());
    }
}
