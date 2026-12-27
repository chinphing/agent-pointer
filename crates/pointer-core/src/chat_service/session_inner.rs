//! Inner orchestration (`run_chat_inner`): settings and the lead agent loop.

use crate::agents::{delegatable_sub_agents_system_block, AgentOrchestrator};
use crate::dispatcher::TriggerSource;
use crate::llm_token_stats::ChatLlmTokenSession;
use crate::models::{
    effective_reasoning_in_messages, AgentSkillState, ChatMessage, ModelSettings, StreamEvent,
};
use crate::provider::OpenAIProvider;
use anyhow::{anyhow, Result};

use super::app_state::AppState;
use super::emit::emit;
use super::session_budget::SessionToolBudget;
use super::session_model::prepare_session_llm_settings;
use std::path::Path;
use std::time::Instant;

/// 回合级技能开关解析：身份已由会话行确定，不再回落到进程级身份或默认值。
///
/// 请求显式带开关表时优先（测试 / 接口注入），否则按该用户读设置。
/// 这是 `agentSkillState` 的**唯一读取点**：入口层（`run_chat`）在拿到会话行
/// `session_user_id` 之前读，只会得到空表并静默落到 agent 的 `defaultSkillIds`。
pub fn resolve_turn_agent_skill_state(
    state: &AppState,
    session_user_id: &str,
    request_state: &AgentSkillState,
) -> AgentSkillState {
    if !request_state.is_empty() {
        return request_state.clone();
    }
    state
        .load_user_settings_for(Some(session_user_id))
        .agent_skill_state
}

fn settings_have_llm_key(settings: &ModelSettings) -> bool {
    settings.has_key
        || settings
            .providers
            .iter()
            .any(|p| !p.api_key.trim().is_empty())
}

fn latest_real_user_index(history: &[ChatMessage]) -> Option<usize> {
    history.iter().enumerate().rev().find_map(|(idx, m)| {
        if !matches!(m.role, crate::models::Role::User) {
            return None;
        }
        if crate::message_context::is_synthetic_user_content(&m.content) {
            return None;
        }
        Some(idx)
    })
}

fn latest_real_user_turn(history: &[ChatMessage]) -> Option<(&str, &str)> {
    let idx = latest_real_user_index(history)?;
    let m = &history[idx];
    Some((m.id.as_str(), m.content.as_str()))
}

/// 最新用户消息的技能注入结果（决定是否落库 / 通知前端）。
#[derive(Debug, PartialEq, Eq)]
struct SkillInjectionUpdate {
    /// 写回消息的正文（`<skill>` 块追加在末尾）。
    next_content: String,
    /// 要写入 `ui_bindings.bubble_text` 的值；`None` 表示本轮与技能无关，不写 bubbleText。
    bubble_text: Option<String>,
    /// 正文是否变化（含旧 `<skill>` 块被剥掉本身）。
    content_changed: bool,
    /// `ui_bindings.bubble_text` 是否变化。
    bindings_changed: bool,
}

/// 计算最新用户消息的技能注入更新（纯函数，便于单测）。
///
/// - `before`：本轮已剥过旧 `<skill>` 块、并可能已追加 `MEDIA:` 标记的正文。
/// - `had_old_skill_blocks`：顶部是否从原 content 剥掉了旧 `<skill>` 块（旧块移除本身
///   也要落库 + 通知前端，即使本轮没有新块）。
/// - `bubble_base`：用户原文剥掉 `MEDIA:` 标记后的文本（气泡展示 / `/技能` 解析用）。
/// - 只有本轮涉及技能（剥掉旧块或注入了新块）才写 `bubble_text`；普通消息不写、不发事件。
fn plan_skill_injection_update(
    before: &str,
    had_old_skill_blocks: bool,
    skill_blocks: &[String],
    bubble_base: &str,
    existing_bubble_text: Option<&str>,
) -> SkillInjectionUpdate {
    let next_content = crate::skills::inject::append_skill_blocks(before, skill_blocks);
    // `before` 已在顶部剥过旧块：旧块被移除时 `next_content == before`，仍算正文变化。
    let content_changed = next_content != before || had_old_skill_blocks;
    let skill_relevant = had_old_skill_blocks || !skill_blocks.is_empty();
    if !skill_relevant {
        return SkillInjectionUpdate {
            next_content,
            bubble_text: None,
            content_changed,
            bindings_changed: false,
        };
    }
    SkillInjectionUpdate {
        next_content,
        bubble_text: Some(bubble_base.to_string()),
        content_changed,
        bindings_changed: existing_bubble_text != Some(bubble_base),
    }
}

fn is_parent_board_unfinished(store: &crate::task_board::TaskBoardStore, store_key: &str) -> bool {
    use crate::task_board::{ItemStatus, MetaStatus};
    let doc = store.document(store_key);
    if matches!(doc.meta.status, MetaStatus::Completed | MetaStatus::Failed) {
        return false;
    }
    if doc.board_is_empty() {
        // Placeholder key with nothing written yet — nothing to resume.
        return true;
    }
    // Rows all terminal means the plan is finished even when the model never
    // called `task_board_finalize`. Treating that as unfinished is what let one
    // board swallow 34 unrelated user turns (see the 2026-11-11 incident).
    !doc.global_milestones.iter().all(|m| {
        matches!(
            m.status,
            ItemStatus::Done | ItemStatus::Cancelled | ItemStatus::Failed
        )
    })
}

fn choose_main_task_board_store_key(
    state: &AppState,
    conversation_id: &str,
    history: &[ChatMessage],
) -> String {
    let Some((last_user_id, _last_user_content)) = latest_real_user_turn(history) else {
        return conversation_id.to_string();
    };

    // Surface the active unfinished board so planner/execution can see it.
    // Reuse vs new board is decided by the model: no init → continue; init → fresh board.
    if let Some(active_key) = state.get_active_main_task_board_key(conversation_id) {
        if !crate::task_board::is_child_store_key(&active_key)
            && is_parent_board_unfinished(state.task_board_store.as_ref(), &active_key)
        {
            // Keep the board on the user message that opened it. A later turn
            // (follow-up chat, or the idle push when a background job returns)
            // must not slide the panel onto the newest user row.
            let anchor = state
                .get_main_task_board_anchor(conversation_id, &active_key)
                .unwrap_or_else(|| last_user_id.to_string());
            state.set_active_main_task_board_key(conversation_id, &active_key);
            log::debug!(
                "task_board_main_key: reuse_active conversation_id={} store_key={} anchor_message_id={}",
                conversation_id,
                active_key,
                anchor
            );
            return active_key;
        }
    }

    let key = crate::task_board::main_turn_task_board_store_key(conversation_id, last_user_id);
    state.set_main_task_board_binding(conversation_id, &key, last_user_id);
    state.set_active_main_task_board_key(conversation_id, &key);
    log::info!(
        "task_board_main_key: new_turn conversation_id={} store_key={} anchor_message_id={}",
        conversation_id,
        key,
        last_user_id
    );
    key
}

/// 一个回合的入口。
///
/// 回合是跨数百个 `await` 的长 future，**不能**用 thread-local + RAII 在整回合
/// 持有会话上下文（并发回合共用 worker 线程时单槽互相覆盖，`Drop` 又把
/// `previous` 写回错误的线程）。这里只负责把回合钉在**自己的 task 作用域**里；
/// 身份与环境由回合内部解析后 `install` 成不可变快照
/// （见 `crate::env::session_snapshot`）。
pub(super) async fn run_chat_inner(
    ctx: &mut super::context::ChatRunContext<'_>,
    req: &super::context::ChatRunRequest,
) -> Result<()> {
    crate::env::session_snapshot::run_turn(run_chat_turn(ctx, req)).await
}

async fn run_chat_turn(
    ctx: &mut super::context::ChatRunContext<'_>,
    req: &super::context::ChatRunRequest,
) -> Result<()> {
    let stream = ctx.stream.clone();
    let state = ctx.state.clone();
    let conversation_id = ctx.conversation_id;
    let request_lead_agent_id = req.lead_agent_id_override.as_deref();
    let request_performance_mode = req.performance_mode_override.as_deref();
    let tool_rounds_used_single_start = req.tool_rounds_used_single_start;
    let workspace_root = req.workspace_root.clone();
    let run_id = req.run_id.as_str();
    let cancel = ctx.cancel.clone();

    // Refresh platform session and gate chat before binding session_user_id or persisting media.
    let web_session = crate::web_request_auth::scoped_login_creds().is_some();
    let is_local_session = crate::web_request_auth::is_local_scoped_session();
    let skip_platform_refresh = crate::deployment_mode::should_skip_platform_refresh(
        crate::platform_endpoints::control_plane_bound(),
        crate::deployment_mode::is_standalone(),
        is_local_session,
    );
    let mut refresh_transient_error: Option<String> = None;
    let auth_refresh_t = Instant::now();
    if !skip_platform_refresh {
        match state.active_platform_auth().refresh_if_needed().await {
            Ok(Some((_session, creds))) => {
                if !web_session {
                    if creds.api_key.is_some()
                        || !creds.provider_api_keys.is_empty()
                        || creds.media_oss.is_some()
                    {
                        state.apply_login_credentials(&creds);
                    } else if let Ok(Some(fetched)) =
                        state.active_platform_auth().fetch_llm_credentials().await
                    {
                        state.apply_login_credentials(&fetched);
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("platform_auth: refresh before chat failed: {e:#}");
                if state
                    .active_platform_auth()
                    .is_refresh_transient_failure(&e)
                {
                    refresh_transient_error = Some(e.to_string());
                }
            }
        }
    }
    crate::logging::log_phase_elapsed_extra(
        "platform_auth_refresh",
        conversation_id,
        auth_refresh_t.elapsed().as_millis(),
        &format!("skipped={skip_platform_refresh}"),
    );
    // Leftover pending from a previous turn whose end-of-run flush skipped
    // (expired access token, or refresh failed). Session is fresh now — do not
    // wait until this turn ends.
    // 补发历史积压放到后台：首轮首帧必须先发出去，不能被积压上报堵住。
    // 失败只记日志，下轮开头（或本轮结束）还会再补。
    let flush_auth = state.active_platform_auth();
    tokio::spawn(async move {
        if let Err(e) = crate::token_usage_store::flush_unsent_reports(&flush_auth).await {
            log::warn!("token_usage_store: background flush before chat failed: {e}");
        }
    });
    let platform_logged_in = state.active_platform_auth().session_view().logged_in;
    let is_automation = req
        .trigger_source
        .is_some_and(TriggerSource::is_headless_automation);
    let has_local_llm = settings_have_llm_key(&state.effective_settings());
    if platform_logged_in || web_session {
        // Platform balance gate once per user turn (GET /auth/partner/balance).
        // Standalone never applies. Login / llm-credentials unchanged.
        if !crate::deployment_mode::is_standalone() && platform_logged_in {
            let balance_t = Instant::now();
            match state
                .active_platform_auth()
                .ensure_llm_allowed_with_balance()
                .await
            {
                Ok(Some(balance)) => {
                    match state
                        .active_platform_auth()
                        .refresh_llm_credentials_if_model_catalog_changed(
                            balance.model_catalog_hash.as_deref(),
                        )
                        .await
                    {
                        Ok(Some(creds)) => state.apply_login_credentials(&creds),
                        Ok(None) => {}
                        Err(err) => log::warn!(
                            "platform_auth: model catalog refresh after balance check failed; keeping cached catalog: {err:#}"
                        ),
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    let raw = e.to_string();
                    let msg = if raw.contains("token_quota_exhausted") {
                        "账户余额已用尽，请前往 Pointer 官网余额页充值。".to_string()
                    } else if raw.contains("网络异常") {
                        // Already normalized after balance-check retries.
                        raw
                    } else if state
                        .active_platform_auth()
                        .is_refresh_transient_failure(&e)
                    {
                        "网络异常，请检查网络链接是否正常，然后重试。".to_string()
                    } else {
                        raw
                    };
                    return Err(anyhow!(msg));
                }
            }
            crate::logging::log_phase_elapsed(
                "platform_balance_gate",
                conversation_id,
                balance_t.elapsed().as_millis(),
            );
        }
    } else if is_automation && has_local_llm {
        log::info!(
            "automation trigger {:?}: using local LLM credentials without platform login conversation_id={}",
            req.trigger_source,
            conversation_id
        );
    } else if is_automation {
        return Err(anyhow!(
            "自动化触发需要 LLM 凭证：云实例请先从桌面「打开云主机」或 Web 端完成一次登录；自部署请在设置 → 模型配置中填写 API Key"
        ));
    } else if let Some(detail) = refresh_transient_error {
        // Access token expired and refresh hit a transport/upstream blip — not a real logout.
        log::warn!(
            "platform_auth: chat gated by transient refresh failure conversation_id={conversation_id} detail={detail}"
        );
        return Err(anyhow!("网络异常，暂时无法验证登录态，请稍后重试"));
    } else if has_local_llm && crate::deployment_mode::is_standalone() {
        // Personal / self-hosted install with a local model key: no login wall.
        log::info!(
            "standalone without platform identity: using local LLM credentials conversation_id={conversation_id}"
        );
    } else {
        let msg = if crate::deployment_mode::is_standalone() {
            "请先登录，或在设置 → 模型配置中填写 API Key"
        } else {
            "请先登录 Pointer 账户"
        };
        return Err(anyhow!(msg));
    }

    // standalone（CLI / 未绑定控制平面的本地运行）没有登录态也没有请求作用域
    // auth，但整个进程只有一个操作者——会话行必须归属他，否则回合快照没有身份，
    // 按需读设置会拿到默认值（空 activeProviderId）。
    let standalone_owner = crate::deployment_mode::is_standalone();
    if platform_logged_in || is_local_session || standalone_owner {
        // Prefer the logged-in session user id (SSO `sub`, OAuth id, or password `local-admin`).
        // Do not force `local-admin` for all Local Cookie sessions — that collapses multi-user SSO.
        // 身份规则只有一处：登录用户优先，standalone 回落到本地操作者。
        // 直接用 `platform_user_id()` 会漏掉 standalone 的本地操作者，
        // 会话行落成空 uid，回合快照也就没有身份（按需读设置直接拿到默认值）。
        let uid = crate::platform_auth::owner_user_id(
            state.active_platform_auth().as_ref(),
        )
        .unwrap_or_default();
        if !uid.is_empty() {
            if let Err(e) = state
                .session_index
                .ensure_session_user_id(conversation_id, uid.as_str())
            {
                log::warn!(
                    "session_user_id ensure failed conversation_id={conversation_id}: {e:#}"
                );
            }
        }
    }
    let session_user_id = state.session_index.session_user_id(conversation_id)?;

    // 旧数据迁移按用户幂等：身份在这里第一次确定。server / managed 桌面启动期
    // （`AppState::try_new`）还没有身份，那次调用不会写「已迁移」标记，所以登录后的
    // 第一个回合必须在这里补上。重复调用只命中每用户标记，不会重复写。
    crate::storage::ensure_legacy_settings_migrated_for(&session_user_id);

    // 接口创建的会话（POST /api/chat、webhook/IM 壳）不带工作区，落库该会话自己
    // 用户的默认项目，右侧工作区面板才不会空白。归属用会话行的 `session_user_id`，
    // 不是当前登录者；已有工作区的会话不动（幂等）。
    match state
        .session_index
        .adopt_default_project_if_unset(conversation_id, session_user_id.as_str())
    {
        Ok(true) => log::info!(
            "session workspace: adopted default project conversation_id={conversation_id} user={session_user_id}"
        ),
        Ok(false) => {}
        Err(e) => log::warn!(
            "session workspace: adopt default project failed conversation_id={conversation_id}: {e:#}"
        ),
    }

    if let Err(e) = state.memory_store.ensure_loaded(session_user_id.as_str()) {
        log::warn!("memory: ensure session user failed conversation_id={conversation_id}: {e:#}");
    }

    let payload_workspace = workspace_root.trim();

    let workspace_t = Instant::now();
    let ui_workspace_before = payload_workspace.to_string();

    let effective_workspace =
        resolve_run_workspace(conversation_id, payload_workspace, session_user_id.as_str())
            .unwrap_or_else(|e| {
        log::warn!("session workspace resolution failed: {e:#}; using empty");
        String::new()
    });

    let effective_workspace = ensure_workspace_at_run_start(
        conversation_id,
        &effective_workspace,
        session_user_id.as_str(),
    )?;
    crate::logging::log_phase_elapsed_extra(
        "ensure_workspace",
        conversation_id,
        workspace_t.elapsed().as_millis(),
        &format!("root={effective_workspace}"),
    );

    // 执行环境解析：沙箱档位下工作区根是 guest 路径 `~/.pointer/workspaces…`，
    // 宿主路径在沙箱里不存在；local 档位原样沿用。
    //
    // 这里**不绑线程局部**：回合级上下文以不可变快照挂在 task 上（下一行 install），
    // 跨 `await` / 跨线程都跟着 task 走。
    //
    // 这是回合里唯一「还没产生副作用」的阶段，所以自动重试只包住这一处
    // （引擎假活 / 创建超时 / 连接类瞬时失败）；工具跑过之后再重试就是重复提交。
    let bind_progress = std::sync::atomic::AtomicU32::new(0);
    let bind_result = crate::env::bind_retry::with_bind_retry(
        crate::env::bind_retry::ENV_BIND_MAX_ATTEMPTS,
        || {
            if cancel.is_cancelled() {
                return Err(anyhow!("已取消"));
            }
            crate::env::session_env::resolve_turn_session(
                conversation_id,
                &session_user_id,
                std::path::PathBuf::from(&effective_workspace),
            )
        },
        |failed, max_attempts, error| {
            let next = failed + 1;
            log::warn!(
                "session env: bind attempt {failed}/{max_attempts} failed conversation_id={conversation_id}: {error:#}"
            );
            bind_progress.store(next, std::sync::atomic::Ordering::Relaxed);
            emit(
                &stream,
                StreamEvent::RunStatus {
                    conversation_id: conversation_id.to_string(),
                    message_id: String::new(),
                    text: crate::env::bind_retry::retry_progress_text(next, max_attempts),
                },
            );
        },
        |delay| {
            let cancel = cancel.clone();
            async move {
                // 取消时不要等满退避：下一轮 attempt 会立刻返回「已取消」。
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = cancel.cancelled() => {}
                }
            }
        },
    )
    .await;
    if bind_progress.load(std::sync::atomic::Ordering::Relaxed) > 0 {
        // 进度文案是临时的：成功或最终失败都清掉。
        emit(
            &stream,
            StreamEvent::RunStatus {
                conversation_id: conversation_id.to_string(),
                message_id: String::new(),
                text: String::new(),
            },
        );
    }
    let (turn_session, tool_workspace) = bind_result?;
    // 容器重建是静默的：用户以为还在原来那台机器上，实际终端断了、dev server 停了。
    // 标记只在「原本有容器、这次被销毁重建」时打；首次创建不弹，否则每个新会话
    // 的第一句话都会弹一次。
    if crate::env::session_env::take_rebuilt_flag(conversation_id) {
        emit(
            &stream,
            StreamEvent::UiToast {
                conversation_id: conversation_id.to_string(),
                message: crate::i18n::t(state.ui_locale(), "toast.environmentRebuilt"),
                level: "warning".into(),
            },
        );
    }
    let turn_env = turn_session.environment();
    let turn_snapshot = crate::env::session_snapshot::SessionSnapshot::new(
        conversation_id,
        session_user_id.clone(),
        turn_session,
        tool_workspace.clone(),
    );
    if !crate::env::session_snapshot::install(turn_snapshot) {
        log::warn!(
            "session env: turn snapshot not installed conversation_id={conversation_id} user={session_user_id} \
             (run_chat_inner must be wrapped in session_snapshot::run_turn)"
        );
    }
    let session_skills = state.skills_for(&session_user_id);
    let session_agents = state.agents_for(&session_user_id);
    // 服务重启后已启用连接器不会自动装配：首回合兜底补装 MCP / 技能（进程内只做一次）。
    if let Err(error) = state.ensure_connector_sessions_synced(&session_user_id) {
        log::warn!("connectors: ensure sync for user={session_user_id} failed: {error:#}");
    }
    // 按会话归属重载：环境必须属于本回合用户，否则显式失败（不再静默保留旧列表）。
    if let Err(error) = session_skills.reload_meta_for(&session_user_id, turn_env.as_ref()) {
        log::warn!("skill_registry: reload for user={session_user_id} failed: {error:#}");
    }
    if let Err(error) = session_agents.reload_external(Some(turn_env.as_ref())) {
        log::warn!("agent_registry: reload for user={session_user_id} failed: {error:#}");
    }
    if let Err(error) = state.plugins.scan_bound() {
        log::warn!("plugins: scan for user={session_user_id} failed: {error:#}");
    }
    // 会话级召唤：按会话把专家插件的 skills / agents 加载到**本回合专用**的
    // registry（fork 基表，不改全局注册表与插件启用状态）；没召唤时清掉该会话
    // 的 skill / agent overlay，避免跨回合 / 跨会话泄漏。
    //
    // `req.turn_summons`（cron 任务配置）是回合级 override：此时不读 / 不消费 /
    // 不写会话 summons，进入前快照原 overlay；回合结束（成功 / 错误 / 取消 /
    // panic）由 guard 的 Drop 还原 overlay 并释放不再使用的专家运行时。
    let mut turn_summons = state.apply_session_summons(
        conversation_id,
        &session_user_id,
        session_skills.clone(),
        session_agents.clone(),
        &turn_env,
        req.turn_summons.as_ref(),
    );
    let _turn_summons_override_guard = turn_summons
        .override_snapshot
        .take()
        .map(|snapshot| crate::chat_service::app_state::TurnSummonsOverrideGuard::new(state.clone(), snapshot));
    let session_skills = turn_summons.skills.clone();
    let session_agents = turn_summons.agents.clone();
    // 这里**不要**再进 `SessionWorkDirGuard` / `SessionUserIdGuard` /
    // `AccessHostGuard` 这类线程槽。它们会在整个回合的数百个 await
    // 之间持有 thread-local：future 一旦被调度到别的 worker 线程，guard 和读取点
    // 就分离了，读到的是空值或上一个回合留在该线程上的残留。
    //
    // 现在的分工：
    // - 回合级身份 / 环境 / 工作区 → `session_snapshot`（task-local，上一行 install）；
    // - 同步工具分发与 `spawn_blocking` 闭包 → 各自的紧作用域重放
    //   （`dispatch/registry.rs`、`dispatch/terminal.rs`、`ToolContextGuard`）；
    // - 请求域名 → `access_host_scope`（task-local）。

    // 回合内一律用真实路径（工具、环境绑定、prompt 都按它走）；对外（UI 事件）
    // 收缩成存储契约形态，否则下一回合拿 `~/...` 和绝对路径比较会反复推送。
    let shown_workspace_real = if tool_workspace != effective_workspace {
        log::info!(
            "session workspace: selected={} tools={}",
            effective_workspace,
            tool_workspace
        );
        tool_workspace.clone()
    } else {
        effective_workspace.clone()
    };
    let shown_workspace =
        contract_workspace_contract(session_user_id.as_str(), &shown_workspace_real);
    if shown_workspace.trim() != ui_workspace_before.trim() {
        let shown_path = Path::new(shown_workspace_real.trim());
        let shown_is_sandbox = crate::session_sandbox::SessionSandbox::is_sandbox(shown_path)?;
        let is_ephemeral = ui_workspace_before.trim().is_empty()
            && (shown_is_sandbox
                || crate::user_data_paths::is_default_workspace_path(
                    session_user_id.as_str(),
                    conversation_id,
                    shown_path,
                )?);
        emit(
            &stream,
            StreamEvent::WorkspaceUpdated {
                conversation_id: conversation_id.to_string(),
                workspace_root: shown_workspace.clone(),
                is_ephemeral_sandbox: is_ephemeral,
            },
        );
    }
    let mut settings = state.effective_settings();
    // 运行时设置按用户：这里按 uid 显式合并，不依赖 thread-local
    // （tokio 可能在 await 之间把 future 挪到别的线程）。
    crate::storage::apply_user_runtime_overlay_to_model_settings(&mut settings, &session_user_id);
    // 技能启用的唯一解析入口。身份已由会话行确定，请求未显式带 overrides
    // （交互聊天、IM、cron 都是空）时按该用户读设置；测试可直接注入。
    let mut agent_skill_state =
        resolve_turn_agent_skill_state(&state, &session_user_id, &req.agent_skill_state);
    if !effective_workspace.trim().is_empty() {
        settings.workspace_root = shown_workspace_real.trim().to_string();
    }
    let tool_approval_mode = settings.tool_approval_mode.clone();
    // 会话召唤的 lead 覆盖 request / 全局 lead：召唤专家时是 base agent id（如
    // `general`），该 id 下是「base + 专家层」合成的 lead 视图（见 activation）。
    let lead_worker_id: Option<String> = turn_summons.lead_agent_id.clone().or_else(|| {
        request_lead_agent_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| {
                let id = settings.lead_agent_id.trim();
                if id.is_empty() {
                    None
                } else {
                    Some(id.to_string())
                }
            })
    });
    // 会话召唤技能：写到本回合 lead 的 `On` 开关，由 `build_plan` 注入技能提示词。
    turn_summons.apply_skill_toggles(&mut agent_skill_state, lead_worker_id.as_deref());
    let api_key = prepare_session_llm_settings(
        &mut settings,
        lead_worker_id.as_deref(),
        request_performance_mode,
    );
    if api_key.is_empty() {
        return Err(anyhow!(
            "尚未配置 API Key（{}），请先登录账户或在设置中配置密钥",
            settings.active_provider_id
        ));
    }
    crate::context_compression::remember_session_llm(conversation_id, &settings, &api_key, None);
    // 最新真实用户消息：先剥掉上一轮注入的 `<skill>` 块并记下用户原文（供 bubbleText）。
    let latest_user_index = latest_real_user_index(ctx.history);
    let mut latest_user_base = String::new();
    let mut had_old_skill_blocks = false;
    if let Some(idx) = latest_user_index {
        let msg = &mut ctx.history[idx];
        let original_content = msg.content.clone();
        let base = crate::skills::inject::strip_trailing_skill_blocks(&original_content);
        had_old_skill_blocks = base != original_content;
        latest_user_base = base.to_string();
        if had_old_skill_blocks {
            msg.content = latest_user_base.clone();
        }
    }
    // 气泡展示 / `/技能` 解析只看用户原文：剥掉历史 `MEDIA:` 标记（不改要发给模型的 content）。
    let bubble_base = crate::media::strip_outbound_media_markers(&latest_user_base);
    let media_t = Instant::now();
    if let Err(e) = crate::media::apply_media_to_history(
        ctx.history,
        &settings,
        run_id,
        conversation_id,
        &api_key,
        &cancel,
    )
    .await
    {
        log::warn!("media: apply_media_to_history failed: {:#}", e);
    }
    crate::logging::log_phase_elapsed(
        "apply_media_to_history",
        conversation_id,
        media_t.elapsed().as_millis(),
    );
    // apply_media persists attachments and clears wire base64; upsert + notify UI.
    for msg in ctx.history.iter() {
        if matches!(msg.role, crate::models::Role::User)
            && msg.attachments.as_ref().is_some_and(|a| !a.is_empty())
        {
            super::conversation_persist::upsert_message(conversation_id, msg);
            crate::stream_broadcast::broadcast_stream(
                &StreamEvent::UserMessageAttachmentsUpdated {
                    conversation_id: conversation_id.to_string(),
                    message_id: msg.id.clone(),
                    attachments: msg.attachments.clone().unwrap_or_default(),
                    content: Some(msg.content.clone()),
                },
            );
        }
    }
    // 本轮显式引用的技能：输入框 chip（turn_summons.explicit_skill_ids）+ 用户消息里的 `/技能`。
    // 正文以 Codex 同款 `<skill>` 块追加到最新用户消息末尾（仅本轮生效，不改系统提示）。
    let mut explicit_skill_ids: Vec<String> = Vec::new();
    for id in &turn_summons.explicit_skill_ids {
        if !explicit_skill_ids.iter().any(|x| x == id) {
            explicit_skill_ids.push(id.clone());
        }
    }
    if let Some(slash_id) =
        crate::skills::slash::slash_skill_id(session_skills.as_ref(), &bubble_base)
    {
        if !explicit_skill_ids.iter().any(|x| x == &slash_id) {
            explicit_skill_ids.push(slash_id);
        }
    }
    let mut skill_blocks: Vec<String> = Vec::new();
    for id in &explicit_skill_ids {
        let Some(resolved) = session_skills.resolve_id(id) else {
            log::warn!("skill inject: 注册表里没有 id={id}，跳过");
            continue;
        };
        match session_skills.read_raw_instructions(turn_env.as_ref(), &resolved) {
            Ok(raw) => skill_blocks.push(crate::skills::inject::format_skill_block(
                &raw.name,
                raw.path.as_deref(),
                &raw.body,
            )),
            Err(err) => log::warn!("skill inject: 读取技能正文失败 id={id}: {err:#}"),
        }
    }
    if let Some(idx) = latest_user_index {
        let msg = &mut ctx.history[idx];
        let existing_bubble = msg
            .ui_bindings
            .as_ref()
            .and_then(|b| b.bubble_text.as_deref());
        let SkillInjectionUpdate {
            next_content,
            bubble_text,
            content_changed,
            bindings_changed,
        } = plan_skill_injection_update(
            &msg.content,
            had_old_skill_blocks,
            &skill_blocks,
            &bubble_base,
            existing_bubble,
        );
        if content_changed {
            msg.content = next_content;
        }
        // 气泡只显示用户原文（`<skill>` / `MEDIA:` 不进气泡）；保留已有 uiBindings（如 skillIds）。
        if bindings_changed {
            let mut bindings = msg.ui_bindings.clone().unwrap_or_default();
            bindings.bubble_text = bubble_text;
            msg.ui_bindings = Some(bindings);
        }
        if content_changed || bindings_changed {
            super::conversation_persist::upsert_message(conversation_id, msg);
            crate::stream_broadcast::broadcast_stream(&StreamEvent::UserMessageContentUpdated {
                conversation_id: conversation_id.to_string(),
                message_id: msg.id.clone(),
                content: msg.content.clone(),
                ui_bindings: msg.ui_bindings.clone(),
            });
        }
    }
    let agent_plan = AgentOrchestrator::build_plan_with_explicit(
        &session_agents,
        &session_skills,
        turn_env.as_ref(),
        &state.tools,
        &[],
        &agent_skill_state,
        lead_worker_id.as_deref(),
        crate::models::ComputerDelegation::from_settings(&settings.computer_delegation),
        &explicit_skill_ids,
    );
    let mut agent_plan = agent_plan;
    // Headless / benchmark override (env-driven; inert unless a caller opts in).
    // Replaces the lead role prompt and, for the `minimal` profile, the desktop
    // scaffolding layers appended below.
    let prompt_override = crate::agents::LeadPromptOverride::from_env();
    prompt_override.apply(&mut agent_plan);
    let minimal_profile = agent_plan.prompt_profile.is_minimal();
    // 稳定规则：用户消息末尾的 `<skill>` 块仅本轮生效（文本不随轮次 / 技能变化）。
    agent_plan
        .system_prompts
        .push(crate::skills::inject::EXPLICIT_SKILL_SYSTEM_RULE.to_string());
    // Effective list for inherit / skill_import persistence (not a resolve input).
    *ctx.enabled_skill_ids = agent_plan.resolved_skill_ids.clone();
    if crate::channel_outbound::is_im_conversation(conversation_id) {
        agent_plan
            .system_prompts
            .push(crate::channel_outbound::im_session_commands_block(
                &session_agents,
            ));
    }
    // Cron: Hermes prepends guidance onto the user message in the scheduler;
    // do not inject a cron system block here.
    if !matches!(req.trigger_source, Some(TriggerSource::Cron)) && req.im_auto_deliver {
        agent_plan
            .system_prompts
            .push(crate::scheduler::auto_deliver_system_prompt());
    }
    if !minimal_profile {
        if let Some(block) =
            delegatable_sub_agents_system_block(&session_agents, &agent_plan.allow_agents)
        {
            agent_plan.system_prompts.push(block);
        }
        // Desktop delegation rules follow the same allow-list: `off` drops
        // `computer` above and returns `None` here, so nothing mentions it.
        if let Some(block) = crate::agents::computer_delegation_block(
            crate::models::ComputerDelegation::from_settings(&settings.computer_delegation),
        ) {
            agent_plan.system_prompts.push(block);
        }
    }
    let provider = OpenAIProvider::new(settings.clone(), api_key);
    let model_name = if settings.model.trim().is_empty() {
        None
    } else {
        Some(settings.model.clone())
    };
    let lead_role = lead_worker_id
        .clone()
        .unwrap_or_else(|| crate::agents::DEFAULT_AGENT_ID.to_string());
    let lead_instance_id = match crate::conversation_store::global_store() {
        Ok(store) => match store.ensure_lead_agent_instance(conversation_id) {
            Ok(id) => id,
            Err(err) => {
                log::error!(
                    "session: ensure_lead_agent_instance failed conversation_id={conversation_id}: {err:#}"
                );
                uuid::Uuid::new_v4().to_string()
            }
        },
        Err(err) => {
            log::error!(
                "session: conversation store unavailable for lead instance conversation_id={conversation_id}: {err:#}"
            );
            uuid::Uuid::new_v4().to_string()
        }
    };
    agent_plan
        .system_prompts
        .push(crate::agent_instance_scope::agent_instance_id_system_line(
            &lead_instance_id,
        ));
    let mut llm_token_session = ChatLlmTokenSession::new(
        run_id.to_string(),
        conversation_id.to_string(),
        lead_role,
        model_name,
        lead_instance_id,
    );
    crate::context_compression::remember_session_llm(
        conversation_id,
        &settings,
        &provider.api_key,
        Some(llm_token_session.lead_scope.clone()),
    );

    let max_cap = settings.max_tool_rounds.clamp(1, 10_000);
    // Tool-round cap is enforced per user turn (each run_chat invocation), not
    // cumulatively across the whole conversation. Cron ticks, follow-up sends,
    // and long transcripts therefore each get a fresh budget up to max_cap.
    let tool_budget_single_start = 0;

    let main_task_board_store_key =
        choose_main_task_board_store_key(state.as_ref(), conversation_id, ctx.history);

    let mut tool_budget = SessionToolBudget::new(max_cap, tool_budget_single_start);
    let reasoning_in_messages = effective_reasoning_in_messages(&provider.settings);

    let memory_due = crate::memory::memory_review_due_for(
        &settings,
        &agent_plan.allowed_tool_names,
        ctx.history,
    );

    let mut lead_ctx = super::context::LeadAgentLoopContext {
        session: super::context::SessionRefsArc {
            stream: &stream,
            state: state.clone(),
            conversation_id,
            cancel: cancel.clone(),
        },
        history: ctx.history,
        enabled_skill_ids: ctx.enabled_skill_ids,
        agent_skill_state: &agent_skill_state,
        agent_plan: &agent_plan,
        provider: &provider,
        settings: &settings,
        main_task_board_store_key: &main_task_board_store_key,
        tool_approval_mode: tool_approval_mode.as_str(),
        tool_budget: &mut tool_budget,
        consumed_single: ctx.consumed_single,
        max_cap,
        token_session: &mut llm_token_session,
        reasoning_in_messages,
        trigger_source: req.trigger_source,
    };
    {
        let fut = Box::pin(super::single_agent::run_single_agent_loop(&mut lead_ctx));
        fut.await?;
    }

    let new_tool_total = tool_rounds_used_single_start.saturating_add(*ctx.consumed_single);
    let skill_due = crate::memory::skill_review_due_for(
        &settings,
        &agent_plan.allowed_tool_names,
        new_tool_total,
    );
    if let Some(kind) = crate::memory::resolve_review_kind(memory_due, skill_due) {
        crate::memory::spawn_background_review(
            state,
            provider,
            conversation_id.to_string(),
            ctx.history.clone(),
            settings,
            ctx.enabled_skill_ids.clone(),
            kind,
            stream,
        );
    }

    Ok(())
}

/// Resolve workspace for a chat run.
///
/// Priority:
/// 1. Non-empty payload from client → user project path
/// 2. This conversation's persisted `workspace_root` → use as-is
/// 3. Default workspace `users/{user_key}/home/.pointer/workspaces/default`
///    (`users/anon/{conversation_id}/home/.pointer/workspaces/default` when anonymous).
///    Legacy `session-sandboxes/...` records fall back here — the old tree is
///    never recreated.
fn resolve_run_workspace(
    conversation_id: &str,
    payload_workspace: &str,
    session_user_id: &str,
) -> Result<String> {
    let payload = payload_workspace.trim();
    if !payload.is_empty() && is_existing_workspace_dir(session_user_id, payload) {
        return Ok(contract_workspace_contract(session_user_id, payload));
    }

    let store = crate::conversation_store::global_store()?;
    let stored = store.workspace_root(conversation_id).unwrap_or_default();
    let stored = stored.trim();
    if is_existing_workspace_dir(session_user_id, stored)
        && !crate::session_sandbox::SessionSandbox::is_sandbox(&expand_workspace_contract(
            session_user_id,
            stored,
        ))?
    {
        log::info!(
            "resolve_run_workspace: conversation workspace conversation_id={conversation_id}: {stored}"
        );
        return Ok(contract_workspace_contract(session_user_id, stored));
    }

    default_workspace_display(conversation_id, session_user_id, "default workspace")
}

/// 默认项目工作区：存储 / UI 契约形态（`~/.pointer/workspaces/default`）。
fn default_workspace_display(
    conversation_id: &str,
    session_user_id: &str,
    reason: &str,
) -> Result<String> {
    let path = crate::user_data_paths::default_session_workspace(session_user_id, conversation_id)?;
    // 容器档位的默认项目是挂载进来的 guest home 下那一份（宿主背面按用户不同，
    // 契约字符串是同一个 `~/.pointer/workspaces/default`）。
    let display = match workspace_tier_for(session_user_id) {
        Some(crate::env::provider::Tier::Headless | crate::env::provider::Tier::Desktop) => {
            crate::user_data_paths::contract_workspace_for_tier(
                crate::env::provider::Tier::Headless,
                Path::new(crate::env::mounts::GUEST_DEFAULT_WORKSPACE),
            )
        }
        _ => contract_workspace_contract(session_user_id, &path.display().to_string()),
    };
    log::info!(
        "resolve_run_workspace: {reason} conversation_id={conversation_id} path={display}"
    );
    Ok(display)
}

/// 当前账号的档位；解析不出来时给 `None`（调用方按「不展开」处理）。
///
/// 走 [`crate::env::tier_for_user`]：它是按用户解析档位的唯一入口，单测的
/// 档位覆盖也只作用在这里。
fn workspace_tier_for(session_user_id: &str) -> Option<crate::env::provider::Tier> {
    crate::env::tier_for_user(session_user_id)
}

/// 契约形态（`~/...`）展开成**当前档位**的真实路径；绝对路径原样返回。
///
/// 家目录取不到时退回原字符串：这里只是「用之前展开一次」，判断不了就不要
/// 猜成别的目录。
fn expand_workspace_contract(session_user_id: &str, raw: &str) -> std::path::PathBuf {
    let trimmed = raw.trim();
    match workspace_tier_for(session_user_id)
        .and_then(|tier| crate::user_data_paths::home_root_for_tier(tier).ok())
    {
        Some(home) => crate::user_data_paths::expand_home(trimmed, &home),
        None => std::path::PathBuf::from(trimmed),
    }
}

/// 真实路径收缩成存储 / UI 契约形态（家目录内 `~/...`，家目录外保持绝对）。
fn contract_workspace_contract(session_user_id: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match workspace_tier_for(session_user_id) {
        Some(tier) => {
            crate::user_data_paths::contract_workspace_for_tier(tier, Path::new(trimmed))
        }
        None => trimmed.to_string(),
    }
}

/// 工作区路径是否可用。
///
/// 沙箱档位下工作区是 **guest 路径**（`~/.pointer/workspaces/...`），宿主上不存在，
/// 直接 `is_dir()` 会把用户选的项目判成「不存在」并静默退回默认工作区。
/// 这类路径交给容器里的 bind 阶段校验存在性。
///
/// 存进来的是契约形态（`~/...`）：先按档位展开，`Path::is_absolute()` 对 `~` 是 false。
fn is_existing_workspace_dir(session_user_id: &str, path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let expanded = expand_workspace_contract(session_user_id, trimmed);
    let expanded = expanded.to_string_lossy().into_owned();
    let p = Path::new(&expanded);
    if !p.is_absolute() {
        return false;
    }
    let sandbox_tier = matches!(
        workspace_tier_for(session_user_id),
        Some(crate::env::provider::Tier::Headless | crate::env::provider::Tier::Desktop)
    ) || crate::server_config::sandbox_tier_configured();
    if sandbox_tier && crate::workspace_resolve::is_guest_workspace_path(&expanded) {
        return true;
    }
    // 宿主档位：目录在宿主上，问宿主视图（整机），不在业务层直接 `is_dir()`。
    crate::env::host_env()
        .metadata(p)
        .map(|meta| meta.is_dir)
        .unwrap_or(false)
}

/// Create the default workspace when this run resolved to it; legacy sandbox
/// paths fall back to it without recreating the old tree.
fn ensure_workspace_at_run_start(
    conversation_id: &str,
    workspace: &str,
    session_user_id: &str,
) -> Result<String> {
    let trimmed = workspace.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    // 存进来的是契约形态（`~/...`）：下面的判定和建目录都要真实路径。
    let expanded = expand_workspace_contract(session_user_id, trimmed);
    let expanded = expanded.to_string_lossy().into_owned();
    let legacy_sandbox = crate::session_sandbox::SessionSandbox::is_sandbox(Path::new(&expanded))?;
    // Host-side check: this run's effective workspace is always the host form here.
    let default_workspace = crate::user_data_paths::default_workspace_host_path(
        session_user_id,
        conversation_id,
    )? == Path::new(&expanded);
    if !legacy_sandbox && !default_workspace {
        return Ok(expanded);
    }
    if legacy_sandbox {
        log::info!(
            "ensure_workspace_at_run_start: legacy session sandbox conversation_id={conversation_id} path={expanded}; using default workspace"
        );
    }
    let path = crate::user_data_paths::default_session_workspace(session_user_id, conversation_id)?;
    log::debug!(
        "ensure_workspace_at_run_start: default workspace conversation_id={conversation_id}: {}",
        path.display()
    );
    Ok(path.display().to_string())
}

#[cfg(test)]
mod skill_injection_tests {
    use super::plan_skill_injection_update;

    fn skill_block(name: &str, path: &str, body: &str) -> String {
        crate::skills::inject::format_skill_block(name, Some(path), body)
    }

    /// 普通消息（无旧块、无新块）：不写 bubbleText、不判定变化（不落库 / 不发事件）。
    #[test]
    fn ordinary_message_does_not_write_bubble_text() {
        let update = plan_skill_injection_update("你好", false, &[], "你好", None);
        assert_eq!(update.next_content, "你好");
        assert_eq!(update.bubble_text, None);
        assert!(!update.content_changed);
        assert!(!update.bindings_changed);
    }

    /// 旧 `<skill>` 块已在顶部剥掉：即使本轮没有新块，也要判定为 changed（落库 + 通知前端）。
    #[test]
    fn removed_old_skill_block_still_counts_as_changed() {
        let blocks: Vec<String> = Vec::new();
        let update = plan_skill_injection_update("用户原文", true, &blocks, "用户原文", None);
        assert_eq!(update.next_content, "用户原文");
        assert_eq!(update.bubble_text.as_deref(), Some("用户原文"));
        assert!(update.content_changed);
        assert!(update.bindings_changed);
    }

    /// 重试带附件 + 技能：旧 content 里的 `MEDIA:` 标记不进 bubbleText。
    #[test]
    fn retry_with_attachment_bubble_text_strips_media_marker() {
        let file = std::env::temp_dir().join(format!(
            "pointer-skill-inject-retry-{}.png",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&file, b"test").expect("write temp media file");
        let _session = crate::test_support::bind_user_home("skill-inject-test", &std::env::temp_dir());
        let path = file.display().to_string();
        let block = skill_block("demo", "/skills/demo/SKILL.md", "body");
        let original = format!("帮我重试\n\nMEDIA:{path}?attachmentId=abc123\n\n{block}");
        let base = crate::skills::inject::strip_trailing_skill_blocks(&original).to_string();
        assert!(base.contains("MEDIA:"), "base should still carry the marker");
        let bubble_base = crate::media::strip_outbound_media_markers(&base);
        assert_eq!(bubble_base, "帮我重试");
        let update = plan_skill_injection_update(&base, true, &[], &bubble_base, None);
        let bubble = update.bubble_text.expect("skill-related turn writes bubbleText");
        assert_eq!(bubble, "帮我重试");
        assert!(!bubble.contains("MEDIA:"));
        assert!(update.bindings_changed);
        let _ = std::fs::remove_file(&file);
    }

    /// 新注入 `<skill>` 块：正文追加块，bubbleText 只留用户原文（空原文也写，清掉旧 bubbleText）。
    #[test]
    fn injected_skill_block_sets_empty_bubble_text_to_clear_old() {
        let blocks = vec![skill_block("demo", "/skills/demo/SKILL.md", "body")];
        let before = "看下技能\n\nMEDIA:/tmp/x.png".to_string();
        let update = plan_skill_injection_update(
            &before,
            false,
            &blocks,
            "",
            Some("旧 bubbleText"),
        );
        assert!(update.next_content.starts_with(&before));
        assert!(update.next_content.contains("<skill>"));
        assert_eq!(update.bubble_text.as_deref(), Some(""));
        assert!(update.content_changed);
        assert!(update.bindings_changed);
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::{
        choose_main_task_board_store_key, ensure_workspace_at_run_start, resolve_run_workspace,
    };
    use crate::chat_service::app_state::AppState;
    use crate::models::ChatMessage;
    use std::path::Path;

    fn user_message(id: &str, content: &str) -> ChatMessage {
        let mut message = ChatMessage::user_text(content);
        message.id = id.to_string();
        message
    }

    fn seed_conversation_meta(
        id: &str,
        workspace_root: &str,
        workspace_inherit_disabled: bool,
    ) {
        let meta = crate::models::ConversationMeta {
            id: id.to_string(),
            title: "workspace test".into(),
            created_at: 0,
            updated_at: 0,
            is_pinned: false,
            skill_ids: vec![],
            tool_rounds_used: 0,
            computer_monitor_id: None,
            project_id: None,
            workspace_root: workspace_root.to_string(),
            workspace_user_set: false,
            workspace_inherit_disabled,
            lead_agent_id: crate::agents::DEFAULT_LEAD_AGENT_ID.to_string(),
            performance_mode: None,
            message_count: 0,
            preview: String::new(),
            session_user_id: "u-workspace-test".to_string(),
        };
        crate::conversation_store::global_store()
            .expect("global conversation store")
            .save_meta_all(&[meta])
            .expect("seed conversation meta");
    }

    /// app data 不可用时，「是不是旧沙箱工作区」无从判断——不能当成「不是」。
    #[test]
    fn workspace_start_check_reports_unavailable_app_data_instead_of_project() {
        let _unavailable = crate::storage::TestAppDataUnavailable::set();
        let error = ensure_workspace_at_run_start("conv-unavailable", "/tmp/some-project", "u")
            .expect_err("unavailable app data must be an error, not a plain workspace");
        assert!(
            format!("{error:#}").contains("无法获取数据目录"),
            "unexpected error: {error:#}"
        );
    }

    /// Legacy `session-sandboxes/...` records must resolve to the new default
    /// workspace instead of being recreated.
    #[test]
    fn legacy_sandbox_workspace_falls_back_to_default_workspace() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
// 断言的是**容器档位**的 per-user 目录与按用户隔离（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);

        let legacy = crate::session_sandbox::SessionSandbox::default_path(
            "conv-legacy-ws",
            "portal:fanwei1",
        )
        .unwrap();
        let resolved = resolve_run_workspace(
            "conv-legacy-ws",
            &legacy.display().to_string(),
            "portal:fanwei1",
        )
        .unwrap();

        let normalized = resolved.replace('\\', "/");
        assert_eq!(
            normalized, "~/.pointer/workspaces/default",
            "legacy sandbox must fall back to the default workspace in contract form"
        );
        // 展开后就是容器里的默认项目（guest home 下那一份）。
        let guest = crate::user_data_paths::expand_workspace_for_tier(
            crate::env::provider::Tier::Headless,
            &resolved,
        )
        .unwrap();
        assert_eq!(
            guest,
            Path::new(crate::env::mounts::GUEST_DEFAULT_WORKSPACE),
            "unexpected default workspace: {}",
            guest.display()
        );
        assert!(!normalized.contains("session-sandboxes"));
        assert!(!legacy.exists(), "legacy sandbox must not be recreated");
    }

    /// 存 `~/...` 后解析出真实目录：local 与容器各自展开正确。
    #[test]
    fn stored_home_contract_resolves_to_real_workspace() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let host_home = temp.path().join("host-home");
        let _home = crate::storage::TestPointerHome::set(host_home.join(".pointer"));

        // local：`~` 展开成宿主家目录。
        {
            let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Local);
            let dir = host_home.join(".pointer/workspaces/demo");
            std::fs::create_dir_all(&dir).unwrap();
            let resolved = resolve_run_workspace(
                "conv-contract-local",
                "~/.pointer/workspaces/demo",
                "u-contract",
            )
            .unwrap();
            assert_eq!(resolved, "~/.pointer/workspaces/demo");
            let ensured =
                ensure_workspace_at_run_start("conv-contract-local", &resolved, "u-contract")
                    .unwrap();
            assert_eq!(Path::new(&ensured), dir);
        }

        // 容器：同一份字符串展开成 guest home。
        {
            let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
            let resolved = resolve_run_workspace(
                "conv-contract-headless",
                "~/.pointer/workspaces/demo",
                "u-contract",
            )
            .unwrap();
            assert_eq!(resolved, "~/.pointer/workspaces/demo");
            let ensured =
                ensure_workspace_at_run_start("conv-contract-headless", &resolved, "u-contract")
                    .unwrap();
            assert_eq!(ensured, "/home/pointer/.pointer/workspaces/demo");
        }

        crate::storage::clear_test_app_data_dir();
    }

    #[test]
    fn stored_project_workspace_root_wins_without_legacy_flags() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Local);
        let project = tempfile::tempdir().unwrap();
        let project_root = project.path().join("project");
        std::fs::create_dir_all(&project_root).unwrap();
        let conv_id = "conv-stored-project-workspace";
        seed_conversation_meta(conv_id, &project_root.display().to_string(), true);

        let resolved = resolve_run_workspace(conv_id, "", "u-workspace-test").unwrap();

        assert_eq!(resolved, project_root.display().to_string());
    }

    #[test]
    fn empty_workspace_root_falls_back_to_default_workspace() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let conv_id = "conv-empty-workspace";
        seed_conversation_meta(conv_id, "", false);

        let resolved = resolve_run_workspace(conv_id, "", "u-workspace-test").unwrap();

        assert_eq!(resolved.replace('\\', "/"), "~/.pointer/workspaces/default");
    }

    #[test]
    fn main_task_board_key_binds_triggering_user_message() {
        let state = AppState::new();
        let history = vec![user_message("u-trigger", "start")];

        let key = choose_main_task_board_store_key(&state, "conv-bind", &history);

        assert_eq!(
            key,
            crate::task_board::main_turn_task_board_store_key("conv-bind", "u-trigger")
        );
        assert_eq!(
            state
                .get_main_task_board_anchor("conv-bind", &key)
                .as_deref(),
            Some("u-trigger")
        );
    }

    #[test]
    fn reused_parent_board_keeps_originating_user_message() {
        let state = AppState::new();
        let original = vec![user_message("u-original", "start")];
        let key = choose_main_task_board_store_key(&state, "conv-resume", &original);
        // A board that can be resumed has content. An empty placeholder key is
        // dropped on read now (see `placeholder_active_key_without_board_falls_back_to_real_board`),
        // so seeding the document is what makes this a real resume.
        state
            .task_board_store
            .apply(
                &key,
                "init",
                &serde_json::json!({
                    "goal": "resume me",
                    "items": [{"id": "m1", "title": "A", "status": "pending"}]
                }),
            )
            .expect("init board");
        let resumed = vec![
            user_message("u-original", "start"),
            user_message("u-resume", "continue"),
        ];

        let reused = choose_main_task_board_store_key(&state, "conv-resume", &resumed);

        assert_eq!(reused, key);
        assert_eq!(
            state
                .get_main_task_board_anchor("conv-resume", &key)
                .as_deref(),
            Some("u-original")
        );
    }

    /// Rows all done but the model never called `task_board_finalize`: the next
    /// user turn must open a new board instead of appending to a finished one.
    #[test]
    fn finished_rows_open_a_new_board_without_finalize() {
        let state = AppState::new();
        let conv = "conv-done-rows";
        let first = vec![user_message("u-a", "开始迁移")];
        let key = choose_main_task_board_store_key(&state, conv, &first);
        state
            .task_board_store
            .apply(
                &key,
                "init",
                &serde_json::json!({
                    "goal": "迁移",
                    "items": [{"id": "m1", "title": "A", "status": "done"}]
                }),
            )
            .expect("init board");

        let next = vec![
            user_message("u-a", "开始迁移"),
            user_message("u-b", "看看充值记录为什么记成赠送"),
        ];
        let next_key = choose_main_task_board_store_key(&state, conv, &next);

        assert_eq!(
            next_key,
            crate::task_board::main_turn_task_board_store_key(conv, "u-b")
        );
        assert_eq!(
            state.get_main_task_board_anchor(conv, &next_key).as_deref(),
            Some("u-b")
        );
    }

}
