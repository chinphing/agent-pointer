//! `cron_job` tool — manage scheduled agent runs from chat (general agent only).

pub mod schedule;

use crate::conversation_store::cron_jobs::{self, CronJobView, NewCronJob};
use crate::conversation_store::ConversationStore;
use crate::tools::{ToolEntry, ToolHandler, ToolRegistry};
use anyhow::{anyhow, Result};
use chrono::{DateTime, Local, TimeZone};
use parking_lot::RwLock;
use serde_json::{json, Value};
use std::sync::Arc;

const CRON_JOB_MD: &str = include_str!("prompts/cron_job.md");
const CRON_JOB_DOC_SOURCE: &str = "tools/cron_job/prompts/cron_job.md";

/// Optional deliver-spec validator installed by the IM outbound bridge
/// (reads live channel bindings). When unset, create skips binding checks.
/// The first two arguments are the caller's conversation id and Pointer user
/// id so the validator can resolve the channel owner without a global lookup.
type DeliverValidator =
    Arc<dyn Fn(&str, &str, Option<&str>) -> Result<(), String> + Send + Sync>;

static DELIVER_VALIDATOR: RwLock<Option<DeliverValidator>> = RwLock::new(None);

/// Install (or clear) the deliver validator used by `cron_job` create.
pub fn set_deliver_validator(validator: Option<DeliverValidator>) {
    let installed = validator.is_some();
    *DELIVER_VALIDATOR.write() = validator;
    if installed {
        log::info!("cron_job: deliver validator installed");
    } else {
        log::info!("cron_job: deliver validator cleared");
    }
}

fn validate_deliver_arg(
    conversation_id: &str,
    user_id: &str,
    deliver: Option<&str>,
) -> Result<()> {
    let guard = DELIVER_VALIDATOR.read();
    let Some(v) = guard.as_ref() else {
        return Ok(());
    };
    v(conversation_id, user_id, deliver).map_err(|e| anyhow!(e))
}

pub fn register(reg: &ToolRegistry, store: Arc<ConversationStore>) {
    let doc = CRON_JOB_MD.trim();
    let st = store.clone();
    let handler: ToolHandler = Arc::new(move |ctx, args: Value| -> Result<String> {
        dispatch(&st, ctx.conversation_id(), ctx.user_id(), &args)
    });

    reg.register(
        ToolEntry::new("cron_job", CRON_JOB_DOC_SOURCE, "low", false, doc, handler)
            .with_schema(json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "list", "enable", "disable", "delete"],
                        "description": "Operation. Default create when prompt_text and schedule are provided."
                    },
                    "prompt_text": {
                        "type": "string",
                        "description": "Agent instruction for each scheduled run (create)."
                    },
                    "schedule": {
                        "type": "string",
                        "description": "When to run: one-shot (30m, 2h, 1d, or ISO 2026-07-22T09:00:00), friendly recurring (daily@9:30, every_5_minutes), or raw 6-field cron (0 30 9 * * *)."
                    },
                    "job_id": {
                        "type": "string",
                        "description": "Cron job id for enable, disable, or delete."
                    },
                    "label": {
                        "type": "string",
                        "description": "Optional short name; defaults to the first line of prompt_text."
                    },
                    "deliver": {
                        "type": "string",
                        "description": "Optional delivery after each run. `origin` continues in the conversation where the job was created (preserving its context); IM channel names (feishu, dingtalk, wecom, weixin, comma-separated, or all) push a notification to bound channels. Combine them with commas, e.g. `origin,feishu`. Omit / empty = no push."
                    },
                    "performance_mode": {
                        "type": "string",
                        "enum": ["fast", "standard", "expert"],
                        "description": "Optional model tier for this job's runs (create): fast = cheapest/fastest, standard = default balance, expert = strongest reasoning. Omit to follow the agent's default tier. Applies to every firing of the job."
                    },
                    "expert_id": {
                        "type": "string",
                        "description": "Optional expert plugin id for this job's runs (create). Omit to inherit the origin conversation's currently summoned expert; pass an empty string to run without an expert; pass an id to override. Applies only to the job's own turns; it does not change the conversation's own expert summon."
                    },
                    "skill_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional skill ids summoned on every firing of this job (create). Omit / empty = no extra skills."
                    },
                    "overlap_policy": {
                        "type": "string",
                        "enum": ["skip", "coalesce"],
                        "description": "What to do when the previous run is still active at the next firing (create): skip = drop this firing (default), coalesce = run once after the current run finishes. One-shot schedules always coalesce."
                    }
                }
            }))
            .with_subagent_inheritance(false),
    );
}

pub fn plan_includes_cron_job(allowed_tool_names: &[String]) -> bool {
    allowed_tool_names.iter().any(|n| n == "cron_job")
}

fn dispatch(
    store: &ConversationStore,
    conversation_id: &str,
    user_id: &str,
    args: &Value,
) -> Result<String> {
    let action = infer_action(args);
    match action.as_str() {
        "create" => create_job(store, conversation_id, user_id, args),
        "list" => list_jobs(store),
        "enable" => set_enabled(store, args, true),
        "disable" => set_enabled(store, args, false),
        "delete" => delete_job(store, args),
        other => Err(anyhow!(
            "Unknown action '{other}'. Use create, list, enable, disable, or delete."
        )),
    }
}

fn infer_action(args: &Value) -> String {
    if let Some(a) = args.get("action").and_then(|v| v.as_str()) {
        let t = a.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    let has_create = args
        .get("prompt_text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
        && args
            .get("schedule")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
    if has_create {
        "create".into()
    } else {
        "list".into()
    }
}

fn create_job(
    store: &ConversationStore,
    conversation_id: &str,
    user_id: &str,
    args: &Value,
) -> Result<String> {
    let prompt = args
        .get("prompt_text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("prompt_text is required for create"))?;
    let schedule_raw = args
        .get("schedule")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("schedule is required for create"))?;

    let parsed = schedule::parse_schedule(schedule_raw)?;
    let (cron_expr, schedule_kind, next_override) = match &parsed {
        schedule::ParsedSchedule::Recurring { cron_expr } => {
            if cron_jobs::next_run_ms_now(cron_expr).is_none() {
                return Err(anyhow!("invalid cron expression after parse: {cron_expr}"));
            }
            (cron_expr.clone(), cron_jobs::SCHEDULE_KIND_CRON, None)
        }
        schedule::ParsedSchedule::Once { fire_at_ms } => (
            schedule::ONCE_CRON_PLACEHOLDER.to_string(),
            cron_jobs::SCHEDULE_KIND_ONCE,
            Some(*fire_at_ms),
        ),
    };

    let conv_id = conversation_id.trim();

    let label = args
        .get("label")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| auto_label(prompt));

    // Owner = the user whose session created the job. 身份来自显式来源
    // （`ToolContext` → 同步紧作用域 → 回合快照），不直接读 thread-local。
    // 拿不到身份就报错：定时任务会以 owner 身份运行，落成 NULL 等于变成
    // 进程级任务，之后谁都可能读到别人的结果。
    let owner_user_id = crate::session_user_env::current_identity()
        .ok_or_else(|| anyhow!("cron 工具缺少会话身份（session_user_id），拒绝创建无主任务"))?;

    let deliver = args
        .get("deliver")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    validate_deliver_arg(conversation_id, user_id, deliver.as_deref())?;
    let deliver = deliver.map(|d| normalize_deliver_local(&d));

    let raw_origin = resolve_origin_conversation(store, conversation_id)?;
    if cron_jobs::deliver_has_origin(deliver.as_deref()) && raw_origin.is_none() {
        return Err(anyhow!(
            "deliver includes 'origin' but no origin conversation is available (create this job from a chat conversation)"
        ));
    }
    let origin_conversation_id = match raw_origin {
        Some(id) => Some(
            store
                .cron_jobs_validate_origin_conversation(&id, Some(owner_user_id.as_str()))?,
        ),
        None => None,
    };
    let deliver = cron_jobs::sync_origin_deliver_token(
        deliver.as_deref(),
        origin_conversation_id.as_deref(),
    );
    // Creation-time snapshot: inherit the origin conversation's executing
    // agent (falls back to the default lead when there is no origin).
    let lead_agent_id = resolve_agent_defaults(
        store,
        origin_conversation_id.as_deref().unwrap_or(""),
    );

    // Per-job model tier. Reject unknown values instead of silently
    // downgrading; store the canonical form so the scheduler and the
    // management API read back the same string.
    let performance_mode = match args
        .get("performance_mode")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            crate::mode_llm::parse_performance_mode(raw).ok_or_else(|| {
                anyhow!(
                    "invalid performance_mode '{raw}': expected one of {}",
                    crate::mode_llm::PERFORMANCE_MODES.join(", ")
                )
            })?,
        ),
        None => None,
    };

    // Overlap policy when the previous run is still active at the next firing.
    // Omitted = `skip`; unknown values are rejected instead of silently
    // falling back (same contract as performance_mode).
    let overlap_policy = cron_jobs::parse_overlap_policy(
        args.get("overlap_policy").and_then(|v| v.as_str()),
    )?;

    // Task-level expert / skill summons. They ride on each firing as a one-turn
    // override (never touch the conversation's own `session_summons`).
    // Omitted expert_id snapshots the origin conversation's summoned expert;
    // an explicit empty string clears it, a non-empty id overrides it.
    let expert_id = resolve_expert_id(store, origin_conversation_id.as_deref(), args);
    let skill_ids = cron_jobs::normalize_skill_ids(
        &args
            .get("skill_ids")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default(),
    );

    let job_id = gen_job_id();
    let job_id_ref = job_id.as_str();
    let label_ref = label.as_str();
    let lead_ref = lead_agent_id.as_str();
    let deliver_ref = deliver.as_deref();
    let origin_ref = origin_conversation_id.as_deref();

    let new = NewCronJob {
        expert_id: expert_id.as_deref(),
        skill_ids: &skill_ids,
        attachments: &[],
        id: job_id_ref,
        label: label_ref,
        cron_expr: &cron_expr,
        schedule_kind,
        schedule_raw: Some(schedule_raw),
        next_run_at_ms: next_override,
        conversation_id: "",
        origin_conversation_id: origin_ref,
        prompt_text: prompt,
        lead_agent_id: Some(lead_ref),
        enabled: true,
        deliver: deliver_ref,
        owner_user_id: Some(owner_user_id.as_str()),
        performance_mode,
        overlap_policy,
    };

    let inserted = store.cron_jobs_insert(&new)?;
    if !inserted {
        return Err(anyhow!("failed to insert cron job (duplicate id)"));
    }

    let rec = store
        .cron_jobs_get(job_id_ref)?
        .ok_or_else(|| anyhow!("cron job vanished after insert"))?;
    let view = CronJobView::from_record(&rec);
    let schedule_desc = schedule::describe_job(
        &rec.schedule_kind,
        &rec.cron_expr,
        rec.schedule_raw.as_deref(),
        rec.next_run_at_ms,
    );
    let next_run = format_next_run(rec.next_run_at_ms);

    log::info!(
        "cron_job tool: created id={} label={} kind={} expr={} from conversation={}",
        job_id,
        label,
        schedule_kind,
        cron_expr,
        if conv_id.is_empty() {
            "(none)"
        } else {
            conv_id
        }
    );

    Ok(json!({
        "ok": true,
        "action": "create",
        "job": view,
        "scheduleDescription": schedule_desc,
        "nextRunAt": next_run,
        "hint": "The user can manage jobs in Settings → Automation, or ask you to list / enable / disable / delete them. One-shot jobs soft-complete after firing (kept disabled for history)."
    })
    .to_string())
}

fn list_jobs(store: &ConversationStore) -> Result<String> {
    let rows = store.cron_jobs_list_all()?;
    let jobs: Vec<Value> = rows
        .iter()
        .map(|r| {
            let view = CronJobView::from_record(r);
            json!({
                "job": view,
                "scheduleDescription": schedule::describe_job(
                    &r.schedule_kind,
                    &r.cron_expr,
                    r.schedule_raw.as_deref(),
                    r.next_run_at_ms,
                ),
                "nextRunAt": format_next_run(r.next_run_at_ms),
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "action": "list",
        "count": jobs.len(),
        "jobs": jobs,
    })
    .to_string())
}

fn set_enabled(store: &ConversationStore, args: &Value, enabled: bool) -> Result<String> {
    let job_id = require_job_id(args)?;
    let ok = store.cron_jobs_set_enabled(&job_id, enabled)?;
    if !ok {
        return Err(anyhow!("cron job not found: {job_id}"));
    }
    let rec = store
        .cron_jobs_get(&job_id)?
        .ok_or_else(|| anyhow!("cron job not found after update: {job_id}"))?;
    let view = CronJobView::from_record(&rec);
    log::info!("cron_job tool: id={} enabled={enabled}", job_id);
    Ok(json!({
        "ok": true,
        "action": if enabled { "enable" } else { "disable" },
        "job": view,
        "scheduleDescription": schedule::describe_job(
            &rec.schedule_kind,
            &rec.cron_expr,
            rec.schedule_raw.as_deref(),
            rec.next_run_at_ms,
        ),
        "nextRunAt": format_next_run(rec.next_run_at_ms),
    })
    .to_string())
}

fn delete_job(store: &ConversationStore, args: &Value) -> Result<String> {
    let job_id = require_job_id(args)?;
    let ok = store.cron_jobs_delete(&job_id)?;
    if !ok {
        return Err(anyhow!("cron job not found: {job_id}"));
    }
    log::info!("cron_job tool: deleted id={job_id}");
    Ok(json!({
        "ok": true,
        "action": "delete",
        "jobId": job_id,
    })
    .to_string())
}

fn require_job_id(args: &Value) -> Result<String> {
    args.get("job_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("job_id is required for this action"))
}

/// Resolve the conversation that should own this job's origin binding.
///
/// A job created from a normal chat points at that chat. A job created from
/// inside a cron run must not point at the transient `cron:{job}:{date}`
/// session — inherit the parent job's origin conversation instead (if any).
fn resolve_origin_conversation(
    store: &ConversationStore,
    conversation_id: &str,
) -> Result<Option<String>> {
    let id = conversation_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    if id.starts_with("cron:") {
        let parent = store.cron_jobs_find_by_session_id(id)?;
        return Ok(parent
            .and_then(|rec| rec.origin_conversation_id)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()));
    }
    Ok(Some(id.to_string()))
}

/// Snapshot the origin conversation's summoned expert for a new job.
///
/// - key omitted / null: inherit the conversation's current expert;
/// - explicit `""`: clear (run without an expert);
/// - non-empty string: override.
fn resolve_expert_id(
    store: &ConversationStore,
    origin_conversation_id: Option<&str>,
    args: &Value,
) -> Option<String> {
    if let Some(raw) = args.get("expert_id").and_then(|v| v.as_str()) {
        let trimmed = raw.trim();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    let conv_id = origin_conversation_id?.trim();
    if conv_id.is_empty() {
        return None;
    }
    match store.session_summons_expert_id(conv_id) {
        Ok(id) => id,
        Err(err) => {
            log::warn!(
                "cron_job tool: load conversation expert failed conversation_id={conv_id}: {err:#}"
            );
            None
        }
    }
}

fn resolve_agent_defaults(store: &ConversationStore, conv_id: &str) -> String {
    const DEFAULT_LEAD: &str = crate::agents::DEFAULT_LEAD_AGENT_ID;
    if conv_id.is_empty() {
        return DEFAULT_LEAD.into();
    }
    match store.load_meta(conv_id) {
        Ok(Some(meta)) => {
            if meta.lead_agent_id.trim().is_empty() {
                DEFAULT_LEAD.to_string()
            } else {
                meta.lead_agent_id
            }
        }
        Ok(None) | Err(_) => DEFAULT_LEAD.into(),
    }
}

fn auto_label(prompt: &str) -> String {
    let line = prompt.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        return "定时任务".into();
    }
    const MAX: usize = 48;
    if line.chars().count() <= MAX {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(MAX).collect::<String>())
    }
}

/// Lowercase bare channel names / `all`; keep explicit `channel:id` recipient casing.
fn normalize_deliver_local(deliver: &str) -> String {
    deliver
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|token| {
            if token.eq_ignore_ascii_case("all") {
                return "all".to_string();
            }
            if let Some((ch, rest)) = token.split_once(':') {
                format!("{}:{}", ch.trim().to_ascii_lowercase(), rest.trim())
            } else {
                token.to_ascii_lowercase()
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn gen_job_id() -> String {
    let short = uuid::Uuid::new_v4().simple().to_string();
    format!("cron-{}", &short[..12])
}

fn format_next_run(ms: Option<i64>) -> Value {
    match ms {
        Some(v) => {
            let local: DateTime<Local> = Local
                .timestamp_millis_opt(v)
                .single()
                .unwrap_or_else(Local::now);
            json!({
                "ms": v,
                "local": local.format("%Y-%m-%d %H:%M:%S %Z").to_string(),
            })
        }
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use tempfile::tempdir;

    /// 创建定时任务必须带会话身份（owner）：测试里显式绑定，等价于工具分发点的
    /// 同步紧作用域。
    fn bind_owner() -> crate::session_user_env::SessionUserIdGuard {
        crate::session_user_env::SessionUserIdGuard::enter("test-owner".to_string())
    }

    #[test]
    fn create_via_tool() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Summarize inbox",
                "schedule": "daily@8:00"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        assert!(v.get("job").is_some());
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

    #[test]
    fn create_from_chat_binds_origin_conversation() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        seed_conversation(&store, "conv-origin", Some("test-owner"));

        let out = dispatch(
            &store,
            "conv-origin",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Daily digest",
                "schedule": "daily@8:00",
                "deliver": "origin"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let id = v["job"]["id"].as_str().unwrap().to_string();
        let rec = store.cron_jobs_get(&id).unwrap().unwrap();
        assert_eq!(rec.origin_conversation_id.as_deref(), Some("conv-origin"));
        assert_eq!(rec.deliver.as_deref(), Some("origin"));
        assert_eq!(
            v["job"]["originConversationId"].as_str(),
            Some("conv-origin")
        );

        // A job created from inside a cron run inherits the parent job's
        // origin instead of binding to the transient cron session.
        store
            .cron_jobs_set_current_session_id(&id, "cron:parent:20261220")
            .unwrap();
        let child = dispatch(
            &store,
            "cron:parent:20261220",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Follow-up",
                "schedule": "daily@9:00"
            }),
        )
        .unwrap();
        let child_v: Value = serde_json::from_str(&child).unwrap();
        let child_id = child_v["job"]["id"].as_str().unwrap();
        assert_eq!(
            store
                .cron_jobs_get(child_id)
                .unwrap()
                .unwrap()
                .origin_conversation_id
                .as_deref(),
            Some("conv-origin")
        );
    }

    #[test]
    fn create_from_chat_snapshots_expert_and_lead() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        seed_conversation(&store, "conv-expert", Some("test-owner"));
        store.patch_session_agent("conv-expert", "coder").unwrap();
        store
            .patch_session_summons_expert_id("conv-expert", Some("com.example.analyst"))
            .unwrap();

        // Omitted expert_id -> snapshot the conversation's expert and lead.
        let out = dispatch(
            &store,
            "conv-expert",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Inherited job",
                "schedule": "daily@8:00"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let id = v["job"]["id"].as_str().unwrap().to_string();
        let rec = store.cron_jobs_get(&id).unwrap().unwrap();
        assert_eq!(rec.expert_id.as_deref(), Some("com.example.analyst"));
        assert_eq!(rec.lead_agent_id.as_deref(), Some("coder"));
        assert_eq!(
            v["job"]["expertId"].as_str(),
            Some("com.example.analyst")
        );

        // Explicit empty string clears the inherited expert.
        let out = dispatch(
            &store,
            "conv-expert",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Cleared job",
                "schedule": "daily@8:00",
                "expert_id": ""
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let cleared_id = v["job"]["id"].as_str().unwrap().to_string();
        let cleared = store.cron_jobs_get(&cleared_id).unwrap().unwrap();
        assert!(cleared.expert_id.is_none());
        assert_eq!(cleared.lead_agent_id.as_deref(), Some("coder"));

        // Explicit non-empty id overrides the inherited expert.
        let out = dispatch(
            &store,
            "conv-expert",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Overridden job",
                "schedule": "daily@8:00",
                "expert_id": "  com.example.other  "
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let overridden_id = v["job"]["id"].as_str().unwrap().to_string();
        let overridden = store.cron_jobs_get(&overridden_id).unwrap().unwrap();
        assert_eq!(
            overridden.expert_id.as_deref(),
            Some("com.example.other")
        );
    }

    #[test]
    fn create_rejects_origin_owned_by_another_user_or_missing() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        seed_conversation(&store, "conv-other", Some("someone-else"));

        let err = dispatch(
            &store,
            "conv-other",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Nope",
                "schedule": "daily@8:00"
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("belongs to another user"), "got {err}");

        let err = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Nope",
                "schedule": "daily@8:00",
                "deliver": "origin"
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("no origin conversation"), "got {err}");
        assert!(store.cron_jobs_list_all().unwrap().is_empty());
    }

    #[test]
    fn create_once_via_tool_then_soft_complete() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Remind me to stretch",
                "schedule": "30m"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v.get("ok").and_then(|x| x.as_bool()), Some(true));
        let job = v.get("job").unwrap();
        assert_eq!(
            job.get("scheduleKind").and_then(|x| x.as_str()),
            Some("once")
        );
        let id = job.get("id").and_then(|x| x.as_str()).unwrap().to_string();
        store.cron_jobs_mark_ran(&id, chrono::Local::now()).unwrap();
        let rec = store.cron_jobs_get(&id).unwrap().unwrap();
        assert!(!rec.enabled);
        assert!(rec.next_run_at_ms.is_none());
        let enable_err = store.cron_jobs_set_enabled(&id, true).unwrap_err();
        assert!(enable_err.to_string().contains("cannot be re-enabled"));
    }

    #[test]
    fn create_with_performance_mode_persists_and_lists_it() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Deep dive",
                "schedule": "daily@8:00",
                "performance_mode": "expert"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["job"]["performanceMode"].as_str(),
            Some("expert"),
            "create response must echo the tier"
        );
        let id = v["job"]["id"].as_str().unwrap().to_string();
        let rec = store.cron_jobs_get(&id).unwrap().unwrap();
        assert_eq!(rec.performance_mode.as_deref(), Some("expert"));

        // list output carries the same field (via CronJobView).
        let listed: Value = serde_json::from_str(
            &dispatch(&store, "", "test-owner", &json!({"action": "list"})).unwrap(),
        )
        .unwrap();
        let row = listed["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["job"]["id"].as_str() == Some(id.as_str()))
            .expect("job must be listed");
        assert_eq!(row["job"]["performanceMode"].as_str(), Some("expert"));

        // No tier → NULL (follow the agent default chain).
        let out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Plain job",
                "schedule": "daily@9:00"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let plain = v["job"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            store.cron_jobs_get(&plain).unwrap().unwrap().performance_mode,
            None
        );
    }

    #[test]
    fn create_rejects_invalid_performance_mode() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let err = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Nope",
                "schedule": "daily@8:00",
                "performance_mode": "turbo"
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("invalid performance_mode"), "got {err}");
        assert!(err.contains("fast, standard, expert"), "got {err}");
        assert!(
            store.cron_jobs_list_all().unwrap().is_empty(),
            "a rejected tier must not create a job"
        );
    }

    #[test]
    fn create_with_overlap_policy_persists_and_defaults_to_skip() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Long report",
                "schedule": "daily@8:00",
                "overlap_policy": "coalesce"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["job"]["overlapPolicy"].as_str(), Some("coalesce"));
        let id = v["job"]["id"].as_str().unwrap().to_string();
        assert_eq!(
            store
                .cron_jobs_get(&id)
                .unwrap()
                .unwrap()
                .overlap_policy
                .as_str(),
            "coalesce"
        );

        // Omitted → default `skip`.
        let out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Plain job",
                "schedule": "daily@9:00"
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["job"]["overlapPolicy"].as_str(), Some("skip"));
    }

    #[test]
    fn create_rejects_invalid_overlap_policy() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let err = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Nope",
                "schedule": "daily@8:00",
                "overlap_policy": "drop"
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("invalid overlapPolicy"), "got {err}");
        assert!(err.contains("skip, coalesce"), "got {err}");
        assert!(
            store.cron_jobs_list_all().unwrap().is_empty(),
            "a rejected overlap policy must not create a job"
        );
    }

    #[test]
    fn create_with_expert_and_skills_persists_and_lists_them() {
        let _data = crate::test_support::isolate_app_data_dir();
        let _owner = bind_owner();
        let dir = tempdir().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Review metrics",
                "schedule": "daily@9:00",
                "expert_id": "  com.example.analyst  ",
                "skill_ids": ["weekly-report", " weekly-report ", "", "charts"]
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        let id = v["job"]["id"].as_str().unwrap().to_string();
        let rec = store.cron_jobs_get(&id).unwrap().unwrap();
        assert_eq!(rec.expert_id.as_deref(), Some("com.example.analyst"));
        assert_eq!(
            rec.skill_ids,
            vec!["weekly-report".to_string(), "charts".to_string()]
        );
        // View serializes camelCase and carries the new fields.
        assert_eq!(
            v["job"]["expertId"].as_str(),
            Some("com.example.analyst")
        );
        assert_eq!(
            v["job"]["skillIds"],
            json!(["weekly-report", "charts"])
        );
        assert_eq!(v["job"]["attachments"], json!([]));

        // `list` exposes the same view fields.
        let listed = dispatch(&store, "", "test-owner", &json!({"action": "list"})).unwrap();
        let lv: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(
            lv["jobs"][0]["job"]["expertId"].as_str(),
            Some("com.example.analyst")
        );
        assert_eq!(
            lv["jobs"][0]["job"]["skillIds"],
            json!(["weekly-report", "charts"])
        );

        // Omitting both keeps the job plain (no expert, no skills).
        let plain_out = dispatch(
            &store,
            "",
            "test-owner",
            &json!({
                "action": "create",
                "prompt_text": "Plain job",
                "schedule": "daily@9:00"
            }),
        )
        .unwrap();
        let pv: Value = serde_json::from_str(&plain_out).unwrap();
        let plain_id = pv["job"]["id"].as_str().unwrap();
        let plain = store.cron_jobs_get(plain_id).unwrap().unwrap();
        assert!(plain.expert_id.is_none());
        assert!(plain.skill_ids.is_empty());
    }
}
