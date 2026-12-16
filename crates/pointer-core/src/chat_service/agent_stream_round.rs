//! Shared `stream_chat` round: drain `ProviderEvent`s and collect assistant output.

use crate::json_tool_caller::JsonToolFinishDiagnostics;
use crate::llm_token_stats::{ChatLlmTokenSession, ConversationLlmStats, LlmUsageSnapshot};
use crate::models::{StreamEvent, ToolCall};
use crate::provider::ProviderEvent;
use crate::tools::parse_tool_call_arguments;
use std::collections::HashSet;
use tokio_util::sync::CancellationToken;

use super::app_state::AppState;
use super::emit::{emit, trace_id_opt};
use super::util::tool_display_stream_fields;
use super::StreamTx;

const TOOL_ARGS_LOG_MAX_CHARS: usize = 400;

/// Collected output from one provider stream round (lead or sub-agent).
#[derive(Debug)]
pub(super) struct StreamRoundBuffers {
    pub raw_content_buf: String,
    pub reasoning_buf: String,
    /// Reasoning characters seen this round, counted **regardless** of whether
    /// reasoning is persisted (`reasoning_in_messages`). Used to tell a
    /// reasoning-only `finish_reason=length` stop from a real payload truncation.
    pub reasoning_chars: usize,
    pub final_tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
    pub json_finish_diag: JsonToolFinishDiagnostics,
    pub xml_thoughts: Option<String>,
}

impl Default for StreamRoundBuffers {
    fn default() -> Self {
        Self {
            raw_content_buf: String::new(),
            reasoning_buf: String::new(),
            reasoning_chars: 0,
            final_tool_calls: Vec::new(),
            finish_reason: String::from("stop"),
            json_finish_diag: JsonToolFinishDiagnostics::default(),
            xml_thoughts: None,
        }
    }
}

pub(super) enum LlmRoundRecorder<'a> {
    TokenSession {
        session: &'a mut ChatLlmTokenSession,
        source: &'static str,
    },
    Scoped {
        stats: &'a mut ConversationLlmStats,
        scope: &'a crate::agent_instance_scope::AgentInstanceScope,
        source: &'static str,
    },
}

impl LlmRoundRecorder<'_> {
    fn record(&mut self, usage: Option<&LlmUsageSnapshot>, model: Option<&str>) {
        match self {
            LlmRoundRecorder::TokenSession { session, source } => {
                session
                    .stats
                    .record_llm_round(&session.lead_scope, usage, model, source);
                if let Some(u) = usage {
                    if let Err(e) = crate::conversation_store::global_store().and_then(|store| {
                        store.set_last_lead_prompt_tokens(
                            &session.lead_scope.conversation_id,
                            Some(u.prompt_tokens),
                        )
                    }) {
                        log::warn!(
                            "conversation_store: set_last_lead_prompt_tokens failed conversation_id={}: {e}",
                            session.lead_scope.conversation_id
                        );
                    }
                }
            }
            LlmRoundRecorder::Scoped {
                stats,
                scope,
                source,
            } => {
                stats.record_llm_round(scope, usage, model, source);
            }
        }
    }
}

/// How to emit streaming assistant text to the UI.
pub(super) enum ContentDeltaMode<'a> {
    /// Lead single-agent turn: raw + visible deltas on `assistant_id`.
    LeadMessage {
        stream: &'a StreamTx,
        message_id: String,
    },
    /// Sub-agent spawned by `run_subagent`: UI routed by `trace_id` (no trace.content streaming).
    SubAgentTrace {
        trace_id: String,
        scoped_message_id: String,
    },
}

pub(super) async fn drain_provider_events(
    rx: &mut tokio::sync::mpsc::Receiver<ProviderEvent>,
    state: &AppState,
    conversation_id: &str,
    workspace_root: &str,
    message_id: &str,
    _reasoning_in_messages: bool,
    content_mode: ContentDeltaMode<'_>,
    llm_recorder: &mut LlmRoundRecorder<'_>,
    stream: &StreamTx,
    buffers: &mut StreamRoundBuffers,
    cancel: CancellationToken,
) {
    let (sub_trace_id, sub_scoped_message_id) = match &content_mode {
        ContentDeltaMode::LeadMessage { .. } => (None, None),
        ContentDeltaMode::SubAgentTrace {
            trace_id,
            scoped_message_id,
        } => (Some(trace_id.as_str()), Some(scoped_message_id.as_str())),
    };
    let mut streamed_tool_call_ids: HashSet<String> = HashSet::new();

    loop {
        let ev = tokio::select! {
            ev = rx.recv() => ev,
            _ = cancel.cancelled() => None,
        };
        let Some(ev) = ev else {
            break;
        };
        match ev {
            ProviderEvent::ContentDelta(delta) => {
                buffers.raw_content_buf.push_str(&delta);
                match &content_mode {
                    ContentDeltaMode::LeadMessage { stream, message_id } => {
                        emit(
                            stream,
                            StreamEvent::RawContentDelta {
                                message_id: message_id.clone(),
                                text: delta.clone(),
                                trace_id: None,
                                scoped_message_id: None,
                            },
                        );
                        emit(
                            stream,
                            StreamEvent::Delta {
                                message_id: message_id.clone(),
                                text: delta,
                            },
                        );
                    }
                    ContentDeltaMode::SubAgentTrace {
                        trace_id,
                        scoped_message_id,
                    } => {
                        emit(
                            stream,
                            StreamEvent::RawContentDelta {
                                message_id: message_id.to_string(),
                                text: delta,
                                trace_id: trace_id_opt(Some(trace_id.as_str())),
                                scoped_message_id: trace_id_opt(Some(scoped_message_id.as_str())),
                            },
                        );
                    }
                }
            }
            ProviderEvent::ReasoningDelta(delta) => {
                buffers.reasoning_chars += delta.chars().count();
                // Always accumulate: this buffer is what gets persisted to
                // `payload.reasoning`. Whether the text is echoed back to the
                // model on the next request is a separate decision made in
                // `make_openai_messages_with_inject`, so it must not gate
                // storage — a run that is never replayed still has to be
                // diagnosable after the fact.
                buffers.reasoning_buf.push_str(&delta);
                emit(
                    stream,
                    StreamEvent::ReasoningDelta {
                        message_id: message_id.to_string(),
                        text: delta,
                        trace_id: trace_id_opt(sub_trace_id),
                        scoped_message_id: trace_id_opt(sub_scoped_message_id),
                    },
                );
            }
            ProviderEvent::ToolCallStart { id, name, .. } => {
                let display = state
                    .tools
                    .format_display_for(
                        &name,
                        &parse_tool_call_arguments(""),
                        state.ui_locale(),
                    );
                let (display_label, display_summary) = tool_display_stream_fields(&display);
                log_tool_call_parsed_block("start", message_id, sub_trace_id, &id, &name, None);
                emit(
                    stream,
                    StreamEvent::ToolCallStart {
                        message_id: message_id.to_string(),
                        tool_call: ToolCall {
                            id,
                            name: name.clone(),
                            arguments: String::new(),
                            status: "pending".into(),
                            result: None,
                            error: None,
                            duration_ms: None,
                            risk_level: state
                                .tools
                                .tool_risk_level_for_invocation(
                                    &name,
                                    &parse_tool_call_arguments(""),
                                )
                                .or(Some("low".into())),
                            display_label,
                            display_summary,
                            resolved_arguments: None,
                        },
                        trace_id: trace_id_opt(sub_trace_id),
                        scoped_message_id: trace_id_opt(sub_scoped_message_id),
                    },
                );
            }
            ProviderEvent::ToolCallArgsDelta {
                tool_call_id, args, ..
            } => {
                emit(
                    stream,
                    StreamEvent::ToolCallArgsDelta {
                        message_id: message_id.to_string(),
                        tool_call_id,
                        args_delta: args,
                        trace_id: trace_id_opt(sub_trace_id),
                        scoped_message_id: trace_id_opt(sub_scoped_message_id),
                    },
                );
            }
            ProviderEvent::JsonToolStreamingReady { tool_calls, .. } => {
                emit_tool_starts(
                    stream,
                    message_id,
                    state,
                    conversation_id,
                    workspace_root,
                    &tool_calls,
                    &mut streamed_tool_call_ids,
                    sub_trace_id,
                    sub_scoped_message_id,
                    true,
                );
            }
            ProviderEvent::AssistantJsonPartial {
                thoughts,
                headline,
                tool_name,
                response_text,
            } => {
                emit(
                    stream,
                    StreamEvent::AssistantJsonPartial {
                        message_id: message_id.to_string(),
                        thoughts,
                        headline,
                        tool_name,
                        response_text,
                        trace_id: trace_id_opt(sub_trace_id),
                        scoped_message_id: trace_id_opt(sub_scoped_message_id),
                    },
                );
            }
            ProviderEvent::Finish {
                reason,
                tool_calls,
                json,
                thoughts,
                headline: _,
                usage,
                model,
            } => {
                buffers.finish_reason = reason;
                buffers.json_finish_diag = json;
                buffers.xml_thoughts = thoughts;
                let model_report = crate::llm_token_stats::model_name_for_usage_report(&model);
                llm_recorder.record(usage.as_ref(), model_report);
                // Always refresh starts on Finish so the UI replaces any polluted
                // streamed `arguments` (e.g. trailing `}`) with the authoritative
                // final payload used for tool execution.
                // The persisted copy must carry the same resolved arguments as the
                // emitted one, or a reload cannot redraw the `ask_user` card.
                let tool_calls = resolve_tool_calls_for_display(
                    state,
                    conversation_id,
                    workspace_root,
                    tool_calls,
                );
                emit_tool_starts(
                    stream,
                    message_id,
                    state,
                    conversation_id,
                    workspace_root,
                    &tool_calls,
                    &mut streamed_tool_call_ids,
                    sub_trace_id,
                    sub_scoped_message_id,
                    true,
                );
                buffers.final_tool_calls = tool_calls;
            }
        }
    }
}

/// Tools that resolve their own arguments (`ask_user` + `file`) need the same
/// session environment the dispatcher will use; the host process environment
/// would read guest workspace paths as host paths.
fn expand_tool_args(
    state: &AppState,
    conversation_id: &str,
    name: &str,
    args: &serde_json::Value,
    workspace_root: &str,
) -> Option<serde_json::Value> {
    if crate::tools::registry_tool_base_name(name) != "ask_user" {
        return None;
    }
    let Some(env) = crate::env::current_session()
        .map(|session| session.environment())
        .or_else(|| crate::env::session_env::env_for_conversation(conversation_id))
    else {
        log::warn!(
            "ask_user: 展开 file 需要会话环境，但 conversation={conversation_id} 没有绑定"
        );
        return None;
    };
    state
        .tools
        .expand_args_for(name, args, env.as_ref(), workspace_root)
}

/// Same resolution `emit_tool_starts` applies, but for the persisted copy: a
/// reload redraws the `ask_user` card from `resolved_arguments`, so it has to be
/// stored next to the raw `arguments` the model wrote.
fn resolve_tool_calls_for_display(
    state: &AppState,
    conversation_id: &str,
    workspace_root: &str,
    tool_calls: Vec<ToolCall>,
) -> Vec<ToolCall> {
    tool_calls
        .into_iter()
        .map(|mut t| {
            let args_v = parse_tool_call_arguments(&t.arguments);
            if let Some(expanded) =
                expand_tool_args(state, conversation_id, &t.name, &args_v, workspace_root)
            {
                t.resolved_arguments = Some(expanded.to_string());
            }
            t
        })
        .collect()
}

fn emit_tool_starts(
    stream: &StreamTx,
    message_id: &str,
    state: &AppState,
    conversation_id: &str,
    workspace_root: &str,
    tool_calls: &[ToolCall],
    streamed_ids: &mut HashSet<String>,
    trace_id: Option<&str>,
    scoped_message_id: Option<&str>,
    refresh_existing: bool,
) {
    for tc in tool_calls {
        let is_new = streamed_ids.insert(tc.id.clone());
        if !is_new && !refresh_existing {
            continue;
        }
        let mut t = tc.clone();
        let mut args_v = parse_tool_call_arguments(&t.arguments);
        log_tool_call_parsed_block(
            if is_new { "finalized" } else { "args_refresh" },
            message_id,
            trace_id,
            &t.id,
            &t.name,
            Some(&t.arguments),
        );
        // `ask_user` may carry `{"file": ...}`. Resolve it for display only: the
        // raw `arguments` stay exactly as the model wrote them (and go to the wire
        // that way), while `resolved_arguments` carries what the card renders.
        if let Some(expanded) =
            expand_tool_args(state, conversation_id, &t.name, &args_v, workspace_root)
        {
            t.resolved_arguments = Some(expanded.to_string());
            args_v = expanded;
        }
        let display = state
            .tools
            .format_display_for(&t.name, &args_v, state.ui_locale());
        let (display_label, display_summary) = tool_display_stream_fields(&display);
        t.display_label = display_label;
        t.display_summary = display_summary;
        t.risk_level = state
            .tools
            .tool_risk_level_for_invocation(&t.name, &args_v)
            .or(Some("low".into()));
        emit(
            stream,
            StreamEvent::ToolCallStart {
                message_id: message_id.to_string(),
                tool_call: t,
                trace_id: trace_id_opt(trace_id),
                scoped_message_id: trace_id_opt(scoped_message_id),
            },
        );
    }
}

fn compact_tool_args_for_log(args: &str) -> String {
    let t = args.trim();
    if t.is_empty() {
        return "(empty)".to_string();
    }
    if t.chars().count() <= TOOL_ARGS_LOG_MAX_CHARS {
        return t.to_string();
    }
    let head: String = t.chars().take(TOOL_ARGS_LOG_MAX_CHARS).collect();
    format!(
        "{head}…(+{} chars)",
        t.chars().count() - TOOL_ARGS_LOG_MAX_CHARS
    )
}

fn log_tool_call_parsed_block(
    stage: &str,
    message_id: &str,
    trace_id: Option<&str>,
    tool_call_id: &str,
    tool_name: &str,
    args: Option<&str>,
) {
    if !crate::logging::internal_runtime_log_enabled() {
        return;
    }
    let args_text = args
        .map(compact_tool_args_for_log)
        .unwrap_or_else(|| "(empty)".into());
    log::debug!(
        "tool_call_segments message_id={} trace_id={} tool_call_id={} tool_name={}\n[工具调用解析|tool_call_parsed]\n{}\n[参数|args]\n{}",
        message_id,
        trace_id.unwrap_or("-"),
        tool_call_id,
        tool_name,
        stage,
        args_text
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 展示/落盘用的参数展开也要读会话环境，不能拿宿主环境直读 guest 路径。
    #[test]
    fn ask_user_file_expands_through_the_bound_session_env() {
        let _data = crate::test_support::isolate_app_data_dir();
        let host = tempfile::tempdir().unwrap();
        let env = crate::test_support::GuestMappedEnv::new(host.path());
        let workspace = env.workspace_guest().to_string_lossy().into_owned();
        let host_ws = host.path().join(".pointer/workspaces/demo");
        std::fs::create_dir_all(&host_ws).unwrap();
        std::fs::write(
            host_ws.join("ask.json"),
            r#"{"title":"沙箱卡片","questions":[{"id":"M1","title":"t","kind":"string"}]}"#,
        )
        .unwrap();
        let _env = crate::env::EnvironmentGuard::enter(
            env.into_session("user-1", "conv-ask-display"),
        );
        let state = AppState::new();

        let expanded = expand_tool_args(
            &state,
            "conv-ask-display",
            "ask_user",
            &json!({ "file": "ask.json" }),
            &workspace,
        )
        .expect("file expands through the session env");

        assert_eq!(expanded["title"], json!("沙箱卡片"));
    }
}
