//! Unified run dispatcher: the single callable / event-triggered entry point
//! for running the agent.
//!
//! All trigger sources (Tauri IPC, HTTP Runs API, webhook, cron, IM channel,
//! internal event) normalize into a [`TriggerRequest`] and call
//! [`RunDispatcher::dispatch`]. The dispatcher owns:
//!
//! - a [`RunQueue`] (nested `session:*` + `global:main`/`global:cron` lane queues),
//! - an [`AgentEventBus`] (typed, per-run-sequenced event stream),
//! - a per-run [`CancellationToken`] registry,
//! - the `runs` table lifecycle (via [`AppState::session_index`]).
//!
//! Execution itself still goes through [`crate::chat_service::run_chat`]; the
//! dispatcher wraps it with queueing, idempotency, status persistence, event
//! emission, and cancellation. This keeps Phase 1 a no-behavior-change wrap:
//! existing callers can keep calling `run_chat` directly while new callers go
//! through the dispatcher, and both share the same `AppState`.
//!
//! Design references:
//! - openclaw `agent` RPC: ack-then-stream-then-final, idempotency key, lane
//!   queue, `emitAgentEvent` bus.
//! - hermes `GatewayRunner._handle_message`: one dispatch pipeline behind many
//!   platform adapters; plugins register `pre_gateway_dispatch` hooks.

pub mod hooks;
pub mod queue;
pub mod trigger;

pub use hooks::{
    HookIdentity, HookOutcome, HookRegistry, OnRunCancelledHook, OnRunFailedHook,
    OnRunFinishedHook, OnRunStartedHook, OnTriggerReceivedHook, PostToolCallContext,
    PostToolCallHook, PreDispatchContext, PreDispatchHook, PreToolCallContext, PreToolCallHook,
    RunCancelledContext, RunFailedContext, RunFinishedContext, RunStartedContext,
    TriggerReceivedContext,
};
pub use queue::{
    resolve_global_lane, resolve_session_lane, BackgroundJobOccupancyView, LaneQueueView,
    PendingRunView, Permit, QueueError, QueueLanesSnapshot, QueueWaiterView, RunQueue,
    RunQueueSnapshot, LANE_CRON, LANE_MAIN,
};
pub use trigger::{
    apply_deliver_string, normalize_deliver_spec, resolve_deliver_marker, DeliverTarget,
    RunAcceptStatus, RunHandle, RunOutcome, TriggerMeta, TriggerRequest, TriggerSource,
};

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::FutureExt;
use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::agent_events::{stream_event_to_agent_event, AgentEvent, AgentEventBus};
use crate::chat_service::{run_chat, AppState, ChatRunOutcome};
use crate::conversation_store::runs::RunStatus;
use crate::models::ChatMessage;

/// Default global concurrency cap when settings omit an explicit value.
pub const DEFAULT_MAX_CONCURRENT: usize = 4;

/// After `cancel`, wait this long for `run_chat` to unwind (sub-agent / tools)
/// before aborting the runner so the session lane is not held forever.
const CANCEL_UNWIND_TIMEOUT: Duration = Duration::from_secs(8);

/// After abort, wait this long for the runner task to drop its lane permit.
const CANCEL_ABORT_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// How often to sweep ghost lane holders / orphan queued rows while the process lives.
const LANE_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

/// Resolve dispatcher global cap from merged user settings (1..=64).
pub fn resolve_max_concurrent_runs(settings: &crate::models::ModelSettings) -> usize {
    settings.max_concurrent_runs.clamp(1, 64) as usize
}

/// In-process run dispatcher. Constructed once per host process and shared by
/// all trigger sources. Cheap to clone (one `Arc`).
#[derive(Clone)]
pub struct RunDispatcher {
    inner: Arc<Inner>,
}

struct Inner {
    state: Arc<AppState>,
    queue: RunQueue,
    events: AgentEventBus,
    hooks: Arc<HookRegistry>,
    cancels: Mutex<HashMap<String, CancellationToken>>,
    /// Live runner tasks; abort after cancel timeout so a stuck sub-agent cannot
    /// pin `session:*` forever (next send would sit in 待执行 with no reply).
    tasks: Mutex<HashMap<String, JoinHandle<()>>>,
}

struct TaskMapCleanup {
    inner: Arc<Inner>,
    run_id: String,
}

impl Drop for TaskMapCleanup {
    fn drop(&mut self) {
        self.inner.tasks.lock().remove(&self.run_id);
    }
}

impl RunDispatcher {
    /// Build a dispatcher backed by the given [`AppState`]. Uses the default
    /// global concurrency cap and an empty [`HookRegistry`]; register hooks via
    /// [`Self::hooks_mut`] before serving triggers, or use
    /// [`Self::with_hooks`].
    pub fn new(state: Arc<AppState>) -> Self {
        Self::with_max_concurrent(state, DEFAULT_MAX_CONCURRENT)
    }

    /// Build with an explicit global concurrency cap (clamped to >= 1).
    pub fn with_max_concurrent(state: Arc<AppState>, max_concurrent: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                state,
                queue: RunQueue::new(max_concurrent),
                events: AgentEventBus::new(),
                hooks: Arc::new(HookRegistry::new()),
                cancels: Mutex::new(HashMap::new()),
                tasks: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Build with a pre-populated [`HookRegistry`] (e.g. with built-in hooks
    /// registered by the host). Build the registry with `&mut` first, wrap in
    /// `Arc`, then pass here:
    ///
    /// ```ignore
    /// let mut hooks = HookRegistry::new();
    /// hooks.register_on_run_finished(Arc::new(MyHook));
    /// let dispatcher = RunDispatcher::with_hooks(state, Arc::new(hooks));
    /// ```
    pub fn with_hooks(state: Arc<AppState>, hooks: Arc<HookRegistry>) -> Self {
        Self::with_hooks_and_max_concurrent(state, hooks, DEFAULT_MAX_CONCURRENT)
    }

    /// Build with a pre-populated [`HookRegistry`] and an explicit global
    /// concurrency cap.
    pub fn with_hooks_and_max_concurrent(
        state: Arc<AppState>,
        hooks: Arc<HookRegistry>,
        max_concurrent: usize,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state,
                queue: RunQueue::new(max_concurrent),
                events: AgentEventBus::new(),
                hooks,
                cancels: Mutex::new(HashMap::new()),
                tasks: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn events(&self) -> &AgentEventBus {
        &self.inner.events
    }

    pub fn queue(&self) -> &RunQueue {
        &self.inner.queue
    }

    pub(crate) fn app_state(&self) -> &Arc<AppState> {
        &self.inner.state
    }

    /// Lane queue + persisted `queued` runs for settings / observability UI.
    pub fn queue_snapshot(&self) -> RunQueueSnapshot {
        let lanes = self.inner.queue.snapshot();
        let active_run_ids: std::collections::HashSet<String> =
            self.inner.cancels.lock().keys().cloned().collect();
        let pending_runs = self
            .inner
            .state
            .session_index
            .runs_list_queued(64)
            .unwrap_or_else(|e| {
                log::warn!("queue_snapshot: runs_list_queued failed: {e:#}");
                Vec::new()
            })
            .into_iter()
            .filter(|r| active_run_ids.contains(&r.run_id))
            .map(|r| PendingRunView {
                run_id: r.run_id,
                conversation_id: r.conversation_id,
                trigger_source: r.trigger_source,
                created_at_ms: r.created_at_ms,
            })
            .collect();
        let background_jobs = self
            .inner
            .state
            .jobs
            .occupancy_by_conversation()
            .into_iter()
            .map(|(conversation_id, running_count)| {
                let jobs = self
                    .inner
                    .state
                    .jobs
                    .occupancy_items_for_conversation(&conversation_id);
                BackgroundJobOccupancyView {
                    conversation_id,
                    running_count,
                    jobs,
                }
            })
            .collect();
        RunQueueSnapshot {
            max_concurrent_main: lanes.max_concurrent_main,
            max_concurrent_cron: lanes.max_concurrent_cron,
            lanes: lanes.lanes,
            pending_runs,
            background_jobs,
        }
    }

    /// Free lane slots held by runs that are already terminal in the DB, and
    /// cancel DB `queued` rows that have no in-memory cancel token / waiter
    /// (orphans after a stuck abort or lost task).
    pub fn reconcile_lane_occupancy(&self) {
        let holders = self.inner.queue.active_run_ids();
        for run_id in &holders {
            let terminal = self
                .inner
                .state
                .session_index
                .runs_get(run_id)
                .ok()
                .flatten()
                .is_some_and(|r| crate::conversation_store::runs::is_terminal_status_str(&r.status));
            if terminal {
                log::warn!(
                    "dispatch: reconcile force-releasing terminal run still holding lane run_id={run_id}"
                );
                self.inner.queue.force_release_run(run_id);
                self.inner.cancels.lock().remove(run_id);
            }
        }

        let live_cancels: std::collections::HashSet<String> =
            self.inner.cancels.lock().keys().cloned().collect();
        let queued = self
            .inner
            .state
            .session_index
            .runs_list_queued(128)
            .unwrap_or_default();
        for rec in queued {
            if live_cancels.contains(&rec.run_id) {
                continue;
            }
            // No in-memory runner / waiter for this queued row — mark cancelled
            // so refresh UI does not treat it as live work.
            log::warn!(
                "dispatch: reconcile cancelling orphan queued run_id={} conversation_id={}",
                rec.run_id,
                rec.conversation_id
            );
            let _ = self.inner.state.session_index.runs_set_status(
                &rec.run_id,
                RunStatus::Cancelled,
                Some("reconciled: orphan queued run with no live runner"),
            );
        }
    }

    /// Background sweep for ghost lane holders / orphan queued rows.
    pub fn spawn_reconcile_loop(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(LANE_RECONCILE_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                this.reconcile_lane_occupancy();
            }
        });
        log::info!(
            "dispatch: lane reconcile loop started interval_secs={}",
            LANE_RECONCILE_INTERVAL.as_secs()
        );
    }

    /// Update global run concurrency cap (see [`RunQueue::set_max_concurrent`]).
    pub fn set_max_concurrent(&self, max_concurrent: usize) {
        self.inner.queue.set_max_concurrent(max_concurrent);
    }

    pub fn hooks(&self) -> &HookRegistry {
        &self.inner.hooks
    }

    /// Unified dispatch entry. Returns immediately with a [`RunHandle`]; the
    /// run executes asynchronously. Subscribe via [`events`] / [`wait`].
    ///
    /// [`events`]: RunDispatcher::events
    /// [`wait`]: RunDispatcher::wait
    /// `uiBindings.hostKind` for a run's trigger messages, derived from its
    /// trigger source. Stamped before dispatch so the store can record
    /// `messages.origin` without guessing from content.
    fn trigger_origin_host_kind(req: &TriggerRequest) -> &'static str {
        use crate::conversation_store::origin::{
            HOST_KIND_CRON, HOST_KIND_IDLE_JOB_PUSH, HOST_KIND_IM_INBOUND, HOST_KIND_INTERNAL,
            HOST_KIND_USER_INPUT, HOST_KIND_WEBHOOK_INBOUND,
        };
        match req.trigger_source {
            TriggerSource::Ipc | TriggerSource::HttpRuns => HOST_KIND_USER_INPUT,
            TriggerSource::Im => HOST_KIND_IM_INBOUND,
            TriggerSource::Webhook => HOST_KIND_WEBHOOK_INBOUND,
            TriggerSource::Cron => HOST_KIND_CRON,
            TriggerSource::Internal => {
                let label = req.trigger_meta.internal_label.as_deref().map(str::trim);
                if label == Some(HOST_KIND_IDLE_JOB_PUSH) {
                    HOST_KIND_IDLE_JOB_PUSH
                } else {
                    HOST_KIND_INTERNAL
                }
            }
        }
    }

    /// Stamp provenance on trigger user messages that carry no marker yet. An
    /// existing marker always wins (the idle job push sets `idle_job_push`
    /// before dispatch). Unstamped rows are stored as `origin = NULL`, never
    /// as `human`.
    fn stamp_trigger_origin(req: &mut TriggerRequest) {
        let kind = Self::trigger_origin_host_kind(req);
        for msg in req.messages.iter_mut() {
            if !matches!(msg.role, crate::models::Role::User) {
                continue;
            }
            let already = msg
                .ui_bindings
                .as_ref()
                .and_then(|b| b.host_kind.as_deref())
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if already {
                continue;
            }
            msg.ui_bindings
                .get_or_insert_with(crate::models::MessageUiBindings::default)
                .host_kind = Some(kind.to_string());
        }
    }

    pub async fn dispatch(&self, mut req: TriggerRequest) -> anyhow::Result<RunHandle> {
        // 0. on_trigger_received: hooks may rewrite or reject before any state
        // mutation. A rewrite replaces `req` for the rest of dispatch.
        {
            let mut ctx = TriggerReceivedContext { req: req.clone() };
            match self.inner.hooks.run_on_trigger_received(&mut ctx).await? {
                HookOutcome::Continue => {}
                HookOutcome::Rewrite(new_req) => {
                    log::info!("dispatch: on_trigger_received rewrote request");
                    req = new_req;
                }
                HookOutcome::Reject { reason } => {
                    log::info!("dispatch: rejected by on_trigger_received: {reason}");
                    anyhow::bail!("trigger rejected: {reason}");
                }
            }
        }

        // Provenance: stamp this run's trigger messages with who authored them
        // before anything is persisted. `messages.origin` is derived from this
        // marker at write time; unstamped rows store NULL, never "human".
        Self::stamp_trigger_origin(&mut req);

        // 1. Resolve conversation id (Phase 1: caller must supply one).
        let conversation_id = match req.conversation_id.clone() {
            Some(id) if !id.trim().is_empty() => id,
            other => anyhow::bail!(
                "dispatch: conversation_id is required (got {:?}); Phase 1 callers must supply one",
                other
            ),
        };

        // 2. Idempotency check: reuse existing run if the key matches.
        if let Some(key) = req.idempotency_key.as_deref() {
            if !key.trim().is_empty() {
                if let Ok(Some((existing_run_id, status))) = self
                    .inner
                    .state
                    .session_index
                    .runs_find_by_idempotency_key(key)
                {
                    log::info!(
                        "dispatch: idempotency key {} reused existing run_id={} status={}",
                        key,
                        existing_run_id,
                        status
                    );
                    return Ok(RunHandle {
                        run_id: existing_run_id.clone(),
                        status: RunAcceptStatus::Reused,
                        reused_run_id: Some(existing_run_id),
                    });
                }
            }
        }

        // 3. Resolve run id.
        let run_id = req
            .run_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        req.run_id = Some(run_id.clone());

        // 3b. pre_dispatch: hooks may reject before queueing (no rewrite here;
        // the request is settled). Fires after idempotency + run-id resolution
        // so the hook sees the final run_id.
        let pre_lane = req
            .lane
            .clone()
            .or_else(|| req.conversation_id.clone())
            .unwrap_or_else(|| "default".to_string());
        {
            let ctx = PreDispatchContext {
                run_id: &run_id,
                conversation_id: &conversation_id,
                lane: &pre_lane,
                trigger_source: req.trigger_source,
            };
            match self.inner.hooks.run_pre_dispatch(&ctx).await? {
                HookOutcome::Continue => {}
                HookOutcome::Rewrite(_) => {}
                HookOutcome::Reject { reason } => {
                    log::info!("dispatch: rejected by pre_dispatch: {reason}");
                    anyhow::bail!("dispatch rejected: {reason}");
                }
            }
        }

        // 4. Persist queued row + emit RunQueued.
        let trigger_meta_json =
            serde_json::to_string(&req.trigger_meta).unwrap_or_else(|_| "{}".into());
        let inserted = self.inner.state.session_index.runs_insert_queued(
            &run_id,
            &conversation_id,
            req.trigger_source,
            &trigger_meta_json,
            req.idempotency_key.as_deref(),
        )?;
        if !inserted {
            // A row with this run_id already exists. Treat as reuse.
            log::warn!(
                "dispatch: run_id {} already present in runs table; returning Reused",
                run_id
            );
            return Ok(RunHandle {
                run_id: run_id.clone(),
                status: RunAcceptStatus::Reused,
                reused_run_id: Some(run_id),
            });
        }

        // Persist inbound messages at accept time (not only when the runner
        // starts). Otherwise a queued follow-up is lost on refresh if the lane
        // never frees and run_chat never runs.
        if !req.messages.is_empty() {
            if let Err(e) =
                crate::conversation_session::append_missing(&conversation_id, &req.messages)
            {
                log::warn!(
                    "dispatch: persist messages at accept failed conversation_id={conversation_id} run_id={run_id}: {e:#}"
                );
            }
        }

        self.inner.events.emit(AgentEvent::RunQueued {
            run_id: run_id.clone(),
            seq: 0,
            ts: 0,
        });

        // 5. Register cancellation token for this run.
        let cancel = CancellationToken::new();
        self.inner
            .cancels
            .lock()
            .insert(run_id.clone(), cancel.clone());

        // 6. Spawn the runner task.
        let this = self.clone();
        let trigger_source = req.trigger_source;
        let lane = req
            .lane
            .clone()
            .or_else(|| req.conversation_id.clone())
            .unwrap_or_else(|| "default".to_string());
        // Pin the resolved lane back onto the request so the queue and the
        // runner agree on the lane key (the queue recomputes it from req).
        req.lane = Some(lane.clone());
        let lane_log = lane.clone();
        let run_id_task = run_id.clone();
        let conv_id_task = conversation_id.clone();
        let web_session_auth = req.web_session_auth.clone();
        let access_host = req.access_host.clone();
        // Heap-pin each scope boundary so access_host → web_session →
        // run_runner does not nest as one giant debug `poll` chain.
        let join = tokio::spawn(async move {
            Box::pin(async move {
                crate::access_host_scope::run_scoped(access_host, || {
                    Box::pin(async move {
                        crate::web_request_auth::run_with_optional_web_session(
                            web_session_auth,
                            || {
                                Box::pin(async move {
                                    this.run_runner(req, run_id_task, conv_id_task, cancel)
                                        .await
                                })
                            },
                        )
                        .await
                    })
                })
                .await
            })
            .await;
        });
        self.inner.tasks.lock().insert(run_id.clone(), join);

        log::info!(
            "dispatch: accepted run_id={} conversation_id={} source={} lane={}",
            run_id,
            conversation_id,
            trigger_source,
            lane_log,
        );

        Ok(RunHandle {
            run_id,
            status: RunAcceptStatus::Accepted,
            reused_run_id: None,
        })
    }

    /// Runner body: acquire queue slot, start run_chat, bridge stream events
    /// to the agent event bus, persist terminal status.
    async fn run_runner(
        self,
        req: TriggerRequest,
        run_id: String,
        conversation_id: String,
        cancel: CancellationToken,
    ) {
        // 登记「这个会话有回合在跑」：空闲清扫靠它判「绝对不能销毁」。
        // guard 随 runner 结束掉落（正常结束 / panic / 任务被 abort 都算）。
        let _turn = crate::run_activity::TurnGuard::enter(&conversation_id);
        let _task_cleanup = TaskMapCleanup {
            inner: self.inner.clone(),
            run_id: run_id.clone(),
        };
        // Acquire lane + global permit (cancellable while queued).
        let permit = match self.inner.queue.acquire(req.clone(), cancel.clone()).await {
            Ok(p) => p,
            Err(QueueError::Cancelled) => {
                self.finalize_terminal(
                    &run_id,
                    &conversation_id,
                    RunStatus::Cancelled,
                    None,
                    AgentEvent::RunCancelled {
                        run_id: run_id.clone(),
                        conversation_id: conversation_id.clone(),
                        seq: 0,
                        ts: 0,
                    },
                )
                .await;
                return;
            }
            Err(QueueError::Closed) => {
                self.finalize_terminal(
                    &run_id,
                    &conversation_id,
                    RunStatus::Failed,
                    Some("run queue closed"),
                    AgentEvent::RunFailed {
                        run_id: run_id.clone(),
                        conversation_id: conversation_id.clone(),
                        error: "run queue closed".into(),
                        seq: 0,
                        ts: 0,
                    },
                )
                .await;
                return;
            }
        };

        // Status -> running, emit RunStarted.
        if let Err(e) =
            self.inner
                .state
                .session_index
                .runs_set_status(&run_id, RunStatus::Running, None)
        {
            log::warn!("dispatch: set running status failed run_id={run_id}: {e}");
        }
        self.inner.events.emit(AgentEvent::RunStarted {
            run_id: run_id.clone(),
            conversation_id: conversation_id.clone(),
            seq: 0,
            ts: 0,
        });
        // Fire on_run_started observers (errors warn-logged, never abort).
        self.inner
            .hooks
            .run_on_run_started(&RunStartedContext {
                run_id: run_id.clone(),
                conversation_id: conversation_id.clone(),
                state: self.inner.state.clone(),
            })
            .await;

        // Build the per-run mpsc channel that run_chat pushes StreamEvents into.
        // `run_chat`'s `emit` calls `publish_stream`, which both broadcasts to
        // global UI subscribers AND sends to this tx. We drain rx in a forwarder
        // task that converts each StreamEvent to an AgentEvent tagged with our
        // run_id. The terminal StreamEvent::Done / Error are NOT converted here
        // (the dispatcher is the single source of truth for run status).
        let session_user_id = self
            .inner
            .state
            .session_index
            .session_user_id(&conversation_id)
            .unwrap_or_default();
        let (tx, mut rx) =
            crate::models::ChatStreamSender::pair(&conversation_id, &session_user_id);
        let events = self.inner.events.clone();
        let run_id_fwd = run_id.clone();
        let fwd_handle = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let Some(agent_ev) = stream_event_to_agent_event(&run_id_fwd, &ev) {
                    events.emit(agent_ev);
                }
            }
        });

        // Execute run_chat. Cancellation: the existing AppState.cancels map is
        // keyed by conversation_id and consulted by the agent loop's round
        // guards. We register our own CancellationToken there too so
        // `AppState::cancel(conversation_id)` (legacy path) cancels our run,
        // and `RunDispatcher::cancel(run_id)` (new path) does the same.
        self.inner
            .state
            .cancels
            .lock()
            .insert(conversation_id.clone(), cancel.clone());

        let im_auto_deliver = match &req.deliver {
            DeliverTarget::Im { .. } => true,
            DeliverTarget::None | DeliverTarget::Webhook { .. } => req
                .trigger_meta
                .extra
                .as_ref()
                .and_then(|v| v.get("deliver"))
                .and_then(|v| v.as_str())
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false),
        };
        // A panic anywhere in the agent loop must still produce a terminal status:
        // otherwise the run stays `running` forever and every waiter (UI stream, IM
        // reply, `wait()`) hangs with no error to show.
        let run = Box::pin(run_chat(
            tx,
            self.inner.state.clone(),
            conversation_id.clone(),
            req.messages,
            req.agent_skill_state,
            req.lead_agent_id,
            req.performance_mode,
            req.tool_rounds_used_single_start,
            req.workspace_root,
            req.workspace_inherit_disabled,
            Some(req.trigger_source),
            im_auto_deliver,
            Some(run_id.clone()),
            req.turn_summons,
        ));
        let result = match std::panic::AssertUnwindSafe(run).catch_unwind().await {
            Ok(result) => result,
            Err(payload) => {
                let detail = crate::logging::panic_payload_message(payload.as_ref());
                log::error!(
                    "dispatch: run panicked run_id={run_id} conversation_id={conversation_id}: {detail}"
                );
                let msg = format!("运行异常中断：{detail}");
                // run_chat never reached its Error/Done emit; UI `generating` would stick
                // forever without a broadcast terminal pair.
                let background_running = self
                    .inner
                    .state
                    .jobs
                    .running_count_for_conversation(&conversation_id);
                crate::stream_broadcast::publish_global_stream(crate::models::StreamEvent::Error {
                    conversation_id: conversation_id.clone(),
                    message_id: None,
                    message: msg.clone(),
                });
                crate::stream_broadcast::publish_global_stream(crate::models::StreamEvent::Done {
                    conversation_id: conversation_id.clone(),
                    tool_rounds_used_total: None,
                    max_tool_rounds: None,
                    started_at_ms: None,
                    finished_at_ms: None,
                    background_running_count: Some(background_running as u32),
                });
                Err(anyhow::anyhow!(msg))
            }
        };

        // Tear down: drop cancel + permit, then mark the lead terminal **before**
        // awaiting the stream forwarder. Background jobs keep `StreamTx` clones and
        // would otherwise hold `fwd_handle` open until the last job ends — that left
        // `runs` as `running`, so idle_job_push treated the lead as busy and deferred
        // every partial completion. Task map entry is removed by `TaskMapCleanup`.
        self.inner.state.cancels.lock().remove(&conversation_id);
        drop(permit);

        match result {
            Ok(ChatRunOutcome::Completed) => {
                self.finalize_terminal(
                    &run_id,
                    &conversation_id,
                    RunStatus::Finished,
                    None,
                    AgentEvent::RunFinished {
                        run_id: run_id.clone(),
                        conversation_id: conversation_id.clone(),
                        seq: 0,
                        ts: 0,
                    },
                )
                .await;
            }
            Ok(ChatRunOutcome::Cancelled) => {
                self.finalize_terminal(
                    &run_id,
                    &conversation_id,
                    RunStatus::Cancelled,
                    None,
                    AgentEvent::RunCancelled {
                        run_id: run_id.clone(),
                        conversation_id: conversation_id.clone(),
                        seq: 0,
                        ts: 0,
                    },
                )
                .await;
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.finalize_terminal(
                    &run_id,
                    &conversation_id,
                    RunStatus::Failed,
                    Some(msg.as_str()),
                    AgentEvent::RunFailed {
                        run_id: run_id.clone(),
                        conversation_id: conversation_id.clone(),
                        error: msg.clone(),
                        seq: 0,
                        ts: 0,
                    },
                )
                .await;
            }
        }

        // Background may still emit on cloned tx; drain until all clones drop.
        let _ = fwd_handle.await;
    }

    /// Persist terminal status, emit the terminal event, fire the matching
    /// observation hook, clean up the cancel registry, and finalize the
    /// per-run sequence counter.
    async fn finalize_terminal(
        &self,
        run_id: &str,
        conversation_id: &str,
        status: RunStatus,
        error: Option<&str>,
        terminal_event: AgentEvent,
    ) {
        if let Ok(Some(rec)) = self.inner.state.session_index.runs_get(run_id) {
            if crate::conversation_store::runs::is_terminal_status_str(&rec.status) {
                log::info!(
                    "dispatch: skip finalize already terminal run_id={run_id} status={}",
                    rec.status
                );
                self.inner.cancels.lock().remove(run_id);
                self.inner.events.finalize_run(run_id);
                return;
            }
        }
        if let Err(e) = self
            .inner
            .state
            .session_index
            .runs_set_status(run_id, status, error)
        {
            log::warn!("dispatch: set terminal status failed run_id={run_id}: {e}");
        }
        self.inner.events.emit(terminal_event);
        // Fire the matching observation hook. Errors are warn-logged inside the
        // registry runner; they never affect the run here.
        match status {
            RunStatus::Finished => {
                self.inner
                    .hooks
                    .run_on_run_finished(&RunFinishedContext {
                        run_id: run_id.to_string(),
                        conversation_id: conversation_id.to_string(),
                        state: self.inner.state.clone(),
                    })
                    .await;
            }
            RunStatus::Failed => {
                self.inner
                    .hooks
                    .run_on_run_failed(&RunFailedContext {
                        run_id: run_id.to_string(),
                        conversation_id: conversation_id.to_string(),
                        error: error.unwrap_or_default().to_string(),
                        state: self.inner.state.clone(),
                    })
                    .await;
            }
            RunStatus::Cancelled => {
                self.inner
                    .hooks
                    .run_on_run_cancelled(&RunCancelledContext {
                        run_id: run_id.to_string(),
                        conversation_id: conversation_id.to_string(),
                        state: self.inner.state.clone(),
                    })
                    .await;
            }
            RunStatus::Queued | RunStatus::Running => {
                // Not a terminal state; no hook fired.
            }
        }
        self.inner.cancels.lock().remove(run_id);
        self.inner.events.finalize_run(run_id);
        log::info!(
            "dispatch: run_id={} conversation_id={} terminal status={}",
            run_id,
            conversation_id,
            status
        );
    }

    /// Cancel a run by id. If the run is queued, the queue acquire bails with
    /// `Cancelled`; if running, the cancellation token cancels the agent loop
    /// (same mechanism as `AppState::cancel`). No-op if the run is unknown /
    /// already terminal.
    pub fn cancel(&self, run_id: &str) {
        let Some(token) = self.inner.cancels.lock().remove(run_id) else {
            log::info!("dispatch: cancel no-op for unknown/terminal run_id={run_id}");
            return;
        };
        log::info!("dispatch: cancelling run_id={run_id}");
        token.cancel();
    }

    /// Cancel all queued/running dispatcher runs for a conversation, plus the
    /// legacy in-flight `run_chat` token registered on `AppState`.
    /// `cancel_background_jobs`: hard stop cancels JobSupervisor jobs; soft
    /// interrupt (new message / end wait) leaves them running.
    pub fn cancel_conversation(&self, conversation_id: &str, cancel_background_jobs: bool) {
        let conversation_id = conversation_id.trim();
        if conversation_id.is_empty() {
            return;
        }
        self.inner
            .state
            .cancel_with_options(conversation_id, cancel_background_jobs);
        let runs = self
            .inner
            .state
            .session_index
            .runs_list_non_terminal_for_conversation(conversation_id, 32)
            .unwrap_or_else(|e| {
                log::warn!(
                    "dispatch: cancel_conversation list runs failed conversation_id={conversation_id}: {e:#}"
                );
                Vec::new()
            });
        let run_count = runs.len();
        for run in runs {
            self.cancel(&run.run_id);
        }
        log::info!(
            "dispatch: cancel_conversation conversation_id={conversation_id} runs={run_count} cancel_background_jobs={cancel_background_jobs}"
        );
    }

    /// Signal cancel, then wait for those runs to leave `running`/`queued`.
    /// If a sub-agent (or other await) ignores the token, abort the runner so
    /// `session:{conversation}` is released and the next send can start.
    pub async fn cancel_conversation_and_wait(
        &self,
        conversation_id: &str,
        cancel_background_jobs: bool,
    ) {
        let conversation_id = conversation_id.trim();
        if conversation_id.is_empty() {
            return;
        }
        let runs = self
            .inner
            .state
            .session_index
            .runs_list_non_terminal_for_conversation(conversation_id, 32)
            .unwrap_or_else(|e| {
                log::warn!(
                    "dispatch: cancel_conversation_and_wait list runs failed conversation_id={conversation_id}: {e:#}"
                );
                Vec::new()
            });
        self.cancel_conversation(conversation_id, cancel_background_jobs);
        if runs.is_empty() {
            // Nothing live to cancel (e.g. the run was already reconciled after
            // a server restart). DB messages may still look live; finalize them
            // so a reload does not revive the「执行中」state.
            match self
                .inner
                .state
                .session_index
                .finalize_interrupted_messages_for_conversation(conversation_id)
            {
                Ok(n) if n > 0 => log::info!(
                    "dispatch: cancel_conversation finalized {n} stale message row(s) conversation_id={conversation_id}"
                ),
                Ok(_) => {}
                Err(e) => log::warn!(
                    "dispatch: cancel_conversation finalize stale messages failed conversation_id={conversation_id}: {e:#}"
                ),
            }
            return;
        }
        let waits = runs.iter().map(|run| {
            let dispatcher = self.clone();
            let run_id = run.run_id.clone();
            async move { dispatcher.wait(&run_id).await }
        });
        match tokio::time::timeout(CANCEL_UNWIND_TIMEOUT, futures_util::future::join_all(waits))
            .await
        {
            Ok(_) => {
                log::info!(
                    "dispatch: cancel_conversation_and_wait settled conversation_id={conversation_id} runs={} cancel_background_jobs={cancel_background_jobs}",
                    runs.len()
                );
            }
            Err(_) => {
                log::error!(
                    "dispatch: cancel unwind timed out conversation_id={conversation_id} runs={}; aborting stuck runners",
                    runs.len()
                );
                for run in &runs {
                    self.abort_stuck_run(&run.run_id, conversation_id).await;
                }
            }
        }
    }

    async fn abort_stuck_run(&self, run_id: &str, conversation_id: &str) {
        if let Ok(Some(rec)) = self.inner.state.session_index.runs_get(run_id) {
            if crate::conversation_store::runs::is_terminal_status_str(&rec.status) {
                return;
            }
        }
        let handle = self.inner.tasks.lock().remove(run_id);
        if let Some(handle) = handle {
            log::error!(
                "dispatch: aborting stuck run_id={run_id} conversation_id={conversation_id}"
            );
            handle.abort();
            match tokio::time::timeout(CANCEL_ABORT_JOIN_TIMEOUT, handle).await {
                Ok(Ok(())) => log::info!(
                    "dispatch: stuck runner exited after abort run_id={run_id} conversation_id={conversation_id}"
                ),
                Ok(Err(e)) => log::info!(
                    "dispatch: stuck runner aborted run_id={run_id} conversation_id={conversation_id}: {e}"
                ),
                Err(_) => {
                    log::error!(
                        "dispatch: runner still blocked after abort run_id={run_id} conversation_id={conversation_id}; force-releasing lane slots"
                    );
                    // Permit Drop may never run — free session/global slots so the
                    // next send is not stuck behind a ghost active=1.
                    self.inner.queue.force_release_run(run_id);
                }
            }
        } else {
            log::warn!(
                "dispatch: stuck run has no abort handle run_id={run_id} conversation_id={conversation_id}"
            );
            self.inner.queue.force_release_run(run_id);
        }
        self.inner.state.cancels.lock().remove(conversation_id);
        // Also drop per-run cancel registry entry (keyed by run_id).
        self.inner.cancels.lock().remove(run_id);
        self.finalize_terminal(
            run_id,
            conversation_id,
            RunStatus::Cancelled,
            Some("stopped: runner did not unwind after cancel"),
            AgentEvent::RunCancelled {
                run_id: run_id.to_string(),
                conversation_id: conversation_id.to_string(),
                seq: 0,
                ts: 0,
            },
        )
        .await;
    }

    /// Block until the run reaches a terminal state, returning the outcome.
    /// If the run is unknown, returns an error. If already terminal, returns
    /// immediately (reads from the `runs` table).
    pub async fn wait(&self, run_id: &str) -> anyhow::Result<RunOutcome> {
        // Fast path: already terminal in the runs table.
        if let Ok(Some(rec)) = self.inner.state.session_index.runs_get(run_id) {
            if crate::conversation_store::runs::is_terminal_status_str(&rec.status) {
                return Ok(record_to_outcome(&rec));
            }
        }
        // Subscribe and wait for a terminal event.
        let mut rx = self.inner.events.subscribe();
        while let Ok(ev) = rx.recv().await {
            if ev.run_id() != run_id {
                continue;
            }
            match &*ev {
                AgentEvent::RunFinished {
                    conversation_id, ..
                } => {
                    return Ok(RunOutcome::Finished {
                        run_id: run_id.to_string(),
                        conversation_id: conversation_id.clone(),
                    });
                }
                AgentEvent::RunFailed {
                    conversation_id,
                    error,
                    ..
                } => {
                    return Ok(RunOutcome::Failed {
                        run_id: run_id.to_string(),
                        conversation_id: conversation_id.clone(),
                        error: error.clone(),
                    });
                }
                AgentEvent::RunCancelled {
                    conversation_id, ..
                } => {
                    return Ok(RunOutcome::Cancelled {
                        run_id: run_id.to_string(),
                        conversation_id: conversation_id.clone(),
                    });
                }
                _ => continue,
            }
        }
        // Bus closed without a terminal event — fall back to the runs table.
        if let Ok(Some(rec)) = self.inner.state.session_index.runs_get(run_id) {
            if crate::conversation_store::runs::is_terminal_status_str(&rec.status) {
                return Ok(record_to_outcome(&rec));
            }
        }
        anyhow::bail!("wait: run_id {} never reached a terminal state", run_id)
    }

    /// Subscribe to the live agent event bus. The receiver yields
    /// `Arc<AgentEvent>`s for ALL runs; callers filter by `run_id`. Late
    /// subscribers do not receive past events — combine with
    /// [`Self::run_status`] for a race-free terminal check.
    pub fn subscribe_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<std::sync::Arc<crate::agent_events::AgentEvent>> {
        self.inner.events.subscribe()
    }

    /// Snapshot of a run's persisted state from the `runs` table, or `None`
    /// if the run id is unknown. Used by SSE / polling clients to recover
    /// the terminal state of a run that already finished before they
    /// subscribed to the bus.
    pub fn run_status(&self, run_id: &str) -> Option<crate::conversation_store::runs::RunRecord> {
        self.inner
            .state
            .session_index
            .runs_get(run_id)
            .ok()
            .flatten()
    }

    /// Convenience for in-process internal triggers (background tasks that
    /// drive a conversation turn). Builds a [`TriggerRequest`] with
    /// `trigger_source = Internal` and the given `internal_label`
    /// (recorded in `trigger_meta`), then dispatches it.
    ///
    /// Note: existing internal background work (curator LLM pass, memory
    /// review) is NOT conversation-turn shaped — they run bespoke LLM passes
    /// outside `run_chat` and are intentionally NOT routed here. This helper
    /// is for future internal triggers that produce a normal conversation
    /// turn (e.g. a boot checklist that posts a user message and runs the
    /// agent loop).
    pub async fn dispatch_internal(
        &self,
        conversation_id: String,
        messages: Vec<ChatMessage>,
        internal_label: impl Into<String>,
    ) -> anyhow::Result<RunHandle> {
        let req = TriggerRequest {
            turn_summons: None,
            run_id: None,
            idempotency_key: None,
            conversation_id: Some(conversation_id),
            trigger_source: TriggerSource::Internal,
            trigger_meta: TriggerMeta {
                internal_label: Some(internal_label.into()),
                ..TriggerMeta::empty()
            },
            lane: None,
            messages,
            agent_skill_state: HashMap::new(),
            lead_agent_id: None,
            performance_mode: None,
            tool_rounds_used_single_start: 0,
            workspace_root: String::new(),
            workspace_inherit_disabled: None,
            deliver: DeliverTarget::None,
            web_session_auth: self.app_state().automation_execution_auth(),
            access_host: None,
        };
        self.dispatch(req).await
    }
}

fn record_to_outcome(rec: &crate::conversation_store::runs::RunRecord) -> RunOutcome {
    match rec.status.as_str() {
        "finished" => RunOutcome::Finished {
            run_id: rec.run_id.clone(),
            conversation_id: rec.conversation_id.clone(),
        },
        "failed" => RunOutcome::Failed {
            run_id: rec.run_id.clone(),
            conversation_id: rec.conversation_id.clone(),
            error: rec.error.clone().unwrap_or_default(),
        },
        "cancelled" => RunOutcome::Cancelled {
            run_id: rec.run_id.clone(),
            conversation_id: rec.conversation_id.clone(),
        },
        other => RunOutcome::Failed {
            run_id: rec.run_id.clone(),
            conversation_id: rec.conversation_id.clone(),
            error: format!("unexpected runs table status: {other}"),
        },
    }
}

#[cfg(test)]
mod origin_stamp_tests {
    use super::*;
    use crate::conversation_store::origin::{
        HOST_KIND_CRON, HOST_KIND_IDLE_JOB_PUSH, HOST_KIND_IM_INBOUND, HOST_KIND_INTERNAL,
        HOST_KIND_USER_INPUT, HOST_KIND_WEBHOOK_INBOUND,
    };
    use crate::models::{ChatMessage, MessageUiBindings, Role};

    fn req(
        source: TriggerSource,
        label: Option<&str>,
        messages: Vec<ChatMessage>,
    ) -> TriggerRequest {
        let mut trigger_meta = TriggerMeta::empty();
        trigger_meta.internal_label = label.map(str::to_string);
        TriggerRequest {
            turn_summons: None,
            run_id: None,
            idempotency_key: None,
            conversation_id: Some("c1".into()),
            trigger_source: source,
            trigger_meta,
            lane: None,
            messages,
            agent_skill_state: std::collections::HashMap::new(),
            lead_agent_id: None,
            performance_mode: None,
            tool_rounds_used_single_start: 0,
            workspace_root: String::new(),
            workspace_inherit_disabled: None,
            deliver: DeliverTarget::None,
            web_session_auth: None,
            access_host: None,
        }
    }

    fn kind_of(req: &TriggerRequest, idx: usize) -> Option<String> {
        req.messages[idx]
            .ui_bindings
            .as_ref()
            .and_then(|b| b.host_kind.clone())
    }

    #[test]
    fn interactive_sources_stamp_human() {
        for source in [TriggerSource::Ipc, TriggerSource::HttpRuns] {
            let mut r = req(source, None, vec![ChatMessage::user_text("hi")]);
            RunDispatcher::stamp_trigger_origin(&mut r);
            assert_eq!(kind_of(&r, 0).as_deref(), Some(HOST_KIND_USER_INPUT));
        }
    }

    #[test]
    fn channel_sources_stamp_their_own_kind() {
        let mut r = req(TriggerSource::Im, None, vec![ChatMessage::user_text("hi")]);
        RunDispatcher::stamp_trigger_origin(&mut r);
        assert_eq!(kind_of(&r, 0).as_deref(), Some(HOST_KIND_IM_INBOUND));

        let mut r = req(
            TriggerSource::Webhook,
            None,
            vec![ChatMessage::user_text("ci event")],
        );
        RunDispatcher::stamp_trigger_origin(&mut r);
        assert_eq!(kind_of(&r, 0).as_deref(), Some(HOST_KIND_WEBHOOK_INBOUND));

        let mut r = req(TriggerSource::Cron, None, vec![ChatMessage::user_text("tick")]);
        RunDispatcher::stamp_trigger_origin(&mut r);
        assert_eq!(kind_of(&r, 0).as_deref(), Some(HOST_KIND_CRON));
    }

    #[test]
    fn internal_label_selects_idle_job_push() {
        let mut r = req(
            TriggerSource::Internal,
            Some("idle_job_push"),
            vec![ChatMessage::user_text("done")],
        );
        RunDispatcher::stamp_trigger_origin(&mut r);
        assert_eq!(kind_of(&r, 0).as_deref(), Some(HOST_KIND_IDLE_JOB_PUSH));

        let mut r = req(
            TriggerSource::Internal,
            Some("boot_checklist"),
            vec![ChatMessage::user_text("boot")],
        );
        RunDispatcher::stamp_trigger_origin(&mut r);
        assert_eq!(kind_of(&r, 0).as_deref(), Some(HOST_KIND_INTERNAL));
    }

    #[test]
    fn existing_marker_wins_and_non_user_rows_stay_unstamped() {
        let mut push = ChatMessage::user_text("后台任务已完成。");
        push.ui_bindings = Some(MessageUiBindings::idle_job_push_bubble("后台任务已完成。"));
        let mut assistant = ChatMessage::user_text("answer");
        assistant.role = Role::Assistant;
        let mut r = req(TriggerSource::Ipc, None, vec![push, assistant]);
        RunDispatcher::stamp_trigger_origin(&mut r);
        // A marker set by the write site is never overwritten by the run source.
        assert_eq!(kind_of(&r, 0).as_deref(), Some(HOST_KIND_IDLE_JOB_PUSH));
        assert!(kind_of(&r, 1).is_none());
    }
}
