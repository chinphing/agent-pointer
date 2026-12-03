//! 会话级执行上下文（`SessionCtx`）：一次执行只有一个环境，且**显式持有**。
//!
//! 设计来源：`docs/zh-CN/design/session-environment-context.md` §4.2 / §4.3。
//!
//! 与 [`crate::env::current_env`] 的区别：那个是「查」，这里是「传」。工具分发点
//! （[`crate::tools::ToolRegistry::invoke`]）构造一次，随调用传给工具实现；工具
//! 子树内不再向线程局部或回合快照要环境。拿不到上下文就报错，不按部署档位回落。
//!
//! 本模块同时承载**过渡期**的隐式解析（[`resolve_for_path`] / [`legacy_bound_env`]）：
//! 这两条链路只服务 `tools/` 之外的公开入口（`chat_service` / `plugins` /
//! `read_lints` 复用 `tools::file::path` 的公开函数），工具执行路径不得调用。
//! 阶段 3.5 删除隐式绑定时一并删除。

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
// 过渡期：`tools/` 之外的公开入口仍需要「没有 ctx 也能解析环境」。
//
// 这两条链路的来源是**显式归属**的（工具上下文 → 回合快照 → 带身份校验的线程绑定
// → 该会话的环境缓存），不是按部署档位兜底。工具执行路径（`Some(ctx)`）不会走到
// 这里：分发点已经给出了唯一答案，再解析一次只会把漏传 ctx 藏起来。
// ---------------------------------------------------------------------------

/// 线程上绑定且归属可核对的会话环境（过渡期，供 `tools/` 外的调用方使用）。
pub(crate) fn legacy_bound_env() -> Option<Arc<dyn Environment>> {
    crate::env::current_env()
}

/// 过渡期：按会话解析 `~` 的展开根。
pub(crate) fn legacy_home_root() -> Option<PathBuf> {
    if let Some(session) = crate::env::current_session() {
        let home = session.home_root().to_path_buf();
        if !home.as_os_str().is_empty() {
            return Some(home);
        }
    }
    let ctx = crate::tools::context::current_tool_context()?;
    let env = crate::env::session_env::env_for_conversation(ctx.conversation_id())?;
    let home = env.home_root().to_path_buf();
    if home.as_os_str().is_empty() {
        None
    } else {
        Some(home)
    }
}

/// 过渡期：为一条路径解析出会话上下文（原 `tools::file::path::runtime_env_for`）。
///
/// 返回 `Ok(None)` 表示「本机路径，且既没有用户也没有会话」——调用方按宿主处理。
/// 已经带上用户或会话，或者路径在沙箱里时，必须拿到该会话的环境，否则报错。
///
/// 环境只从**有明确所有者**的地方取：工具上下文 → 回合快照 → （阻塞边界上）与线程
/// 身份一致的线程绑定 → 该会话的环境缓存。线程上残留的环境如果没有身份与之对应，
/// 一律不当数。
pub(crate) fn resolve_for_path(path: &Path) -> Result<Option<SessionCtx>> {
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
            return Ok(Some(SessionCtx::new(
                session.environment(),
                session_user_id,
                conversation_id,
                session.workspace_root(),
            )));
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
                return Ok(Some(SessionCtx::new(
                    session.environment(),
                    session_user_id,
                    conversation_id,
                    session.workspace_root(),
                )));
            }
            log::info!(
                "session ctx: thread-local env does not match user={session_user_id}, ignoring it"
            );
        }
    }
    let text = path.to_string_lossy();
    let guest = crate::workspace_resolve::looks_like_sandbox_guest_path(&text);
    let identified = !session_user_id.trim().is_empty() || !conversation_id.trim().is_empty();
    if !guest && !identified {
        return Ok(None);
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
            return Ok(Some(SessionCtx::new(
                session.environment(),
                session_user_id,
                conversation_id,
                session.workspace_root(),
            )));
        }
    }
    if guest {
        log::warn!(
            "session ctx: sandbox path has no session environment conversation={conversation_id} path={}",
            path.display()
        );
        anyhow::bail!("工作区在沙箱内（{}），但当前没有会话环境", path.display())
    } else {
        log::warn!(
            "session ctx: host path has no session environment user={session_user_id} conversation={conversation_id} path={}",
            path.display()
        );
        anyhow::bail!("文件工具缺少当前用户的执行环境")
    }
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
