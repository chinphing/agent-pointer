//! Session entry: cancel registration, `run_chat_inner`, `Done` / error streaming.

use crate::dispatcher::TriggerSource;
use crate::models::{ChatMessage, Role, StreamEvent};
use crate::observability::{capture_truncate, CAPTURE_MAX_BYTES};
use crate::provider::OpenAIProvider;
use anyhow::Result;
use std::backtrace::Backtrace;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use uuid::Uuid;

use super::app_state::AppState;
use super::emit::emit;
use super::session_model::prepare_session_llm_settings;
use super::StreamTx;

fn assistant_stream_started(before: &[ChatMessage], after: &[ChatMessage]) -> bool {
    let before_ids: std::collections::HashSet<&str> =
        before.iter().map(|m| m.id.as_str()).collect();
    for m in after {
        if !matches!(m.role, Role::Assistant) {
            continue;
        }
        let is_new = !before_ids.contains(m.id.as_str());
        let has_body = !m.content.trim().is_empty()
            || m.reasoning.as_ref().is_some_and(|r| !r.trim().is_empty())
            || m.tool_calls.as_ref().is_some_and(|t| !t.is_empty());
        let streaming = m.status == "streaming" || m.status == "pending";
        if is_new && (has_body || streaming) {
            return true;
        }
        if !is_new && has_body {
            // Existing assistant row gained content during this turn.
            if let Some(old) = before.iter().find(|x| x.id == m.id) {
                let tools_changed = old.tool_calls.as_ref().map(|t| t.len()).unwrap_or(0)
                    != m.tool_calls.as_ref().map(|t| t.len()).unwrap_or(0);
                if old.content != m.content || old.reasoning != m.reasoning || tools_changed {
                    return true;
                }
            }
        }
    }
    false
}

/// Last user message content for run-span input capture (trace only).
fn last_user_message_content(history: &[ChatMessage]) -> Option<String> {
    history
        .iter()
        .rev()
        .find(|m| matches!(m.role, Role::User))
        .map(|m| m.content.clone())
}

/// Last non-empty assistant reply for run-span output capture (trace only).
fn last_assistant_reply_content(history: &[ChatMessage]) -> Option<String> {
    history
        .iter()
        .rev()
        .find(|m| matches!(m.role, Role::Assistant) && !m.content.trim().is_empty())
        .map(|m| m.content.clone())
}

/// How a lead chat run ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRunOutcome {
    Completed,
    Cancelled,
}

pub async fn run_chat(
    stream: StreamTx,
    state: Arc<AppState>,
    conversation_id: String,
    mut history: Vec<ChatMessage>,
    agent_skill_state: crate::models::AgentSkillState,
    lead_agent_id_override: Option<String>,
    performance_mode_override: Option<String>,
    tool_rounds_used_single_start: u32,
    workspace_root: String,
    _workspace_inherit_disabled: Option<bool>,
    trigger_source: Option<TriggerSource>,
    im_auto_deliver: bool,
    run_id: Option<String>,
    turn_summons: Option<crate::chat_service::app_state::SessionSummons>,
) -> Result<ChatRunOutcome> {
    // 本轮 AI 工作区间起点（排除前端 dispatch / 排队 / 网络传输），Done 事件携带。
    let run_started_at_ms = super::util::now_ms();
    // 空闲清扫要能看见「这一轮在跑」：IM 通道等入口直接调 `run_chat`、不经
    // `RunDispatcher`，只在 dispatcher 登记会漏掉。guard 随函数返回掉落
    // （正常结束 / early return / panic 都算）。
    let _turn = crate::run_activity::TurnGuard::enter(&conversation_id);
    // 技能启用解析不在这里做：此刻线程槽和回合快照都还没有身份，读用户设置只会
    // 落到「无归属默认值」。真正的解析在 `run_chat_turn` 拿到会话行
    // `session_user_id` 之后（见 session_inner.rs）。这里只透传请求里的原始值，
    // 交互聊天通常为空，测试可以直接注入。
    // Filled with the lead's resolved skill ids after build_plan (for inherit/import).
    let mut enabled_skill_ids: Vec<String> = Vec::new();
    log::info!(
        "run_chat start conversation_id={} incoming_history_messages={} agent_skill_state={} lead_agent_id_override={:?} tool_rounds_used_single_start={} trigger_source={:?} im_auto_deliver={}",
        conversation_id,
        history.len(),
        agent_skill_state.len(),
        lead_agent_id_override,
        tool_rounds_used_single_start,
        trigger_source,
        im_auto_deliver,
    );

    // Keep scoped rows on the incoming buffer so `prepare_lead_history` can
    // `append_missing` them. Working-set reload drops scoped for the LLM.
    state.touch_activity();

    let cancel = CancellationToken::new();
    state
        .cancels
        .lock()
        .insert(conversation_id.clone(), cancel.clone());

    // Do not await precompress — send path stays non-blocking. Busy precompress
    // enqueues splice for idle apply after this turn.

    let transcript_session =
        match crate::conversation_transcript::ConversationTranscriptSession::begin(
            &conversation_id,
            &mut history,
        ) {
            Ok(session) => Some(session),
            Err(e) => {
                log::warn!(
                    "run_chat: transcript begin failed conversation_id={}: {e:#}",
                    conversation_id
                );
                super::conversation_persist::append_missing(&conversation_id, &history);
                None
            }
        };

    // Anchor of this turn, resolved once from the incoming history and kept for
    // the whole run: the finished span must land on the message that *started*
    // this run. Resolving it again at the end would let a force-send (the next
    // turn's user message is already in `history`) charge this run's span to the
    // following turn.
    let turn_anchor_id = crate::task_board::latest_real_user_message_id(&history);
    if let Some(turn_id) = turn_anchor_id.as_deref() {
        crate::turn_file_baseline::remember_active_turn_id(&conversation_id, turn_id);
    } else {
        log::warn!(
            "run_chat: no real lead user message to pin turn id conversation_id={conversation_id}"
        );
    }

    let run_id = run_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let mut run_span: Option<crate::observability::TraceEvent> = {
        let mut span = crate::observability::TraceEvent::new(
            run_id.clone(),
            "run-root",
            crate::observability::SpanKind::Run,
            "run",
        );
        span.conversation_id = conversation_id.clone();
        span.run_id = run_id.clone();
        if let Some(user_msg) = last_user_message_content(&history) {
            span.input = Some(capture_truncate(
                serde_json::Value::String(user_msg),
                CAPTURE_MAX_BYTES,
            ));
        }
        Some(span)
    };
    let mut consumed_single = 0u32;
    let run_req = super::context::ChatRunRequest {
        lead_agent_id_override: lead_agent_id_override.clone(),
        performance_mode_override: performance_mode_override.clone(),
        agent_skill_state: agent_skill_state.clone(),
        tool_rounds_used_single_start,
        workspace_root: workspace_root.clone(),
        run_id: run_id.clone(),
        trigger_source,
        im_auto_deliver,
        turn_summons,
    };
    let history_before = history.clone();
    let mut run_ctx = super::context::ChatRunContext {
        stream: stream.clone(),
        state: state.clone(),
        conversation_id: &conversation_id,
        history: &mut history,
        enabled_skill_ids: &mut enabled_skill_ids,
        consumed_single: &mut consumed_single,
        cancel: cancel.clone(),
    };
    let mut result = super::session_inner::run_chat_inner(&mut run_ctx, &run_req).await;

    // Overflow → sync compress once → retry same turn if no assistant stream yet.
    if let Err(err) = &result {
        if crate::context_compression::is_context_overflow_error(err) {
            let settings = state.effective_settings();
            let started = assistant_stream_started(&history_before, &history);
            log::warn!(
                    "run_chat: context overflow conversation_id={} assistant_stream_started={} err={err:#}",
                    conversation_id,
                    started
                );
            crate::context_compression::discard_pending_compression(&conversation_id);
            let session_snap =
                crate::context_compression::session_llm_for_conversation(&conversation_id);
            let overflow_scope = session_snap.as_ref().and_then(|s| s.agent_scope.clone());
            let (llm_settings, api_key) = if let Some(snap) = session_snap {
                (snap.settings, snap.api_key)
            } else {
                let mut llm_settings = settings.clone();
                let api_key = prepare_session_llm_settings(
                    &mut llm_settings,
                    lead_agent_id_override.as_deref(),
                    performance_mode_override.as_deref(),
                );
                crate::context_compression::remember_session_llm(
                    &conversation_id,
                    &llm_settings,
                    &api_key,
                    None,
                );
                (llm_settings, api_key)
            };
            crate::context_compression::remember_model_context_window_from_error(
                &llm_settings,
                &err.to_string(),
            );
            if !api_key.trim().is_empty() {
                let provider = OpenAIProvider::new(llm_settings.clone(), api_key);
                let last_api = crate::conversation_store::global_store()
                    .ok()
                    .and_then(|store| {
                        store
                            .get_last_lead_prompt_tokens(&conversation_id)
                            .ok()
                            .flatten()
                    });
                let lead_role = lead_agent_id_override
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        let id = llm_settings.lead_agent_id.trim();
                        if id.is_empty() {
                            None
                        } else {
                            Some(id.to_string())
                        }
                    })
                    .unwrap_or_else(|| crate::agents::DEFAULT_AGENT_ID.to_string());
                let ui_scope = overflow_scope.unwrap_or_else(|| {
                    crate::agent_instance_scope::AgentInstanceScope::new(
                        run_id.clone(),
                        conversation_id.clone(),
                        lead_role,
                    )
                });
                let ui = crate::context_compression::CompressionUiContext::main(ui_scope);
                let locale = state.ui_locale();
                emit(
                    &stream,
                    StreamEvent::UiToast {
                        conversation_id: conversation_id.clone(),
                        message: if started {
                            crate::i18n::t(locale, "toast.contextOverflowCompressLater")
                        } else {
                            crate::i18n::t(locale, "toast.contextOverflowCompressRetry")
                        },
                        level: "warning".into(),
                    },
                );
                let compressed = crate::context_compression::recover_history_after_overflow(
                    &mut history,
                    &llm_settings,
                    &provider,
                    &conversation_id,
                    &stream,
                    cancel.clone(),
                    ui,
                    last_api,
                )
                .await;
                if compressed {
                    if let Err(e) = state
                        .memory_store
                        .reload_snapshot_for_conversation(&conversation_id)
                    {
                        log::warn!("memory: reload after overflow recover failed: {e:#}");
                    }
                }
                if compressed && !started && !cancel.is_cancelled() {
                    log::info!(
                        "run_chat: retrying after overflow compress conversation_id={}",
                        conversation_id
                    );
                    enabled_skill_ids.clear();
                    consumed_single = 0;
                    let mut retry_ctx = super::context::ChatRunContext {
                        stream: stream.clone(),
                        state: state.clone(),
                        conversation_id: &conversation_id,
                        history: &mut history,
                        enabled_skill_ids: &mut enabled_skill_ids,
                        consumed_single: &mut consumed_single,
                        cancel: cancel.clone(),
                    };
                    result = super::session_inner::run_chat_inner(&mut retry_ctx, &run_req).await;
                } else if !compressed && !started {
                    log::warn!(
                        "run_chat: overflow but recover did not shrink history conversation_id={}",
                        conversation_id
                    );
                    emit(
                        &stream,
                        StreamEvent::UiToast {
                            conversation_id: conversation_id.clone(),
                            message: crate::i18n::t(
                                state.ui_locale(),
                                "toast.contextOverflowUnrecoverable",
                            ),
                            level: "error".into(),
                        },
                    );
                }
            }
        }
    }

    // Strip images_base64 from all messages after each chat round.
    // These base64 payloads (screenshots from computer agent) are wire-only and
    // can be 500 KB–2 MB each. Keeping them in the history Vec across turns
    // causes unbounded memory growth in long-running sessions.
    crate::chat_service::util::strip_images_from_history(&mut history);

    super::deferred_token_finalize::on_parent_run_finished(
        &state,
        &run_id,
        &conversation_id,
        &history,
    )
    .await;

    if let Some(session) = transcript_session.as_ref() {
        crate::conversation_transcript::ConversationTranscriptSession::end(&history, session);
    } else {
        super::conversation_persist::append_missing(&conversation_id, &history);
    }

    let was_cancelled = cancel.is_cancelled();
    state.cancels.lock().remove(&conversation_id);

    // Idle: apply any precompress splice queued while this turn was active.
    // 不能 `?` 上抛：这是回合收尾的旁路动作，提前返回会跳过下面的失败事件上报、
    // tool_rounds 落库、task board finalize 和 run span 收尾。失败只记日志（缺会话库 /
    // 缺身份 = 本次 splice 没应用，不当作「没有待应用压缩」）。
    if let Err(err) =
        crate::context_compression::try_apply_pending_compression(&state, &conversation_id)
    {
        log::warn!(
            "context_compress: pending apply failed conversation_id={conversation_id}: {err:#}"
        );
    }

    let outcome: Result<ChatRunOutcome> = match result {
        Ok(()) => Ok(ChatRunOutcome::Completed),
        Err(err) if was_cancelled => {
            log::info!(
                "run_chat cancelled conversation_id={} error={:#}",
                conversation_id,
                err
            );
            let (_, message_id) = super::emit::chat_run_error_parts(&err);
            emit(
                &stream,
                StreamEvent::Cancelled {
                    conversation_id: conversation_id.clone(),
                    message_id,
                },
            );
            log::info!(
                "run_chat emitted StreamEvent::Cancelled conversation_id={}",
                conversation_id
            );
            Ok(ChatRunOutcome::Cancelled)
        }
        Err(err) => {
            // Root cause is in `err` (often an HTTP/API message). `Backtrace::capture()` here only
            // shows the async poll point (e.g. chat_service + tokio), not the failing await site.
            log::error!(
                "run_chat failed conversation_id={} error={:#}",
                conversation_id,
                err
            );
            log::debug!(
                "run_chat failure poll-point backtrace (for deep debugging):\n{}",
                Backtrace::capture()
            );
            let (message, message_id) = super::emit::chat_run_error_parts(&err);
            emit(
                &stream,
                StreamEvent::Error {
                    conversation_id: conversation_id.clone(),
                    message_id,
                    message,
                },
            );
            log::info!(
                "run_chat emitted StreamEvent::Error conversation_id={} message_len_chars={}",
                conversation_id,
                err.to_string().chars().count(),
            );
            Err(err)
        }
    };
    let run_completed = matches!(outcome, Ok(ChatRunOutcome::Completed));
    // 回合结束时快照可能已卸载，不能靠 thread-local / 快照取身份：
    // 用本会话的 owner 显式解析，否则拿到默认值（`maxToolRounds` 变 5000）。
    let max_tr = state
        .effective_settings_for_session(&conversation_id)
        .max_tool_rounds;
    // Persist per-turn consumption only; the cap is evaluated from the latest
    // user prompt (each run_chat starts a fresh budget at 0).
    super::conversation_persist::patch_tool_rounds(
        &conversation_id,
        consumed_single,
        super::util::now_ms(),
    );
    let main_store_key = state
        .get_active_main_task_board_key(&conversation_id)
        .unwrap_or_else(|| conversation_id.clone());
    if run_completed
        && crate::task_board::maybe_auto_finalize_if_complete(
            &state.task_board_store,
            &main_store_key,
        )
    {
        let doc = state.task_board_store.document(&main_store_key);
        let anchor_message_id = state.get_main_task_board_anchor(&conversation_id, &main_store_key);
        super::emit::emit_task_board_updated(
            &stream,
            &conversation_id,
            &main_store_key,
            anchor_message_id,
            doc.to_value(),
        );
    }
    let run_finished_at_ms = super::util::now_ms();
    // Persist the turn's authoritative span on its anchor message. The
    // transcript is already written above, so the row exists; the frontend's
    // Done handler keeps the same span in memory for the current session and
    // falls back to this column after a reload.
    if let Some(anchor_id) = turn_anchor_id.as_deref() {
        let elapsed_ms = run_finished_at_ms.saturating_sub(run_started_at_ms);
        match crate::conversation_store::global_store()
            .and_then(|store| store.set_turn_elapsed_ms(&conversation_id, anchor_id, elapsed_ms))
        {
            Ok(true) => log::info!(
                "run_chat: recorded turn_elapsed_ms={elapsed_ms} conversation_id={conversation_id} message_id={anchor_id}"
            ),
            Ok(false) => log::warn!(
                "run_chat: turn_elapsed_ms not recorded (missing row or already set) conversation_id={conversation_id} message_id={anchor_id} elapsed_ms={elapsed_ms}"
            ),
            Err(e) => log::warn!(
                "run_chat: turn_elapsed_ms write failed conversation_id={conversation_id} message_id={anchor_id}: {e:#}"
            ),
        }
    }
    let run_outcome_label = match &outcome {
        Ok(ChatRunOutcome::Completed) => "Completed",
        Ok(ChatRunOutcome::Cancelled) => "Cancelled",
        Err(_) => "Err",
    };
    log::info!(
        "run_chat conversation end: emitting StreamEvent::Done conversation_id={} run_outcome={} history_messages_final={} consumed_this_run_single={} max_tool_rounds_attached={} started_at_ms={} finished_at_ms={} elapsed_ms={}",
        conversation_id,
        run_outcome_label,
        history.len(),
        consumed_single,
        max_tr,
        run_started_at_ms,
        run_finished_at_ms,
        run_finished_at_ms.saturating_sub(run_started_at_ms),
    );
    let background_running = state.jobs.running_count_for_conversation(&conversation_id);
    log::info!(
        "run_chat conversation end: background job occupancy conversation_id={} running_count={background_running}",
        conversation_id
    );
    super::run_subagent_delegation::emit_background_jobs(&stream, &conversation_id, &state.jobs);
    emit(
        &stream,
        StreamEvent::Done {
            conversation_id: conversation_id.clone(),
            tool_rounds_used_total: Some(consumed_single),
            max_tool_rounds: Some(max_tr),
            started_at_ms: Some(run_started_at_ms),
            finished_at_ms: Some(run_finished_at_ms),
            background_running_count: Some(background_running as u32),
        },
    );
    log::info!(
        "run_chat finished after Done emit run_outcome={}",
        run_outcome_label,
    );
    // Soft-threshold background compress while the user is idle / composing.
    if run_completed {
        crate::context_compression::maybe_spawn_precompress(state.clone(), conversation_id);
    }
    if let Some(mut span) = run_span.take() {
        match &outcome {
            Err(err) => span.set_error("run_failed", err.to_string()),
            Ok(ChatRunOutcome::Cancelled) => span.set_error("run_cancelled", "cancelled"),
            Ok(ChatRunOutcome::Completed) => {}
        }
        if let Some(reply) = last_assistant_reply_content(&history) {
            span.output = Some(capture_truncate(
                serde_json::Value::String(reply),
                CAPTURE_MAX_BYTES,
            ));
        }
        span.end();
        state.trace_bus.emit(span);
    }
    outcome
}

#[cfg(test)]
mod run_span_capture_tests {
    use super::*;

    fn user(content: &str) -> ChatMessage {
        ChatMessage::user_text(content)
    }

    fn assistant(content: &str) -> ChatMessage {
        let mut m = ChatMessage::user_text(content);
        m.role = Role::Assistant;
        m
    }

    #[test]
    fn last_user_message_content_picks_last_user() {
        let history = vec![
            user("first"),
            assistant("a1"),
            user("second"),
            assistant("a2"),
        ];
        assert_eq!(
            last_user_message_content(&history).as_deref(),
            Some("second")
        );
        // No user message -> None.
        assert!(last_user_message_content(&[assistant("only")]).is_none());
        assert!(last_user_message_content(&[]).is_none());
    }

    #[test]
    fn last_assistant_reply_content_skips_empty() {
        let history = vec![user("q"), assistant("real reply"), assistant("")];
        assert_eq!(
            last_assistant_reply_content(&history).as_deref(),
            Some("real reply")
        );
        // All assistant empty -> None.
        assert!(last_assistant_reply_content(&[user("q"), assistant("  ")]).is_none());
        assert!(last_assistant_reply_content(&[]).is_none());
    }
}
