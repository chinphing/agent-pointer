//! Cron-based scheduler for the trigger dispatcher (Phase 5).
//!
//! A single ticker task wakes every `TICK_INTERVAL`, loads due `cron_jobs`
//! rows from the conversation store, and dispatches one [`TriggerRequest`]
//! per due job through the shared [`RunDispatcher`]. Each firing carries an
//! idempotency key derived from the job id + scheduled time, so a repeated
//! tick for the same scheduled slot is deduplicated by the dispatcher.
//!
//! Enablement is host-specific:
//! - **Web / server**: started by default (cron is a server-side capability).
//! - **Desktop / Tauri**: started by default (same as server). Disable via
//!   `POINTER_SCHEDULER_ENABLED=0`.
//!
//! Design borrows from openclaw `cron_loop` (DB-driven schedule + ticker) and
//! hermes (single dispatch entry reused by every trigger source).

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use tokio_util::sync::CancellationToken;

use crate::chat_service::AppState;
use crate::conversation_store::cron_jobs::CronJobRecord;
use crate::conversation_store::ConversationStore;
use crate::dispatcher::{RunDispatcher, TriggerMeta, TriggerRequest, TriggerSource};
use crate::models::{ChatMessage, StreamEvent};
use crate::stream_broadcast;

/// Default ticker interval. The cron `Schedule` determines the actual firing
/// time; this is only the polling granularity. 60s keeps next-fire latency
/// under a minute while staying cheap (one index scan per tick).
const TICK_INTERVAL: Duration = Duration::from_secs(60);

/// What the tick loop does for one due job, given whether the previous run of
/// its execution session is still active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlapDecision {
    /// Session idle: dispatch this slot.
    Dispatch,
    /// Session busy + `skip`: drop this slot and advance `next_run_at_ms`.
    Skip,
    /// Session busy + `coalesce`: keep `next_run_at_ms` due, retry on a later
    /// tick; the missed slots merge into one catch-up run.
    Defer,
}

/// Overlap gate. Runs **before** the injected user message is broadcast and
/// before `dispatcher.dispatch`, so a busy session never receives a queued
/// prompt for a slot that will not run.
pub(crate) fn overlap_decision(job: &CronJobRecord, session_busy: bool) -> OverlapDecision {
    if !session_busy {
        return OverlapDecision::Dispatch;
    }
    match crate::conversation_store::cron_jobs::effective_overlap_policy(job) {
        crate::conversation_store::cron_jobs::OVERLAP_POLICY_COALESCE => OverlapDecision::Defer,
        _ => OverlapDecision::Skip,
    }
}

/// Handle one due job: apply the overlap gate, dispatch when allowed, then
/// advance `next_run_at_ms` — except for a deferred slot, which stays due so a
/// later tick can catch it up. A failing dispatch still advances (original
/// semantics: never re-fire the same slot).
async fn process_due_job<F, Fut>(
    store: &ConversationStore,
    job: &CronJobRecord,
    session_busy: bool,
    dispatch: F,
) -> OverlapDecision
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let decision = overlap_decision(job, session_busy);
    match decision {
        OverlapDecision::Defer => {
            log::info!(
                "scheduler: deferred job id={} slot={:?}: previous run still active (overlap_policy=coalesce)",
                job.id,
                job.next_run_at_ms
            );
            return decision;
        }
        OverlapDecision::Skip => {
            log::info!(
                "scheduler: skipped job id={} slot={:?}: previous run still active (overlap_policy=skip)",
                job.id,
                job.next_run_at_ms
            );
        }
        OverlapDecision::Dispatch => dispatch().await,
    }
    // Pass `Local::now()` so the cron expression is interpreted in the user's
    // local timezone when recomputing the next firing.
    if let Err(e) = store.cron_jobs_mark_ran(&job.id, chrono::Local::now()) {
        log::warn!("scheduler: mark_ran failed id={}: {e:#}", job.id);
    }
    decision
}

/// Cron scheduler. Owns the ticker task handle so the host can stop it on
/// shutdown.
pub struct Scheduler {
    state: Arc<AppState>,
    dispatcher: Arc<RunDispatcher>,
    cancel: CancellationToken,
}

impl Scheduler {
    pub fn new(state: Arc<AppState>, dispatcher: Arc<RunDispatcher>) -> Self {
        Self {
            state,
            dispatcher,
            cancel: CancellationToken::new(),
        }
    }

    /// Spawn the ticker loop on the **current tokio runtime**. Returns the
    /// scheduler so the host can hold the handle and call [`Self::stop`] on
    /// shutdown. The task runs until the process exits or `stop` is called.
    ///
    /// **Only call this from within a tokio runtime context** (e.g. the
    /// server's `#[tokio::main]`). Tauri desktop's `setup` closure runs on the
    /// UI thread outside the tokio runtime, so desktop hosts must use
    /// [`Self::run`] with `tauri::async_runtime::spawn` instead — calling this
    /// from Tauri setup panics ("no reactor running") and aborts the process.
    pub fn start(self) -> Arc<Self> {
        let arc = Arc::new(self);
        let runner = arc.clone();
        tokio::spawn(async move {
            runner.run().await;
        });
        arc
    }

    /// The ticker loop itself. Hosts that cannot call [`Self::start`] (notably
    /// Tauri desktop, whose `setup` runs outside the tokio runtime) spawn this
    /// on their own async runtime, e.g.
    /// `tauri::async_runtime::spawn(scheduler.clone().run())`.
    pub async fn run(self: Arc<Self>) {
        log::info!("scheduler: ticker started (interval={:?})", TICK_INTERVAL);
        loop {
            self.tick().await;
            tokio::select! {
                _ = self.cancel.cancelled() => {
                    log::info!("scheduler: ticker cancelled, exiting");
                    break;
                }
                _ = tokio::time::sleep(TICK_INTERVAL) => {}
            }
        }
    }

    /// Stop the ticker. In-flight dispatches are not cancelled (they run to
    /// completion under the dispatcher's own cancellation token).
    pub fn stop(&self) {
        self.cancel.cancel();
    }

    /// One polling pass: load due jobs, dispatch each, advance next_run.
    async fn tick(&self) {
        let now_ms = Utc::now().timestamp_millis();
        let due: Vec<CronJobRecord> = match self.state.session_index.cron_jobs_list_due(now_ms) {
            Ok(rows) => rows,
            Err(e) => {
                log::warn!("scheduler: list_due failed: {e:#}");
                return;
            }
        };
        if due.is_empty() {
            return;
        }
        log::info!("scheduler: {} due job(s) at now_ms={now_ms}", due.len());
        for job in due {
            // Resolve the execution session first: the overlap gate needs it to
            // tell whether the previous run of this slot's session is still
            // active.
            let now_local = chrono::Local::now();
            let (expected_session_id, origin_bound) =
                resolve_cron_execution_session(&self.state.session_index, &job, &now_local);
            let session_busy = self
                .dispatcher
                .queue()
                .session_has_activity(&expected_session_id);
            process_due_job(
                &self.state.session_index,
                &job,
                session_busy,
                || async {
                    self.dispatch_job(&job, &expected_session_id, origin_bound)
                        .await;
                },
            )
            .await;
        }
    }

    async fn dispatch_job(
        &self,
        job: &CronJobRecord,
        expected_session_id: &str,
        origin_bound: bool,
    ) {
        // Owned copy so the rest of the body keeps using `&expected_session_id`
        // / `expected_session_id.clone()` unchanged.
        let expected_session_id = expected_session_id.to_string();
        let scheduled_ms = job
            .next_run_at_ms
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        // Idempotency key scopes to this scheduled slot; a repeated tick for
        // the same slot reuses the existing run instead of double-firing.
        let idempotency_key = format!("cron:{}:{}", job.id, scheduled_ms);
        // Each cron job owns a dedicated isolated session `cron:{job_id}`
        // (OpenClaw model). The session is reused across ticks so the agent
        // continues the same transcript — prior turns are loaded and prepended
        // to the new prompt, letting run_chat's history compression manage
        // length over time.
        // Each cron job owns a dedicated isolated session whose id encodes the
        // reset-day: `cron:{job_id}:{yyyymmdd}` (the calendar date of the most
        // recent 04:00 local boundary). All ticks within the same
        // [D 04:00, D+1 04:00) window share this id and continue one transcript;
        // crossing the boundary yields a new id → a fresh transcript, while the
        // prior id's transcript stays on disk (openclaw retention model). The
        // active id is persisted on the cron_jobs row so a process restart
        // resumes the same session within the day.
        if origin_bound {
            log::info!(
                "scheduler: dispatching job id={} in origin conversation={}",
                job.id,
                expected_session_id
            );
        } else {
            let needs_new_session = job.current_session_id.as_deref() != Some(&expected_session_id);
            if needs_new_session {
                if let Err(e) = self
                    .state
                    .session_index
                    .cron_jobs_set_current_session_id(&job.id, &expected_session_id)
                {
                    log::warn!(
                        "scheduler: set_current_session_id failed id={}: {e:#}",
                        job.id
                    );
                }
                log::info!(
                    "scheduler: cron session {} id={} session={}",
                    if job.current_session_id.is_none() {
                        "first-fire"
                    } else {
                        "rollover"
                    },
                    job.id,
                    expected_session_id
                );
            }
            // Ownership: the cron session row inherits the job creator's
            // `session_user_id` (created here on first fire / rollover) so the run
            // resolves the creator's environment tier, runtime settings, memory and
            // workspace instead of the deployment default.
            if let Err(e) = ensure_cron_session_owner(
                &self.state.session_index,
                &expected_session_id,
                &job.label,
                job.owner_user_id.as_deref(),
                &job.id,
            ) {
                log::warn!(
                    "scheduler: cron session owner stamp failed id={}: {e:#}",
                    job.id
                );
            }
        }
        // Hermes-aligned: cron execution guidance is prepended to the user
        // message (`build_cron_user_prompt`), not injected as a system block.
        // Broadcast so a live-open cron session UI sees the user turn (same
        // pattern as IM inbound); otherwise only assistant stream events appear.
        // Delta only — `prepare_lead_history` reloads the lead working set.
        // A first-fire / rollover session has no prior rows, so this is the
        // whole transcript until the turn writes more.
        // Task attachments ride on the injected user message (runtime fields only;
        // `contentBase64` / `localAbsPath` were stripped when the job row was written).
        let job_attachments = job_message_attachments(job);
        let mut user_msg = ChatMessage::user_text(build_cron_user_prompt(&job.prompt_text));
        user_msg.attachments = job_attachments.clone();
        let user_msg_id = user_msg.id.clone();
        let user_msg_content = user_msg.content.clone();
        let messages = vec![user_msg];
        stream_broadcast::broadcast_stream(&StreamEvent::InjectedUserMessage {
            conversation_id: expected_session_id.clone(),
            message_id: user_msg_id,
            content: user_msg_content,
            attachments: job_attachments,
            ui_bindings: None,
        });
        log::info!(
            "scheduler: dispatching job id={} session={} dispatch_messages={} prompt_len={} deliver={:?}",
            job.id,
            expected_session_id,
            messages.len(),
            job.prompt_text.len(),
            job.deliver,
        );
        // Resolve the deliver target marker. The structured `DeliverTarget::Im`
        // variant is used only as an in-flight marker (channel = first segment
        // of the deliver spec); the authoritative spec lives in
        // `trigger_meta.extra.deliver`, which is persisted to `runs.trigger_meta_json`
        // and read back by `ImDeliverHook` on run finish (survives restarts).
        let deliver_marker = crate::dispatcher::resolve_deliver_marker(job.deliver.as_deref());
        let trigger_meta = build_trigger_meta(
            &job.id,
            job.deliver.as_deref(),
            job.owner_user_id.as_deref(),
            origin_bound.then_some(expected_session_id.as_str()),
        );
        let req = TriggerRequest {
            // Task config is the single source of truth for this turn's expert /
            // skill summons: always pass `Some`, even when empty (empty override
            // = no expert, never reads / consumes the session's own summons).
            turn_summons: Some(job_turn_summons(job)),
            run_id: None,
            idempotency_key: Some(idempotency_key),
            conversation_id: Some(expected_session_id),
            trigger_source: TriggerSource::Cron,
            trigger_meta,
            lane: None,
            messages,
            // Empty → run_chat loads agentSkillState from user_settings.
            agent_skill_state: std::collections::HashMap::new(),
            lead_agent_id: job.lead_agent_id.clone(),
            performance_mode: job_performance_mode(job),
            tool_rounds_used_single_start: 0,
            workspace_root: String::new(),
            workspace_inherit_disabled: None,
            deliver: deliver_marker,
            web_session_auth: self.state.automation_execution_auth(),
            access_host: None,
        };
        match self.dispatcher.dispatch(req).await {
            Ok(handle) => log::info!(
                "scheduler: dispatched job id={} run_id={} status={:?}",
                job.id,
                handle.run_id,
                handle.status
            ),
            Err(e) => log::error!("scheduler: dispatch failed job id={}: {e:#}", job.id),
        }
    }
}

/// 任务配置 → 本回合召唤 override。空任务也返回（`expert_id: None` + 空
/// `skill_ids`），调度器总是包成 `Some` 传进 `TriggerRequest::turn_summons`：
/// 任务配置是本回合专家 / 技能引用的唯一事实源，空 override 不召唤专家，也
/// 不读取 / 消费会话自身的 `session_summons`。
fn job_turn_summons(job: &CronJobRecord) -> crate::chat_service::app_state::SessionSummons {
    crate::chat_service::app_state::SessionSummons {
        expert_id: job.expert_id.clone(),
        skill_ids: job.skill_ids.clone(),
    }
}

/// 任务附件 → 注入用户消息的 `attachments`。空任务返回 `None`（不把「无附件」
/// 伪装成 `Some(vec![])`）；非空时克隆运行时字段（`storageRelPath` 等）。
fn job_message_attachments(job: &CronJobRecord) -> Option<Vec<crate::models::MediaAttachment>> {
    if job.attachments.is_empty() {
        None
    } else {
        Some(job.attachments.clone())
    }
}

/// Resolve which conversation a cron tick should execute in.
///
/// An origin-bound job runs directly in its bound user conversation
/// (`origin_bound = true`) so the transcript and context continue across
/// ticks. If the bound conversation is missing or belongs to another user we
/// fall back to the legacy isolated `cron:{job_id}:{yyyymmdd}` session rather
/// than crossing users or failing the job.
fn resolve_cron_execution_session(
    store: &ConversationStore,
    job: &CronJobRecord,
    now_local: &chrono::DateTime<chrono::Local>,
) -> (String, bool) {
    let origin = job
        .origin_conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(origin) = origin {
        match store.cron_jobs_validate_origin_conversation(origin, job.owner_user_id.as_deref()) {
            Ok(id) => return (id, true),
            Err(e) => {
                log::warn!(
                    "scheduler: origin conversation unavailable id={} origin={} err={e:#}; falling back to isolated cron session",
                    job.id,
                    origin
                );
            }
        }
    }
    (
        crate::conversation_store::cron_jobs::current_cron_session_id(&job.id, now_local),
        false,
    )
}

/// Ensure the cron session row exists and carries the job creator's identity.
///
/// The row is created on first fire / daily rollover (`cron:{job_id}:{yyyymmdd}`)
/// and only gains an owner when it has none — an existing binding always wins
/// (`ensure_session_user_id` semantics). Once the row carries the creator's
/// `session_user_id`, the cron turn resolves that user's environment tier,
/// runtime settings, memory and workspace instead of the deployment default.
///
/// A job without an owner (legacy row written before `owner_user_id` existed)
/// leaves the session anonymous → deployment default tier, and warns once per
/// job rather than on every tick.
pub fn ensure_cron_session_owner(
    store: &ConversationStore,
    session_id: &str,
    title: &str,
    owner_user_id: Option<&str>,
    job_id: &str,
) -> anyhow::Result<()> {
    store.ensure_cron_session(session_id, title)?;
    let existing = store.session_user_id(session_id)?;
    if !existing.trim().is_empty() {
        return Ok(());
    }
    match owner_user_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(owner) => {
            store.ensure_session_user_id(session_id, owner)?;
            log::info!(
                "scheduler: cron session {session_id} owner={owner} id={job_id}"
            );
        }
        None => warn_missing_cron_owner_once(job_id, session_id),
    }
    Ok(())
}

/// Warn once per job about a missing owner record (legacy rows), so a due job
/// does not spam the log every tick.
fn warn_missing_cron_owner_once(job_id: &str, session_id: &str) {
    static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let warned = WARNED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = match warned.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if guard.insert(job_id.to_string()) {
        log::warn!(
            "scheduler: cron job id={job_id} 没有归属记录（owner_user_id 为空），会话 {session_id} 按部署默认档位执行"
        );
    }
}

/// Hermes-aligned cron tick user message: prepend execution guidance to the
/// job's `prompt_text`, then pass the whole string as the user turn
/// (`run_conversation(user_message=…)`). Not a system prompt block.
pub fn build_cron_user_prompt(prompt_text: &str) -> String {
    format!("{CRON_USER_HINT}{}", prompt_text.trim_start())
}

/// System prompt for non-cron runs that requested IM auto-delivery
/// (HTTP Runs / Webhook). Cron uses [`build_cron_user_prompt`] instead.
pub fn auto_deliver_system_prompt() -> String {
    AUTO_DELIVER_HINT.to_string()
}

/// Mirrors hermes `cron/scheduler.py` `_build_job_prompt` `cron_hint`
/// (`im_send` instead of `send_message`). Always prepended on every tick.
pub(crate) const CRON_USER_HINT: &str = "\
[IMPORTANT: You are running as a scheduled cron job. \
DELIVERY: Your final response will be automatically delivered \
to the user — do NOT use im_send or try to deliver \
the output yourself. Just produce your report/output as your \
final response and the system handles the rest. \
SILENT: If there is genuinely nothing new to report, respond \
with exactly \"[SILENT]\" (nothing else) to suppress delivery. \
Never combine [SILENT] with content — either report your \
findings normally, or say [SILENT] and nothing more.]\n\n";

const AUTO_DELIVER_HINT: &str =
    "Your final reply is auto-delivered to IM — do not call im_send to duplicate it.\n\
If there is nothing to report, reply with exactly [SILENT] and nothing else.";

/// Per-job model tier carried into the [`TriggerRequest`].
///
/// `None` = the job does not override the tier, so the run keeps the normal
/// default chain (agent `agentPerformanceModes` → `standard`). Values are
/// validated at the write sites; re-parsing here normalises aliases and lets a
/// hand-edited / unknown value fall back to the default chain instead of
/// pinning a wrong tier.
fn job_performance_mode(job: &CronJobRecord) -> Option<String> {
    job.performance_mode
        .as_deref()
        .and_then(crate::mode_llm::parse_performance_mode)
        .map(str::to_string)
}

/// Build the `TriggerMeta` for a cron tick. `job_id` is always set so the
/// delivery hook can correlate the run back to its cron job; `extra.deliver`
/// carries the authoritative delivery spec (persisted to `runs.trigger_meta_json`).
fn build_trigger_meta(
    job_id: &str,
    deliver: Option<&str>,
    owner_user_id: Option<&str>,
    origin_conversation_id: Option<&str>,
) -> TriggerMeta {
    let mut meta = TriggerMeta {
        job_id: Some(job_id.to_string()),
        ..TriggerMeta::empty()
    };
    let _ = crate::dispatcher::apply_deliver_string(&mut meta, deliver);
    let mut extra = meta.extra.take().unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = extra.as_object_mut() {
        if let Some(owner) = owner_user_id.map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert(
                "ownerId".to_string(),
                serde_json::Value::String(owner.to_string()),
            );
        }
        if let Some(origin) = origin_conversation_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert(
                "originConversationId".to_string(),
                serde_json::Value::String(origin.to_string()),
            );
        }
    }
    if extra.as_object().is_some_and(|o| !o.is_empty()) {
        meta.extra = Some(extra);
    }
    meta
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_run_ms_parses_valid_expr() {
        // Every minute.
        let next = next_run_ms("0 * * * * *", Utc::now());
        assert!(next.is_some());
    }

    #[test]
    fn next_run_ms_rejects_invalid_expr() {
        assert!(next_run_ms("not a cron expr", Utc::now()).is_none());
    }

    #[test]
    fn build_cron_user_prompt_prepends_hermes_hint() {
        let p = build_cron_user_prompt("Remind the user to drink water");
        assert!(p.starts_with("[IMPORTANT:"));
        assert!(p.contains("scheduled cron job"));
        assert!(p.contains("im_send"));
        assert!(p.contains("[SILENT]"));
        assert!(p.contains("Remind the user to drink water"));
    }

    // Re-export the free function for the test helpers above.
    fn next_run_ms(expr: &str, after: chrono::DateTime<chrono::Utc>) -> Option<i64> {
        crate::conversation_store::cron_jobs::next_run_ms(expr, &after)
    }

    // ---- cron session ownership (owner_user_id → conversations.session_user_id) ----

    use crate::conversation_store::cron_jobs::{self, NewCronJob, SCHEDULE_KIND_CRON};
    use crate::env::provider::{AdminTier, ProviderConfig, Tier};
    use chrono::TimeZone;

    fn test_store() -> (tempfile::TempDir, ConversationStore) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        (dir, store)
    }

    fn insert_job(store: &ConversationStore, id: &str, owner: Option<&str>) {
        assert!(store
            .cron_jobs_insert(&NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id,
                label: "nightly",
                cron_expr: "0 0 9 * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: Some("daily@9:00"),
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "report",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: owner,
                performance_mode: None,
                overlap_policy: None,
            })
            .unwrap());
    }

    fn seed_conversation(store: &ConversationStore, id: &str, owner: Option<&str>) {
        let meta = crate::models::ConversationMeta {
            id: id.to_string(),
            title: "origin chat".into(),
            created_at: 1_000,
            updated_at: 1_000,
            is_pinned: false,
            skill_ids: vec![],
            tool_rounds_used: 0,
            computer_monitor_id: None,
            project_id: None,
            workspace_root: String::new(),
            workspace_user_set: false,
            workspace_inherit_disabled: false,
            lead_agent_id: crate::agents::DEFAULT_LEAD_AGENT_ID.to_string(),
            performance_mode: None,
            message_count: 0,
            preview: String::new(),
            session_user_id: owner.unwrap_or("").to_string(),
        };
        store.save_meta_all(&[meta]).unwrap();
    }

    fn insert_origin_job(
        store: &ConversationStore,
        id: &str,
        owner: Option<&str>,
        origin: Option<&str>,
        deliver: Option<&str>,
    ) {
        assert!(store
            .cron_jobs_insert(&NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id,
                label: "nightly",
                cron_expr: "0 0 9 * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: Some("daily@9:00"),
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: origin,
                prompt_text: "report",
                lead_agent_id: None,
                enabled: true,
                deliver,
                owner_user_id: owner,
                performance_mode: None,
                overlap_policy: None,
            })
            .unwrap());
    }

    #[test]
    fn origin_job_executes_in_bound_conversation_without_rollover() {
        let (_dir, store) = test_store();
        seed_conversation(&store, "conv-origin", Some("admin"));
        insert_origin_job(&store, "job-origin", Some("admin"), Some("conv-origin"), Some("origin"));
        let rec = store.cron_jobs_get("job-origin").unwrap().unwrap();

        let day1 = chrono::Local
            .with_ymd_and_hms(2026, 6, 28, 10, 0, 0)
            .single()
            .unwrap();
        let day2 = chrono::Local
            .with_ymd_and_hms(2026, 6, 29, 10, 0, 0)
            .single()
            .unwrap();
        let (s1, bound1) = resolve_cron_execution_session(&store, &rec, &day1);
        let (s2, bound2) = resolve_cron_execution_session(&store, &rec, &day2);
        assert_eq!(s1, "conv-origin");
        assert_eq!(s2, "conv-origin", "origin jobs must not roll over daily");
        assert!(bound1 && bound2);
        assert_eq!(rec.current_session_id, None);
        let legacy = cron_jobs::current_cron_session_id(&rec.id, &day1);
        assert!(!store.conversation_exists(&legacy).unwrap());
    }

    #[test]
    fn origin_job_stamps_missing_owner_on_conversation() {
        let (_dir, store) = test_store();
        seed_conversation(&store, "conv-unowned", None);
        insert_origin_job(&store, "job-stamp", Some("admin"), Some("conv-unowned"), Some("origin"));
        let rec = store.cron_jobs_get("job-stamp").unwrap().unwrap();
        let (session, bound) =
            resolve_cron_execution_session(&store, &rec, &chrono::Local::now());
        assert_eq!(session, "conv-unowned");
        assert!(bound);
        assert_eq!(store.session_user_id("conv-unowned").unwrap(), "admin");
    }

    #[test]
    fn origin_job_falls_back_when_conversation_missing_or_foreign() {
        let (_dir, store) = test_store();
        insert_origin_job(&store, "job-missing", Some("admin"), Some("conv-gone"), Some("origin"));
        let rec = store.cron_jobs_get("job-missing").unwrap().unwrap();
        let now = chrono::Local::now();
        let (session, bound) = resolve_cron_execution_session(&store, &rec, &now);
        assert!(!bound);
        assert!(session.starts_with("cron:job-missing:"), "got {session}");

        seed_conversation(&store, "conv-foreign", Some("other"));
        insert_origin_job(&store, "job-foreign", Some("admin"), Some("conv-foreign"), Some("origin"));
        let rec = store.cron_jobs_get("job-foreign").unwrap().unwrap();
        let (session, bound) = resolve_cron_execution_session(&store, &rec, &now);
        assert!(!bound);
        assert!(session.starts_with("cron:job-foreign:"), "got {session}");
        assert_eq!(store.session_user_id("conv-foreign").unwrap(), "other");
    }

    #[test]
    fn origin_job_trigger_meta_carries_origin_and_im_deliver() {
        let meta = build_trigger_meta(
            "job-1",
            Some("origin,feishu"),
            Some("admin"),
            Some("conv-origin"),
        );
        let extra = meta.extra.expect("extra");
        assert_eq!(extra["deliver"].as_str(), Some("origin,feishu"));
        assert_eq!(extra["ownerId"].as_str(), Some("admin"));
        assert_eq!(extra["originConversationId"].as_str(), Some("conv-origin"));
    }

    /// Deployment default `headless` + admin list containing `admin`, mirroring
    /// a self-hosted deployment where admins must run on the host (`local`).
    fn provider() -> ProviderConfig {
        ProviderConfig {
            tier: Some(Tier::Headless),
            admin_tier: AdminTier::Local,
            admins: vec!["admin".to_string()],
            sandbox_url: Some("http://127.0.0.1:3000".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn cron_session_inherits_admin_owner_and_resolves_local_tier() {
        let (_dir, store) = test_store();
        insert_job(&store, "job-admin", Some("admin"));
        let rec = store.cron_jobs_get("job-admin").unwrap().unwrap();
        let session = cron_jobs::current_cron_session_id(&rec.id, &chrono::Local::now());
        ensure_cron_session_owner(
            &store,
            &session,
            &rec.label,
            rec.owner_user_id.as_deref(),
            &rec.id,
        )
        .unwrap();
        assert_eq!(store.session_user_id(&session).unwrap(), "admin");
        // The session row uid is what tier resolution reads → admin runs local.
        assert_eq!(provider().resolve(Some("admin")).unwrap().tier, Tier::Local);
    }

    #[test]
    fn cron_session_inherits_normal_user_and_keeps_default_tier() {
        let (_dir, store) = test_store();
        insert_job(&store, "job-bob", Some("bob"));
        let rec = store.cron_jobs_get("job-bob").unwrap().unwrap();
        let session = cron_jobs::current_cron_session_id(&rec.id, &chrono::Local::now());
        ensure_cron_session_owner(
            &store,
            &session,
            &rec.label,
            rec.owner_user_id.as_deref(),
            &rec.id,
        )
        .unwrap();
        assert_eq!(store.session_user_id(&session).unwrap(), "bob");
        assert_eq!(
            provider().resolve(Some("bob")).unwrap().tier,
            Tier::Headless,
            "non-admin creators keep the deployment default tier"
        );
    }

    #[test]
    fn daily_rollover_session_also_inherits_owner() {
        let (_dir, store) = test_store();
        insert_job(&store, "job-roll", Some("admin"));
        let rec = store.cron_jobs_get("job-roll").unwrap().unwrap();
        let tz = chrono::Local;
        let day1 = tz.with_ymd_and_hms(2026, 6, 28, 10, 0, 0).single().unwrap();
        let day2 = tz.with_ymd_and_hms(2026, 6, 29, 10, 0, 0).single().unwrap();
        let s1 = cron_jobs::current_cron_session_id(&rec.id, &day1);
        let s2 = cron_jobs::current_cron_session_id(&rec.id, &day2);
        assert_ne!(s1, s2, "crossing 04:00 must yield a new session id");
        for session in [&s1, &s2] {
            ensure_cron_session_owner(
                &store,
                session,
                &rec.label,
                rec.owner_user_id.as_deref(),
                &rec.id,
            )
            .unwrap();
            assert_eq!(store.session_user_id(session).unwrap(), "admin");
        }
    }

    #[test]
    fn legacy_job_without_owner_keeps_session_anonymous() {
        let (_dir, store) = test_store();
        insert_job(&store, "job-legacy", None);
        let rec = store.cron_jobs_get("job-legacy").unwrap().unwrap();
        assert_eq!(rec.owner_user_id, None);
        let session = cron_jobs::current_cron_session_id(&rec.id, &chrono::Local::now());
        // Must not error, must not invent an owner.
        ensure_cron_session_owner(
            &store,
            &session,
            &rec.label,
            rec.owner_user_id.as_deref(),
            &rec.id,
        )
        .unwrap();
        assert_eq!(store.session_user_id(&session).unwrap(), "");
        assert_eq!(
            provider().resolve(Some("")).unwrap().tier,
            Tier::Headless,
            "unknown owner falls back to the deployment default tier"
        );
    }

    #[test]
    fn existing_session_owner_is_not_overwritten() {
        let (_dir, store) = test_store();
        let session = "cron:job-x:20260628";
        store.ensure_cron_session(session, "nightly").unwrap();
        store.ensure_session_user_id(session, "first").unwrap();
        ensure_cron_session_owner(&store, session, "nightly", Some("second"), "job-x").unwrap();
        assert_eq!(store.session_user_id(session).unwrap(), "first");
    }

    // ---- per-job performance tier → TriggerRequest.performance_mode ----

    /// A job created with a tier hands exactly that tier to the dispatcher;
    /// `None` keeps `TriggerRequest.performance_mode = None` so the run follows
    /// the normal default chain (agent setting → standard).
    #[test]
    fn job_performance_mode_flows_from_row_to_trigger_request() {
        let (_dir, store) = test_store();
        assert!(store
            .cron_jobs_insert(&NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "job-expert",
                label: "nightly",
                cron_expr: "0 0 9 * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: Some("daily@9:00"),
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "report",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: Some("admin"),
                performance_mode: Some("expert"),
                overlap_policy: None,
            })
            .unwrap());
        insert_job(&store, "job-default", Some("admin"));

        let expert = store.cron_jobs_get("job-expert").unwrap().unwrap();
        assert_eq!(expert.performance_mode.as_deref(), Some("expert"));
        assert_eq!(job_performance_mode(&expert).as_deref(), Some("expert"));

        let default = store.cron_jobs_get("job-default").unwrap().unwrap();
        assert_eq!(default.performance_mode, None);
        assert_eq!(job_performance_mode(&default), None);

        // Aliases / hand-edited values normalise; unknown values fall back to
        // the default chain instead of pinning a wrong tier.
        let mut alias = default.clone();
        alias.performance_mode = Some(" quick ".into());
        assert_eq!(job_performance_mode(&alias).as_deref(), Some("fast"));
        alias.performance_mode = Some("turbo".into());
        assert_eq!(job_performance_mode(&alias), None);
        alias.performance_mode = Some("   ".into());
        assert_eq!(job_performance_mode(&alias), None);
    }

    // ---- task expert / skills / attachments → the turn ----

    #[test]
    fn job_turn_config_and_attachments_flow_to_the_turn() {
        let (_dir, store) = test_store();
        let att = crate::models::MediaAttachment {
            id: "abcdef123456".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: "report.txt".into(),
            size_bytes: 5,
            storage_rel_path: Some("data:attachments/abcd/abcdef123456_report.txt".into()),
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        };
        let skill_ids = vec!["weekly-report".to_string()];
        assert!(store
            .cron_jobs_insert(&NewCronJob {
                expert_id: Some("com.example.analyst"),
                skill_ids: &skill_ids,
                attachments: &[att.clone()],
                id: "job-turn",
                label: "weekly",
                cron_expr: "0 0 9 * * 1",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: Some("weekly@1@9:00"),
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "review metrics",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: Some("admin"),
                performance_mode: None,
                overlap_policy: None,
            })
            .unwrap());

        let rec = store.cron_jobs_get("job-turn").unwrap().unwrap();
        let summons = job_turn_summons(&rec);
        assert_eq!(summons.expert_id.as_deref(), Some("com.example.analyst"));
        assert_eq!(summons.skill_ids, skill_ids);
        let atts = job_message_attachments(&rec).expect("attachments");
        assert_eq!(atts.len(), 1);
        assert_eq!(
            atts[0].storage_rel_path.as_deref(),
            Some("data:attachments/abcd/abcdef123456_report.txt")
        );
        assert!(atts[0].content_base64.is_none());

        // Empty task config still yields an override object (the scheduler wraps
        // it in `Some`), so the turn never falls back to session summons; and no
        // attachments → `None` (not `Some(vec![])`).
        insert_job(&store, "job-plain", Some("admin"));
        let plain = store.cron_jobs_get("job-plain").unwrap().unwrap();
        let summons = job_turn_summons(&plain);
        assert!(summons.expert_id.is_none());
        assert!(summons.skill_ids.is_empty());
        assert!(job_message_attachments(&plain).is_none());
    }

    // ---- overlap policy: skip / coalesce / one-shot ----

    fn insert_overlap_job(
        store: &ConversationStore,
        id: &str,
        kind: &str,
        policy: Option<&str>,
    ) -> CronJobRecord {
        let once = kind == cron_jobs::SCHEDULE_KIND_ONCE;
        assert!(store
            .cron_jobs_insert(&NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id,
                label: id,
                cron_expr: if once { "@once" } else { "0 * * * * *" },
                schedule_kind: kind,
                schedule_raw: None,
                next_run_at_ms: if once {
                    Some(Utc::now().timestamp_millis() + 60_000)
                } else {
                    None
                },
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "report",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: Some("admin"),
                performance_mode: None,
                overlap_policy: policy,
            })
            .unwrap());
        store.cron_jobs_get(id).unwrap().unwrap()
    }

    #[tokio::test]
    async fn skip_policy_drops_busy_slot_and_marks_ran() {
        let (_dir, store) = test_store();
        let job = insert_overlap_job(&store, "job-skip", SCHEDULE_KIND_CRON, Some("skip"));
        let calls = std::cell::Cell::new(0u32);

        let decision = process_due_job(&store, &job, true, || async {
            calls.set(calls.get() + 1)
        })
        .await;
        assert_eq!(decision, OverlapDecision::Skip);
        assert_eq!(calls.get(), 0, "a busy slot must not dispatch");
        let after = store.cron_jobs_get("job-skip").unwrap().unwrap();
        assert!(
            after.last_run_at_ms.is_some(),
            "skip still marks the slot as ran"
        );
        assert_eq!(
            after.next_run_at_ms,
            job.next_run_at_ms,
            "skip leaves the job scheduled on its next cron slot"
        );

        // Idle session → the next slot dispatches normally.
        let next_job = store.cron_jobs_get("job-skip").unwrap().unwrap();
        let decision = process_due_job(&store, &next_job, false, || async {
            calls.set(calls.get() + 1)
        })
        .await;
        assert_eq!(decision, OverlapDecision::Dispatch);
        assert_eq!(calls.get(), 1);
    }

    #[tokio::test]
    async fn coalesce_policy_defers_busy_slots_then_catches_up_once() {
        let (_dir, store) = test_store();
        let job = insert_overlap_job(
            &store,
            "job-coal",
            SCHEDULE_KIND_CRON,
            Some("coalesce"),
        );
        let slot = job.next_run_at_ms;
        let calls = std::cell::Cell::new(0u32);

        // Three missed slots while the previous run is still active.
        for _ in 0..3 {
            let decision = process_due_job(&store, &job, true, || async {
                calls.set(calls.get() + 1)
            })
            .await;
            assert_eq!(decision, OverlapDecision::Defer);
        }
        assert_eq!(calls.get(), 0, "deferred slots must not dispatch");
        let deferred = store.cron_jobs_get("job-coal").unwrap().unwrap();
        assert_eq!(
            deferred.next_run_at_ms, slot,
            "a deferred slot keeps its original next_run_at_ms"
        );
        assert_eq!(deferred.last_run_at_ms, None, "deferred slot is not marked ran");

        // Session idle again: one catch-up run for the original slot, then advance.
        let decision = process_due_job(&store, &job, false, || async {
            calls.set(calls.get() + 1)
        })
        .await;
        assert_eq!(decision, OverlapDecision::Dispatch);
        assert_eq!(calls.get(), 1, "missed slots merge into one catch-up run");
        let after = store.cron_jobs_get("job-coal").unwrap().unwrap();
        assert!(after.last_run_at_ms.is_some());
        assert!(
            after.next_run_at_ms.is_some(),
            "the catch-up run leaves the job scheduled on its next cron slot"
        );
    }

    #[tokio::test]
    async fn once_job_always_coalesces_even_when_skip_is_requested() {
        let (_dir, store) = test_store();
        let job = insert_overlap_job(
            &store,
            "job-once",
            cron_jobs::SCHEDULE_KIND_ONCE,
            Some("skip"),
        );
        assert_eq!(job.overlap_policy, "coalesce");
        assert_eq!(
            cron_jobs::effective_overlap_policy(&job),
            cron_jobs::OVERLAP_POLICY_COALESCE
        );
        let calls = std::cell::Cell::new(0u32);

        let decision = process_due_job(&store, &job, true, || async {
            calls.set(calls.get() + 1)
        })
        .await;
        assert_eq!(
            decision,
            OverlapDecision::Defer,
            "a one-shot job defers instead of dropping its only fire"
        );
        assert_eq!(calls.get(), 0);
        let deferred = store.cron_jobs_get("job-once").unwrap().unwrap();
        assert!(deferred.enabled, "a deferred one-shot stays enabled");
        assert_eq!(deferred.next_run_at_ms, job.next_run_at_ms);

        let decision = process_due_job(&store, &job, false, || async {
            calls.set(calls.get() + 1)
        })
        .await;
        assert_eq!(decision, OverlapDecision::Dispatch);
        assert_eq!(calls.get(), 1);
        let done = store.cron_jobs_get("job-once").unwrap().unwrap();
        assert!(!done.enabled, "a dispatched one-shot soft-completes");
        assert_eq!(done.next_run_at_ms, None);
    }
}
