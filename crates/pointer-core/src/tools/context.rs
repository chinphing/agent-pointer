//! 工具执行上下文：显式携带「这个工具属于哪个会话、该用哪个执行环境」。
//!
//! 为什么需要它：`Environment` 抽象解决了「主机操作怎么做」，但没解决
//! 「工具拿到的是哪一份实例」。此前靠线程局部（`env::current_env()`）隐式传递，
//! tokio 在 `await` 点换线程、`spawn_blocking` 必然换线程，绑定一丢就会静默
//! 回落到宿主——headless 档位等于失效。
//!
//! 这里的做法：**上下文由 `ToolRegistry::invoke` 的入参显式传入**，
//! 调用期间在**同一线程**上短暂挂成线程局部（`invoke` 是同步函数，工具体内部
//! 不跨 `await`，所以作用域是紧的），工具实现用 `SessionCtx`（或 `env::require_session()`）
//! 取实例——绑不上就显式报错，不按部署档位兜底；调用返回即恢复，不会把环境泄漏到
//! 线程复用后的下一轮。
//!
//! 工具对模型暴露的 JSON Schema **不包含**这些字段——上下文只存在于执行侧。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;

use crate::env::{Environment, EnvironmentGuard, SessionEnv};

/// 一次工具调用的执行上下文。
#[derive(Clone)]
pub struct ToolContext {
    conversation_id: String,
    session_user_id: String,
    env: SessionEnv,
    workspace_root: PathBuf,
    /// 当前 agent 实例 id（`ToolSearch` / `DeferExecuteTool` 的 loaded 集合 key 用）。
    agent_instance_id: Option<String>,
    /// 当前 agent 的完整 allow 列表（含 deferred；`ToolSearch` 只能加载被允许的工具）。
    allowed_tools: Vec<String>,
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext")
            .field("conversation_id", &self.conversation_id)
            .field("session_user_id", &self.session_user_id)
            .field("env_kind", &self.env.kind())
            .field("workspace_root", &self.workspace_root)
            .finish()
    }
}

impl ToolContext {
    pub fn new(
        conversation_id: impl Into<String>,
        session_user_id: impl Into<String>,
        env: SessionEnv,
        workspace_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            session_user_id: session_user_id.into(),
            env,
            workspace_root: workspace_root.into(),
            agent_instance_id: None,
            allowed_tools: Vec::new(),
        }
    }

    pub fn with_agent_instance_id(mut self, agent_instance_id: Option<String>) -> Self {
        self.agent_instance_id = agent_instance_id.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn with_allowed_tools(mut self, allowed_tools: Vec<String>) -> Self {
        self.allowed_tools = allowed_tools;
        self
    }

    pub fn with_conversation(mut self, conversation_id: impl Into<String>) -> Self {
        self.conversation_id = conversation_id.into();
        self
    }

    pub fn with_session_user(mut self, session_user_id: impl Into<String>) -> Self {
        self.session_user_id = session_user_id.into();
        self
    }

    pub fn agent_instance_id(&self) -> Option<&str> {
        self.agent_instance_id.as_deref()
    }

    pub fn allowed_tools(&self) -> &[String] {
        &self.allowed_tools
    }

    /// 按会话解析上下文：先用档位相符的线程绑定，其次用该会话已建好的环境。
    ///
    /// 两边都不符（例如线程上还留着上一个用户的沙箱）就按当前用户重新绑定。
    /// 不按部署档位兜底：沙箱部署下那会给出 `DeniedEnv`，local 部署下会给出与
    /// 会话无关的 `LocalEnv`。
    ///
    /// `fallback_workspace` 只在 local 档位生效——headless 档位的工作区一律是
    /// `env.workspace_root()`（沙箱内的 guest 路径），宿主路径在沙箱里不存在。
    pub fn for_conversation(
        conversation_id: &str,
        session_user_id: &str,
        fallback_workspace: impl Into<PathBuf>,
    ) -> Result<Self> {
        let fallback_workspace = fallback_workspace.into();
        let session = if let Some(session) = crate::env::current_session().filter(|session| {
            crate::env::session_env::env_matches_session_user(session.environment().as_ref(), session_user_id)
        }) {
            session
        } else {
            log::info!(
                "tool context: conversation={conversation_id} user={session_user_id} env does not match tier, rebinding"
            );
            let (guard, _) = crate::env::session_env::bind_and_resolve_workspace(
                conversation_id,
                session_user_id,
                fallback_workspace.clone(),
            )?;
            let session = crate::env::current_session().ok_or_else(|| {
                anyhow::anyhow!(
                    "执行环境未绑定，且调用方要求显式绑定：该入口不会按部署档位回落到默认环境"
                )
            })?;
            drop(guard);
            session
        };
        let workspace_root = session.workspace_root().to_path_buf();
        Ok(Self::new(
            conversation_id,
            session_user_id,
            session,
            workspace_root,
        ))
    }

    /// 无会话场景（单元测试、工具自检）：显式按宿主处理。
    ///
    /// 只在测试构建里存在：生产路径一律走 [`Self::for_conversation`]，
    /// 免得「没有会话上下文」变成一条静默落到宿主的入口。
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    #[cfg(test)]
    pub fn local_default() -> Self {
        let dir = std::env::temp_dir().join("pointer-tool-context");
        let session = SessionEnv::open_roots("test", &dir, &dir, &dir).expect("test session");
        let workspace_root = session.workspace_root().to_path_buf();
        Self::new("", "", session, workspace_root)
    }

    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }

    pub fn session_user_id(&self) -> &str {
        &self.session_user_id
    }

    pub fn env(&self) -> Arc<dyn Environment> {
        self.env.environment()
    }

    pub fn session(&self) -> SessionEnv {
        self.env.clone()
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// 转成显式会话上下文：分发点用它构造一次，随调用传给工具实现。
    ///
    /// 只做字段搬运，不再解析环境——`ToolContext` 本身已经是「这个工具属于哪个会话」
    /// 的唯一来源。
    pub fn to_session_ctx(&self) -> crate::session_ctx::SessionCtx {
        crate::session_ctx::SessionCtx::new(
            self.env.environment(),
            self.session_user_id.clone(),
            self.conversation_id.clone(),
            self.workspace_root.clone(),
        )
    }
}

thread_local! {
    static CURRENT_TOOL_CONTEXT: RefCell<Option<ToolContext>> = const { RefCell::new(None) };
}

/// 工具调用期间挂载上下文 + 环境 + 身份绑定，`Drop` 时恢复原值。
///
/// 三样东西一起绑，是因为「工具调用的身份」只有这一个来源：`ToolContext` 已经
/// 显式声明了 `session_user_id` / `SessionEnv` / `workspace_root`。此前这里只绑
/// 环境，工具实现读 `current_session_user_id()` 恒为空，于是落到 anon 桶
/// （现场症状 `tool: 未找到 Skill: …`）。
///
/// 作用域是**同步**的：`ToolRegistry::invoke` 是同步函数，工具体内部不跨 `await`，
/// 所以这里用 thread-local 是安全的。回合级身份由 `env::session_snapshot` 承载。
pub struct ToolContextGuard {
    previous: Option<ToolContext>,
    _env_guard: Option<EnvironmentGuard>,
    _user_guard: crate::session_user_env::SessionUserIdGuard,
    _work_dir_guard: crate::session_work_dir_env::SessionWorkDirGuard,
}

impl ToolContextGuard {
    pub fn enter(ctx: ToolContext) -> Self {
        let env_guard = EnvironmentGuard::enter(ctx.session());
        let user_guard =
            crate::session_user_env::SessionUserIdGuard::enter(ctx.session_user_id().to_string());
        let work_dir_guard = crate::session_work_dir_env::SessionWorkDirGuard::enter(
            ctx.workspace_root().display().to_string(),
        );
        let previous = CURRENT_TOOL_CONTEXT.with(|slot| slot.borrow_mut().replace(ctx));
        Self {
            previous,
            _env_guard: Some(env_guard),
            _user_guard: user_guard,
            _work_dir_guard: work_dir_guard,
        }
    }
}

impl Drop for ToolContextGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT_TOOL_CONTEXT.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

/// 当前正在执行的工具上下文（工具实现需要 conversation_id 时用）。
pub fn current_tool_context() -> Option<ToolContext> {
    CURRENT_TOOL_CONTEXT.with(|slot| slot.borrow().clone())
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

    #[test]
    fn guard_exposes_context_and_clears_on_drop() {
        assert!(current_tool_context().is_none());
        let dir = tempfile::tempdir().unwrap();
        let session = SessionEnv::open_roots("c:conv-1", dir.path(), dir.path(), dir.path())
            .expect("session");
        {
            let ctx = ToolContext::new("conv-1", "user-1", session, dir.path());
            let _g = ToolContextGuard::enter(ctx);
            let seen = current_tool_context().expect("上下文应可见");
            assert_eq!(seen.conversation_id(), "conv-1");
            assert!(!crate::env::current_env()
                .expect("上下文绑定后本线程必须有会话环境")
                .path_map()
                .is_host_passthrough());
            // `LocalEnv` 构造时规范化路径（macOS `/var` → `/private/var`）。
            let bound_root = crate::env::current_env()
                .expect("上下文绑定后本线程必须有会话环境")
                .workspace_root()
                .canonicalize()
                .expect("canonical bound root");
            let session_root = dir.path().canonicalize().expect("canonical session root");
            assert!(bound_root.starts_with(&session_root) || session_root.starts_with(&bound_root));
        }
        assert!(current_tool_context().is_none());
        // 退出后环境绑定也恢复：不会把上一个会话的环境留给线程复用的下一轮
        assert!(crate::env::current_env().is_none());
    }

    #[test]
    fn nested_guard_restores_outer_context() {
        let dir = tempfile::tempdir().unwrap();
        let outer = ToolContext::new(
            "outer",
            "u",
            SessionEnv::open_roots("outer", dir.path(), dir.path(), dir.path()).unwrap(),
            dir.path(),
        );
        let _g1 = ToolContextGuard::enter(outer);
        {
            let inner = ToolContext::new(
                "inner",
                "u",
                SessionEnv::open_roots("inner", dir.path(), dir.path(), dir.path()).unwrap(),
                dir.path(),
            );
            let _g2 = ToolContextGuard::enter(inner);
            assert_eq!(current_tool_context().unwrap().conversation_id(), "inner");
        }
        assert_eq!(current_tool_context().unwrap().conversation_id(), "outer");
    }
}
