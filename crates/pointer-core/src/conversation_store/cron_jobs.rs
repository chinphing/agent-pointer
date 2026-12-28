//! `cron_jobs` table persistence for the scheduler (Phase 5).
//!
//! One row per scheduled agent run. The scheduler ticker reads enabled rows
//! whose `next_run_at_ms <= now`, dispatches a TriggerRequest via the
//! dispatcher, and updates `last_run_at_ms` / `next_run_at_ms`.
//!
//! Functions take a `&Connection` following the `runs` module convention;
//! [`crate::conversation_store::ConversationStore`] wraps them with connection
//! locking / write retry.

use anyhow::Result;
use chrono::{DateTime, Local, TimeZone};
use rusqlite::{params, Connection, OptionalExtension};

use crate::models::MediaAttachment;

/// Recurring schedule stored as a 6-field cron expression.
pub const SCHEDULE_KIND_CRON: &str = "cron";
/// One-shot delay / absolute time; soft-completes after fire (row kept, disabled).
pub const SCHEDULE_KIND_ONCE: &str = "once";

/// Overlap policy: when the previous run is still active at the next firing,
/// drop this slot and advance `next_run_at_ms` normally.
pub const OVERLAP_POLICY_SKIP: &str = "skip";
/// Overlap policy: when the previous run is still active, keep `next_run_at_ms`
/// due and retry on a later tick — the run catches up once after the current
/// run finishes (multiple missed slots merge into one).
pub const OVERLAP_POLICY_COALESCE: &str = "coalesce";
/// Accepted `overlap_policy` values (default first).
pub const OVERLAP_POLICIES: [&str; 2] = [OVERLAP_POLICY_SKIP, OVERLAP_POLICY_COALESCE];

/// Normalize a stored `overlap_policy` value. NULL / blank / unknown reads as
/// `skip` (legacy rows written before the column existed behave as before).
pub fn normalize_overlap_policy(raw: Option<&str>) -> &'static str {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some(OVERLAP_POLICY_COALESCE) => OVERLAP_POLICY_COALESCE,
        _ => OVERLAP_POLICY_SKIP,
    }
}

/// Strict parse for write paths: `None` / blank = not provided; anything else
/// must be a known policy. Callers map the error to a 400 / tool error.
pub fn parse_overlap_policy(raw: Option<&str>) -> Result<Option<&'static str>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(v) => match v.to_ascii_lowercase().as_str() {
            OVERLAP_POLICY_SKIP => Ok(Some(OVERLAP_POLICY_SKIP)),
            OVERLAP_POLICY_COALESCE => Ok(Some(OVERLAP_POLICY_COALESCE)),
            _ => anyhow::bail!(
                "invalid overlapPolicy '{v}': expected one of {}",
                OVERLAP_POLICIES.join(", ")
            ),
        },
    }
}

/// Effective overlap policy for a job. One-shot jobs always coalesce: a
/// skipped slot would lose the only firing they ever get.
pub fn effective_overlap_policy(rec: &CronJobRecord) -> &'static str {
    if rec.schedule_kind.trim() == SCHEDULE_KIND_ONCE {
        return OVERLAP_POLICY_COALESCE;
    }
    normalize_overlap_policy(Some(rec.overlap_policy.as_str()))
}

/// A row in the `cron_jobs` table.
#[derive(Debug, Clone)]
pub struct CronJobRecord {
    pub id: String,
    pub label: String,
    pub cron_expr: String,
    /// `cron` (recurring) or `once` (one-shot soft-complete).
    pub schedule_kind: String,
    /// Original user/model schedule string (for display / audit).
    pub schedule_raw: Option<String>,
    pub conversation_id: String,
    /// Optional user conversation this job is bound to. When set, the
    /// scheduler runs the job directly in this conversation (continuing its
    /// transcript / context) instead of creating an isolated `cron:{job_id}`
    /// session. `None` keeps the legacy isolated-session behaviour.
    pub origin_conversation_id: Option<String>,
    /// Active cron session id (`cron:{job_id}:{yyyymmdd}`, the reset-day label).
    /// `None` until the scheduler first fires the job; advanced on each daily
    /// rollover. The transcript lives under this id in the `messages` table;
    /// prior session ids' transcripts are retained for traceability (aligned
    /// with openclaw's per-sessionId transcript retention).
    pub current_session_id: Option<String>,
    pub prompt_text: String,
    pub lead_agent_id: Option<String>,
    pub enabled: bool,
    pub last_run_at_ms: Option<i64>,
    pub next_run_at_ms: Option<i64>,
    pub created_at_ms: i64,
    /// Optional Run → IM delivery spec (e.g. "feishu", "feishu:ou_xxx",
    /// "feishu:group:chatid", comma-separated, "all"). `None` / empty means no
    /// IM push after the run. Consumed by `ImDeliverHook` via
    /// `trigger_meta.extra.deliver`.
    pub deliver: Option<String>,
    /// Last IM delivery error for this job (best-effort). Cleared on success.
    pub last_delivery_error: Option<String>,
    /// `session_user_id` of the user who created the job (owner). Copied onto
    /// the job's cron session row when the scheduler fires it, so the run
    /// resolves the creator's environment tier / settings / memory. `None` for
    /// legacy rows written before the column existed — those fall back to the
    /// deployment default tier.
    pub owner_user_id: Option<String>,
    /// Per-job model tier (`fast` / `standard` / `expert`). `None` = do not
    /// override: the firing run follows the normal default chain (agent
    /// `agentPerformanceModes` → `standard`). Write paths validate the value;
    /// legacy rows read back as `None`, so their behaviour is unchanged.
    pub performance_mode: Option<String>,
    /// Task-level expert plugin id. Passed to the runtime as a one-turn
    /// summons override; never read from / written to the conversation's
    /// `session_summons`.
    pub expert_id: Option<String>,
    /// Task-level skill references (normalized: trimmed, non-empty, deduped).
    pub skill_ids: Vec<String>,
    /// Task attachments injected into the user message on each run. Only the
    /// runtime-relevant fields are stored (`contentBase64` / `localAbsPath`
    /// are cleared before writing).
    pub attachments: Vec<MediaAttachment>,
    /// Overlap policy when the previous run is still active at the next
    /// firing: `skip` (default) drops the slot, `coalesce` retries after the
    /// current run ends. Normalized on read; legacy NULL rows read as `skip`.
    /// One-shot jobs always behave as `coalesce` (see [`effective_overlap_policy`]).
    pub overlap_policy: String,
}

/// Input for creating a new cron job.
///
/// `conversation_id` is **ignored** by [`insert`]: each cron job owns a
/// dedicated, isolated session whose id is derived as `cron:{job_id}` (aligned
/// with the OpenClaw cron-session model). The field is retained only for
/// caller compatibility; new callers may pass an empty string.
pub struct NewCronJob<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub cron_expr: &'a str,
    /// `cron` or `once`. Defaults to recurring when empty.
    pub schedule_kind: &'a str,
    /// Original schedule string (e.g. `30m`, `daily@9:30`).
    pub schedule_raw: Option<&'a str>,
    /// Absolute next fire for one-shot jobs. Ignored for recurring (computed
    /// from `cron_expr`).
    pub next_run_at_ms: Option<i64>,
    pub conversation_id: &'a str,
    /// Optional user conversation to bind the job to. When set, each firing
    /// runs in this conversation (continuing its transcript) instead of an
    /// isolated `cron:{job_id}` session.
    pub origin_conversation_id: Option<&'a str>,
    pub prompt_text: &'a str,
    pub lead_agent_id: Option<&'a str>,
    pub enabled: bool,
    /// Optional Run → IM delivery spec. `None` / empty means no IM push.
    /// See [`CronJobRecord::deliver`] for the format.
    pub deliver: Option<&'a str>,
    /// Creator identity (`session_user_id`). `None` / empty is stored as NULL so
    /// "unknown owner" stays distinguishable from an empty user id.
    pub owner_user_id: Option<&'a str>,
    /// Per-job model tier (`fast` / `standard` / `expert`). Callers validate
    /// with [`crate::mode_llm::parse_performance_mode`] before insert; `None` /
    /// empty is stored as NULL (= follow the agent default chain).
    pub performance_mode: Option<&'a str>,
    /// Task-level expert plugin id. `None` / empty is stored as NULL.
    pub expert_id: Option<&'a str>,
    /// Task-level skill references; normalized before insert (trim / drop
    /// empty / dedupe).
    pub skill_ids: &'a [String],
    /// Task attachments. `contentBase64` / `localAbsPath` are cleared before
    /// the JSON is written to the row.
    pub attachments: &'a [MediaAttachment],
    /// Overlap policy (`skip` / `coalesce`). `None` / blank = `skip`; one-shot
    /// jobs are stored as `coalesce`. Callers validate with
    /// [`parse_overlap_policy`] before insert.
    pub overlap_policy: Option<&'a str>,
}

/// Dedicated conversation id that owns a cron job's uploaded attachments:
/// `cronjob-{job_id}`. Uploads for a job use this conversation id so
/// `ensure_session_user_id` puts the files under the job owner's user tree.
pub fn attachment_conversation_id(job_id: &str) -> String {
    format!("cronjob-{}", job_id.trim())
}

/// Normalize skill ids: trim, drop empty, dedupe (first-seen order kept).
pub fn normalize_skill_ids(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(ids.len());
    let mut seen = std::collections::HashSet::new();
    for raw in ids {
        let id = raw.trim();
        if id.is_empty() {
            continue;
        }
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    out
}

/// Parse the `skill_ids` column (JSON array text). Tolerates NULL / empty /
/// corrupt values (corrupt logs a warning and yields an empty list).
pub fn parse_skill_ids_json(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<String>>(raw) {
        Ok(ids) => normalize_skill_ids(&ids),
        Err(err) => {
            log::warn!("cron_jobs: corrupt skill_ids JSON: {err}");
            Vec::new()
        }
    }
}

/// Parse the `attachments` column (JSON array of [`MediaAttachment`]).
/// Tolerates NULL / empty / corrupt values; `contentBase64` is always cleared.
pub fn parse_attachments_json(raw: Option<&str>) -> Vec<MediaAttachment> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<MediaAttachment>>(raw) {
        Ok(mut list) => {
            for att in &mut list {
                att.content_base64 = None;
                att.local_abs_path = None;
            }
            list
        }
        Err(err) => {
            log::warn!("cron_jobs: corrupt attachments JSON: {err}");
            Vec::new()
        }
    }
}

/// Storage-safe copy of task attachments: bulky `contentBase64` and
/// machine-specific `localAbsPath` never go into the `cron_jobs` row (both are
/// re-derived at runtime from `storageRelPath`).
pub fn attachments_for_storage(attachments: &[MediaAttachment]) -> Vec<MediaAttachment> {
    attachments
        .iter()
        .map(|att| {
            let mut copy = att.clone();
            copy.content_base64 = None;
            copy.local_abs_path = None;
            copy
        })
        .collect()
}

fn serialize_skill_ids_json(ids: &[String]) -> Option<String> {
    let normalized = normalize_skill_ids(ids);
    if normalized.is_empty() {
        None
    } else {
        serde_json::to_string(&normalized).ok()
    }
}

fn serialize_attachments_json(attachments: &[MediaAttachment]) -> Option<String> {
    let stored = attachments_for_storage(attachments);
    if stored.is_empty() {
        None
    } else {
        serde_json::to_string(&stored).ok()
    }
}

/// Derive the stable cron session *key* for a job (`cron:{job_id}`). This is
/// stored in `cron_jobs.conversation_id` as a stable identifier; it is NOT the
/// id under which the transcript lives — see [`current_cron_session_id`].
pub fn cron_session_id(job_id: &str) -> String {
    format!("cron:{job_id}")
}

/// Derive the active cron session id for a job at `now`: the reset-day label
/// `cron:{job_id}:{yyyymmdd}` where the date is the calendar date of the most
/// recent daily reset boundary (`CRON_SESSION_RESET_AT_HOUR` local). All ticks
/// within the same `[D 04:00, D+1 04:00)` window share this id and thus share
/// one transcript; crossing the boundary yields a new id → a fresh transcript,
/// while the prior id's transcript stays on disk (openclaw retention model).
pub fn current_cron_session_id<Z: TimeZone>(job_id: &str, now: &DateTime<Z>) -> String {
    let boundary_ms = daily_reset_at_ms(now, CRON_SESSION_RESET_AT_HOUR);
    // The boundary instant is `CRON_SESSION_RESET_AT_HOUR:00` local; format its
    // calendar date in the local timezone so the label matches the user's day.
    let boundary_local = Local.timestamp_millis_opt(boundary_ms).unwrap();
    format!("cron:{}:{}", job_id, boundary_local.format("%Y%m%d"))
}

/// Compute the next firing time (ms since epoch) for a cron expression after
/// `after`. The cron fields (hour, day, …) are interpreted in the timezone of
/// `after` — pass [`Local::now()`] so "9 点" means 9 o'clock local time, not
/// UTC. Returns `None` if the expression has no future firings (e.g. a
/// past-only year range) or fails to parse.
pub fn next_run_ms<Z: TimeZone>(cron_expr: &str, after: &DateTime<Z>) -> Option<i64> {
    let schedule: cron::Schedule = cron_expr.parse().ok()?;
    schedule.after(after).next().map(|dt| dt.timestamp_millis())
}

/// Convenience wrapper around [`next_run_ms`] using the current **local** time,
/// so cron expressions are evaluated in the user's local timezone. Lets callers
/// (e.g. Tauri commands) validate a cron expression without depending on
/// `chrono` directly.
pub fn next_run_ms_now(cron_expr: &str) -> Option<i64> {
    next_run_ms(cron_expr, &Local::now())
}

/// Default local hour at which a cron session's transcript rolls over (OpenClaw
/// reset policy, `daily` mode, `atHour = 4`). A cron session whose first turn
/// (`session_started_at`) is before the most recent `04:00` local starts a
/// fresh transcript; per-job preferences (agent / prompt) live on the cron job
/// row, so they survive the rollover.
pub const CRON_SESSION_RESET_AT_HOUR: u32 = 4;

/// Resolve the most recent daily reset instant (ms since epoch) for `now` in
/// `now`'s timezone at the given local hour. Mirrors openclaw's
/// `resolveDailyResetAtMs`: today at `at_hour:00` local; if `now` is before
/// that, the reset boundary is yesterday's.
pub fn daily_reset_at_ms<Z: TimeZone>(now: &DateTime<Z>, at_hour: u32) -> i64 {
    let at_hour = if at_hour > 23 { 0 } else { at_hour };
    let today = now.date_naive();
    let reset_today = today
        .and_hms_opt(at_hour, 0, 0)
        .unwrap_or_else(|| today.and_hms_opt(0, 0, 0).unwrap());
    let reset_today_local = now
        .timezone()
        .from_local_datetime(&reset_today)
        .single()
        .unwrap_or_else(|| now.clone());
    if *now >= reset_today_local {
        reset_today_local.timestamp_millis()
    } else {
        // Yesterday's reset boundary.
        let reset_yesterday = reset_today - chrono::Duration::days(1);
        now.timezone()
            .from_local_datetime(&reset_yesterday)
            .single()
            .map(|dt| dt.timestamp_millis())
            .unwrap_or(reset_today_local.timestamp_millis())
    }
}

/// Insert a new cron job. Recurring jobs compute `next_run_at_ms` from the
/// cron expression; one-shot jobs use [`NewCronJob::next_run_at_ms`]. Returns
/// whether the row was inserted (false on duplicate id).
pub fn insert(conn: &Connection, job: &NewCronJob<'_>) -> Result<bool> {
    let now = Local::now();
    let kind = if job.schedule_kind.trim() == SCHEDULE_KIND_ONCE {
        SCHEDULE_KIND_ONCE
    } else {
        SCHEDULE_KIND_CRON
    };
    let next = if kind == SCHEDULE_KIND_ONCE {
        job.next_run_at_ms
    } else {
        next_run_ms(job.cron_expr, &now)
    };
    if next.is_none() {
        anyhow::bail!(
            "cron_jobs: cannot insert id={} kind={kind}: missing next_run_at_ms",
            job.id
        );
    }
    // Each cron job owns a dedicated isolated session `cron:{id}`; ignore any
    // caller-supplied conversation_id so the job never binds to a user chat.
    let session_id = cron_session_id(job.id);
    if !job.conversation_id.is_empty() && job.conversation_id != session_id {
        log::warn!(
            "cron_jobs: ignoring caller-supplied conversation_id={} for id={}; using dedicated session {}",
            job.conversation_id,
            job.id,
            session_id
        );
    }
    let schedule_raw = job.schedule_raw.map(str::trim).filter(|s| !s.is_empty());
    let owner_user_id = job
        .owner_user_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let performance_mode = job
        .performance_mode
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let origin_conversation_id = job
        .origin_conversation_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let expert_id = job
        .expert_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let skill_ids_json = serialize_skill_ids_json(job.skill_ids);
    let attachments_json = serialize_attachments_json(job.attachments);
    // One-shot jobs always coalesce (a skipped slot would lose the only fire).
    let overlap_policy = if kind == SCHEDULE_KIND_ONCE {
        OVERLAP_POLICY_COALESCE
    } else {
        normalize_overlap_policy(job.overlap_policy)
    };
    let affected = conn.execute(
        "INSERT OR IGNORE INTO cron_jobs
           (id, label, cron_expr, schedule_kind, schedule_raw, conversation_id, prompt_text,
            lead_agent_id, enabled, next_run_at_ms, created_at_ms, deliver, owner_user_id,
            performance_mode, origin_conversation_id, expert_id, skill_ids, attachments,
            overlap_policy)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            job.id,
            job.label,
            job.cron_expr,
            kind,
            schedule_raw,
            session_id,
            job.prompt_text,
            job.lead_agent_id,
            job.enabled as i32,
            next,
            now.timestamp_millis(),
            job.deliver,
            owner_user_id,
            performance_mode,
            origin_conversation_id,
            expert_id,
            skill_ids_json,
            attachments_json,
            overlap_policy,
        ],
    )?;
    if affected == 0 {
        log::warn!("cron_jobs: insert ignored duplicate id={}", job.id);
        return Ok(false);
    }
    log::info!(
        "cron_jobs: inserted id={} label={} kind={kind} expr={} next_run_at_ms={:?}",
        job.id,
        job.label,
        job.cron_expr,
        next
    );
    Ok(true)
}

/// List all enabled cron jobs whose `next_run_at_ms` is due (<= now or NULL).
/// The scheduler dispatches one TriggerRequest per due row.
pub fn list_due(conn: &Connection, now_ms: i64) -> Result<Vec<CronJobRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, label, cron_expr, schedule_kind, schedule_raw, conversation_id, current_session_id,
                prompt_text, lead_agent_id, enabled, last_run_at_ms,
                next_run_at_ms, created_at_ms, deliver, last_delivery_error, owner_user_id,
                performance_mode, origin_conversation_id,
                expert_id, skill_ids, attachments, overlap_policy
           FROM cron_jobs
          WHERE enabled = 1
            AND (next_run_at_ms IS NULL OR next_run_at_ms <= ?1)",
    )?;
    let rows = stmt
        .query_map(params![now_ms], row_to_record)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// List all cron jobs (enabled and disabled) for management endpoints.
pub fn list_all(conn: &Connection) -> Result<Vec<CronJobRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, label, cron_expr, schedule_kind, schedule_raw, conversation_id, current_session_id,
                prompt_text, lead_agent_id, enabled, last_run_at_ms,
                next_run_at_ms, created_at_ms, deliver, last_delivery_error, owner_user_id,
                performance_mode, origin_conversation_id,
                expert_id, skill_ids, attachments, overlap_policy
           FROM cron_jobs
          ORDER BY created_at_ms ASC",
    )?;
    let rows = stmt
        .query_map([], row_to_record)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get(conn: &Connection, id: &str) -> Result<Option<CronJobRecord>> {
    let row = conn
        .query_row(
            "SELECT id, label, cron_expr, schedule_kind, schedule_raw, conversation_id, current_session_id,
                    prompt_text, lead_agent_id, enabled, last_run_at_ms,
                    next_run_at_ms, created_at_ms, deliver, last_delivery_error, owner_user_id,
                    performance_mode, origin_conversation_id,
                    expert_id, skill_ids, attachments, overlap_policy
               FROM cron_jobs WHERE id = ?1",
            params![id],
            row_to_record,
        )
        .optional()?;
    Ok(row)
}

/// After a scheduled run fires, record the run time and advance or soft-complete.
///
/// - **once**: disable the job, clear `next_run_at_ms` (soft complete — row kept).
/// - **cron**: recompute next fire; if none, disable.
pub fn mark_ran<Z: TimeZone>(conn: &Connection, id: &str, ran_at: DateTime<Z>) -> Result<()> {
    let (kind, expr): (String, String) = conn.query_row(
        "SELECT COALESCE(schedule_kind, 'cron'), cron_expr FROM cron_jobs WHERE id = ?1",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if kind == SCHEDULE_KIND_ONCE {
        conn.execute(
            "UPDATE cron_jobs SET last_run_at_ms = ?2, next_run_at_ms = NULL, enabled = 0 WHERE id = ?1",
            params![id, ran_at.timestamp_millis()],
        )?;
        log::info!(
            "cron_jobs: id={} one-shot soft-completed at={}",
            id,
            ran_at.to_rfc3339()
        );
        return Ok(());
    }
    // `ran_at` carries the timezone used to interpret the cron fields; pass it
    // through so the next firing is computed in the same (local) timezone.
    let next = next_run_ms(&expr, &ran_at);
    if next.is_none() {
        log::warn!("cron_jobs: id={} has no future firings; disabling", id);
        conn.execute(
            "UPDATE cron_jobs SET last_run_at_ms = ?2, next_run_at_ms = NULL, enabled = 0 WHERE id = ?1",
            params![id, ran_at.timestamp_millis()],
        )?;
        return Ok(());
    }
    conn.execute(
        "UPDATE cron_jobs SET last_run_at_ms = ?2, next_run_at_ms = ?3 WHERE id = ?1",
        params![id, ran_at.timestamp_millis(), next],
    )?;
    log::info!(
        "cron_jobs: id={} ran_at={} next_run_at_ms={:?}",
        id,
        ran_at.to_rfc3339(),
        next
    );
    Ok(())
}

/// Enable / disable a cron job. When enabling a recurring job, recompute
/// `next_run_at_ms` from now. One-shot jobs **cannot** be re-enabled (create a
/// new job instead).
pub fn set_enabled(conn: &Connection, id: &str, enabled: bool) -> Result<bool> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT COALESCE(schedule_kind, 'cron'), cron_expr FROM cron_jobs WHERE id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((kind, expr)) = row else {
        return Ok(false);
    };
    if enabled && kind == SCHEDULE_KIND_ONCE {
        anyhow::bail!("one-shot cron jobs cannot be re-enabled; create a new job");
    }
    let next = if enabled {
        next_run_ms(&expr, &Local::now())
    } else {
        None
    };
    conn.execute(
        "UPDATE cron_jobs SET enabled = ?2, next_run_at_ms = ?3 WHERE id = ?1",
        params![id, enabled as i32, next],
    )?;
    log::info!("cron_jobs: id={} enabled={}", id, enabled);
    Ok(true)
}

pub fn delete(conn: &Connection, id: &str) -> Result<bool> {
    let affected = conn.execute("DELETE FROM cron_jobs WHERE id = ?1", params![id])?;
    if affected > 0 {
        log::info!("cron_jobs: deleted id={}", id);
    }
    Ok(affected > 0)
}

fn row_to_record(r: &rusqlite::Row<'_>) -> rusqlite::Result<CronJobRecord> {
    Ok(CronJobRecord {
        id: r.get(0)?,
        label: r.get(1)?,
        cron_expr: r.get(2)?,
        schedule_kind: r
            .get::<_, Option<String>>(3)?
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| SCHEDULE_KIND_CRON.to_string()),
        schedule_raw: r.get(4)?,
        conversation_id: r.get(5)?,
        current_session_id: r.get(6)?,
        prompt_text: r.get(7)?,
        lead_agent_id: r.get(8)?,
        enabled: r.get::<_, i32>(9)? != 0,
        last_run_at_ms: r.get(10)?,
        next_run_at_ms: r.get(11)?,
        created_at_ms: r.get(12)?,
        deliver: r.get(13)?,
        last_delivery_error: r.get(14)?,
        owner_user_id: r.get(15)?,
        performance_mode: r.get(16)?,
        origin_conversation_id: r.get(17)?,
        expert_id: r
            .get::<_, Option<String>>(18)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        skill_ids: {
            let raw: Option<String> = r.get(19)?;
            parse_skill_ids_json(raw.as_deref())
        },
        attachments: {
            let raw: Option<String> = r.get(20)?;
            parse_attachments_json(raw.as_deref())
        },
        overlap_policy: {
            let raw: Option<String> = r.get(21)?;
            normalize_overlap_policy(raw.as_deref()).to_string()
        },
    })
}

/// JSON view of a cron job row (camelCase) shared by the server HTTP API and
/// the Tauri IPC commands so the frontend gets an identical shape on both
/// runtimes.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJobView {
    pub id: String,
    pub label: String,
    pub cron_expr: String,
    pub schedule_kind: String,
    pub schedule_raw: Option<String>,
    pub conversation_id: String,
    /// Optional user conversation this job is bound to (origin). When set, the
    /// scheduler runs in this conversation instead of an isolated cron session.
    pub origin_conversation_id: Option<String>,
    /// Active cron session id under which the current transcript lives. `None`
    /// until the scheduler first fires the job. The frontend's "查看会话" entry
    /// opens this id; prior ids (after a daily rollover) remain on disk but are
    /// not exposed here.
    pub current_session_id: Option<String>,
    pub prompt_text: String,
    pub lead_agent_id: Option<String>,
    pub enabled: bool,
    pub last_run_at_ms: Option<i64>,
    pub next_run_at_ms: Option<i64>,
    pub created_at_ms: i64,
    /// Optional Run → IM delivery spec. See [`CronJobRecord::deliver`].
    pub deliver: Option<String>,
    /// Last IM delivery error. Cleared when delivery succeeds.
    pub last_delivery_error: Option<String>,
    /// Creator identity (`session_user_id`) or `None` for legacy rows. The
    /// management API uses it to scope non-admin viewers to their own jobs.
    pub owner_user_id: Option<String>,
    /// Per-job model tier (`fast` / `standard` / `expert`); serialized as
    /// `performanceMode`. `None` = follow the agent default chain.
    pub performance_mode: Option<String>,
    /// Task-level expert plugin id (serialized as `expertId`).
    pub expert_id: Option<String>,
    /// Task-level skill references (serialized as `skillIds`).
    pub skill_ids: Vec<String>,
    /// Task attachments injected into each run's user message.
    pub attachments: Vec<MediaAttachment>,
    /// Effective overlap policy (`skip` / `coalesce`, serialized as
    /// `overlapPolicy`). One-shot jobs always report `coalesce`.
    pub overlap_policy: String,
}

impl CronJobView {
    /// Session id for the automation UI "查看会话" entry. Prefer the persisted
    /// active id; fall back to deriving from `last_run_at_ms` so jobs that ran
    /// before the `current_session_id` column migration remain viewable.
    pub fn resolve_view_session_id(r: &CronJobRecord) -> Option<String> {
        if let Some(ref id) = r.current_session_id {
            if !id.trim().is_empty() {
                return Some(id.clone());
            }
        }
        r.last_run_at_ms.map(|ms| {
            let dt = Local
                .timestamp_millis_opt(ms)
                .single()
                .unwrap_or_else(Local::now);
            current_cron_session_id(&r.id, &dt)
        })
    }

    pub fn from_record(r: &CronJobRecord) -> Self {
        Self {
            id: r.id.clone(),
            label: r.label.clone(),
            cron_expr: r.cron_expr.clone(),
            schedule_kind: r.schedule_kind.clone(),
            schedule_raw: r.schedule_raw.clone(),
            conversation_id: r.conversation_id.clone(),
            origin_conversation_id: r.origin_conversation_id.clone(),
            current_session_id: Self::resolve_view_session_id(r),
            prompt_text: r.prompt_text.clone(),
            lead_agent_id: r.lead_agent_id.clone(),
            enabled: r.enabled,
            last_run_at_ms: r.last_run_at_ms,
            next_run_at_ms: r.next_run_at_ms,
            created_at_ms: r.created_at_ms,
            deliver: r.deliver.clone(),
            last_delivery_error: r.last_delivery_error.clone(),
            owner_user_id: r.owner_user_id.clone(),
            performance_mode: r.performance_mode.clone(),
            expert_id: r.expert_id.clone(),
            skill_ids: r.skill_ids.clone(),
            attachments: r.attachments.clone(),
            overlap_policy: effective_overlap_policy(r).to_string(),
        }
    }
}

/// Update the job's deliver spec. Pass `None` / empty to clear IM auto-delivery.
pub fn update_deliver(conn: &Connection, id: &str, deliver: Option<&str>) -> Result<bool> {
    let deliver = deliver.map(str::trim).filter(|s| !s.is_empty());
    let affected = conn.execute(
        "UPDATE cron_jobs SET deliver = ?2 WHERE id = ?1",
        params![id, deliver],
    )?;
    if affected > 0 {
        log::info!("cron_jobs: id={} deliver updated to {:?}", id, deliver);
    }
    Ok(affected > 0)
}

/// Update the job's origin conversation binding. Pass `None` / empty to clear
/// (the job returns to the isolated `cron:{job_id}` session model).
pub fn update_origin_conversation_id(
    conn: &Connection,
    id: &str,
    origin_conversation_id: Option<&str>,
) -> Result<bool> {
    let origin = origin_conversation_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let affected = conn.execute(
        "UPDATE cron_jobs SET origin_conversation_id = ?2 WHERE id = ?1",
        params![id, origin],
    )?;
    if affected > 0 {
        log::info!(
            "cron_jobs: id={} origin_conversation_id updated to {:?}",
            id,
            origin
        );
    }
    Ok(affected > 0)
}

/// Whether a `deliver` spec includes the `origin` token (case-insensitive).
pub fn deliver_has_origin(deliver: Option<&str>) -> bool {
    deliver
        .map(|d| {
            d.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("origin"))
        })
        .unwrap_or(false)
}

/// Keep the `origin` token in a `deliver` spec in sync with the job's origin
/// conversation binding. When `origin` is set the token is placed first so the
/// spec reads naturally (`origin`, `origin,feishu`); when cleared it is
/// removed. All other tokens keep their original order/casing.
pub fn sync_origin_deliver_token(
    deliver: Option<&str>,
    origin_conversation_id: Option<&str>,
) -> Option<String> {
    let mut tokens: Vec<String> = deliver
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("origin"))
        .map(str::to_string)
        .collect();
    if origin_conversation_id
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        tokens.insert(0, "origin".to_string());
    }
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(","))
    }
}

/// Look up a job by its active session id or stable `cron:{job_id}` key.
/// Used when a cron run creates another job: the child inherits the parent
/// job's origin conversation instead of pointing at the transient cron session.
pub fn find_by_session_id(conn: &Connection, session_id: &str) -> Result<Option<CronJobRecord>> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Ok(None);
    }
    let row = conn
        .query_row(
            "SELECT id, label, cron_expr, schedule_kind, schedule_raw, conversation_id, current_session_id,
                    prompt_text, lead_agent_id, enabled, last_run_at_ms,
                    next_run_at_ms, created_at_ms, deliver, last_delivery_error, owner_user_id,
                    performance_mode, origin_conversation_id,
                    expert_id, skill_ids, attachments, overlap_policy
               FROM cron_jobs
              WHERE current_session_id = ?1 OR conversation_id = ?1
              LIMIT 1",
            params![session_id],
            row_to_record,
        )
        .optional()?;
    Ok(row)
}

/// Editable content fields for an existing cron job.
///
/// Every field is optional: `None` leaves the stored value untouched. A
/// non-empty `schedule` replaces the schedule fields and recomputes
/// `next_run_at_ms` (a completed one-shot job cannot be rescheduled).
pub struct UpdateCronJob<'a> {
    pub label: Option<&'a str>,
    pub prompt_text: Option<&'a str>,
    /// Empty string clears the stored agent id (falls back to the default).
    pub lead_agent_id: Option<&'a str>,
    /// Friendly schedule string or 6-field cron expression.
    pub schedule: Option<&'a str>,
    /// `Some("")` clears the task-level expert; `None` leaves it unchanged.
    pub expert_id: Option<&'a str>,
    /// `Some(&[])` clears the task-level skill references; `None` leaves them
    /// unchanged.
    pub skill_ids: Option<&'a [String]>,
    /// `Some(&[])` clears the task attachments; `None` leaves them unchanged.
    pub attachments: Option<&'a [MediaAttachment]>,
}

/// Update editable content fields (label / prompt / agent / schedule).
///
/// Deliver / performance mode / enabled remain separate single-field updates
/// so callers can clear nullable values without overloading `Option`.
pub fn update_job(conn: &Connection, id: &str, fields: &UpdateCronJob<'_>) -> Result<bool> {
    let Some(current) = get(conn, id)? else {
        return Ok(false);
    };

    let mut label = current.label.clone();
    if let Some(v) = fields.label {
        let v = v.trim();
        if v.is_empty() {
            anyhow::bail!("cron_jobs: label must not be empty");
        }
        label = v.to_string();
    }

    let prompt_text = match fields.prompt_text {
        Some(v) => v.to_string(),
        None => current.prompt_text.clone(),
    };

    let lead_agent_id = match fields.lead_agent_id {
        Some(v) => Some(v.trim().to_string()).filter(|s| !s.is_empty()),
        None => current.lead_agent_id.clone(),
    };

    let expert_id = match fields.expert_id {
        Some(v) => Some(v.trim().to_string()).filter(|s| !s.is_empty()),
        None => current.expert_id.clone(),
    };
    let skill_ids = match fields.skill_ids {
        Some(ids) => normalize_skill_ids(ids),
        None => current.skill_ids.clone(),
    };
    let attachments = match fields.attachments {
        Some(list) => attachments_for_storage(list),
        None => current.attachments.clone(),
    };
    let skill_ids_json = if skill_ids.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&skill_ids)?)
    };
    let attachments_json = if attachments.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&attachments)?)
    };

    let mut cron_expr = current.cron_expr.clone();
    let mut schedule_kind = current.schedule_kind.clone();
    let mut schedule_raw = current.schedule_raw.clone();
    let mut next_run_at_ms = current.next_run_at_ms;

    if let Some(raw) = fields.schedule {
        let raw = raw.trim();
        if raw.is_empty() {
            anyhow::bail!("cron_jobs: schedule must not be empty");
        }
        let completed_once = schedule_kind == SCHEDULE_KIND_ONCE
            && next_run_at_ms.is_none()
            && current.last_run_at_ms.is_some();
        if completed_once {
            anyhow::bail!(
                "cron_jobs: completed one-shot job {} cannot be rescheduled",
                id
            );
        }
        let parsed = crate::tools::cron_job::schedule::parse_schedule(raw)?;
        match parsed {
            crate::tools::cron_job::schedule::ParsedSchedule::Recurring { cron_expr: expr } => {
                let next = next_run_ms_now(&expr);
                if next.is_none() {
                    anyhow::bail!("cron_jobs: invalid cron expression: {expr}");
                }
                cron_expr = expr;
                schedule_kind = SCHEDULE_KIND_CRON.to_string();
                schedule_raw = Some(raw.to_string());
                next_run_at_ms = if current.enabled { next } else { None };
            }
            crate::tools::cron_job::schedule::ParsedSchedule::Once { fire_at_ms } => {
                cron_expr = crate::tools::cron_job::schedule::ONCE_CRON_PLACEHOLDER.to_string();
                schedule_kind = SCHEDULE_KIND_ONCE.to_string();
                schedule_raw = Some(raw.to_string());
                next_run_at_ms = if current.enabled {
                    Some(fire_at_ms)
                } else {
                    None
                };
            }
        }
    }

    let affected = conn.execute(
        "UPDATE cron_jobs
            SET label = ?2,
                prompt_text = ?3,
                lead_agent_id = ?4,
                cron_expr = ?5,
                schedule_kind = ?6,
                schedule_raw = ?7,
                next_run_at_ms = ?8,
                expert_id = ?9,
                skill_ids = ?10,
                attachments = ?11
          WHERE id = ?1",
        params![
            id,
            label,
            prompt_text,
            lead_agent_id,
            cron_expr,
            schedule_kind,
            schedule_raw,
            next_run_at_ms,
            expert_id,
            skill_ids_json,
            attachments_json
        ],
    )?;
    if affected > 0 {
        log::info!(
            "cron_jobs: id={} updated label={:?} schedule={:?} expert={:?} skills={} attachments={}",
            id,
            fields.label,
            fields.schedule,
            expert_id,
            skill_ids.len(),
            attachments.len()
        );
    }
    Ok(affected > 0)
}

/// Update the job's per-run model tier. `None` clears the override (the run
/// follows the agent default chain); `Some` must already be a validated
/// canonical tier (`fast` / `standard` / `expert`).
pub fn update_performance_mode(conn: &Connection, id: &str, mode: Option<&str>) -> Result<bool> {
    let mode = mode.map(str::trim).filter(|s| !s.is_empty());
    let affected = conn.execute(
        "UPDATE cron_jobs SET performance_mode = ?2 WHERE id = ?1",
        params![id, mode],
    )?;
    if affected > 0 {
        log::info!("cron_jobs: id={} performance_mode updated to {:?}", id, mode);
    }
    Ok(affected > 0)
}

/// Update the job's overlap policy (`skip` / `coalesce`). `None` / blank
/// resets to the default `skip`; one-shot jobs are always stored as
/// `coalesce` so the row reads back what the scheduler does.
pub fn update_overlap_policy(conn: &Connection, id: &str, policy: Option<&str>) -> Result<bool> {
    let kind: Option<String> = conn
        .query_row(
            "SELECT COALESCE(schedule_kind, 'cron') FROM cron_jobs WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(kind) = kind else {
        return Ok(false);
    };
    let policy = if kind.trim() == SCHEDULE_KIND_ONCE {
        OVERLAP_POLICY_COALESCE
    } else {
        normalize_overlap_policy(policy)
    };
    let affected = conn.execute(
        "UPDATE cron_jobs SET overlap_policy = ?2 WHERE id = ?1",
        params![id, policy],
    )?;
    if affected > 0 {
        log::info!("cron_jobs: id={} overlap_policy updated to {}", id, policy);
    }
    Ok(affected > 0)
}

/// Persist the last IM delivery error (or clear it with `None` on success).
pub fn set_last_delivery_error(conn: &Connection, id: &str, err: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE cron_jobs SET last_delivery_error = ?2 WHERE id = ?1",
        params![id, err],
    )?;
    match err {
        Some(e) => log::warn!("cron_jobs: id={id} last_delivery_error={e}"),
        None => log::info!("cron_jobs: id={id} last_delivery_error cleared"),
    }
    Ok(())
}

/// Advance the job's active cron session id (on first fire or daily rollover).
/// The caller ensures the corresponding conversation meta row exists and loads
/// the transcript under this id. Prior ids' transcripts are left untouched.
pub fn set_current_session_id(conn: &Connection, id: &str, session_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE cron_jobs SET current_session_id = ?2 WHERE id = ?1",
        params![id, session_id],
    )?;
    Ok(())
}

/// Create the `cron_jobs` table (idempotent). Called from `init_schema`.
pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cron_jobs (
           id TEXT PRIMARY KEY,
           label TEXT NOT NULL,
           cron_expr TEXT NOT NULL,
           schedule_kind TEXT NOT NULL DEFAULT 'cron',
           schedule_raw TEXT,
           conversation_id TEXT NOT NULL,
           current_session_id TEXT,
           prompt_text TEXT NOT NULL,
           agent_mode TEXT,
           lead_agent_id TEXT,
           enabled INTEGER NOT NULL DEFAULT 1,
           last_run_at_ms INTEGER,
           next_run_at_ms INTEGER,
           created_at_ms INTEGER NOT NULL,
           deliver TEXT,
           last_delivery_error TEXT,
           owner_user_id TEXT,
           performance_mode TEXT,
           origin_conversation_id TEXT,
           expert_id TEXT,
           skill_ids TEXT,
           attachments TEXT,
           overlap_policy TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_cron_jobs_by_conv
           ON cron_jobs(conversation_id);",
    )?;
    migrate_owner_user_id(conn)?;
    migrate_performance_mode(conn)?;
    migrate_origin_conversation_id(conn)?;
    migrate_expert_id(conn)?;
    migrate_skill_ids(conn)?;
    migrate_attachments(conn)?;
    migrate_overlap_policy(conn)?;
    Ok(())
}

/// Add the `overlap_policy` column to databases created before it existed.
/// Existing rows stay NULL and read back as `skip`, so legacy schedules keep
/// their previous behaviour (fire on every due tick).
fn migrate_overlap_policy(conn: &Connection) -> Result<()> {
    if table_has_column(conn, "cron_jobs", "overlap_policy")? {
        return Ok(());
    }
    super::add_column_if_missing(conn, "cron_jobs", "overlap_policy", "TEXT")?;
    log::info!("conversation_store: added cron_jobs.overlap_policy");
    Ok(())
}

/// Add the `owner_user_id` column to databases created before it existed and
/// backfill existing rows once from their cron session row's
/// `conversations.session_user_id` (NULL when that row is unknown / anonymous).
///
/// Idempotent: the column check short-circuits on later startups, so the
/// backfill only ever runs on the migration that actually adds the column.
fn migrate_owner_user_id(conn: &Connection) -> Result<()> {
    if table_has_column(conn, "cron_jobs", "owner_user_id")? {
        return Ok(());
    }
    super::add_column_if_missing(conn, "cron_jobs", "owner_user_id", "TEXT")?;
    log::info!("conversation_store: added cron_jobs.owner_user_id");
    if !table_exists(conn, "conversations")? {
        return Ok(());
    }
    // Only one row per job: the stable `cron:{job_id}` key lives in
    // `cron_jobs.conversation_id`; the daily transcript ids
    // (`cron:{job_id}:{yyyymmdd}`) are not linked back from the job row.
    let updated = conn.execute(
        "UPDATE cron_jobs
            SET owner_user_id = (
                  SELECT c.session_user_id FROM conversations c
                   WHERE c.id = cron_jobs.conversation_id
                )
          WHERE owner_user_id IS NULL
            AND EXISTS (
                  SELECT 1 FROM conversations c
                   WHERE c.id = cron_jobs.conversation_id
                     AND TRIM(COALESCE(c.session_user_id, '')) <> ''
                )",
        [],
    )?;
    log::info!("conversation_store: backfilled cron_jobs.owner_user_id rows={updated}");
    Ok(())
}

/// Add the `performance_mode` column to databases created before it existed.
/// Existing rows stay NULL (= no per-job override → the run follows the agent
/// default chain), so legacy schedules behave exactly as before.
///
/// Idempotent: the column check short-circuits on later startups.
fn migrate_performance_mode(conn: &Connection) -> Result<()> {
    if table_has_column(conn, "cron_jobs", "performance_mode")? {
        return Ok(());
    }
    super::add_column_if_missing(conn, "cron_jobs", "performance_mode", "TEXT")?;
    log::info!("conversation_store: added cron_jobs.performance_mode");
    Ok(())
}

/// Add the `origin_conversation_id` column to databases created before it
/// existed. Existing rows stay NULL (= legacy isolated cron session).
fn migrate_origin_conversation_id(conn: &Connection) -> Result<()> {
    if table_has_column(conn, "cron_jobs", "origin_conversation_id")? {
        return Ok(());
    }
    super::add_column_if_missing(conn, "cron_jobs", "origin_conversation_id", "TEXT")?;
    log::info!("conversation_store: added cron_jobs.origin_conversation_id");
    Ok(())
}

/// Add the `expert_id` column (task-level expert plugin id). Existing rows stay
/// NULL (= no expert override).
fn migrate_expert_id(conn: &Connection) -> Result<()> {
    if table_has_column(conn, "cron_jobs", "expert_id")? {
        return Ok(());
    }
    super::add_column_if_missing(conn, "cron_jobs", "expert_id", "TEXT")?;
    log::info!("conversation_store: added cron_jobs.expert_id");
    Ok(())
}

/// Add the `skill_ids` column (JSON array of task-level skill references).
/// Existing rows stay NULL (= no skill override).
fn migrate_skill_ids(conn: &Connection) -> Result<()> {
    if table_has_column(conn, "cron_jobs", "skill_ids")? {
        return Ok(());
    }
    super::add_column_if_missing(conn, "cron_jobs", "skill_ids", "TEXT")?;
    log::info!("conversation_store: added cron_jobs.skill_ids");
    Ok(())
}

/// Add the `attachments` column (JSON array of task attachments). Existing rows
/// stay NULL (= no attachments).
fn migrate_attachments(conn: &Connection) -> Result<()> {
    if table_has_column(conn, "cron_jobs", "attachments")? {
        return Ok(());
    }
    super::add_column_if_missing(conn, "cron_jobs", "attachments", "TEXT")?;
    log::info!("conversation_store: added cron_jobs.attachments");
    Ok(())
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let found: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![table],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in rows {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Management-API visibility for one job. Platform admins see every job;
/// everyone else sees only the jobs they created. Rows without an owner
/// (legacy jobs written before `owner_user_id` existed) stay admin-only — an
/// unknown owner must not leak another user's schedule.
pub fn is_visible_to(rec: &CronJobRecord, viewer_user_id: &str, is_admin: bool) -> bool {
    if is_admin {
        return true;
    }
    let viewer = viewer_user_id.trim();
    if viewer.is_empty() {
        return false;
    }
    rec.owner_user_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|owner| owner == viewer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn insert_and_list_due() {
        let conn = mem();
        let job = NewCronJob {
            expert_id: None,
            skill_ids: &[],
            attachments: &[],
            id: "j1",
            label: "every-minute",
            cron_expr: "0 * * * * *",
            schedule_kind: SCHEDULE_KIND_CRON,
            schedule_raw: Some("every_minute"),
            next_run_at_ms: None,
            conversation_id: "c1",
            origin_conversation_id: None,
            prompt_text: "ping",
            lead_agent_id: None,
            enabled: true,
            deliver: None,
            owner_user_id: Some("admin"),
            performance_mode: None,
            overlap_policy: None,
        };
        assert!(insert(&conn, &job).unwrap());
        // next_run is in the future relative to a far-future now, so list_due
        // with now=0 should return it (next_run_at_ms > 0 > ... actually <= 0?).
        // Use a now far in the future to make it due.
        let due = list_due(&conn, i64::MAX).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, "j1");
    }

    #[test]
    fn set_enabled_recomputes_next() {
        let conn = mem();
        insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "j2",
                label: "off",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "c2",
                origin_conversation_id: None,
                prompt_text: "x",
                lead_agent_id: None,
                enabled: false,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();
        assert!(set_enabled(&conn, "j2", true).unwrap());
        let rec = get(&conn, "j2").unwrap().unwrap();
        assert!(rec.enabled);
        assert!(rec.next_run_at_ms.is_some());
    }

    #[test]
    fn mark_ran_advances_next() {
        let conn = mem();
        insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "j3",
                label: "adv",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "c3",
                origin_conversation_id: None,
                prompt_text: "y",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();
        let before = get(&conn, "j3").unwrap().unwrap().next_run_at_ms;
        // Advance ran_at past the insert-time next fire so the recomputed
        // next is strictly later (insert next is <= 60s away).
        let ran_at = Utc::now() + chrono::Duration::seconds(65);
        mark_ran(&conn, "j3", ran_at).unwrap();
        let after = get(&conn, "j3").unwrap().unwrap().next_run_at_ms;
        assert!(after > before, "next_run must advance after mark_ran");
    }

    #[test]
    fn once_insert_due_soft_complete() {
        let conn = mem();
        let fire = Utc::now().timestamp_millis() - 1000;
        assert!(insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "once1",
                label: "remind",
                cron_expr: "@once",
                schedule_kind: SCHEDULE_KIND_ONCE,
                schedule_raw: Some("30m"),
                next_run_at_ms: Some(fire),
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "ping me",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap());
        let due = list_due(&conn, Utc::now().timestamp_millis()).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].schedule_kind, SCHEDULE_KIND_ONCE);
        mark_ran(&conn, "once1", Local::now()).unwrap();
        let rec = get(&conn, "once1").unwrap().unwrap();
        assert!(!rec.enabled);
        assert!(rec.next_run_at_ms.is_none());
        assert!(rec.last_run_at_ms.is_some());
        assert!(list_due(&conn, i64::MAX).unwrap().is_empty());
        let err = set_enabled(&conn, "once1", true).unwrap_err();
        assert!(
            err.to_string().contains("cannot be re-enabled"),
            "got {err}"
        );
    }

    #[test]
    fn daily_reset_boundary_is_today_then_yesterday() {
        // 10:00 local today -> reset boundary is today 04:00.
        let tz = chrono::Local;
        let today_10 = tz.with_ymd_and_hms(2026, 6, 28, 10, 0, 0).single().unwrap();
        let reset = daily_reset_at_ms(&today_10, 4);
        let expected = tz
            .with_ymd_and_hms(2026, 6, 28, 4, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(reset, expected);

        // 02:00 local (before today's 04:00) -> boundary is yesterday 04:00.
        let today_02 = tz.with_ymd_and_hms(2026, 6, 28, 2, 0, 0).single().unwrap();
        let reset_early = daily_reset_at_ms(&today_02, 4);
        let expected_yesterday = tz
            .with_ymd_and_hms(2026, 6, 27, 4, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(reset_early, expected_yesterday);
    }

    #[test]
    fn current_session_id_is_stable_within_reset_window() {
        let tz = chrono::Local;
        // 10:00 and 15:00 on the same day both fall after today's 04:00, so
        // they share the same reset-day label (today) → same session id.
        let morning = tz.with_ymd_and_hms(2026, 6, 28, 10, 0, 0).single().unwrap();
        let afternoon = tz.with_ymd_and_hms(2026, 6, 28, 15, 0, 0).single().unwrap();
        let a = current_cron_session_id("job1", &morning);
        let b = current_cron_session_id("job1", &afternoon);
        assert_eq!(a, b);
        assert!(a.starts_with("cron:job1:20260628"), "got {a}");

        // 02:00 (before today's 04:00) belongs to yesterday's reset window.
        let early = tz.with_ymd_and_hms(2026, 6, 28, 2, 0, 0).single().unwrap();
        let c = current_cron_session_id("job1", &early);
        assert!(c.starts_with("cron:job1:20260627"), "got {c}");

        // Crossing 04:00 yields a new id (rollover), old id differs.
        let after_reset = tz.with_ymd_and_hms(2026, 6, 28, 4, 30, 0).single().unwrap();
        let d = current_cron_session_id("job1", &after_reset);
        assert_ne!(c, d);
    }

    #[test]
    fn view_session_id_falls_back_to_last_run() {
        let r = CronJobRecord {
            id: "job1".into(),
            label: "test".into(),
            cron_expr: "0 * * * * *".into(),
            schedule_kind: SCHEDULE_KIND_CRON.into(),
            schedule_raw: None,
            conversation_id: "cron:job1".into(),
            origin_conversation_id: None,
            current_session_id: None,
            prompt_text: "hi".into(),
            lead_agent_id: None,
            enabled: true,
            last_run_at_ms: Some(
                chrono::Local
                    .with_ymd_and_hms(2026, 6, 28, 10, 0, 0)
                    .single()
                    .unwrap()
                    .timestamp_millis(),
            ),
            next_run_at_ms: None,
            created_at_ms: 0,
            deliver: None,
            last_delivery_error: None,
            owner_user_id: None,
            performance_mode: None,
            expert_id: None,
            skill_ids: vec![],
            attachments: vec![],
            overlap_policy: OVERLAP_POLICY_SKIP.into(),
        };
        let view = CronJobView::from_record(&r);
        assert_eq!(
            view.current_session_id.as_deref(),
            Some("cron:job1:20260628")
        );
    }

    /// DB written before `owner_user_id` existed: no such column, and the job's
    /// cron session row already knows its user.
    fn legacy_schema_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE conversations (
               id TEXT PRIMARY KEY,
               session_user_id TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE cron_jobs (
               id TEXT PRIMARY KEY,
               label TEXT NOT NULL,
               cron_expr TEXT NOT NULL,
               schedule_kind TEXT NOT NULL DEFAULT 'cron',
               schedule_raw TEXT,
               conversation_id TEXT NOT NULL,
               current_session_id TEXT,
               prompt_text TEXT NOT NULL,
               agent_mode TEXT,
               lead_agent_id TEXT,
               enabled INTEGER NOT NULL DEFAULT 1,
               last_run_at_ms INTEGER,
               next_run_at_ms INTEGER,
               created_at_ms INTEGER NOT NULL,
               deliver TEXT,
               last_delivery_error TEXT
             );
             INSERT INTO conversations (id, session_user_id) VALUES ('cron:legacy', 'admin');
             INSERT INTO conversations (id, session_user_id) VALUES ('cron:anon', '   ');
             INSERT INTO cron_jobs (id, label, cron_expr, conversation_id, prompt_text, created_at_ms)
               VALUES ('legacy', 'old', '0 * * * * *', 'cron:legacy', 'p', 1);
             INSERT INTO cron_jobs (id, label, cron_expr, conversation_id, prompt_text, created_at_ms)
               VALUES ('anon', 'old-anon', '0 * * * * *', 'cron:anon', 'p', 2);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn migration_adds_owner_column_and_backfills_once() {
        let conn = legacy_schema_conn();
        ensure_schema(&conn).unwrap();
        assert_eq!(
            get(&conn, "legacy").unwrap().unwrap().owner_user_id.as_deref(),
            Some("admin"),
            "existing row must be backfilled from its cron session row"
        );
        assert_eq!(
            get(&conn, "anon").unwrap().unwrap().owner_user_id,
            None,
            "blank session_user_id must stay NULL (unknown owner)"
        );
        // Repeatable: a second / third startup must not fail or rewrite rows.
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        assert_eq!(
            get(&conn, "legacy").unwrap().unwrap().owner_user_id.as_deref(),
            Some("admin")
        );
    }

    #[test]
    fn insert_persists_owner_and_blank_becomes_null() {
        let conn = mem();
        for (id, owner) in [("o1", Some("   ")), ("o2", Some("admin"))] {
            insert(
                &conn,
                &NewCronJob {
                    expert_id: None,
                    skill_ids: &[],
                    attachments: &[],
                    id,
                    label: id,
                    cron_expr: "0 * * * * *",
                    schedule_kind: SCHEDULE_KIND_CRON,
                    schedule_raw: None,
                    next_run_at_ms: None,
                    conversation_id: "",
                    origin_conversation_id: None,
                    prompt_text: "p",
                    lead_agent_id: None,
                    enabled: true,
                    deliver: None,
                    owner_user_id: owner,
                    performance_mode: None,
                    overlap_policy: None,
                },
            )
            .unwrap();
        }
        assert_eq!(
            get(&conn, "o1").unwrap().unwrap().owner_user_id,
            None,
            "whitespace-only owner must be stored as NULL"
        );
        assert_eq!(
            get(&conn, "o2").unwrap().unwrap().owner_user_id.as_deref(),
            Some("admin")
        );
        let due = list_due(&conn, i64::MAX).unwrap();
        assert!(due
            .iter()
            .any(|r| r.id == "o2" && r.owner_user_id.as_deref() == Some("admin")));
        assert!(list_all(&conn)
            .unwrap()
            .iter()
            .any(|r| r.id == "o2" && r.owner_user_id.as_deref() == Some("admin")));
        let view = CronJobView::from_record(&get(&conn, "o2").unwrap().unwrap());
        assert_eq!(view.owner_user_id.as_deref(), Some("admin"));
    }

    #[test]
    fn visibility_scopes_non_admin_to_own_jobs() {
        let conn = mem();
        for (id, owner) in [
            ("a", Some("alice")),
            ("b", Some("bob")),
            ("legacy", None),
        ] {
            insert(
                &conn,
                &NewCronJob {
                    expert_id: None,
                    skill_ids: &[],
                    attachments: &[],
                    id,
                    label: id,
                    cron_expr: "0 * * * * *",
                    schedule_kind: SCHEDULE_KIND_CRON,
                    schedule_raw: None,
                    next_run_at_ms: None,
                    conversation_id: "",
                    origin_conversation_id: None,
                    prompt_text: "p",
                    lead_agent_id: None,
                    enabled: true,
                    deliver: None,
                    owner_user_id: owner,
                    performance_mode: None,
                    overlap_policy: None,
                },
            )
            .unwrap();
        }
        let rows = list_all(&conn).unwrap();
        let visible = |viewer: &str, admin: bool| -> Vec<String> {
            rows.iter()
                .filter(|r| is_visible_to(r, viewer, admin))
                .map(|r| r.id.clone())
                .collect()
        };
        assert_eq!(visible("alice", false), vec!["a".to_string()]);
        assert_eq!(visible("bob", false), vec!["b".to_string()]);
        assert!(
            visible("", false).is_empty(),
            "unknown viewer must not see ownerless or other jobs"
        );
        assert_eq!(
            visible("alice", true).len(),
            3,
            "admins keep seeing every job"
        );
    }

    /// DB written before `performance_mode` existed: the column is added on
    /// startup and legacy rows read back as NULL (no per-job override), so
    /// their scheduled runs keep the previous behaviour.
    #[test]
    fn migration_adds_performance_mode_column_and_keeps_legacy_null() {
        let conn = legacy_schema_conn();
        assert!(
            !table_has_column(&conn, "cron_jobs", "performance_mode").unwrap(),
            "fixture must not have the column yet"
        );
        ensure_schema(&conn).unwrap();
        assert!(table_has_column(&conn, "cron_jobs", "performance_mode").unwrap());
        let legacy = get(&conn, "legacy").unwrap().unwrap();
        assert_eq!(legacy.performance_mode, None);
        assert_eq!(get(&conn, "anon").unwrap().unwrap().performance_mode, None);
        // Repeatable on later startups (column check short-circuits).
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        assert_eq!(
            get(&conn, "legacy").unwrap().unwrap().performance_mode,
            None
        );
        // A legacy row can gain a tier afterwards without touching other fields.
        assert!(update_performance_mode(&conn, "legacy", Some("expert")).unwrap());
        assert_eq!(
            get(&conn, "legacy")
                .unwrap()
                .unwrap()
                .performance_mode
                .as_deref(),
            Some("expert")
        );
    }

    #[test]
    fn insert_persists_performance_mode_and_blank_becomes_null() {
        let conn = mem();
        for (id, mode) in [("m1", Some("expert")), ("m2", Some("   "))] {
            insert(
                &conn,
                &NewCronJob {
                    expert_id: None,
                    skill_ids: &[],
                    attachments: &[],
                    id,
                    label: id,
                    cron_expr: "0 * * * * *",
                    schedule_kind: SCHEDULE_KIND_CRON,
                    schedule_raw: None,
                    next_run_at_ms: None,
                    conversation_id: "",
                    origin_conversation_id: None,
                    prompt_text: "p",
                    lead_agent_id: None,
                    enabled: true,
                    deliver: None,
                    owner_user_id: None,
                    performance_mode: mode,
                    overlap_policy: None,
                },
            )
            .unwrap();
        }
        assert_eq!(
            get(&conn, "m1").unwrap().unwrap().performance_mode.as_deref(),
            Some("expert")
        );
        assert_eq!(
            get(&conn, "m2").unwrap().unwrap().performance_mode,
            None,
            "whitespace-only tier must be stored as NULL"
        );
        // Both read paths carry the column (row index alignment).
        let due = list_due(&conn, i64::MAX).unwrap();
        assert!(due
            .iter()
            .any(|r| r.id == "m1" && r.performance_mode.as_deref() == Some("expert")));
        let all = list_all(&conn).unwrap();
        let m2 = all.iter().find(|r| r.id == "m2").unwrap();
        assert_eq!(m2.performance_mode, None);
        assert_eq!(m2.owner_user_id, None, "column order must stay aligned");

        let view = CronJobView::from_record(&get(&conn, "m1").unwrap().unwrap());
        assert_eq!(view.performance_mode.as_deref(), Some("expert"));
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["performanceMode"].as_str(), Some("expert"));
    }

    #[test]
    fn update_performance_mode_sets_and_clears() {
        let conn = mem();
        insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "u1",
                label: "u1",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();
        assert!(update_performance_mode(&conn, "u1", Some("fast")).unwrap());
        assert_eq!(
            get(&conn, "u1").unwrap().unwrap().performance_mode.as_deref(),
            Some("fast")
        );
        // Empty string clears the override back to NULL (agent default chain).
        assert!(update_performance_mode(&conn, "u1", Some("  ")).unwrap());
        assert_eq!(get(&conn, "u1").unwrap().unwrap().performance_mode, None);
        assert!(update_performance_mode(&conn, "u1", Some("standard")).unwrap());
        assert!(!update_performance_mode(&conn, "missing", Some("expert")).unwrap());
    }

    #[test]
    fn update_job_edits_fields_and_recomputes_next() {
        let conn = mem();
        insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "edit1",
                label: "old",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: Some("every_minute"),
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "old prompt",
                lead_agent_id: Some("agent-a"),
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();
        let before = get(&conn, "edit1").unwrap().unwrap().next_run_at_ms;

        assert!(update_job(
            &conn,
            "edit1",
            &UpdateCronJob {
                expert_id: None,
                skill_ids: None,
                attachments: None,
                label: Some("  new label  "),
                prompt_text: Some("new prompt"),
                lead_agent_id: Some("agent-b"),
                schedule: Some("0 30 9 * * *"),
            },
        )
        .unwrap());

        let rec = get(&conn, "edit1").unwrap().unwrap();
        assert_eq!(rec.label, "new label");
        assert_eq!(rec.prompt_text, "new prompt");
        assert_eq!(rec.lead_agent_id.as_deref(), Some("agent-b"));
        assert_eq!(rec.cron_expr, "0 30 9 * * *");
        assert_eq!(rec.schedule_kind, SCHEDULE_KIND_CRON);
        assert_eq!(rec.schedule_raw.as_deref(), Some("0 30 9 * * *"));
        assert!(rec.next_run_at_ms.is_some());
        assert_ne!(rec.next_run_at_ms, before);
        assert!(!update_job(
            &conn,
            "missing",
            &UpdateCronJob {
                expert_id: None,
                skill_ids: None,
                attachments: None,
                label: Some("x"),
                prompt_text: None,
                lead_agent_id: None,
                schedule: None,
            },
        )
        .unwrap());
    }

    #[test]
    fn update_job_rejects_invalid_schedule() {
        let conn = mem();
        insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "bad1",
                label: "bad",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();
        let err = update_job(
            &conn,
            "bad1",
            &UpdateCronJob {
                expert_id: None,
                skill_ids: None,
                attachments: None,
                label: None,
                prompt_text: None,
                lead_agent_id: None,
                schedule: Some("not a schedule"),
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("could not parse schedule"),
            "got {err}"
        );
        let rec = get(&conn, "bad1").unwrap().unwrap();
        assert_eq!(rec.cron_expr, "0 * * * * *");
    }

    #[test]
    fn update_job_rejects_rescheduling_completed_once() {
        let conn = mem();
        let fire = Utc::now().timestamp_millis() - 1000;
        insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "once-edit",
                label: "once",
                cron_expr: crate::tools::cron_job::schedule::ONCE_CRON_PLACEHOLDER,
                schedule_kind: SCHEDULE_KIND_ONCE,
                schedule_raw: Some("30m"),
                next_run_at_ms: Some(fire),
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();
        mark_ran(&conn, "once-edit", Local::now()).unwrap();

        let err = update_job(
            &conn,
            "once-edit",
            &UpdateCronJob {
                expert_id: None,
                skill_ids: None,
                attachments: None,
                label: None,
                prompt_text: None,
                lead_agent_id: None,
                schedule: Some("0 0 10 * * *"),
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("cannot be rescheduled"),
            "got {err}"
        );
        let rec = get(&conn, "once-edit").unwrap().unwrap();
        assert_eq!(rec.cron_expr, crate::tools::cron_job::schedule::ONCE_CRON_PLACEHOLDER);

        // Other content fields stay editable after completion.
        assert!(update_job(
            &conn,
            "once-edit",
            &UpdateCronJob {
                expert_id: None,
                skill_ids: None,
                attachments: None,
                label: Some("renamed"),
                prompt_text: Some("new prompt"),
                lead_agent_id: None,
                schedule: None,
            },
        )
        .unwrap());
        let rec = get(&conn, "once-edit").unwrap().unwrap();
        assert_eq!(rec.label, "renamed");
        assert_eq!(rec.prompt_text, "new prompt");
        assert_eq!(rec.schedule_kind, SCHEDULE_KIND_ONCE);
    }

    #[test]
    fn insert_and_update_origin_conversation_id() {
        let conn = mem();
        insert(
            &conn,
            &NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: "origin1",
                label: "origin",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: Some("  conv-origin  "),
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: Some("origin,feishu"),
                owner_user_id: Some("admin"),
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();

        let rec = get(&conn, "origin1").unwrap().unwrap();
        assert_eq!(rec.origin_conversation_id.as_deref(), Some("conv-origin"));
        let all = list_all(&conn).unwrap();
        assert_eq!(
            all.iter()
                .find(|r| r.id == "origin1")
                .unwrap()
                .origin_conversation_id
                .as_deref(),
            Some("conv-origin")
        );
        let due = list_due(&conn, i64::MAX).unwrap();
        assert_eq!(
            due.iter()
                .find(|r| r.id == "origin1")
                .unwrap()
                .origin_conversation_id
                .as_deref(),
            Some("conv-origin")
        );
        let view = CronJobView::from_record(&rec);
        assert_eq!(view.origin_conversation_id.as_deref(), Some("conv-origin"));
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["originConversationId"].as_str(), Some("conv-origin"));

        assert!(update_origin_conversation_id(&conn, "origin1", Some("conv-2")).unwrap());
        assert_eq!(
            get(&conn, "origin1")
                .unwrap()
                .unwrap()
                .origin_conversation_id
                .as_deref(),
            Some("conv-2")
        );
        assert!(update_origin_conversation_id(&conn, "origin1", Some("   ")).unwrap());
        assert_eq!(
            get(&conn, "origin1").unwrap().unwrap().origin_conversation_id,
            None
        );
        assert!(!update_origin_conversation_id(&conn, "missing", Some("x")).unwrap());
    }

    #[test]
    fn deliver_origin_token_helpers() {
        assert!(deliver_has_origin(Some("origin")));
        assert!(deliver_has_origin(Some("feishu, ORIGIN")));
        assert!(!deliver_has_origin(Some("feishu,dingtalk")));
        assert!(!deliver_has_origin(None));

        assert_eq!(
            sync_origin_deliver_token(Some("feishu"), Some("conv-1")).as_deref(),
            Some("origin,feishu")
        );
        assert_eq!(
            sync_origin_deliver_token(Some("origin,feishu"), None).as_deref(),
            Some("feishu")
        );
        assert_eq!(sync_origin_deliver_token(Some("origin"), None), None);
        assert_eq!(sync_origin_deliver_token(None, Some("conv-1")).as_deref(), Some("origin"));
        assert_eq!(sync_origin_deliver_token(None, None), None);
    }

    fn sample_attachment(id: &str, rel: &str) -> MediaAttachment {
        MediaAttachment {
            id: id.to_string(),
            kind: "file".to_string(),
            mime_type: "application/pdf".to_string(),
            file_name: "report.pdf".to_string(),
            size_bytes: 42,
            storage_rel_path: Some(rel.to_string()),
            content_base64: Some("QUJD".to_string()),
            derived_text: None,
            local_abs_path: Some("/host/tmp/report.pdf".to_string()),
            remote_url: Some("https://oss.example/report.pdf".to_string()),
            oss_object_key: Some("obj/report.pdf".to_string()),
        }
    }

    #[test]
    fn normalize_and_parse_helpers_tolerate_bad_input() {
        let ids = vec![
            " b ".to_string(),
            "a".to_string(),
            "".to_string(),
            "   ".to_string(),
            "a".to_string(),
            "b".to_string(),
        ];
        assert_eq!(normalize_skill_ids(&ids), vec!["b".to_string(), "a".to_string()]);
        assert!(parse_skill_ids_json(None).is_empty());
        assert!(parse_skill_ids_json(Some("   ")).is_empty());
        assert!(parse_skill_ids_json(Some("not json")).is_empty());
        assert_eq!(
            parse_skill_ids_json(Some("[\"x\", \" x \", \"\", \"y\"]")),
            vec!["x".to_string(), "y".to_string()]
        );
        assert!(parse_attachments_json(None).is_empty());
        assert!(parse_attachments_json(Some("oops")).is_empty());
        let parsed = parse_attachments_json(Some(
            "[{\"id\":\"abc\",\"kind\":\"file\",\"mimeType\":\"text/plain\",\"fileName\":\"a.txt\",\
              \"storageRelPath\":\"data:attachments/abcd/abc_a.txt\",\"contentBase64\":\"QUJD\",\
              \"localAbsPath\":\"/host/a.txt\"}]",
        ));
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, "abc");
        assert!(parsed[0].content_base64.is_none());
        assert!(parsed[0].local_abs_path.is_none());
        assert_eq!(
            parsed[0].storage_rel_path.as_deref(),
            Some("data:attachments/abcd/abc_a.txt")
        );
        assert_eq!(attachment_conversation_id("job-1"), "cronjob-job-1");
    }

    #[test]
    fn insert_persists_turn_config_and_view_is_camel_case() {
        let conn = mem();
        let skills = vec![
            " s1 ".to_string(),
            "".to_string(),
            "s2".to_string(),
            "s1".to_string(),
        ];
        let attachments = vec![sample_attachment(
            "abcdef123456",
            "data:attachments/abcd/abcdef123456_report.pdf",
        )];
        assert!(insert(
            &conn,
            &NewCronJob {
                expert_id: Some("  workbuddy.demo  "),
                skill_ids: &skills,
                attachments: &attachments,
                id: "cfg1",
                label: "configured",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: Some("alice"),
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap());

        // Every read path must decode the new columns.
        let rec = get(&conn, "cfg1").unwrap().unwrap();
        for candidate in [
            rec.clone(),
            list_due(&conn, i64::MAX).unwrap().into_iter().next().unwrap(),
            list_all(&conn).unwrap().into_iter().next().unwrap(),
            find_by_session_id(&conn, "cron:cfg1")
                .unwrap()
                .unwrap(),
        ] {
            assert_eq!(candidate.expert_id.as_deref(), Some("workbuddy.demo"));
            assert_eq!(candidate.skill_ids, vec!["s1".to_string(), "s2".to_string()]);
            assert_eq!(candidate.attachments.len(), 1);
            let att = &candidate.attachments[0];
            assert_eq!(att.id, "abcdef123456");
            assert_eq!(
                att.storage_rel_path.as_deref(),
                Some("data:attachments/abcd/abcdef123456_report.pdf")
            );
            assert!(att.content_base64.is_none(), "base64 must never be persisted");
            assert!(att.local_abs_path.is_none(), "host path is derived at runtime");
            assert_eq!(att.remote_url.as_deref(), Some("https://oss.example/report.pdf"));
            assert_eq!(att.oss_object_key.as_deref(), Some("obj/report.pdf"));
            assert_eq!(att.size_bytes, 42);
        }

        // Raw row: no base64 payload anywhere in the JSON column.
        let raw: Option<String> = conn
            .query_row(
                "SELECT attachments FROM cron_jobs WHERE id = 'cfg1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let raw = raw.expect("attachments column written");
        assert!(!raw.contains("contentBase64"), "raw={raw}");
        assert!(!raw.contains("QUJD"), "raw={raw}");

        let view = CronJobView::from_record(&rec);
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["expertId"].as_str(), Some("workbuddy.demo"));
        assert_eq!(json["skillIds"], serde_json::json!(["s1", "s2"]));
        assert_eq!(json["attachments"][0]["id"].as_str(), Some("abcdef123456"));
        assert_eq!(
            json["attachments"][0]["storageRelPath"].as_str(),
            Some("data:attachments/abcd/abcdef123456_report.pdf")
        );
        assert!(json["attachments"][0].get("contentBase64").is_none());
    }

    #[test]
    fn update_job_sets_and_clears_turn_config() {
        let conn = mem();
        insert(
            &conn,
            &NewCronJob {
                expert_id: Some("expert-a"),
                skill_ids: &["s1".to_string()],
                attachments: &[sample_attachment(
                    "aaaaaaaaaaaa",
                    "data:attachments/aaaa/aaaaaaaaaaaa_report.pdf",
                )],
                id: "turn1",
                label: "turn",
                cron_expr: "0 * * * * *",
                schedule_kind: SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: None,
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            },
        )
        .unwrap();

        // None on every field → nothing changes (label still required to be Some
        // here so the call mirrors an edit that only touches the label).
        assert!(update_job(
            &conn,
            "turn1",
            &UpdateCronJob {
                expert_id: None,
                skill_ids: None,
                attachments: None,
                label: Some("renamed"),
                prompt_text: None,
                lead_agent_id: None,
                schedule: None,
            },
        )
        .unwrap());
        let rec = get(&conn, "turn1").unwrap().unwrap();
        assert_eq!(rec.label, "renamed");
        assert_eq!(rec.expert_id.as_deref(), Some("expert-a"));
        assert_eq!(rec.skill_ids, vec!["s1".to_string()]);
        assert_eq!(rec.attachments.len(), 1);

        // Some values replace (skills normalized, attachment base64 stripped).
        let new_skills = vec![" s2 ".to_string(), "s2".to_string(), "s3".to_string()];
        let new_attachments = vec![sample_attachment(
            "bbbbbbbbbbbb",
            "data:attachments/bbbb/bbbbbbbbbbbb_report.pdf",
        )];
        assert!(update_job(
            &conn,
            "turn1",
            &UpdateCronJob {
                expert_id: Some("expert-b"),
                skill_ids: Some(&new_skills),
                attachments: Some(&new_attachments),
                label: None,
                prompt_text: None,
                lead_agent_id: None,
                schedule: None,
            },
        )
        .unwrap());
        let rec = get(&conn, "turn1").unwrap().unwrap();
        assert_eq!(rec.expert_id.as_deref(), Some("expert-b"));
        assert_eq!(rec.skill_ids, vec!["s2".to_string(), "s3".to_string()]);
        assert_eq!(rec.attachments.len(), 1);
        assert_eq!(rec.attachments[0].id, "bbbbbbbbbbbb");
        assert!(rec.attachments[0].content_base64.is_none());

        // Some("") / Some(&[]) clear each field back to NULL / empty.
        assert!(update_job(
            &conn,
            "turn1",
            &UpdateCronJob {
                expert_id: Some("   "),
                skill_ids: Some(&[]),
                attachments: Some(&[]),
                label: None,
                prompt_text: None,
                lead_agent_id: None,
                schedule: None,
            },
        )
        .unwrap());
        let rec = get(&conn, "turn1").unwrap().unwrap();
        assert_eq!(rec.expert_id, None);
        assert!(rec.skill_ids.is_empty());
        assert!(rec.attachments.is_empty());
        let raw_skills: Option<String> = conn
            .query_row(
                "SELECT skill_ids FROM cron_jobs WHERE id = 'turn1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw_skills, None, "cleared skills stored as NULL");
    }

    #[test]
    fn migration_adds_turn_config_columns_to_legacy_schema() {
        let conn = legacy_schema_conn();
        for col in ["expert_id", "skill_ids", "attachments"] {
            assert!(
                !table_has_column(&conn, "cron_jobs", col).unwrap(),
                "fixture must not have {col} yet"
            );
        }
        ensure_schema(&conn).unwrap();
        for col in ["expert_id", "skill_ids", "attachments"] {
            assert!(table_has_column(&conn, "cron_jobs", col).unwrap());
        }
        let legacy = get(&conn, "legacy").unwrap().unwrap();
        assert_eq!(legacy.expert_id, None);
        assert!(legacy.skill_ids.is_empty());
        assert!(legacy.attachments.is_empty());
        // Idempotent on later startups.
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        let legacy = get(&conn, "legacy").unwrap().unwrap();
        assert_eq!(legacy.expert_id, None);
        assert!(legacy.skill_ids.is_empty());
        assert!(legacy.attachments.is_empty());
        // Legacy rows can gain the new config afterwards.
        let skills = vec!["s1".to_string()];
        assert!(update_job(
            &conn,
            "legacy",
            &UpdateCronJob {
                expert_id: Some("expert-x"),
                skill_ids: Some(&skills),
                attachments: Some(&[]),
                label: None,
                prompt_text: None,
                lead_agent_id: None,
                schedule: None,
            },
        )
        .unwrap());
        let legacy = get(&conn, "legacy").unwrap().unwrap();
        assert_eq!(legacy.expert_id.as_deref(), Some("expert-x"));
        assert_eq!(legacy.skill_ids, vec!["s1".to_string()]);
    }

    // ---- overlap policy (skip / coalesce) ----

    fn insert_overlap(conn: &Connection, id: &str, kind: &str, policy: Option<&str>) {
        let once = kind == SCHEDULE_KIND_ONCE;
        assert!(insert(
            conn,
            &NewCronJob {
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
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: Some("admin"),
                performance_mode: None,
                overlap_policy: policy,
            }
        )
        .unwrap());
    }

    #[test]
    fn insert_defaults_overlap_policy_to_skip_and_once_to_coalesce() {
        let conn = mem();
        insert_overlap(&conn, "j-default", SCHEDULE_KIND_CRON, None);
        insert_overlap(&conn, "j-skip", SCHEDULE_KIND_CRON, Some("skip"));
        insert_overlap(&conn, "j-coal", SCHEDULE_KIND_CRON, Some(" COALESCE "));
        insert_overlap(&conn, "j-once", SCHEDULE_KIND_ONCE, Some("skip"));
        assert_eq!(
            get(&conn, "j-default").unwrap().unwrap().overlap_policy,
            "skip"
        );
        assert_eq!(get(&conn, "j-skip").unwrap().unwrap().overlap_policy, "skip");
        assert_eq!(
            get(&conn, "j-coal").unwrap().unwrap().overlap_policy,
            "coalesce"
        );
        let once = get(&conn, "j-once").unwrap().unwrap();
        assert_eq!(
            once.overlap_policy, "coalesce",
            "one-shot jobs are stored as coalesce"
        );
        assert_eq!(effective_overlap_policy(&once), OVERLAP_POLICY_COALESCE);
        // The view carries the effective policy as camelCase.
        let once_view = serde_json::to_value(CronJobView::from_record(&once)).unwrap();
        assert_eq!(once_view["overlapPolicy"], "coalesce");
        let cron_view = serde_json::to_value(CronJobView::from_record(
            &get(&conn, "j-default").unwrap().unwrap(),
        ))
        .unwrap();
        assert_eq!(cron_view["overlapPolicy"], "skip");
    }

    #[test]
    fn update_overlap_policy_sets_resets_and_forces_once() {
        let conn = mem();
        insert_overlap(&conn, "j-cron", SCHEDULE_KIND_CRON, None);
        assert!(update_overlap_policy(&conn, "j-cron", Some("coalesce")).unwrap());
        assert_eq!(
            get(&conn, "j-cron").unwrap().unwrap().overlap_policy,
            "coalesce"
        );
        assert!(update_overlap_policy(&conn, "j-cron", None).unwrap());
        assert_eq!(get(&conn, "j-cron").unwrap().unwrap().overlap_policy, "skip");
        assert!(update_overlap_policy(&conn, "j-cron", Some(" bogus ")).unwrap());
        assert_eq!(get(&conn, "j-cron").unwrap().unwrap().overlap_policy, "skip");
        insert_overlap(&conn, "j-once", SCHEDULE_KIND_ONCE, None);
        assert!(update_overlap_policy(&conn, "j-once", Some("skip")).unwrap());
        assert_eq!(
            get(&conn, "j-once").unwrap().unwrap().overlap_policy,
            "coalesce"
        );
        assert!(!update_overlap_policy(&conn, "missing", Some("skip")).unwrap());
    }

    #[test]
    fn parse_overlap_policy_rejects_unknown_values() {
        assert_eq!(parse_overlap_policy(None).unwrap(), None);
        assert_eq!(parse_overlap_policy(Some("  ")).unwrap(), None);
        assert_eq!(parse_overlap_policy(Some("skip")).unwrap(), Some("skip"));
        assert_eq!(
            parse_overlap_policy(Some("Coalesce")).unwrap(),
            Some("coalesce")
        );
        let err = parse_overlap_policy(Some("drop")).unwrap_err().to_string();
        assert!(err.contains("invalid overlapPolicy"), "got {err}");
        assert!(err.contains("skip, coalesce"), "got {err}");
    }

    #[test]
    fn migration_adds_overlap_policy_column_and_legacy_rows_read_skip() {
        let conn = legacy_schema_conn();
        assert!(
            !table_has_column(&conn, "cron_jobs", "overlap_policy").unwrap(),
            "fixture must not have the column yet"
        );
        ensure_schema(&conn).unwrap();
        assert!(table_has_column(&conn, "cron_jobs", "overlap_policy").unwrap());
        let legacy = get(&conn, "legacy").unwrap().unwrap();
        assert_eq!(legacy.overlap_policy, "skip");
        assert_eq!(effective_overlap_policy(&legacy), OVERLAP_POLICY_SKIP);
        // Idempotent on later startups.
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        assert_eq!(get(&conn, "legacy").unwrap().unwrap().overlap_policy, "skip");
        // Legacy rows can gain the policy afterwards.
        assert!(update_overlap_policy(&conn, "legacy", Some("coalesce")).unwrap());
        assert_eq!(
            get(&conn, "legacy").unwrap().unwrap().overlap_policy,
            "coalesce"
        );
    }
}
