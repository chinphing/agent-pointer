//! Shared tool execution pass after envelope validation (lead single-agent and sub-agent).

mod approval;
mod batch;
mod dispatch;
mod outcome;
mod types;

pub(super) use types::{
    ActiveAgentExecutionState, LeadSingleToolPassRequest, LeadToolPassConfig, SubToolPassConfig,
    ToolInvocationStats, ToolPassContext, ToolPassRequest, ToolPassResult,
};

use crate::agents::AgentProfile;
use crate::models::{StreamEvent, ToolCall};
use crate::task_board::{
    inject_host_task_board_conversation_id, is_task_board_tool_name, maybe_trim_after_tool_pass,
    task_board_call_is_checkpoint,
};
use crate::tools::normalize_tool_invoke_name;
use crate::tools::parallel::{ParallelLimits, ToolConflictClass};
use crate::tools::parse_tool_call_arguments_strict;
use crate::tools::registry_tool_in_allow_list;
use anyhow::{anyhow, Result};
use batch::{batch_needs_serial_for_approval, plan_tool_batch, PlanToolBatchInput, ToolWave};
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::context::TranscriptPersist;
use super::emit::{emit, emit_task_board_updated, trace_id_opt};
use super::util::{
    patch_assistant_tool_call_display, patch_assistant_tool_call_outcome,
    tool_display_stream_fields,
};

use super::run_subagent_delegation::{
    cancelled_owned_subagent_outcome, commit_subagent_outcome, execute_owned_subagent,
    failed_owned_subagent_outcome, finalize_subagent_outcome, OwnedSubagentExecutionInput,
    OwnedSubagentSource, PreparedSubagentOutcome, SubagentCommitContext,
};
use approval::run_approval_gate;
use dispatch::{execute_tool_invocation, invoke_prepared_parallel};
use outcome::{record_tool_exec_outcome, tool_error_chain_text, PostActionSettle};
use types::ToolExecResult;

use crate::dispatcher::{HookOutcome, PreToolCallContext};
use crate::observability::{capture_truncate, SpanKind, TraceEvent, CAPTURE_MAX_BYTES};

fn task_board_emit_anchor_for_store_key(
    ctx: &ToolPassContext<'_>,
    store_key: &str,
) -> Option<String> {
    if crate::task_board::is_child_store_key(store_key) {
        if let TranscriptPersist::SubLinked(linkage) = &ctx.persist {
            return Some(linkage.trace_id.clone());
        }
    }
    ctx.session
        .state
        .get_main_task_board_anchor(ctx.session.conversation_id, store_key)
        .or_else(|| crate::task_board::anchor_message_id_from_main_turn_key(store_key))
}

struct PreparedTool {
    index: usize,
    tc: ToolCall,
    tool_id: String,
    args_value: serde_json::Value,
    task_board_store_key: String,
}

/// 把一次 `DeferExecuteTool` 调用解析成真实内层工具 + 内层参数。
///
/// 校验：内层工具存在、在当前 agent 完整 allow 列表内、若为 deferred 则已被当前
/// `(conversation_id, agent_instance_id)` 加载。失败直接返回给模型可读的错误。
fn resolve_defer_execute_rewrite(
    tools: &crate::tools::ToolRegistry,
    ctx: &ToolPassContext<'_>,
    args_value: &serde_json::Value,
) -> Result<(String, serde_json::Value), String> {
    let raw_name = args_value
        .get("tool_name")
        .or_else(|| args_value.get("toolName"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "DeferExecuteTool 缺少 tool_name".to_string())?;
    let inner_args = crate::tools::defer_execute::parse_inner_arguments(args_value)
        .map_err(|e| e.to_string())?;
    let inner = crate::tools::defer_execute::resolve_inner_tool_name(tools, raw_name)
        .map_err(|e| e.to_string())?;
    let (allowed_tools, instance_id): (&[String], Option<&str>) =
        if let Some(lead) = ctx.lead.as_ref() {
            (
                lead.active.full_allowed_tools,
                Some(lead.instance_scope.agent_instance_id.as_str()),
            )
        } else if let Some(sub) = ctx.sub.as_ref() {
            (
                sub.active.full_allowed_tools,
                Some(sub.instance_scope.agent_instance_id.as_str()),
            )
        } else {
            (&[], None)
        };
    let loaded_key = crate::tools::ToolRegistry::session_loaded_key(
        ctx.session.conversation_id,
        instance_id,
    );
    crate::tools::defer_execute::check_inner_tool_allowed_and_loaded(
        tools,
        allowed_tools,
        &loaded_key,
        &inner,
    )
    .map_err(|e| e.to_string())?;
    Ok((inner, inner_args))
}

struct SelfForkWaveItem<I> {
    index: usize,
    task_id: String,
    tool_call_id: String,
    input: I,
    /// Deferred `running` notification, published only once the fork actually
    /// acquires a concurrency permit so queued forks are not shown as running.
    running_event: Option<(super::StreamTx, StreamEvent)>,
}

enum SelfForkWaveWork<'a> {
    Execute(OwnedSubagentExecutionInput<'a>),
    Prepared(PreparedSubagentOutcome),
}

#[derive(Debug, Clone)]
enum WaveSlotSkip {
    CancelledBeforeSlot,
}

async fn collect_self_fork_wave<T, F, Fut, S>(
    items: Vec<SelfForkWaveItem<T>>,
    jobs: &crate::chat_service::job_supervisor::JobSupervisor,
    conversation_id: &str,
    cap: usize,
    needs_root: bool,
    cancel: CancellationToken,
    execute: F,
    on_skip: S,
) -> Vec<(usize, Fut::Output)>
where
    F: Fn(T) -> Fut + Clone,
    Fut: std::future::Future,
    S: Fn(T, WaveSlotSkip) -> Fut::Output + Clone,
{
    let mut futures = FuturesUnordered::new();
    for item in items {
        let execute = execute.clone();
        let on_skip = on_skip.clone();
        let cancel = cancel.clone();
        let conversation_id = conversation_id.to_string();
        // `&JobSupervisor` is Copy — each task borrows the same supervisor.
        futures.push(async move {
            let wait_started = Instant::now();
            let held: Result<
                crate::chat_service::job_supervisor::WorkerSlotLease,
                WaveSlotSkip,
            > = if needs_root {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        log::info!(
                            "run_subagent self-fork skipped wait task_id={} fork_id={} index={} (cancelled before permit)",
                            item.task_id,
                            item.tool_call_id,
                            item.index
                        );
                        Err(WaveSlotSkip::CancelledBeforeSlot)
                    }
                    lease = jobs.acquire_root(&conversation_id, cap, &cancel) => {
                        match lease {
                            Some(lease) => Ok(crate::chat_service::job_supervisor::WorkerSlotLease::Root(lease)),
                            None => Err(WaveSlotSkip::CancelledBeforeSlot),
                        }
                    }
                }
            } else {
                // Nested workers share the ancestor root; if that root is gone
                // they are promoted to a root slot instead of being refused.
                match jobs
                    .acquire_worker_slot(&conversation_id, cap, &cancel, false)
                    .await
                {
                    Some(lease) => Ok(lease),
                    None => {
                        log::info!(
                            "run_subagent self-fork skipped wait task_id={} fork_id={} index={} (cancelled before worker slot)",
                            item.task_id,
                            item.tool_call_id,
                            item.index
                        );
                        Err(WaveSlotSkip::CancelledBeforeSlot)
                    }
                }
            };
            match held {
                Ok(held) => {
                    log::info!(
                        "run_subagent self-fork permit acquired task_id={} fork_id={} index={} cap={} needs_root={needs_root} wait_ms={}",
                        item.task_id,
                        item.tool_call_id,
                        item.index,
                        cap,
                        wait_started.elapsed().as_millis()
                    );
                    if !cancel.is_cancelled() {
                        if let Some((stream, event)) = item.running_event {
                            emit(&stream, event);
                        }
                    }
                    let outcome = execute(item.input).await;
                    drop(held);
                    (item.index, outcome)
                }
                Err(skip) => {
                    log::info!(
                        "run_subagent self-fork skipped execute task_id={} fork_id={} index={} reason={skip:?}",
                        item.task_id,
                        item.tool_call_id,
                        item.index
                    );
                    (item.index, on_skip(item.input, skip))
                }
            }
        });
    }

    let mut outcomes = Vec::new();
    while let Some(outcome) = futures.next().await {
        outcomes.push(outcome);
    }
    outcomes.sort_by_key(|(index, _)| *index);
    outcomes
}

pub(super) async fn run_agent_tool_pass(mut pass: ToolPassRequest<'_>) -> Result<ToolPassResult> {
    let sub_trace_id = pass.ctx.sub.as_ref().map(|s| s.trace_id.clone());
    let sub_scoped_id = pass.ctx.sub.as_ref().map(|s| s.scoped_message_id.clone());
    let _persist_transcript = pass.ctx.persist_transcript();
    let mut any_executed = false;
    let mut task_board_succeeded = false;
    let mut final_reply_output: Option<String> = None;
    // Largest post-action delay any tool of this pass asked for. Applied **once** after the
    // whole pass — see the sleep below the wave loop.
    let mut round_post_delay_ms: u64 = 0;
    // A tool already slept an explicit `wait` inline; that is this pass's settle, so the
    // round-level default must not stack on top of it.
    let mut round_explicit_waited = false;

    let settings = &pass.ctx.provider.settings;
    let parallel_limits = ParallelLimits::from_settings(settings);
    let force_serial = pass
        .ctx
        .lead
        .as_ref()
        .is_some_and(|l| l.file_tool_lead_for_invoke == AgentProfile::Computer)
        || !settings.parallel_tool_execution_enabled;

    let mut prepared: Vec<PreparedTool> = Vec::with_capacity(pass.final_tool_calls.len());
    let mut parsed_args: Vec<serde_json::Value> = Vec::new();
    let mut tool_ids: Vec<String> = Vec::new();

    for (index, tc) in pass.final_tool_calls.iter().enumerate() {
        if pass.cancel.is_cancelled() {
            if let Some(consumed) = pass.ctx.consumed_single.as_mut() {
                pass.ctx.tool_budget.sync_out(consumed);
            }
            pass.ctx
                .session
                .state
                .computer_state
                .mark_cancelled(pass.ctx.session.conversation_id);
            return Err(anyhow!(crate::i18n::generation_stopped_msg()));
        }

        let args_value = match parse_tool_call_arguments_strict(&tc.arguments) {
            Ok(value) => value,
            Err(e) => {
                let err = format!(
                    "工具参数解析失败：{e}. 请检查参数是否为有效 JSON；Windows 路径请使用 / 或转义后的 \\\\。"
                );
                emit_tool_failed(
                    pass.ctx.session.stream,
                    &pass.ctx.message_id,
                    tc,
                    sub_trace_id.as_deref(),
                    sub_scoped_id.as_deref(),
                    &err,
                );
                super::util::push_tool_result(
                    pass.ctx.transcript.history,
                    pass.ctx.session.conversation_id,
                    &pass.ctx.message_id,
                    &tc.id,
                    &format!("ERROR: {err}"),
                    &pass.ctx.persist,
                );
                any_executed = true;
                continue;
            }
        };
        let (mut tool_id, mut args_value) = normalize_tool_invoke_name(&tc.name, args_value);
        // `DeferExecuteTool` 在审批 / 并行规划 / 分发之前解析成真实内层工具：
        // 审批与风险按内层工具判定，执行仍用当前 SessionCtx（连接器多用户路由不变）。
        if tool_id == crate::tools::defer_execute::DEFER_EXECUTE_NAME {
            match resolve_defer_execute_rewrite(
                pass.ctx.state_arc.tools.as_ref(),
                &pass.ctx,
                &args_value,
            ) {
                Ok((inner, inner_args)) => {
                    tool_id = inner;
                    args_value = inner_args;
                }
                Err(err) => {
                    emit_tool_failed(
                        pass.ctx.session.stream,
                        &pass.ctx.message_id,
                        tc,
                        sub_trace_id.as_deref(),
                        sub_scoped_id.as_deref(),
                        &err,
                    );
                    super::util::push_tool_result(
                        pass.ctx.transcript.history,
                        pass.ctx.session.conversation_id,
                        &pass.ctx.message_id,
                        &tc.id,
                        &format!("ERROR: {err}"),
                        &pass.ctx.persist,
                    );
                    any_executed = true;
                    continue;
                }
            }
        }
        // `goal` 已并入 `action`：模型只发 `action`，但执行层（各工具的参数
        // 校验、卡片标题、`[Recent desktop tool calls]`）都还在读 `goal`。
        // 在入口补一次，下游一行都不用改；旧会话的历史行本来就带 `goal`。
        crate::agents::computer::pipeline::operation::ensure_goal_from_action(
            &tool_id,
            &mut args_value,
        );
        if tool_id == "run_subagent" {
            let rewrite = match pass.ctx.active_delegation_scope() {
                Some((current_agent_id, allow_agents)) => {
                    crate::tools::run_subagent::apply_self_delegation_rewrite(
                        &mut args_value,
                        current_agent_id,
                        allow_agents,
                    )
                }
                None => Ok(false),
            };
            match rewrite {
                Ok(true) => log::info!(
                    "run_subagent: own agent id resolved as self fork conversation_id={} agent_id={}",
                    pass.ctx.session.conversation_id,
                    pass.ctx
                        .active_delegation_scope()
                        .map(|(id, _)| id)
                        .unwrap_or_default()
                ),
                Ok(false) => {}
                Err(err) => {
                    log::warn!(
                        "run_subagent: self delegation rejected conversation_id={}: {err}",
                        pass.ctx.session.conversation_id
                    );
                    emit_tool_failed(
                        pass.ctx.session.stream,
                        &pass.ctx.message_id,
                        tc,
                        sub_trace_id.as_deref(),
                        sub_scoped_id.as_deref(),
                        &err,
                    );
                    super::util::push_tool_result(
                        pass.ctx.transcript.history,
                        pass.ctx.session.conversation_id,
                        &pass.ctx.message_id,
                        &tc.id,
                        &format!("ERROR: {err}"),
                        &pass.ctx.persist,
                    );
                    any_executed = true;
                    continue;
                }
            }
        }
        let mut task_board_store_key = pass.ctx.task_board_store_key.to_string();
        if tool_id == "task_board_init" {
            if let Some(fresh) = crate::task_board::resolve_fresh_main_turn_init_store_key(
                pass.ctx.session.state.task_board_store.as_ref(),
                pass.ctx.session.conversation_id,
                pass.ctx.task_board_store_key,
                pass.ctx.transcript.history,
            ) {
                let previous_key = pass.ctx.task_board_store_key.to_string();
                let conv = pass.ctx.session.conversation_id;
                match crate::task_board::abandon_previous_board_for_fresh_init(
                    pass.ctx.session.state.task_board_store.as_ref(),
                    &previous_key,
                ) {
                    Ok(prev_doc) => {
                        let restore_anchor =
                            crate::task_board::supersede_anchor_for_previous_board(&previous_key)
                                .or_else(|| {
                                    pass.ctx
                                        .session
                                        .state
                                        .get_main_task_board_anchor(conv, &previous_key)
                                });
                        if let Some(ref anchor) = restore_anchor {
                            pass.ctx.session.state.set_main_task_board_binding(
                                conv,
                                &previous_key,
                                anchor,
                            );
                        }
                        emit_task_board_updated(
                            pass.ctx.session.stream,
                            conv,
                            &previous_key,
                            restore_anchor,
                            prev_doc.to_value(),
                        );
                        log::info!(
                            "task_board_exec: auto-abandoned previous board before fresh init conversation_id={} previous_store_key={} fresh_store_key={}",
                            conv,
                            previous_key,
                            fresh
                        );
                    }
                    Err(err) => {
                        log::warn!(
                            "task_board_exec: auto-abandon previous board failed conversation_id={} previous_store_key={}: {err:#}",
                            conv,
                            previous_key
                        );
                    }
                }
                if let Some(uid) =
                    crate::task_board::latest_real_user_message_id(pass.ctx.transcript.history)
                {
                    pass.ctx.session.state.set_main_task_board_binding(
                        pass.ctx.session.conversation_id,
                        &fresh,
                        &uid,
                    );
                    pass.ctx
                        .session
                        .state
                        .set_active_main_task_board_key(pass.ctx.session.conversation_id, &fresh);
                    log::info!(
                        "task_board_exec: init fresh board conversation_id={} store_key={} anchor={uid}",
                        pass.ctx.session.conversation_id,
                        fresh
                    );
                }
                task_board_store_key = fresh;
            }
        } else if tool_id == "task_board_abandon"
            && !crate::task_board::is_child_store_key(pass.ctx.task_board_store_key)
        {
            let conv = pass.ctx.session.conversation_id;
            if pass
                .ctx
                .session
                .state
                .get_active_main_task_board_key(conv)
                .as_deref()
                == Some(pass.ctx.task_board_store_key)
            {
                pass.ctx
                    .session
                    .state
                    .clear_active_main_task_board_key(conv);
                log::info!(
                    "task_board_exec: abandoned active board conversation_id={} store_key={}",
                    conv,
                    pass.ctx.task_board_store_key
                );
            }
        }
        let args_value = inject_host_task_board_conversation_id(
            &tool_id,
            args_value,
            pass.ctx.session.conversation_id,
            task_board_store_key.as_str(),
            pass.ctx
                .session
                .state
                .session_index
                .session_user_id(pass.ctx.session.conversation_id)
                .unwrap_or_default()
                .as_str(),
            pass.ctx.transcript.history,
            Some(pass.ctx.session.state),
            pass.ctx.task_board_work_items_enabled,
            false,
        );

        if tool_id.is_empty() {
            emit_tool_failed(
                pass.ctx.session.stream,
                &pass.ctx.message_id,
                tc,
                sub_trace_id.as_deref(),
                sub_scoped_id.as_deref(),
                "工具名为空：请检查 <tool_name>（例如 mouse_click_index、input、response）。",
            );
            super::util::push_tool_result(
                pass.ctx.transcript.history,
                pass.ctx.session.conversation_id,
                &pass.ctx.message_id,
                &tc.id,
                "ERROR: 工具名为空：请检查 <tool_name>（例如 mouse_click_index、input、response）。",
                &pass.ctx.persist,
            );
            any_executed = true;
            continue;
        }

        if let Some(sub_cfg) = pass.ctx.sub.as_ref() {
            if !registry_tool_in_allow_list(sub_cfg.active.allowed_tools, &tool_id) {
                let err = format!(
                    "Agent {} 不允许调用工具: {}",
                    sub_cfg.active.def.id, tc.name
                );
                emit_tool_failed(
                    pass.ctx.session.stream,
                    &pass.ctx.message_id,
                    tc,
                    sub_trace_id.as_deref(),
                    sub_scoped_id.as_deref(),
                    &err,
                );
                super::util::push_tool_result(
                    pass.ctx.transcript.history,
                    pass.ctx.session.conversation_id,
                    &pass.ctx.message_id,
                    &tc.id,
                    &format!("ERROR: {err}"),
                    &pass.ctx.persist,
                );
                any_executed = true;
                continue;
            }
        }

        tool_ids.push(tool_id.clone());
        parsed_args.push(args_value.clone());
        prepared.push(PreparedTool {
            index,
            tc: tc.clone(),
            tool_id,
            args_value,
            task_board_store_key,
        });
    }

    let approval_serial = batch_needs_serial_for_approval(
        &pass.ctx.session.state.tools,
        pass.ctx.tool_approval_mode,
        &tool_ids,
        &parsed_args,
    );
    let force_serial = force_serial || approval_serial;

    let prep_calls: Vec<ToolCall> = prepared.iter().map(|p| p.tc.clone()).collect();
    // 冲突键解析要会话环境：工具分发入口构造一次（拿不到即报错，不回落宿主）。
    let batch_ctx = crate::session_ctx::ctx_for_entry(std::path::Path::new(pass.ctx.workspace_root))?;
    let plan = plan_tool_batch(PlanToolBatchInput {
        registry: &pass.ctx.session.state.tools,
        batch: &prep_calls,
        parsed_args: &parsed_args,
        tool_ids: &tool_ids,
        ctx: &batch_ctx,
        workspace_root: pass.ctx.workspace_root,
        conversation_id: pass.ctx.session.conversation_id,
        force_serial,
        max_parallel_tools: parallel_limits.max_parallel_tools,
    });

    log::info!(
        "tool_batch_exec: mode={:?} waves={} degrade={:?} conversation_id={}",
        plan.mode,
        plan.waves.len(),
        plan.degrade_reason,
        pass.ctx.session.conversation_id
    );

    let tool_sem = Arc::new(Semaphore::new(parallel_limits.max_parallel_tools.max(1)));
    let media_sem = Arc::new(Semaphore::new(
        parallel_limits.max_parallel_media_jobs.max(1),
    ));

    for wave in plan.waves {
        // An `ask_user` that timed out ends the pass: nothing after it should
        // run, or the model would still be working past an unanswered question.
        if pass
            .ctx
            .ask_user_deferred
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            log::info!(
                "tool_batch_exec: stopping after ask_user timed out conversation_id={}",
                pass.ctx.session.conversation_id
            );
            break;
        }
        match wave {
            ToolWave::Serial(indices) => {
                for idx in indices {
                    if pass
                        .ctx
                        .ask_user_deferred
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        break;
                    }
                    if prepared_is_parallel_subagent(&prepared[idx]) {
                        run_self_fork_wave(
                            &mut pass,
                            &prepared,
                            vec![idx],
                            parallel_limits.max_parallel_sub_agents,
                            &sub_trace_id,
                            &mut any_executed,
                        )
                        .await?;
                        continue;
                    }
                    if pass.cancel.is_cancelled() {
                        if let Some(consumed) = pass.ctx.consumed_single.as_mut() {
                            pass.ctx.tool_budget.sync_out(consumed);
                        }
                        pass.ctx
                            .session
                            .state
                            .computer_state
                            .mark_cancelled(pass.ctx.session.conversation_id);
                        return Err(anyhow!(crate::i18n::generation_stopped_msg()));
                    }
                    let outcome = run_one_prepared(
                        &mut pass,
                        &prepared,
                        idx,
                        &sub_trace_id,
                        sub_scoped_id.as_deref(),
                    )
                    .await?;
                    let settle = apply_one_outcome(
                        &mut pass,
                        &prepared,
                        idx,
                        outcome,
                        &sub_trace_id,
                        &mut any_executed,
                        &mut task_board_succeeded,
                        &mut final_reply_output,
                    )
                    .await;
                    round_post_delay_ms = round_post_delay_ms.max(settle.round_default_ms);
                    round_explicit_waited |= settle.explicit_waited;
                }
            }
            ToolWave::Parallel(indices) => {
                let mut exec_futures: FuturesUnordered<_> = FuturesUnordered::new();
                let mut in_flight_prep: Vec<usize> = Vec::new();
                let mut wave_cancelled = false;

                for idx in indices {
                    if pass.cancel.is_cancelled() {
                        wave_cancelled = true;
                        break;
                    }
                    let prep = &prepared[idx];
                    let prep_run_id = pass
                        .ctx
                        .lead
                        .as_ref()
                        .map(|l| l.run_id.to_string())
                        .or_else(|| {
                            pass.ctx
                                .sub
                                .as_ref()
                                .map(|s| s.instance_scope.run_id.clone())
                        })
                        .unwrap_or_default();
                    let prep_conversation_id = pass.ctx.session.conversation_id.to_string();
                    let hook_state = pass.ctx.session.state;
                    {
                        let outcome = hook_state
                            .hooks
                            .run_pre_tool_call(&PreToolCallContext {
                                run_id: &prep_run_id,
                                conversation_id: &prep_conversation_id,
                                message_id: pass.ctx.message_id.as_str(),
                                tool_call_id: prep.tc.id.as_str(),
                                tool_name: prep.tool_id.as_str(),
                                args: &prep.args_value,
                                state: hook_state,
                            })
                            .await?;
                        if let HookOutcome::Reject { reason } = outcome {
                            let settle = apply_one_outcome(
                                &mut pass,
                                &prepared,
                                idx,
                                OneToolOutcome {
                                    index: prep.index,
                                    exec: Ok((format!("被策略拦截: {reason}"), false, None)),
                                    duration_ms: 0,
                                    skipped: true,
                                    span_id: None,
                                },
                                &sub_trace_id,
                                &mut any_executed,
                                &mut task_board_succeeded,
                                &mut final_reply_output,
                            )
                            .await;
                            round_post_delay_ms = round_post_delay_ms.max(settle.round_default_ms);
                            round_explicit_waited |= settle.explicit_waited;
                            continue;
                        }
                    }
                    if !run_approval_gate(
                        &mut pass.ctx,
                        &prep.tc,
                        &prep.tool_id,
                        &prep.args_value,
                        sub_trace_id.as_deref(),
                    )
                    .await?
                    {
                        let settle = apply_one_outcome(
                            &mut pass,
                            &prepared,
                            idx,
                            OneToolOutcome {
                                index: prep.index,
                                exec: Ok(("用户已拒绝该工具调用".into(), false, None)),
                                duration_ms: 0,
                                skipped: true,
                                span_id: None,
                            },
                            &sub_trace_id,
                            &mut any_executed,
                            &mut task_board_succeeded,
                            &mut final_reply_output,
                        )
                        .await;
                        round_post_delay_ms = round_post_delay_ms.max(settle.round_default_ms);
                        round_explicit_waited |= settle.explicit_waited;
                        continue;
                    }
                    emit_tool_running(
                        pass.ctx.session.stream,
                        pass.ctx.session.state,
                        pass.ctx.transcript.history,
                        &pass.ctx.message_id,
                        &prep.tc,
                        &prep.tool_id,
                        &prep.args_value,
                        sub_trace_id.as_deref(),
                        sub_scoped_id.as_deref(),
                        pass.ctx.sub.as_ref().and_then(|s| s.background_job_id),
                    );
                    pass.ctx.stats.record_tool_invocation();

                    let class = pass
                        .ctx
                        .session
                        .state
                        .tools
                        .tool_conflict_class(&prep.tool_id);
                    let tool_sem = tool_sem.clone();
                    let media_sem = media_sem.clone();
                    let stream = pass.ctx.session.stream.clone();
                    let state = pass.ctx.session.state;
                    let provider = pass.ctx.provider;
                    let conversation_id = pass.ctx.session.conversation_id.to_string();
                    let store_key = prep.task_board_store_key.clone();
                    let message_id = pass.ctx.message_id.clone();
                    let tc = prep.tc.clone();
                    let tool_id = prep.tool_id.clone();
                    let args = prep.args_value.clone();
                    let span_run_id = prep_run_id.clone();
                    let trace_bus = hook_state.trace_bus.clone();
                    let cancel = pass.cancel.clone();
                    let state_arc = pass.ctx.state_arc.clone();
                    let workspace = pass.ctx.workspace_root.to_string();
                    let prep_index = prep.index;
                    let lead_profile = pass
                        .ctx
                        .lead
                        .as_ref()
                        .map(|l| l.file_tool_lead_for_invoke.clone());
                    let sub_profile = pass.ctx.sub.as_ref().map(|s| s.active.def.profile.clone());
                    let lead_run_id = pass.ctx.lead.as_ref().map(|l| l.run_id.to_string());
                    let sub_run_id = pass
                        .ctx
                        .sub
                        .as_ref()
                        .map(|s| s.instance_scope.run_id.clone());
                    let agent_instance_id = pass
                        .ctx
                        .sub
                        .as_ref()
                        .map(|s| s.instance_scope.agent_instance_id.clone())
                        .or_else(|| {
                            pass.ctx
                                .lead
                                .as_ref()
                                .map(|l| l.instance_scope.agent_instance_id.clone())
                        });
                    let agent_chain = pass
                        .ctx
                        .sub
                        .as_ref()
                        .map(|s| s.agent_chain.clone())
                        .unwrap_or_default();
                    let (web_search_invocation, web_search_history) = if prep.tool_id
                        == "web_search"
                    {
                        let lead_scope = match &*pass.ctx.stats {
                            ToolInvocationStats::TokenSession(session) => Some(&session.lead_scope),
                            ToolInvocationStats::Conversation(_) => None,
                        };
                        let invocation = dispatch::web_search::prepare_web_search_invocation(
                            lead_scope,
                            pass.ctx.lead.as_ref().map(|l| l.lead_agent_id),
                            pass.ctx.sub.as_ref(),
                        )?;
                        (
                            Some(invocation),
                            Some(Arc::new(pass.ctx.transcript.history.clone())),
                        )
                    } else {
                        (None, None)
                    };

                    exec_futures.push(async move {
                        let mut tool_span = TraceEvent::new(
                            span_run_id.clone(),
                            uuid::Uuid::new_v4().to_string(),
                            SpanKind::ToolCall,
                            tool_id.as_str(),
                        );
                        tool_span.parent_span_id = Some("run-root".to_string());
                        tool_span.run_id = span_run_id.clone();
                        tool_span.conversation_id = conversation_id.clone();
                        if let serde_json::Value::Object(ref mut attrs) = tool_span.attributes {
                            attrs.insert("tool_id".into(), serde_json::json!(tool_id));
                        }
                        tool_span.input = Some(capture_truncate(args.clone(), CAPTURE_MAX_BYTES));
                        let _tool_permit = tool_sem.acquire_owned().await;
                        if class == ToolConflictClass::Media {
                            let _media = media_sem.acquire_owned().await;
                        }
                        let started = Instant::now();
                        let exec = invoke_prepared_parallel(
                            &stream,
                            state,
                            provider,
                            &conversation_id,
                            &store_key,
                            &message_id,
                            &tc,
                            &tool_id,
                            args,
                            &workspace,
                            lead_profile,
                            sub_profile,
                            lead_run_id.as_deref(),
                            sub_run_id.as_deref(),
                            agent_instance_id.as_deref(),
                            Some(agent_chain.clone()),
                            web_search_invocation,
                            web_search_history
                                .as_deref()
                                .map(|history| history.as_slice()),
                            &cancel,
                            Some(tool_span.span_id.clone()),
                            state_arc,
                        )
                        .await;
                        let tool_failed =
                            exec.is_err() || matches!(&exec, Ok((_, false, _)));
                        if tool_failed {
                            tool_span.set_error(
                                "tool_failed",
                                "tool execution failed or reported not ok",
                            );
                        }
                        tool_span.output = Some(match &exec {
                            Ok((text, ok, _)) => capture_truncate(
                                serde_json::json!({ "ok": ok, "result": text }),
                                CAPTURE_MAX_BYTES,
                            ),
                            Err(e) => serde_json::json!({
                                "error": tool_error_chain_text(&e)
                            }),
                        });
                        tool_span.end();
                        trace_bus.emit(tool_span);
                        OneToolOutcome {
                            index: prep_index,
                            exec,
                            duration_ms: started.elapsed().as_millis() as u64,
                            skipped: false,
                            span_id: None,
                        }
                    });
                    in_flight_prep.push(idx);
                }

                while !exec_futures.is_empty() {
                    tokio::select! {
                        biased;
                        _ = pass.cancel.cancelled() => {
                            wave_cancelled = true;
                            log::info!(
                                "parallel tool wave cancelled conversation_id={}",
                                pass.ctx.session.conversation_id
                            );
                            break;
                        }
                        outcome = exec_futures.next() => {
                            if let Some(outcome) = outcome {
                                let prep_pos = prepared
                                    .iter()
                                    .position(|p| p.index == outcome.index)
                                    .expect("prepared index");
                                in_flight_prep.retain(|&p| p != prep_pos);
                                let settle = apply_one_outcome(
                                    &mut pass,
                                    &prepared,
                                    prep_pos,
                                    outcome,
                                    &sub_trace_id,
                                    &mut any_executed,
                                    &mut task_board_succeeded,
                                    &mut final_reply_output,
                                )
                                .await;
                                round_post_delay_ms = round_post_delay_ms.max(settle.round_default_ms);
                                round_explicit_waited |= settle.explicit_waited;
                            }
                        }
                    }
                }

                if wave_cancelled {
                    for prep_pos in in_flight_prep {
                        emit_tool_pass_cancelled(&mut pass, &prepared[prep_pos], &sub_trace_id);
                    }
                    if let Some(consumed) = pass.ctx.consumed_single.as_mut() {
                        pass.ctx.tool_budget.sync_out(consumed);
                    }
                    pass.ctx
                        .session
                        .state
                        .computer_state
                        .mark_cancelled(pass.ctx.session.conversation_id);
                    return Err(anyhow!(crate::i18n::generation_stopped_msg()));
                }
            }
            ToolWave::ParallelSelfFork(indices) => {
                run_self_fork_wave(
                    &mut pass,
                    &prepared,
                    indices,
                    parallel_limits.max_parallel_sub_agents,
                    &sub_trace_id,
                    &mut any_executed,
                )
                .await?;
                // Owned outcomes (including cancelled ones) are already committed above.
                // Short-circuit the pass on cancellation to match the parallel/serial waves
                // so the turn stops instead of issuing another LLM round.
                if pass.cancel.is_cancelled() {
                    if let Some(consumed) = pass.ctx.consumed_single.as_mut() {
                        pass.ctx.tool_budget.sync_out(consumed);
                    }
                    pass.ctx
                        .session
                        .state
                        .computer_state
                        .mark_cancelled(pass.ctx.session.conversation_id);
                    return Err(anyhow!(crate::i18n::generation_stopped_msg()));
                }
            }
        }
    }

    if pass.cancel.is_cancelled() {
        if let Some(consumed) = pass.ctx.consumed_single.as_mut() {
            pass.ctx.tool_budget.sync_out(consumed);
        }
        pass.ctx
            .session
            .state
            .computer_state
            .mark_cancelled(pass.ctx.session.conversation_id);
        return Err(anyhow!(crate::i18n::generation_stopped_msg()));
    }

    // One settle per pass, not per tool: the next screenshot is captured at the start of the
    // next model round, so waiting between two tools of the same round only costs wall time.
    if round_explicit_waited && round_post_delay_ms > 0 {
        log::info!(
            "desktop post_action: explicit wait already settled this pass, skipping {}ms default (tool_calls={})",
            round_post_delay_ms,
            pass.final_tool_calls.len()
        );
    } else if round_post_delay_ms > 0 {
        log::info!(
            "desktop post_action sleep {}ms after tool pass before next capture (tool_calls={})",
            round_post_delay_ms,
            pass.final_tool_calls.len()
        );
        tokio::time::sleep(std::time::Duration::from_millis(round_post_delay_ms)).await;
    }

    if let Some(hook) = pass.trim_hook.as_ref() {
        maybe_trim_after_tool_pass(pass.ctx.transcript.history, hook, task_board_succeeded);
    }

    if pass.ctx.persist.flush_tool_pass_history() {
        crate::conversation_transcript::flush_after_tool_pass(
            pass.ctx.session.conversation_id,
            pass.ctx.transcript.history,
        );
    }

    if !any_executed {
        if let Some(consumed) = pass.ctx.consumed_single.as_mut() {
            pass.ctx.tool_budget.sync_out(consumed);
            return Ok(ToolPassResult::NoopExit);
        }
        if let Some(sub_cfg) = pass.ctx.sub {
            return Ok(ToolPassResult::SubFinished(
                super::agent_post_stream::sub_agent_run_result(
                    &sub_cfg.task.id,
                    sub_cfg.active.def,
                    sub_cfg.accumulated_content,
                    &sub_cfg.instance_scope.agent_instance_id,
                ),
            ));
        }
        return Ok(ToolPassResult::NoopExit);
    }
    if let Some(output) = final_reply_output {
        return Ok(ToolPassResult::FinalReplyComplete(output));
    }
    if pass
        .ctx
        .ask_user_deferred
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Ok(ToolPassResult::AskUserDeferred);
    }
    Ok(ToolPassResult::RanTools)
}

struct OneToolOutcome {
    index: usize,
    exec: ToolExecResult,
    duration_ms: u64,
    skipped: bool,
    /// ToolCall span id for the executed tool (serial path). Reserved for
    /// future SpanStore linkage; not consumed today (out of scope).
    #[allow(dead_code)]
    span_id: Option<String>,
}

fn prepared_is_parallel_subagent(prepared: &PreparedTool) -> bool {
    prepared.tool_id == "run_subagent"
        && crate::tools::run_subagent::parse_run_subagent_args(&prepared.args_value)
            .is_ok_and(|args| args.is_parallel_wave_target())
}

async fn run_self_fork_wave(
    pass: &mut ToolPassRequest<'_>,
    prepared: &[PreparedTool],
    indices: Vec<usize>,
    limit: usize,
    sub_trace_id: &Option<String>,
    any_executed: &mut bool,
) -> Result<()> {
    let mut items = Vec::new();
    // Holds the fan-out slot of every foreground child in this wave until the
    // wave finishes (background children are counted from the job table).
    let mut foreground_guards = Vec::new();
    for idx in indices {
        let prep = &prepared[idx];
        let run_id = pass
            .ctx
            .lead
            .as_ref()
            .map(|l| l.run_id.to_string())
            .or_else(|| {
                pass.ctx
                    .sub
                    .as_ref()
                    .map(|s| s.instance_scope.run_id.clone())
            })
            .unwrap_or_default();
        let conversation_id = pass.ctx.session.conversation_id.to_string();
        let hook_state = pass.ctx.session.state;
        {
            let outcome = hook_state
                .hooks
                .run_pre_tool_call(&PreToolCallContext {
                    run_id: &run_id,
                    conversation_id: &conversation_id,
                    message_id: pass.ctx.message_id.as_str(),
                    tool_call_id: prep.tc.id.as_str(),
                    tool_name: prep.tool_id.as_str(),
                    args: &prep.args_value,
                    state: hook_state,
                })
                .await?;
            if let HookOutcome::Reject { reason } = outcome {
                log::info!(
                    "tool_batch_exec: self-fork rejected by pre_tool_call hook tool={} reason={reason}",
                    prep.tool_id
                );
                *any_executed = true;
                continue;
            }
        }
        if !run_approval_gate(
            &mut pass.ctx,
            &prep.tc,
            &prep.tool_id,
            &prep.args_value,
            sub_trace_id.as_deref(),
        )
        .await?
        {
            *any_executed = true;
            continue;
        }

        let max_spawn_depth = pass.ctx.provider.settings.max_sub_agent_spawn_depth.max(1);
        let (active, run_id, parent_spawn_depth, allow_agents, enabled_skill_ids, skill_overrides) =
            if let Some(lead) = pass.ctx.lead.as_ref() {
                (
                    lead.active,
                    lead.run_id.to_string(),
                    0u32,
                    lead.allow_agents.to_vec(),
                    lead.enabled_skill_ids.clone(),
                    lead.agent_skill_state.clone(),
                )
            } else if let Some(sub) = pass.ctx.sub.as_ref() {
                (
                    sub.active,
                    sub.instance_scope.run_id.clone(),
                    sub.spawn_depth,
                    sub.allow_agents.to_vec(),
                    Vec::new(),
                    (*sub.agent_skill_state).clone(),
                )
            } else {
                return Err(anyhow!(
                    "parallel subagent wave requires an active parent agent"
                ));
            };
        let max_children = crate::models::effective_sub_agent_concurrency(
            pass.ctx.provider.settings.max_parallel_sub_agents,
        ) as usize;
        let issuer_instance_id = pass
            .ctx
            .sub
            .as_ref()
            .and_then(|sub| sub.agent_chain.last())
            .map(String::as_str);
        let mut running_event = build_self_fork_running_event(
            pass.ctx.session.stream,
            pass.ctx.session.state,
            pass.ctx.transcript.history,
            &pass.ctx.message_id,
            &prep.tc,
            &prep.args_value,
            sub_trace_id.as_deref(),
            pass.ctx
                .sub
                .as_ref()
                .map(|sub| sub.scoped_message_id.as_str()),
        );
        pass.ctx.stats.record_tool_invocation();

        let invocation = dispatch::subagent::prepare_owned_subagent_invocation(
            pass.ctx.session.state,
            &active,
            &run_id,
            &allow_agents,
            parent_spawn_depth,
            max_spawn_depth,
            pass.ctx.workspace_root,
            &prep.args_value,
            &prep.tc.id,
            pass.ctx.session.conversation_id,
        );
        let (task_id, work) = match invocation {
            Ok(invocation) => {
                let mut task_id = invocation.task.id.clone();
                let mut input = OwnedSubagentExecutionInput {
                    stream: pass.ctx.session.stream,
                    state: pass.ctx.session.state,
                    conversation_id: pass.ctx.session.conversation_id,
                    cancel: pass.cancel.clone(),
                    provider: crate::provider::OpenAIProvider::new(
                        pass.ctx.provider.settings.clone(),
                        pass.ctx.provider.api_key.clone(),
                    ),
                    performance_mode: invocation.performance_mode,
                    parent_task_board_store_key: prep.task_board_store_key.clone(),
                    message_id: pass.ctx.message_id.clone(),
                    tool_call_id: prep.tc.id.clone(),
                    run_id: invocation.run_id,
                    task: invocation.task,
                    source: invocation.source,
                    enabled_skill_ids: enabled_skill_ids.clone(),
                    agent_skill_state: skill_overrides.clone(),
                    child_spawn_depth: invocation.child_spawn_depth,
                    max_spawn_depth: invocation.max_spawn_depth,
                    issuer_chain: pass
                        .ctx
                        .sub
                        .as_ref()
                        .map(|s| s.agent_chain.clone())
                        .unwrap_or_default(),
                    resume_agent_chain: None,
                    host_trace_id: pass.ctx.sub.as_ref().map(|s| s.trace_id.clone()),
                    host_scoped_message_id: pass
                        .ctx
                        .sub
                        .as_ref()
                        .map(|s| s.scoped_message_id.clone()),
                    issuer_trace_id: pass
                        .ctx
                        .sub
                        .as_ref()
                        .map(|s| s.instance_scope.agent_instance_id.clone()),
                    state_arc: pass.ctx.state_arc.clone(),
                    emit_host_tool_status: true,
                    instance_scope: None,
                    // Foreground join under a background worker: keep posting to the outer job.
                    background_job_id: pass
                        .ctx
                        .sub
                        .as_ref()
                        .and_then(|s| s.background_job_id.map(str::to_string)),
                    resume_history: None,
                    followup_reserve: None,
                };
                if let Ok(parsed) =
                    crate::tools::run_subagent::parse_run_subagent_args(&prep.args_value)
                {
                    if let Some(instance_id) = parsed.followup_instance_id.as_deref() {
                        match super::worker_followup::prepare_worker_followup(
                            pass.ctx.session.state,
                            pass.ctx.session.conversation_id,
                            &run_id,
                            instance_id,
                            &parsed.agent_id,
                            active.def.id.as_str(),
                            &parsed.goal,
                            &parsed.context,
                        ) {
                            Ok(prepared) => {
                                task_id = prepared.task_id.clone();
                                input.task.id = prepared.task_id;
                                input.child_spawn_depth = prepared.spawn_depth;
                                input.instance_scope = Some(prepared.instance_scope);
                                input.resume_agent_chain = Some(prepared.agent_chain);
                                input.followup_reserve = prepared.reserve;
                                input.resume_history = Some(prepared.history);
                            }
                            Err(msg) => {
                                let outcome = failed_owned_subagent_outcome(
                                    &run_id,
                                    pass.ctx.session.conversation_id,
                                    &prep.tc.id,
                                    input.task.clone(),
                                    &input.source,
                                    input.issuer_trace_id.as_deref(),
                                    input.child_spawn_depth,
                                    None,
                                    msg,
                                );
                                items.push(SelfForkWaveItem {
                                    index: idx,
                                    task_id: input.task.id.clone(),
                                    tool_call_id: prep.tc.id.clone(),
                                    input: SelfForkWaveWork::Prepared(outcome),
                                    running_event,
                                });
                                continue;
                            }
                        }
                    }
                }
                let parsed_bg =
                    crate::tools::run_subagent::parse_run_subagent_args(&prep.args_value);
                let background = parsed_bg.as_ref().is_ok_and(|a| a.background);
                if background {
                    if let Ok(parsed) = parsed_bg.as_ref() {
                        if let Err(msg) =
                            crate::tools::run_subagent::validate_background_target(parsed)
                        {
                            let outcome = failed_owned_subagent_outcome(
                                &run_id,
                                pass.ctx.session.conversation_id,
                                &prep.tc.id,
                                input.task.clone(),
                                &input.source,
                                input.issuer_trace_id.as_deref(),
                                input.child_spawn_depth,
                                None,
                                msg,
                            );
                            items.push(SelfForkWaveItem {
                                index: idx,
                                task_id: input.task.id.clone(),
                                tool_call_id: prep.tc.id.clone(),
                                input: SelfForkWaveWork::Prepared(outcome),
                                running_event,
                            });
                            continue;
                        }
                    }
                    if let Err(msg) = pass.ctx.session.state.jobs.check_child_spawn(
                        pass.ctx.session.conversation_id,
                        issuer_instance_id,
                        max_children,
                    ) {
                        let outcome = failed_owned_subagent_outcome(
                            &run_id,
                            pass.ctx.session.conversation_id,
                            &prep.tc.id,
                            input.task.clone(),
                            &input.source,
                            input.issuer_trace_id.as_deref(),
                            input.child_spawn_depth,
                            None,
                            msg,
                        );
                        items.push(SelfForkWaveItem {
                            index: idx,
                            task_id: input.task.id.clone(),
                            tool_call_id: prep.tc.id.clone(),
                            input: SelfForkWaveWork::Prepared(outcome),
                            running_event,
                        });
                        continue;
                    }
                    if let Some((stream, event)) = running_event.take() {
                        emit(&stream, event);
                    }
                    let child_scope = if let Some(scope) = input.instance_scope.clone() {
                        scope
                    } else {
                        super::run_subagent_delegation::mint_owned_child_instance_scope(
                            &input.source,
                            &input.run_id,
                            pass.ctx.session.conversation_id,
                        )
                    };
                    let job_id = super::run_subagent_delegation::spawn_background_owned_subagent(
                        super::run_subagent_delegation::BackgroundOwnedSpawn {
                            stream: pass.ctx.session.stream.clone(),
                            state: pass.ctx.state_arc.clone(),
                            conversation_id: pass.ctx.session.conversation_id.to_string(),
                            cancel: CancellationToken::new(),
                            settings: pass.ctx.provider.settings.clone(),
                            api_key: pass.ctx.provider.api_key.clone(),
                            performance_mode: input.performance_mode.clone(),
                            parent_task_board_store_key: input.parent_task_board_store_key.clone(),
                            message_id: input.message_id.clone(),
                            tool_call_id: input.tool_call_id.clone(),
                            run_id: input.run_id.clone(),
                            task: input.task.clone(),
                            source: input.source.clone(),
                            enabled_skill_ids: input.enabled_skill_ids.clone(),
                            agent_skill_state: input.agent_skill_state.clone(),
                            child_spawn_depth: input.child_spawn_depth,
                            max_spawn_depth: input.max_spawn_depth,
                            host_trace_id: input.host_trace_id.clone(),
                            host_scoped_message_id: input.host_scoped_message_id.clone(),
                            issuer_trace_id: input.issuer_trace_id.clone(),
                            instance_scope: child_scope.clone(),
                            issuer_chain: input.issuer_chain.clone(),
                            resume_agent_chain: input.resume_agent_chain.clone(),
                            resume_history: input.resume_history.clone(),
                            followup_reserve: input.followup_reserve.take(),
                        },
                    );
                    let handle_performance =
                        super::run_subagent_delegation::owned_spawn_performance_mode(
                            &pass.ctx.provider.settings,
                            &input.source,
                            input.performance_mode.as_deref(),
                        );
                    record_background_spawn_result(
                        pass,
                        prep,
                        &job_id,
                        Some(child_scope.agent_instance_id.as_str()),
                        Some(handle_performance),
                    );
                    *any_executed = true;
                    continue;
                }
                let child_guard = match pass.ctx.session.state.jobs.try_begin_child_spawn(
                    pass.ctx.session.conversation_id,
                    issuer_instance_id,
                    max_children,
                ) {
                    Ok(guard) => guard,
                    Err(msg) => {
                        let outcome = failed_owned_subagent_outcome(
                            &run_id,
                            pass.ctx.session.conversation_id,
                            &prep.tc.id,
                            input.task.clone(),
                            &input.source,
                            input.issuer_trace_id.as_deref(),
                            input.child_spawn_depth,
                            None,
                            msg,
                        );
                        items.push(SelfForkWaveItem {
                            index: idx,
                            task_id: input.task.id.clone(),
                            tool_call_id: prep.tc.id.clone(),
                            input: SelfForkWaveWork::Prepared(outcome),
                            running_event,
                        });
                        continue;
                    }
                };
                foreground_guards.push(child_guard);
                (task_id, SelfForkWaveWork::Execute(input))
            }
            Err(error) => {
                let parsed = crate::tools::run_subagent::parse_run_subagent_args(&prep.args_value);
                let agent_id = parsed
                    .as_ref()
                    .map(|a| a.agent_id.clone())
                    .unwrap_or_else(|_| "self".into());
                let task = parsed
                    .ok()
                    .map(|a| crate::agents::AgentTask {
                        id: if a.task_id.trim().is_empty() {
                            prep.tc.id.clone()
                        } else {
                            a.task_id
                        },
                        agent_id: a.agent_id.clone(),
                        title: if a.title.trim().is_empty() {
                            format!("Delegated: {}", a.agent_id)
                        } else {
                            a.title
                        },
                        goal: a.goal,
                        context: a.context,
                        depends_on: vec![],
                    })
                    .unwrap_or_else(|| crate::agents::AgentTask {
                        id: prep.tc.id.clone(),
                        agent_id: agent_id.clone(),
                        title: "Invalid subagent".into(),
                        goal: "Invalid parallel subagent invocation".into(),
                        context: error.clone(),
                        depends_on: vec![],
                    });
                let task_id = task.id.clone();
                let source = if agent_id == "self" {
                    OwnedSubagentSource::SelfFork(
                        dispatch::subagent::build_active_self_fork_snapshot(
                            pass.ctx.session.state,
                            &active,
                            &allow_agents,
                            pass.ctx.workspace_root,
                        ),
                    )
                } else if let Some(exec) = pass
                    .ctx
                    .session
                    .state
                    .agents_for_conversation(pass.ctx.session.conversation_id)
                    .get(&agent_id)
                {
                    OwnedSubagentSource::Registered(exec.def())
                } else {
                    OwnedSubagentSource::SelfFork(
                        dispatch::subagent::build_active_self_fork_snapshot(
                            pass.ctx.session.state,
                            &active,
                            &allow_agents,
                            pass.ctx.workspace_root,
                        ),
                    )
                };
                let outcome = failed_owned_subagent_outcome(
                    &run_id,
                    pass.ctx.session.conversation_id,
                    &prep.tc.id,
                    task,
                    &source,
                    pass
                        .ctx
                        .sub
                        .as_ref()
                        .map(|s| s.instance_scope.agent_instance_id.as_str()),
                    parent_spawn_depth.saturating_add(1),
                    None,
                    error,
                );
                (task_id, SelfForkWaveWork::Prepared(outcome))
            }
        };
        items.push(SelfForkWaveItem {
            index: idx,
            task_id,
            tool_call_id: prep.tc.id.clone(),
            input: work,
            running_event,
        });
    }

    log::info!(
        "run_subagent parallel-wave start conversation_id={} count={} limit={}",
        pass.ctx.session.conversation_id,
        items.len(),
        limit.max(1)
    );
    // Lead-owned wave takes root slots. Nested wave (parent is already a worker)
    // shares the ancestor root via acquire_nested.
    let needs_root = pass.ctx.lead.is_some();
    let outcomes = collect_self_fork_wave(
        items,
        &pass.ctx.session.state.jobs,
        pass.ctx.session.conversation_id,
        limit.max(1),
        needs_root,
        pass.cancel.clone(),
        |work| async move {
            let started = Instant::now();
            let outcome = match work {
                SelfForkWaveWork::Execute(input) => execute_owned_subagent(input).await,
                SelfForkWaveWork::Prepared(outcome) => outcome,
            };
            (outcome, started.elapsed().as_millis() as u64)
        },
        |work, skip| {
            let outcome = match work {
                SelfForkWaveWork::Prepared(outcome) => outcome,
                SelfForkWaveWork::Execute(input) => match skip {
                    WaveSlotSkip::CancelledBeforeSlot => cancelled_owned_subagent_outcome(
                        &input.run_id,
                        input.conversation_id,
                        &input.tool_call_id,
                        input.task,
                        &input.source,
                        input.issuer_trace_id.as_deref(),
                        input.child_spawn_depth,
                        input.instance_scope,
                    ),
                },
            };
            (outcome, 0)
        },
    )
    .await;

    for (idx, (outcome, duration_ms)) in outcomes {
        apply_self_fork_outcome(pass, &prepared[idx], outcome, duration_ms).await;
        *any_executed = true;
    }
    Ok(())
}

fn record_background_spawn_result(
    pass: &mut ToolPassRequest<'_>,
    prep: &PreparedTool,
    job_id: &str,
    agent_instance_id: Option<&str>,
    performance_mode: Option<&str>,
) {
    let body = super::run_subagent_delegation::background_job_handle_json(
        job_id,
        super::job_supervisor::JobStatus::Running,
        "subagent",
        agent_instance_id,
        performance_mode,
    );
    log::info!(
        "run_subagent background tool result conversation_id={} tool_call_id={} job_id={job_id}",
        pass.ctx.session.conversation_id,
        prep.tc.id
    );
    let persist = pass.ctx.persist.clone();
    super::util::push_tool_result(
        pass.ctx.transcript.history,
        pass.ctx.session.conversation_id,
        &pass.ctx.message_id,
        &prep.tc.id,
        &body,
        &persist,
    );
    let display = pass.ctx.session.state.tools.format_display_for(
        &prep.tc.name,
        &prep.args_value,
        pass.ctx.session.state.ui_locale(),
    );
    patch_assistant_tool_call_display(
        pass.ctx.transcript.history,
        &pass.ctx.message_id,
        &prep.tc.id,
        &display,
    );
    let (display_label, display_summary) = tool_display_stream_fields(&display);
    patch_assistant_tool_call_outcome(
        pass.ctx.transcript.history,
        &pass.ctx.message_id,
        &prep.tc.id,
        "running",
        Some(&body),
        None,
        None,
        display_label.as_deref(),
        display_summary.as_deref(),
    );
    let trace_id = pass.ctx.sub.as_ref().map(|s| s.trace_id.as_str());
    let scoped_message_id = pass.ctx.sub.as_ref().map(|s| s.scoped_message_id.as_str());
    // Live UI must see the job handle immediately (stop / 「后台执行中」 rely on result).
    emit(
        pass.ctx.session.stream,
        StreamEvent::ToolCallStatus {
            message_id: pass.ctx.message_id.clone(),
            tool_call_id: prep.tc.id.clone(),
            status: "running".into(),
            result: Some(body),
            error: None,
            duration_ms: None,
            display_label,
            display_summary,
            trace_id: trace_id_opt(trace_id),
            scoped_message_id: trace_id_opt(scoped_message_id),
        },
    );
}

async fn apply_self_fork_outcome(
    pass: &mut ToolPassRequest<'_>,
    prep: &PreparedTool,
    outcome: super::run_subagent_delegation::PreparedSubagentOutcome,
    duration_ms: u64,
) {
    let trace_id = pass.ctx.sub.as_ref().map(|sub| sub.trace_id.clone());
    let pending = {
        let agent_trace = active_parent_trace_mut(&mut pass.ctx.lead, &mut pass.ctx.sub);
        commit_subagent_outcome(
            &mut SubagentCommitContext {
                stream: pass.ctx.session.stream,
                conversation_id: pass.ctx.session.conversation_id,
                message_id: &pass.ctx.message_id,
                history: Some(pass.ctx.transcript.history),
                agent_trace,
                llm_stats: pass.ctx.stats.conversation_stats_mut(),
            },
            outcome,
        )
    };

    let recorded = pending
        .record_tool_result(|exec| async {
            record_tool_exec_outcome(
                &mut pass.ctx,
                &prep.tc,
                &prep.tool_id,
                &prep.args_value,
                exec,
                duration_ms,
                trace_id.as_deref(),
            )
            .await;
        })
        .await;

    let agent_trace = active_parent_trace_mut(&mut pass.ctx.lead, &mut pass.ctx.sub);
    finalize_subagent_outcome(
        &mut SubagentCommitContext {
            stream: pass.ctx.session.stream,
            conversation_id: pass.ctx.session.conversation_id,
            message_id: &pass.ctx.message_id,
            history: Some(pass.ctx.transcript.history),
            agent_trace,
            llm_stats: pass.ctx.stats.conversation_stats_mut(),
        },
        recorded,
    );
}

fn active_parent_trace_mut<'a>(
    lead: &'a mut Option<LeadToolPassConfig<'_>>,
    sub: &'a mut Option<SubToolPassConfig<'_>>,
) -> &'a mut Vec<crate::models::AgentTrace> {
    if let Some(lead) = lead.as_mut() {
        return lead.agent_trace;
    }
    if let Some(sub) = sub.as_mut() {
        return sub.agent_trace;
    }
    unreachable!("self-fork execution requires an active parent agent")
}

async fn run_one_prepared(
    pass: &mut ToolPassRequest<'_>,
    prepared: &[PreparedTool],
    prep_index: usize,
    sub_trace_id: &Option<String>,
    sub_scoped_id: Option<&str>,
) -> Result<OneToolOutcome> {
    let prep = &prepared[prep_index];
    let tc = &prep.tc;
    let run_id = pass
        .ctx
        .lead
        .as_ref()
        .map(|l| l.run_id.to_string())
        .or_else(|| {
            pass.ctx
                .sub
                .as_ref()
                .map(|s| s.instance_scope.run_id.clone())
        })
        .unwrap_or_default();
    let conversation_id = pass.ctx.session.conversation_id.to_string();
    let state = pass.ctx.session.state;

    // Fire pre_tool_call hooks; a rejection short-circuits before approval.
    {
        let outcome = state
            .hooks
            .run_pre_tool_call(&PreToolCallContext {
                run_id: &run_id,
                conversation_id: &conversation_id,
                message_id: pass.ctx.message_id.as_str(),
                tool_call_id: tc.id.as_str(),
                tool_name: prep.tool_id.as_str(),
                args: &prep.args_value,
                state,
            })
            .await?;
        if let HookOutcome::Reject { reason } = outcome {
            return Ok(OneToolOutcome {
                index: prep.index,
                exec: Ok((format!("被策略拦截: {reason}"), false, None)),
                duration_ms: 0,
                skipped: true,
                span_id: None,
            });
        }
    }

    if !run_approval_gate(
        &mut pass.ctx,
        tc,
        &prep.tool_id,
        &prep.args_value,
        sub_trace_id.as_deref(),
    )
    .await?
    {
        return Ok(OneToolOutcome {
            index: prep.index,
            exec: Ok(("用户已拒绝该工具调用".into(), false, None)),
            duration_ms: 0,
            skipped: true,
            span_id: None,
        });
    }

    let mut tool_span = TraceEvent::new(
        run_id.clone(),
        uuid::Uuid::new_v4().to_string(),
        SpanKind::ToolCall,
        prep.tool_id.as_str(),
    );
    tool_span.parent_span_id = Some("run-root".to_string());
    tool_span.run_id = run_id.clone();
    tool_span.conversation_id = conversation_id.clone();
    if let serde_json::Value::Object(ref mut attrs) = tool_span.attributes {
        attrs.insert("tool_id".into(), serde_json::json!(prep.tool_id));
    }
    tool_span.input = Some(capture_truncate(prep.args_value.clone(), CAPTURE_MAX_BYTES));
    let span_id = tool_span.span_id.clone();

    emit_tool_running(
        pass.ctx.session.stream,
        pass.ctx.session.state,
        pass.ctx.transcript.history,
        &pass.ctx.message_id,
        tc,
        &prep.tool_id,
        &prep.args_value,
        sub_trace_id.as_deref(),
        sub_scoped_id,
        pass.ctx.sub.as_ref().and_then(|s| s.background_job_id),
    );
    pass.ctx.stats.record_tool_invocation();
    let started = Instant::now();

    let exec = execute_tool_invocation(
        pass.ctx.session.stream,
        pass.ctx.session.state,
        pass.ctx.provider,
        pass.ctx.session.conversation_id,
        prep.task_board_store_key.as_str(),
        &pass.ctx.message_id,
        pass.ctx.transcript.history,
        tc,
        &prep.tool_id,
        prep.args_value.clone(),
        pass.ctx.lead.as_mut(),
        pass.ctx.sub.as_mut(),
        &pass.cancel,
        pass.ctx.stats,
        &pass.ctx.trigger_source,
        &pass.ctx.ask_user_deferred,
        Some(run_id.as_str()),
        Some(span_id.as_str()),
        pass.ctx.state_arc.clone(),
    )
    .await;

    let tool_failed = exec.is_err() || matches!(&exec, Ok((_, false, _)));
    if tool_failed {
        tool_span.set_error("tool_failed", "tool execution failed or reported not ok");
    }
    tool_span.output = Some(match &exec {
        Ok((text, ok, _)) => capture_truncate(
            serde_json::json!({ "ok": ok, "result": text }),
            CAPTURE_MAX_BYTES,
        ),
        Err(e) => serde_json::json!({ "error": tool_error_chain_text(&e) }),
    });
    tool_span.end();
    state.trace_bus.emit(tool_span);

    Ok(OneToolOutcome {
        index: prep.index,
        exec,
        duration_ms: started.elapsed().as_millis() as u64,
        skipped: false,
        span_id: Some(span_id),
    })
}

async fn apply_one_outcome(
    pass: &mut ToolPassRequest<'_>,
    prepared: &[PreparedTool],
    prep_index: usize,
    outcome: OneToolOutcome,
    sub_trace_id: &Option<String>,
    any_executed: &mut bool,
    task_board_succeeded: &mut bool,
    final_reply_output: &mut Option<String>,
) -> PostActionSettle {
    if outcome.skipped {
        *any_executed = true;
        return PostActionSettle::default();
    }
    let prep = &prepared[prep_index];
    let tc = &prep.tc;
    let tool_ok = matches!(&outcome.exec, Ok((_, ok, _)) if *ok);
    let final_reply_candidate = outcome.exec.as_ref().ok().and_then(|(out, ok, _)| {
        pass.ctx
            .session
            .state
            .tools
            .should_finalize_after_success(pass.final_tool_calls, &prep.tool_id, *ok)
            .then(|| out.clone())
    });

    let settle = record_tool_exec_outcome(
        &mut pass.ctx,
        tc,
        &prep.tool_id,
        &prep.args_value,
        outcome.exec,
        outcome.duration_ms,
        sub_trace_id.as_deref(),
    )
    .await;

    if let Some(out) = final_reply_candidate {
        *final_reply_output = Some(out);
    }
    if tool_ok && is_task_board_tool_name(&prep.tool_id) {
        if task_board_call_is_checkpoint(&prep.tool_id, &prep.args_value) {
            *task_board_succeeded = true;
        }
        let doc = pass
            .ctx
            .session
            .state
            .task_board_store
            .document(prep.task_board_store_key.as_str());
        emit_task_board_updated(
            pass.ctx.session.stream,
            pass.ctx.session.conversation_id,
            prep.task_board_store_key.as_str(),
            task_board_emit_anchor_for_store_key(&pass.ctx, prep.task_board_store_key.as_str()),
            doc.to_value(),
        );
    }
    *any_executed = true;
    settle
}

fn emit_tool_pass_cancelled(
    pass: &mut ToolPassRequest<'_>,
    prep: &PreparedTool,
    sub_trace_id: &Option<String>,
) {
    let err = crate::i18n::generation_stopped_msg();
    let scoped_message_id = pass.ctx.sub.as_ref().map(|s| s.scoped_message_id.as_str());
    emit_tool_failed(
        pass.ctx.session.stream,
        pass.ctx.message_id.as_str(),
        &prep.tc,
        sub_trace_id.as_deref(),
        scoped_message_id,
        err.as_str(),
    );
    patch_assistant_tool_call_outcome(
        pass.ctx.transcript.history,
        pass.ctx.message_id.as_str(),
        &prep.tc.id,
        "failed",
        None,
        Some(err.as_str()),
        Some(0),
        None,
        None,
    );
}

fn emit_tool_failed(
    stream: &super::StreamTx,
    message_id: &str,
    tc: &ToolCall,
    trace_id: Option<&str>,
    scoped_message_id: Option<&str>,
    err: &str,
) {
    emit(
        stream,
        StreamEvent::ToolCallStatus {
            message_id: message_id.to_string(),
            tool_call_id: tc.id.clone(),
            status: "failed".into(),
            result: None,
            error: Some(err.to_string()),
            duration_ms: Some(0),
            display_label: None,
            display_summary: None,
            trace_id: trace_id_opt(trace_id),
            scoped_message_id: trace_id_opt(scoped_message_id),
        },
    );
}

/// Patch the assistant tool-call display up front (serial) and build a deferred
/// `running` stream event. The event is emitted only once the self-fork acquires
/// a concurrency permit, so forks queued behind the limit are not shown as running.
fn build_self_fork_running_event(
    stream: &super::StreamTx,
    state: &super::app_state::AppState,
    history: &mut [crate::models::ChatMessage],
    message_id: &str,
    tc: &ToolCall,
    args_value: &serde_json::Value,
    trace_id: Option<&str>,
    scoped_message_id: Option<&str>,
) -> Option<(super::StreamTx, StreamEvent)> {
    let display = state
        .tools
        .format_display_for(&tc.name, args_value, state.ui_locale());
    patch_assistant_tool_call_display(history, message_id, &tc.id, &display);
    let (display_label, display_summary) = tool_display_stream_fields(&display);
    let event = StreamEvent::ToolCallStatus {
        message_id: message_id.to_string(),
        tool_call_id: tc.id.clone(),
        status: "running".into(),
        result: None,
        error: None,
        duration_ms: None,
        display_label,
        display_summary,
        trace_id: trace_id_opt(trace_id),
        scoped_message_id: trace_id_opt(scoped_message_id),
    };
    Some((stream.clone(), event))
}

fn emit_tool_running(
    stream: &super::StreamTx,
    state: &super::app_state::AppState,
    history: &mut [crate::models::ChatMessage],
    message_id: &str,
    tc: &ToolCall,
    _tool_id: &str,
    args_value: &serde_json::Value,
    trace_id: Option<&str>,
    scoped_message_id: Option<&str>,
    _background_job_id: Option<&str>,
) {
    let display = state
        .tools
        .format_display_for(&tc.name, args_value, state.ui_locale());
    patch_assistant_tool_call_display(history, message_id, &tc.id, &display);
    let (display_label, display_summary) = tool_display_stream_fields(&display);
    emit(
        stream,
        StreamEvent::ToolCallStatus {
            message_id: message_id.to_string(),
            tool_call_id: tc.id.clone(),
            status: "running".into(),
            result: None,
            error: None,
            duration_ms: None,
            display_label,
            display_summary,
            trace_id: trace_id_opt(trace_id),
            scoped_message_id: trace_id_opt(scoped_message_id),
        },
    );
}

#[cfg(test)]
mod self_fork_wave_tests {
    use super::batch::{plan_tool_batch, PlanToolBatchInput, ToolWave};
    use super::{collect_self_fork_wave, SelfForkWaveItem, WaveSlotSkip};
    use crate::chat_service::job_supervisor::JobSupervisor;
    use crate::models::ModelSettings;
    use crate::models::ToolCall;
    use crate::tools::parallel::ParallelLimits;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    fn planned_self_fork_indices(count: usize) -> Vec<usize> {
        let registry = crate::tools::ToolRegistry::new();
        let store = Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&registry, store);
        let batch: Vec<_> = (0..count)
            .map(|index| ToolCall {
                id: format!("call-{index}"),
                name: "run_subagent".into(),
                arguments: r#"{"agentId":"self","goal":"work"}"#.into(),
                status: "pending".into(),
                result: None,
                error: None,
                duration_ms: None,
                risk_level: None,
                display_label: None,
                resolved_arguments: None,
                display_summary: None,
            })
            .collect();
        let parsed = vec![serde_json::json!({"agentId": "self", "goal": "work"}); count];
        let tool_ids = vec!["run_subagent".to_string(); count];
        let plan = plan_tool_batch(PlanToolBatchInput {
            registry: &registry,
            batch: &batch,
            parsed_args: &parsed,
            tool_ids: &tool_ids,
            ctx: &crate::session_ctx::SessionCtx::new(
                crate::env::test_denied_env(),
                "test",
                "conversation",
                ".",
            ),
            workspace_root: ".",
            conversation_id: "conversation",
            force_serial: false,
            max_parallel_tools: 8,
        });
        match plan.waves.as_slice() {
            [ToolWave::ParallelSelfFork(indices)] => indices.clone(),
            waves => panic!("expected one self-fork wave, got {waves:?}"),
        }
    }

    async fn observed_peak_for_setting(limit: u32) -> usize {
        let settings = ModelSettings {
            max_parallel_sub_agents: Some(limit),
            ..Default::default()
        };
        let limits = ParallelLimits::from_settings(&settings);
        let jobs = JobSupervisor::new();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let active_for_run = active.clone();
        let peak_for_run = peak.clone();
        let items = (0..3)
            .map(|index| SelfForkWaveItem {
                index,
                task_id: format!("task-{index}"),
                tool_call_id: format!("call-{index}"),
                input: index,
                running_event: None,
            })
            .collect();
        let outcomes = collect_self_fork_wave(
            items,
            &jobs,
            "conv-peak",
            limits.max_parallel_sub_agents,
            true,
            tokio_util::sync::CancellationToken::new(),
            move |index| {
                let active = active_for_run.clone();
                let peak = peak_for_run.clone();
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    index
                }
            },
            |_, skip| panic!("unexpected skip: {skip:?}"),
        )
        .await;

        assert_eq!(
            outcomes.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        peak.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn self_fork_wave_uses_effective_runtime_concurrency_limit() {
        assert_eq!(observed_peak_for_setting(1).await, 1);
        assert_eq!(observed_peak_for_setting(2).await, 2);
    }

    #[tokio::test]
    async fn self_fork_wave_commits_owned_outcomes_in_tool_call_order() {
        let jobs = JobSupervisor::new();
        let completion_order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let items = (0..2)
            .map(|index| SelfForkWaveItem {
                index,
                task_id: format!("task-{index}"),
                tool_call_id: format!("call-{index}"),
                input: index,
                running_event: None,
            })
            .collect();
        let outcomes = collect_self_fork_wave(
            items,
            &jobs,
            "conv-order",
            2,
            true,
            tokio_util::sync::CancellationToken::new(),
            {
                let completion_order = completion_order.clone();
                move |index| {
                    let completion_order = completion_order.clone();
                    async move {
                        if index == 0 {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                        }
                        completion_order.lock().unwrap().push(index);
                        format!("outcome-{index}")
                    }
                }
            },
            |_, skip| panic!("unexpected skip: {skip:?}"),
        )
        .await;

        assert_eq!(*completion_order.lock().unwrap(), vec![1, 0]);
        let committed = outcomes;
        assert_eq!(
            committed,
            vec![(0, "outcome-0".to_string()), (1, "outcome-1".to_string())]
        );
    }

    #[tokio::test]
    async fn queued_self_fork_starts_when_any_permit_is_released() {
        let jobs = JobSupervisor::new();
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let items = planned_self_fork_indices(3)
            .into_iter()
            .map(|prepared_index| SelfForkWaveItem {
                index: prepared_index,
                task_id: format!("task-{prepared_index}"),
                tool_call_id: format!("call-{prepared_index}"),
                input: prepared_index,
                running_event: None,
            })
            .collect();
        collect_self_fork_wave(
            items,
            &jobs,
            "conv-queue",
            2,
            true,
            tokio_util::sync::CancellationToken::new(),
            {
                let events = events.clone();
                move |index| {
                    let events = events.clone();
                    async move {
                        events.lock().unwrap().push(format!("start-{index}"));
                        let delay = match index {
                            0 => 10,
                            1 => 80,
                            _ => 0,
                        };
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        events.lock().unwrap().push(format!("finish-{index}"));
                    }
                }
            },
            |_, skip| panic!("unexpected skip: {skip:?}"),
        )
        .await;

        let events = events.lock().unwrap();
        let finish_first = events.iter().position(|event| event == "finish-0").unwrap();
        let start_third = events.iter().position(|event| event == "start-2").unwrap();
        let finish_second = events.iter().position(|event| event == "finish-1").unwrap();
        assert!(finish_first < start_third);
        assert!(start_third < finish_second);
    }

    #[tokio::test]
    async fn sibling_failure_keeps_every_self_fork_outcome() {
        let jobs = JobSupervisor::new();
        let items = (0..3)
            .map(|index| SelfForkWaveItem {
                index,
                task_id: format!("task-{index}"),
                tool_call_id: format!("call-{index}"),
                input: index,
                running_event: None,
            })
            .collect();
        let outcomes = collect_self_fork_wave(
            items,
            &jobs,
            "conv-fail",
            3,
            true,
            tokio_util::sync::CancellationToken::new(),
            |index| async move {
                if index == 1 {
                    Err("boom")
                } else {
                    Ok(index)
                }
            },
            |_, skip| panic!("unexpected skip: {skip:?}"),
        )
        .await;

        assert_eq!(outcomes.len(), 3);
        assert!(outcomes[0].1.is_ok());
        assert!(outcomes[1].1.is_err());
        assert!(outcomes[2].1.is_ok());
    }

    #[tokio::test]
    async fn cancellation_keeps_running_and_queued_self_fork_outcomes() {
        let jobs = JobSupervisor::new();
        let cancel = tokio_util::sync::CancellationToken::new();
        let started = Arc::new(AtomicUsize::new(0));
        let items = (0..3)
            .map(|index| SelfForkWaveItem {
                index,
                task_id: format!("task-{index}"),
                tool_call_id: format!("call-{index}"),
                input: index,
                running_event: None,
            })
            .collect();
        let cancel_when_running = cancel.clone();
        let started_for_cancel = started.clone();
        let cancel_task = tokio::spawn(async move {
            while started_for_cancel.load(Ordering::SeqCst) < 2 {
                tokio::task::yield_now().await;
            }
            cancel_when_running.cancel();
        });
        let outcomes = collect_self_fork_wave(
            items,
            &jobs,
            "conv-cancel",
            2,
            true,
            cancel.clone(),
            {
                let cancel = cancel.clone();
                let started = started.clone();
                move |_| {
                    let cancel = cancel.clone();
                    let started = started.clone();
                    async move {
                        started.fetch_add(1, Ordering::SeqCst);
                        cancel.cancelled().await;
                        "cancelled"
                    }
                }
            },
            |_, skip| match skip {
                WaveSlotSkip::CancelledBeforeSlot => "cancelled",
            },
        )
        .await;
        cancel_task.await.unwrap();

        assert_eq!(outcomes.len(), 3);
        assert!(outcomes.iter().all(|(_, status)| *status == "cancelled"));
        assert_eq!(
            started.load(Ordering::SeqCst),
            2,
            "queued fork must not execute without a slot"
        );
    }

    #[tokio::test]
    async fn cancellation_does_not_block_queued_self_fork_on_pool() {
        let jobs = JobSupervisor::new();
        let cancel = tokio_util::sync::CancellationToken::new();
        let started = Arc::new(AtomicUsize::new(0));
        let items = (0..2)
            .map(|index| SelfForkWaveItem {
                index,
                task_id: format!("task-{index}"),
                tool_call_id: format!("call-{index}"),
                input: index,
                running_event: None,
            })
            .collect();
        let cancel_when_running = cancel.clone();
        let started_for_cancel = started.clone();
        let cancel_task = tokio::spawn(async move {
            while started_for_cancel.load(Ordering::SeqCst) < 1 {
                tokio::task::yield_now().await;
            }
            cancel_when_running.cancel();
        });
        let started_at = std::time::Instant::now();
        let outcomes = collect_self_fork_wave(
            items,
            &jobs,
            "conv-cancel-queue",
            1,
            true,
            cancel.clone(),
            {
                let cancel = cancel.clone();
                let started = started.clone();
                move |index| {
                    let cancel = cancel.clone();
                    let started = started.clone();
                    async move {
                        started.fetch_add(1, Ordering::SeqCst);
                        if index == 0 {
                            cancel.cancelled().await;
                        }
                        index
                    }
                }
            },
            |index, skip| {
                assert!(matches!(skip, WaveSlotSkip::CancelledBeforeSlot));
                index
            },
        )
        .await;
        cancel_task.await.unwrap();

        assert!(
            started_at.elapsed() < Duration::from_millis(500),
            "queued fork must not wait on the pool after cancel"
        );
        assert_eq!(outcomes.len(), 2);
        assert_eq!(started.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn nested_wave_does_not_take_extra_root_slots() {
        let jobs = JobSupervisor::new();
        let _ancestor = jobs
            .acquire_root(
                "conv-nested",
                1,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let items = (0..3)
            .map(|index| SelfForkWaveItem {
                index,
                task_id: format!("task-{index}"),
                tool_call_id: format!("call-{index}"),
                input: index,
                running_event: None,
            })
            .collect();
        let active_r = active.clone();
        let peak_r = peak.clone();
        collect_self_fork_wave(
            items,
            &jobs,
            "conv-nested",
            1,
            false,
            tokio_util::sync::CancellationToken::new(),
            move |_| {
                let active = active_r.clone();
                let peak = peak_r.clone();
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            },
            |_, skip| panic!("unexpected skip: {skip:?}"),
        )
        .await;
        // Nested path does not queue on the root cap — all three can overlap.
        assert_eq!(peak.load(Ordering::SeqCst), 3);
        assert_eq!(jobs.pool_running_roots("conv-nested"), 1);
    }

    #[tokio::test]
    async fn nested_wave_without_ancestor_promotes_to_root_and_executes() {
        let jobs = JobSupervisor::new();
        let executed = Arc::new(AtomicUsize::new(0));
        let items = (0..2)
            .map(|index| SelfForkWaveItem {
                index,
                task_id: format!("task-{index}"),
                tool_call_id: format!("call-{index}"),
                input: index,
                running_event: None,
            })
            .collect();
        let executed_run = executed.clone();
        let outcomes = collect_self_fork_wave(
            items,
            &jobs,
            "conv-nested-promote",
            1,
            false,
            tokio_util::sync::CancellationToken::new(),
            move |index| {
                let executed = executed_run.clone();
                async move {
                    executed.fetch_add(1, Ordering::SeqCst);
                    index
                }
            },
            |_, skip| panic!("unexpected skip: {skip:?}"),
        )
        .await;
        // No ancestor root: each nested item is promoted to a root slot instead
        // of being refused, so the work is never dropped.
        assert_eq!(executed.load(Ordering::SeqCst), 2);
        assert_eq!(outcomes, vec![(0, 0), (1, 1)]);
        assert_eq!(jobs.pool_running_roots("conv-nested-promote"), 0);
    }
}
