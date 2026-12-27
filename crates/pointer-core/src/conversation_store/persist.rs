//! Conversation/message persistence helpers.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use super::ListScope;
use crate::models::{
    ChatMessage, Conversation, ConversationMeta, ConversationOutlineItem, Project, ProjectCursor,
    ProjectPage, Role, ToolCall,
};

/// Scalar anchor probe row for turn paging: only real user-turn anchors.
/// The SQL already filters `role='user' AND is_system_generated=0`, so every
/// row returned here is a turn anchor — no content/payload deserialization.
/// Only `position` is needed for window math (ids resolved separately when
/// looking up around-targets).
pub(crate) struct AnchorProbeRow {
    pub position: i64,
}

/// Whether a message row must NOT count as a turn anchor.
///
/// Derived from [`crate::conversation_store::origin::classify_origin`]: a row a
/// human authored is an anchor; anything the host injected (cron prompt, idle
/// job push, webhook event, synthetic glue, sub-agent scoped row) is not.
/// Provenance that cannot be proven (`origin = NULL`) keeps the legacy
/// behaviour and stays an anchor, so old transcripts page exactly as before.
pub fn is_system_generated_user_message(msg: &ChatMessage) -> bool {
    match crate::conversation_store::origin::classify_origin(msg) {
        Some(origin) => !origin.is_human(),
        None => false,
    }
}

/// Content-only fast path for the one-time backfill: skips payload
/// deserialization when the synthetic marker is already visible in `content`.
fn content_marks_system_generated_user(content: &str) -> bool {
    crate::task_board::history_trim::is_injected_or_synthetic_user_content(content)
        || crate::message_context::is_synthetic_user_content(content)
}

/// `messages.origin` column: who authored this row, or `NULL` when it cannot be
/// proven. This column is the source of truth — `is_system_generated` is
/// derived from it, so provenance is decided once and never inferred twice.
pub fn origin_column_value(msg: &ChatMessage) -> Option<&'static str> {
    crate::conversation_store::origin::classify_origin(msg).map(|o| o.as_str())
}

const SYSTEM_GENERATED_BACKFILL_META: &str = "is_system_generated_backfilled_v2";
const CONTEXT_INCLUDED_BACKFILL_META: &str = "context_included_backfilled";
const THREAD_CONTEXT_IDENTITY_META: &str = "thread_context_identity_v1";
const IS_SCOPED_BACKFILL_META: &str = "is_scoped_backfilled_v26";
const AGENT_INSTANCE_ID_COL_BACKFILL_META: &str = "agent_instance_id_col_v25";
/// Indexed `messages.content` for a prior `session_search` tool row.
/// Full JSON stays in `payload` for the UI; FTS and recall skip this stub.
pub const SESSION_SEARCH_INDEX_STUB: &str = "[session_search]";
pub const SESSION_READ_INDEX_STUB: &str = "[session_read]";

const SESSION_SEARCH_MODES: &[&str] = &["discovery", "scroll", "read", "browse"];

/// Last segment of a registry / MCP-style tool name (`mcp.session_search` → `session_search`).
pub fn tool_name_base(name: &str) -> &str {
    name.trim()
        .rsplit(['.', '/', ':'])
        .next()
        .unwrap_or(name)
        .trim()
}

pub fn is_session_search_tool_name(name: Option<&str>) -> bool {
    is_session_recall_tool_name(name)
}

pub fn is_session_recall_tool_name(name: Option<&str>) -> bool {
    name.map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|raw| {
            let base = tool_name_base(raw);
            base == "session_search" || base == "session_read"
        })
}

/// `messages.tool_name` column: short name so SQL can use `!= 'session_search'`.
/// Payload `toolName` keeps the original string on [`ChatMessage`].
pub fn persist_tool_name(msg: &ChatMessage) -> Option<String> {
    msg.tool_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(tool_name_base)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `messages.agent_instance_id` column; empty omitted as NULL.
pub fn persist_agent_instance_id(msg: &ChatMessage) -> Option<String> {
    msg.agent_instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Tool body (raw or `[tool] ` prefixed) that is a `session_search` envelope.
/// Only inspects the leading object — nested dumps inside `results` do not count.
pub fn is_session_search_tool_body(content: &str) -> bool {
    let mut t = content.trim();
    if let Some(rest) = t.strip_prefix("[tool]") {
        t = rest.trim();
    }
    if !t.starts_with('{') {
        return false;
    }
    // Only the envelope head. `serde_json::Value` may emit keys alphabetically,
    // so `success` can sit after a huge `results` array — do not require it.
    let head: String = t.chars().take(240).collect();
    let has_mode = SESSION_SEARCH_MODES.iter().any(|mode| {
        head.contains(&format!("\"mode\":\"{mode}\""))
            || head.contains(&format!("\"mode\": \"{mode}\""))
    });
    if !has_mode {
        return false;
    }
    head.contains("\"results\"")
        || head.contains("\"query\"")
        || head.contains("\"conversation_id\"")
        || head.contains("\"messages\"")
}

/// Column value: scoped sub-agent process rows (has `anchorMessageId`).
pub fn is_scoped_column_value(msg: &ChatMessage) -> i64 {
    i64::from(crate::models::is_scoped_sub_message(msg))
}

/// Column value: whether the row enters its own thread's LLM call.
/// Scoped sub-agent rows are included when they are not really excluded.
/// Lead working-set loads also require `is_scoped = 0`.
pub fn context_included_column_value(msg: &ChatMessage) -> i64 {
    i64::from(crate::message_context::is_context_included(msg))
}

fn missing_lead_instance_column(err: &rusqlite::Error) -> bool {
    err.to_string().contains("no such column: lead_agent_instance_id")
}

/// Mint a lead thread id if the conversation row exists and the column is empty.
pub fn mint_lead_agent_instance_if_empty(
    conn: &Connection,
    conversation_id: &str,
) -> Result<String> {
    let stored: Option<String> = match conn
        .query_row(
            "SELECT lead_agent_instance_id FROM conversations WHERE id = ?1",
            params![conversation_id],
            |row| row.get(0),
        )
        .optional()
    {
        Ok(value) => value.flatten(),
        Err(err) if missing_lead_instance_column(&err) => {
            log::warn!(
                "conversation_store: conversations.lead_agent_instance_id missing, adding column conversation_id={conversation_id}"
            );
            conn.execute(
                "ALTER TABLE conversations ADD COLUMN lead_agent_instance_id TEXT",
                [],
            )?;
            None
        }
        Err(err) => return Err(err.into()),
    };
    if let Some(id) = stored.filter(|s| !s.trim().is_empty()) {
        return Ok(id);
    }
    let minted = uuid::Uuid::new_v4().to_string();
    let updated = conn.execute(
        "UPDATE conversations SET lead_agent_instance_id = ?2
         WHERE id = ?1 AND (lead_agent_instance_id IS NULL OR trim(lead_agent_instance_id) = '')",
        params![conversation_id, minted],
    )?;
    if updated == 0 {
        anyhow::bail!("conversation not found: {conversation_id}");
    }
    let id: Option<String> = conn.query_row(
        "SELECT lead_agent_instance_id FROM conversations WHERE id = ?1",
        params![conversation_id],
        |row| row.get(0),
    )?;
    let id = id.filter(|s| !s.trim().is_empty()).unwrap_or(minted);
    log::info!(
        "conversation_store: minted lead_agent_instance_id conversation_id={conversation_id} agent_instance_id={id}"
    );
    Ok(id)
}

/// Lead instance stays for the life of the conversation. Assistant identity is
/// `lead_agent_id` and does not rotate this id. Compression does not rotate it either.
pub fn stamp_new_lead_message(
    conn: &Connection,
    conversation_id: &str,
    msg: &ChatMessage,
) -> Result<Option<ChatMessage>> {
    if msg
        .agent_instance_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return Ok(None);
    }
    if crate::models::is_scoped_sub_message(msg) {
        return Ok(None);
    }
    let instance_id = mint_lead_agent_instance_if_empty(conn, conversation_id)?;
    let mut owned = msg.clone();
    owned.agent_instance_id = Some(instance_id);
    Ok(Some(owned))
}

/// One-time migration: materialize `context_included` for existing rows.
///
/// Set-based `json_extract` update (only flips 1→0). Avoids deserializing every
/// payload into `ChatMessage` on launch for multi‑GB local DBs.
/// `json_valid(payload) = 1` guards against legacy rows with truncated/corrupt
/// JSON payloads — a single malformed row would otherwise fail the whole
/// UPDATE (SQLite raises "malformed JSON") and brick the v22 migration.
pub(crate) fn backfill_context_included(conn: &Connection) -> Result<()> {
    let done: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![CONTEXT_INCLUDED_BACKFILL_META],
            |row| row.get(0),
        )
        .optional()?;
    if done.as_deref() == Some("1") {
        return Ok(());
    }

    log::info!("conversation_store: backfilling context_included (soft-excluded + scoped)");
    let started = std::time::Instant::now();
    let apply = || -> Result<u64> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let updated = conn.execute(
            "UPDATE messages SET context_included = 0
             WHERE context_included != 0
               AND json_valid(payload) = 1
               AND (
                 json_extract(payload, '$.contextState.included') = 0
                 OR (
                   json_extract(payload, '$.anchorMessageId') IS NOT NULL
                   AND length(trim(json_extract(payload, '$.anchorMessageId'))) > 0
                 )
               )",
            [],
        )? as u64;
        conn.execute(
            "INSERT INTO store_meta(key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![CONTEXT_INCLUDED_BACKFILL_META],
        )?;
        conn.execute_batch("COMMIT")?;
        Ok(updated)
    };
    let updated = match apply() {
        Ok(n) => n,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    };

    log::info!(
        "conversation_store: context_included backfill done updated={updated} elapsed_ms={}",
        started.elapsed().as_millis()
    );
    Ok(())
}

/// One-time migration: stable lead instance, lead-row instance ids, and legacy
/// scope stamps (`included=false` with no reason) back to admitted.
///
/// Set-based. Does not rewrite sub-agent instance ids. Real exclusions
/// (compression / trim / planner shell) stay `context_included = 0`.
pub(crate) fn backfill_thread_context_identity(conn: &Connection) -> Result<()> {
    let done: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![THREAD_CONTEXT_IDENTITY_META],
            |row| row.get(0),
        )
        .optional()?;
    if done.as_deref() == Some("1") {
        return Ok(());
    }

    log::info!("conversation_store: backfilling thread context identity");
    let started = std::time::Instant::now();
    let missing: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT id FROM conversations
             WHERE lead_agent_instance_id IS NULL OR trim(lead_agent_instance_id) = ''",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<Result<Vec<String>, _>>()?
    };
    for id in &missing {
        mint_lead_agent_instance_if_empty(conn, id)?;
    }
    if !missing.is_empty() {
        log::info!(
            "conversation_store: minted missing lead instances count={}",
            missing.len()
        );
    }

    let apply = || -> Result<(u64, u64, u64)> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let lead_ids = conn.execute(
            "UPDATE messages
             SET agent_instance_id = (
                   SELECT c.lead_agent_instance_id FROM conversations c
                   WHERE c.id = messages.conversation_id
                 ),
                 payload = json_set(
                   payload,
                   '$.agentInstanceId',
                   (SELECT c.lead_agent_instance_id FROM conversations c
                    WHERE c.id = messages.conversation_id)
                 )
             WHERE is_scoped = 0
               AND json_valid(payload) = 1
               AND EXISTS (
                 SELECT 1 FROM conversations c
                 WHERE c.id = messages.conversation_id
                   AND c.lead_agent_instance_id IS NOT NULL
                   AND trim(c.lead_agent_instance_id) != ''
               )
               AND (
                 agent_instance_id IS NULL
                 OR trim(agent_instance_id) = ''
                 OR agent_instance_id != (
                   SELECT c.lead_agent_instance_id FROM conversations c
                   WHERE c.id = messages.conversation_id
                 )
               )",
            [],
        )? as u64;
        let fake_stamps = conn.execute(
            "UPDATE messages
             SET context_included = 1,
                 payload = json_remove(payload, '$.contextState')
             WHERE json_valid(payload) = 1
               AND json_extract(payload, '$.contextState.included') = 0
               AND json_extract(payload, '$.contextState.excludedReason') IS NULL",
            [],
        )? as u64;
        let scoped_admitted = conn.execute(
            "UPDATE messages
             SET context_included = 1
             WHERE is_scoped = 1
               AND context_included = 0
               AND json_valid(payload) = 1
               AND (
                 json_extract(payload, '$.contextState.included') IS NULL
                 OR json_extract(payload, '$.contextState.included') != 0
               )",
            [],
        )? as u64;
        conn.execute(
            "INSERT INTO store_meta(key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![THREAD_CONTEXT_IDENTITY_META],
        )?;
        conn.execute_batch("COMMIT")?;
        Ok((lead_ids, fake_stamps, scoped_admitted))
    };
    let (lead_ids, fake_stamps, scoped_admitted) = match apply() {
        Ok(counts) => counts,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            log::error!("conversation_store: thread context identity backfill failed: {e:#}");
            return Err(e);
        }
    };
    log::info!(
        "conversation_store: thread context identity backfill done lead_instance_rows={lead_ids} cleared_scope_stamps={fake_stamps} scoped_admitted={scoped_admitted} elapsed_ms={}",
        started.elapsed().as_millis()
    );
    Ok(())
}

/// One-time migration: materialize `is_scoped` for existing rows (UI paging).
pub(crate) fn backfill_is_scoped(conn: &Connection) -> Result<()> {
    let done: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![IS_SCOPED_BACKFILL_META],
            |row| row.get(0),
        )
        .optional()?;
    if done.as_deref() == Some("1") {
        return Ok(());
    }

    log::info!("conversation_store: backfilling is_scoped from payload.anchorMessageId");
    let started = std::time::Instant::now();
    let apply = || -> Result<u64> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let updated = conn.execute(
            "UPDATE messages SET is_scoped = 1
             WHERE is_scoped = 0
               AND json_valid(payload) = 1
               AND json_extract(payload, '$.anchorMessageId') IS NOT NULL
               AND length(trim(json_extract(payload, '$.anchorMessageId'))) > 0",
            [],
        )? as u64;
        conn.execute(
            "INSERT INTO store_meta(key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![IS_SCOPED_BACKFILL_META],
        )?;
        conn.execute_batch("COMMIT")?;
        Ok(updated)
    };
    let updated = match apply() {
        Ok(n) => n,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    };
    log::info!(
        "conversation_store: is_scoped backfill done updated={updated} elapsed_ms={}",
        started.elapsed().as_millis()
    );
    Ok(())
}

/// Copy already-stamped `payload.agentInstanceId` onto `messages.agent_instance_id`.
/// Does not invent ids for unstamped historical rows.
pub(crate) fn backfill_agent_instance_id_column(conn: &Connection) -> Result<()> {
    let done: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![AGENT_INSTANCE_ID_COL_BACKFILL_META],
            |row| row.get(0),
        )
        .optional()?;
    if done.as_deref() == Some("1") {
        return Ok(());
    }

    log::info!("conversation_store: backfilling messages.agent_instance_id from payload");
    let started = std::time::Instant::now();
    let apply = || -> Result<u64> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let updated = conn.execute(
            "UPDATE messages SET agent_instance_id = trim(json_extract(payload, '$.agentInstanceId'))
             WHERE agent_instance_id IS NULL
               AND json_valid(payload) = 1
               AND json_extract(payload, '$.agentInstanceId') IS NOT NULL
               AND trim(json_extract(payload, '$.agentInstanceId')) != ''",
            [],
        )? as u64;
        conn.execute(
            "INSERT INTO store_meta(key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![AGENT_INSTANCE_ID_COL_BACKFILL_META],
        )?;
        conn.execute_batch("COMMIT")?;
        Ok(updated)
    };
    let updated = match apply() {
        Ok(n) => n,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    };

    log::info!(
        "conversation_store: agent_instance_id column backfill done updated={updated} elapsed_ms={}",
        started.elapsed().as_millis()
    );
    Ok(())
}

/// One-time migration: materialize `is_system_generated` for existing rows.
///
/// Only **user** payloads can be system-generated; assistant/tool stay at the
/// column default `0`. Writing every row once (as an early build did) rewrote
/// multi-GB DBs into the WAL on the UI thread and hung production launch.
pub(crate) fn backfill_is_system_generated(conn: &Connection) -> Result<()> {
    let done: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![SYSTEM_GENERATED_BACKFILL_META],
            |row| row.get(0),
        )
        .optional()?;
    if done.as_deref() == Some("1") {
        return Ok(());
    }

    log::info!("conversation_store: backfilling is_system_generated (user rows only)");
    let started = std::time::Instant::now();
    // Prefer `content` over full `payload` when present — synthetic markers live
    // in the text; scoped-sub detection still needs the payload JSON.
    let mut stmt = conn.prepare(
        "SELECT conversation_id, message_id, content, payload
         FROM messages
         WHERE role = 'user' AND is_system_generated = 0",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;

    let mut set_true: Vec<(String, String)> = Vec::new();
    let mut scanned: u64 = 0;
    let mut corrupt: u64 = 0;
    for row in rows {
        let (conversation_id, message_id, content, payload) = row?;
        scanned += 1;
        let flag = if content_marks_system_generated_user(&content) {
            true
        } else {
            match serde_json::from_str::<ChatMessage>(&payload) {
                Ok(msg) => is_system_generated_user_message(&msg),
                Err(_) => {
                    corrupt += 1;
                    log::warn!(
                        "conversation_store: skip corrupt message in backfill_is_system_generated {conversation_id}/{message_id}"
                    );
                    false
                }
            }
        };
        if flag {
            set_true.push((conversation_id, message_id));
        }
    }

    let apply = || -> Result<u64> {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let mut updated: u64 = 0;
        for (conversation_id, message_id) in &set_true {
            let n = conn.execute(
                "UPDATE messages SET is_system_generated = 1
                 WHERE conversation_id = ?1 AND message_id = ?2 AND is_system_generated = 0",
                params![conversation_id, message_id],
            )?;
            updated += n as u64;
        }
        conn.execute(
            "INSERT INTO store_meta(key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SYSTEM_GENERATED_BACKFILL_META],
        )?;
        conn.execute_batch("COMMIT")?;
        Ok(updated)
    };
    let updated = match apply() {
        Ok(n) => n,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            return Err(e);
        }
    };

    log::info!(
        "conversation_store: is_system_generated backfill done scanned_user={scanned} set_true={} updated={updated} corrupt={corrupt} elapsed_ms={}",
        set_true.len(),
        started.elapsed().as_millis()
    );
    Ok(())
}

pub fn load_all_from_conn(conn: &Connection) -> Result<Vec<Conversation>> {
    let mut stmt = conn.prepare(
        "SELECT id, title, created_at_ms, updated_at_ms, skill_ids_json,
                tool_rounds_used, computer_monitor_id, project_id, workspace_root,
                workspace_user_set, workspace_inherit_disabled, lead_agent_id, performance_mode,
                session_user_id, is_pinned
         FROM conversations
         WHERE id NOT LIKE 'cron:%'
           AND id NOT LIKE 'webhook:%'
           AND id NOT LIKE 'cronjob-%'
         ORDER BY is_pinned DESC, updated_at_ms DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, u32>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<String>>(7)?,
            row.get::<_, String>(8)?,
            row.get::<_, i64>(9)? != 0,
            row.get::<_, i64>(10)? != 0,
            row.get::<_, String>(11)?,
            row.get::<_, Option<String>>(12)?,
            row.get::<_, String>(13)?,
            row.get::<_, i64>(14)? != 0,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            title,
            created_at,
            updated_at,
            skill_ids_json,
            tool_rounds_used,
            computer_monitor_id,
            project_id,
            workspace_root,
            workspace_user_set,
            workspace_inherit_disabled,
            lead_agent_id,
            performance_mode,
            session_user_id,
            is_pinned,
        ) = row?;
        let skill_ids: Vec<String> = serde_json::from_str(&skill_ids_json).unwrap_or_default();
        let messages = load_messages(conn, &id)?;
        out.push(Conversation {
            id,
            title,
            created_at,
            updated_at,
            is_pinned,
            messages,
            skill_ids,
            tool_rounds_used,
            computer_monitor_id,
            project_id,
            workspace_root,
            workspace_user_set,
            workspace_inherit_disabled,
            lead_agent_id,
            performance_mode,
            session_user_id,
        });
    }
    Ok(out)
}

pub(crate) fn load_messages(conn: &Connection, conversation_id: &str) -> Result<Vec<ChatMessage>> {
    Ok(load_messages_with_positions(conn, conversation_id)?
        .into_iter()
        .map(|(_, msg)| msg)
        .collect())
}

/// Materialize `messages.turn_elapsed_ms` onto the decoded row.
///
/// The span lives in a column (never in `payload`), so every read path that
/// feeds the UI has to fold it back onto the message. A `NULL` column leaves
/// the decoded value untouched — a payload written by an older build cannot
/// carry this field, so this only ever fills it in.
fn apply_turn_elapsed_column(msg: &mut ChatMessage, turn_elapsed_ms: Option<i64>) {
    if let Some(elapsed_ms) = turn_elapsed_ms {
        msg.turn_elapsed_ms = Some(elapsed_ms);
    }
}

fn decode_stored_payload(
    conversation_id: &str,
    message_id: &str,
    payload: &str,
) -> Option<ChatMessage> {
    match serde_json::from_str::<ChatMessage>(payload) {
        Ok(msg) => Some(msg),
        Err(err) => {
            log::warn!(
                "conversation_store: skip corrupt message conversation_id={conversation_id} message_id={message_id}: {err}"
            );
            None
        }
    }
}

/// One row by `(conversation_id, message_id)`. Does not scan the transcript.
pub(crate) fn load_message_by_id(
    conn: &Connection,
    conversation_id: &str,
    message_id: &str,
) -> Result<Option<ChatMessage>> {
    let id = message_id.trim();
    if id.is_empty() {
        log::warn!(
            "conversation_store: load_message skipped; empty message_id conversation_id={conversation_id}"
        );
        return Ok(None);
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT message_id, payload FROM messages
             WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((message_id, payload)) = row else {
        return Ok(None);
    };
    Ok(decode_stored_payload(
        conversation_id,
        &message_id,
        &payload,
    ))
}

/// First `role=tool` row whose payload `toolCallId` matches. One row, not the transcript.
pub(crate) fn load_tool_message_by_call_id(
    conn: &Connection,
    conversation_id: &str,
    tool_call_id: &str,
) -> Result<Option<ChatMessage>> {
    let id = tool_call_id.trim();
    if id.is_empty() {
        log::warn!(
            "conversation_store: tool message lookup skipped; empty tool_call_id conversation_id={conversation_id}"
        );
        return Ok(None);
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT message_id, payload FROM messages
             WHERE conversation_id = ?1
               AND role = 'tool'
               AND json_valid(payload) = 1
               AND json_extract(payload, '$.toolCallId') = ?2
             ORDER BY position ASC
             LIMIT 1",
            params![conversation_id, id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((message_id, payload)) = row else {
        return Ok(None);
    };
    Ok(decode_stored_payload(
        conversation_id,
        &message_id,
        &payload,
    ))
}

/// First tool row whose `content` column contains `needle` (position order).
pub(crate) fn load_first_tool_message_containing(
    conn: &Connection,
    conversation_id: &str,
    needle: &str,
) -> Result<Option<ChatMessage>> {
    let needle = needle.trim();
    if needle.is_empty() {
        log::warn!(
            "conversation_store: tool content lookup skipped; empty needle conversation_id={conversation_id}"
        );
        return Ok(None);
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT message_id, payload FROM messages
             WHERE conversation_id = ?1
               AND role = 'tool'
               AND instr(content, ?2) > 0
             ORDER BY position ASC
             LIMIT 1",
            params![conversation_id, needle],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((message_id, payload)) = row else {
        return Ok(None);
    };
    Ok(decode_stored_payload(
        conversation_id,
        &message_id,
        &payload,
    ))
}

/// First assistant row that has a tool call with this id and name.
pub(crate) fn load_assistant_message_with_tool_call(
    conn: &Connection,
    conversation_id: &str,
    tool_call_id: &str,
    tool_name: &str,
) -> Result<Option<ChatMessage>> {
    let id = tool_call_id.trim();
    let name = tool_name.trim();
    if id.is_empty() || name.is_empty() {
        log::warn!(
            "conversation_store: assistant tool-call lookup skipped; empty id or name conversation_id={conversation_id}"
        );
        return Ok(None);
    }
    // `json_each` errors when `toolCalls` is null. Match the id in SQL, then
    // confirm name + id on the decoded row so a content substring cannot win.
    let mut stmt = conn.prepare(
        "SELECT message_id, payload FROM messages
         WHERE conversation_id = ?1
           AND role = 'assistant'
           AND json_valid(payload) = 1
           AND instr(payload, ?2) > 0
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![conversation_id, id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (message_id, payload) = row?;
        let Some(msg) = decode_stored_payload(conversation_id, &message_id, &payload) else {
            continue;
        };
        let hit = msg
            .tool_calls
            .as_ref()
            .is_some_and(|calls| calls.iter().any(|call| call.id == id && call.name == name));
        if hit {
            return Ok(Some(msg));
        }
    }
    Ok(None)
}

/// Lead user turn ids after `turn_id`, ordered by position.
///
/// Used by turn-file review to find the next baseline without deserializing the
/// full transcript payload (critical for multi-10k-message conversations).
pub(crate) fn load_subsequent_lead_turn_ids(
    conn: &Connection,
    conversation_id: &str,
    turn_id: &str,
) -> Result<Vec<String>> {
    let current_position: Option<i64> = conn
        .query_row(
            "SELECT position FROM messages
             WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, turn_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(current_position) = current_position else {
        log::info!(
            "conversation_store: subsequent lead turns skipped; turn not found conversation_id={conversation_id} turn_id={turn_id}"
        );
        return Ok(Vec::new());
    };

    let mut stmt = conn.prepare(
        "SELECT message_id, content FROM messages
         WHERE conversation_id = ?1
           AND role = 'user'
           AND is_scoped = 0
           AND position > ?2
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![conversation_id, current_position], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (message_id, content) = row?;
        let id = message_id.trim();
        if id.is_empty() {
            continue;
        }
        // Match lead-user filter used for turn baselines (content + is_scoped).
        if crate::message_context::is_synthetic_user_content(&content) {
            continue;
        }
        out.push(id.to_string());
    }
    log::info!(
        "conversation_store: subsequent lead turns conversation_id={conversation_id} turn_id={turn_id} count={}",
        out.len()
    );
    Ok(out)
}

const TAIL_PAGE: i64 = 32;

struct TailCursor {
    position: i64,
    row_id: i64,
}

impl TailCursor {
    fn start() -> Self {
        Self {
            position: i64::MAX,
            row_id: i64::MAX,
        }
    }

    fn advance(&mut self, position: i64, row_id: i64) {
        self.position = position;
        self.row_id = row_id;
    }
}

/// Latest lead user message id (`role=user`, `is_scoped=0`, not synthetic).
///
/// Pages `message_id` + `content` from the tail. Does not deserialize `payload`
/// and does not use `is_system_generated` (that column also skips screen injects).
pub(crate) fn load_latest_real_lead_user_message_id(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Option<String>> {
    let mut cursor = TailCursor::start();
    let mut scanned = 0u32;
    loop {
        let mut stmt = conn.prepare(
            "SELECT id, position, message_id, content FROM messages
             WHERE conversation_id = ?1
               AND role = 'user'
               AND is_scoped = 0
               AND (position < ?2 OR (position = ?2 AND id < ?3))
             ORDER BY position DESC, id DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![conversation_id, cursor.position, cursor.row_id, TAIL_PAGE],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?;
        let mut batch = Vec::new();
        for row in rows {
            batch.push(row?);
        }
        if batch.is_empty() {
            log::info!(
                "conversation_store: latest lead user turn conversation_id={conversation_id} scanned={scanned} found=false"
            );
            return Ok(None);
        }
        for (row_id, position, message_id, content) in &batch {
            cursor.advance(*position, *row_id);
            scanned += 1;
            let id = message_id.trim();
            if id.is_empty() {
                continue;
            }
            if crate::message_context::is_synthetic_user_content(content) {
                continue;
            }
            log::info!(
                "conversation_store: latest lead user turn conversation_id={conversation_id} scanned={scanned} message_id={id}"
            );
            return Ok(Some(id.to_string()));
        }
        if (batch.len() as i64) < TAIL_PAGE {
            log::info!(
                "conversation_store: latest lead user turn conversation_id={conversation_id} scanned={scanned} found=false"
            );
            return Ok(None);
        }
    }
}

/// Last non-empty assistant `content` column, newest position first.
///
/// `content` is the indexed assistant body (`rawContent` is payload-only).
pub(crate) fn load_last_assistant_content(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Option<String>> {
    let content: Option<String> = conn
        .query_row(
            "SELECT content FROM messages
             WHERE conversation_id = ?1
               AND role = 'assistant'
               AND length(trim(content)) > 0
             ORDER BY position DESC, id DESC
             LIMIT 1",
            params![conversation_id],
            |row| row.get(0),
        )
        .optional()?;
    let text = content
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    log::info!(
        "conversation_store: last assistant content conversation_id={conversation_id} found={}",
        text.is_some()
    );
    Ok(text)
}

/// Newest assistant body for IM delivery: `rawContent`, then `content`.
///
/// Pages assistant payloads from the tail and stops at the first non-empty body.
pub(crate) fn load_last_assistant_outbound_text(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Option<String>> {
    let mut cursor = TailCursor::start();
    let mut scanned = 0u32;
    loop {
        let mut stmt = conn.prepare(
            "SELECT id, position, message_id, payload FROM messages
             WHERE conversation_id = ?1
               AND role = 'assistant'
               AND (position < ?2 OR (position = ?2 AND id < ?3))
             ORDER BY position DESC, id DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![conversation_id, cursor.position, cursor.row_id, TAIL_PAGE],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?;
        let mut batch = Vec::new();
        for row in rows {
            batch.push(row?);
        }
        if batch.is_empty() {
            log::info!(
                "conversation_store: last assistant outbound conversation_id={conversation_id} scanned={scanned} found=false"
            );
            return Ok(None);
        }
        for (row_id, position, message_id, payload) in &batch {
            cursor.advance(*position, *row_id);
            scanned += 1;
            let Some(msg) = decode_stored_payload(conversation_id, message_id, payload) else {
                continue;
            };
            let raw = msg.raw_content.as_deref().unwrap_or("").trim();
            if !raw.is_empty() {
                log::info!(
                    "conversation_store: last assistant outbound conversation_id={conversation_id} scanned={scanned} source=raw message_id={message_id}"
                );
                return Ok(Some(raw.to_string()));
            }
            let content = msg.content.trim();
            if !content.is_empty() {
                log::info!(
                    "conversation_store: last assistant outbound conversation_id={conversation_id} scanned={scanned} source=content message_id={message_id}"
                );
                return Ok(Some(content.to_string()));
            }
        }
        if (batch.len() as i64) < TAIL_PAGE {
            log::info!(
                "conversation_store: last assistant outbound conversation_id={conversation_id} scanned={scanned} found=false"
            );
            return Ok(None);
        }
    }
}

fn payload_contains_needle_sql() -> &'static str {
    "SELECT id, position, message_id, payload FROM messages
     WHERE conversation_id = ?1
       AND role = 'user'
       AND (instr(payload, ?2) > 0 OR (?3 != '' AND instr(payload, ?3) > 0))
       AND (position < ?4 OR (position = ?4 AND id < ?5))
     ORDER BY position DESC, id DESC
     LIMIT ?6"
}

/// Newest user row whose payload contains `needle` (or `alt_needle`) and whose
/// attachment matches `matches`. Stops at the first confirmed hit.
pub(crate) fn find_user_attachment(
    conn: &Connection,
    conversation_id: &str,
    needle: &str,
    alt_needle: &str,
    matches: impl Fn(&crate::models::MediaAttachment) -> bool,
) -> Result<Option<crate::models::MediaAttachment>> {
    let needle = needle.trim();
    let alt_needle = alt_needle.trim();
    if needle.is_empty() && alt_needle.is_empty() {
        log::warn!(
            "conversation_store: attachment lookup skipped empty needle conversation_id={conversation_id}"
        );
        return Ok(None);
    }
    let primary = if needle.is_empty() {
        alt_needle
    } else {
        needle
    };
    let alternate = if needle.is_empty() || alt_needle == primary {
        ""
    } else {
        alt_needle
    };
    let mut cursor = TailCursor::start();
    let mut scanned = 0u32;
    loop {
        let mut stmt = conn.prepare(payload_contains_needle_sql())?;
        let rows = stmt.query_map(
            params![
                conversation_id,
                primary,
                alternate,
                cursor.position,
                cursor.row_id,
                TAIL_PAGE
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?;
        let mut batch = Vec::new();
        for row in rows {
            batch.push(row?);
        }
        if batch.is_empty() {
            log::info!(
                "conversation_store: attachment lookup conversation_id={conversation_id} scanned={scanned} found=false"
            );
            return Ok(None);
        }
        for (row_id, position, message_id, payload) in &batch {
            cursor.advance(*position, *row_id);
            scanned += 1;
            if scanned == 64 {
                log::warn!(
                    "conversation_store: attachment lookup scanned 64 payloads without a confirm conversation_id={conversation_id}"
                );
            }
            let Some(msg) = decode_stored_payload(conversation_id, message_id, payload) else {
                continue;
            };
            let Some(atts) = msg.attachments else {
                continue;
            };
            if let Some(att) = atts.into_iter().find(|att| matches(att)) {
                log::info!(
                    "conversation_store: attachment lookup conversation_id={conversation_id} scanned={scanned} attachment_id={}",
                    att.id
                );
                return Ok(Some(att));
            }
        }
        if (batch.len() as i64) < TAIL_PAGE {
            log::info!(
                "conversation_store: attachment lookup conversation_id={conversation_id} scanned={scanned} found=false"
            );
            return Ok(None);
        }
    }
}

/// Recent user attachments, newest message first, until `min_count` or the tail ends.
pub(crate) fn load_recent_user_attachments(
    conn: &Connection,
    conversation_id: &str,
    min_count: usize,
) -> Result<Vec<crate::models::MediaAttachment>> {
    let min_count = min_count.max(1);
    let marker = "\"attachments\"";
    let mut cursor = TailCursor::start();
    let mut scanned = 0u32;
    let mut out = Vec::new();
    loop {
        let mut stmt = conn.prepare(
            "SELECT id, position, message_id, payload FROM messages
             WHERE conversation_id = ?1
               AND role = 'user'
               AND instr(payload, ?2) > 0
               AND (position < ?3 OR (position = ?3 AND id < ?4))
             ORDER BY position DESC, id DESC
             LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![
                conversation_id,
                marker,
                cursor.position,
                cursor.row_id,
                TAIL_PAGE
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?;
        let mut batch = Vec::new();
        for row in rows {
            batch.push(row?);
        }
        if batch.is_empty() {
            break;
        }
        for (row_id, position, message_id, payload) in &batch {
            cursor.advance(*position, *row_id);
            scanned += 1;
            let Some(msg) = decode_stored_payload(conversation_id, message_id, payload) else {
                continue;
            };
            let Some(atts) = msg.attachments.filter(|atts| !atts.is_empty()) else {
                continue;
            };
            out.extend(atts);
            if out.len() >= min_count {
                log::info!(
                    "conversation_store: recent user attachments conversation_id={conversation_id} scanned={scanned} attachments={}",
                    out.len()
                );
                return Ok(out);
            }
        }
        if (batch.len() as i64) < TAIL_PAGE {
            break;
        }
    }
    log::info!(
        "conversation_store: recent user attachments conversation_id={conversation_id} scanned={scanned} attachments={}",
        out.len()
    );
    Ok(out)
}

/// Lead `run_chat` working set.
///
/// `context_included` is admission into the row's own thread. Lead membership is
/// `is_scoped = 0` plus this conversation's lead instance (empty instance is a
/// legacy lead row). `db_count` is still the full transcript row count.
pub(crate) fn load_lead_working_messages(
    conn: &Connection,
    conversation_id: &str,
) -> Result<(Vec<ChatMessage>, u32)> {
    // Trigger-maintained column, primary-key lookup — no `COUNT(*)` over the
    // conversation's index range on the reload path.
    let db_count = super::write::stored_message_count_in_conn(conn, conversation_id)?;
    let lead_instance: Option<String> = conn
        .query_row(
            "SELECT lead_agent_instance_id FROM conversations WHERE id = ?1",
            params![conversation_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten()
        .filter(|s: &String| !s.trim().is_empty());
    let mut stmt = conn.prepare(
        "SELECT message_id, position, payload FROM messages
         WHERE conversation_id = ?1
           AND is_scoped = 0
           AND context_included = 1
           AND (
             agent_instance_id IS NULL
             OR trim(agent_instance_id) = ''
             OR agent_instance_id = (
               SELECT lead_agent_instance_id FROM conversations WHERE id = ?1
             )
           )
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![conversation_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut working = Vec::new();
    let mut scrub: Vec<(String, i64, ChatMessage)> = Vec::new();
    for row in rows {
        let (message_id, position, payload) = row?;
        match serde_json::from_str::<ChatMessage>(&payload) {
            Ok(mut msg) => {
                if msg.strip_tool_raw_output() {
                    scrub.push((message_id, position, msg.clone()));
                }
                if crate::models::is_scoped_sub_message(&msg) {
                    log::warn!(
                        "conversation_store: scoped row in lead working set conversation_id={conversation_id} message_id={}",
                        msg.id
                    );
                    continue;
                }
                if !crate::message_context::is_context_included(&msg) {
                    log::warn!(
                        "conversation_store: context_included column stale conversation_id={conversation_id} message_id={}",
                        msg.id
                    );
                    continue;
                }
                if let Some(lead) = lead_instance.as_deref() {
                    if let Some(inst) = msg.agent_instance_id.as_deref().map(str::trim) {
                        if !inst.is_empty() && inst != lead {
                            log::warn!(
                                "conversation_store: foreign instance in lead working set conversation_id={conversation_id} message_id={} agent_instance_id={inst}",
                                msg.id
                            );
                            continue;
                        }
                    }
                }
                working.push(msg);
            }
            Err(e) => {
                log::warn!("conversation_store: skip corrupt message in {conversation_id}: {e}")
            }
        }
    }
    scrub_tool_raw_output(conn, conversation_id, scrub);
    Ok((working, db_count))
}

/// Load transcript rows with SQLite `position` (ascending). Used by turn paging.
pub(crate) fn load_messages_with_positions(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Vec<(i64, ChatMessage)>> {
    let mut stmt = conn.prepare(
        "SELECT message_id, position, payload, turn_elapsed_ms FROM messages
         WHERE conversation_id = ?1
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![conversation_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    let mut scrub: Vec<(String, i64, ChatMessage)> = Vec::new();
    for row in rows {
        let (message_id, position, payload, turn_elapsed_ms) = row?;
        match serde_json::from_str::<ChatMessage>(&payload) {
            Ok(mut msg) => {
                apply_turn_elapsed_column(&mut msg, turn_elapsed_ms);
                if msg.strip_tool_raw_output() {
                    scrub.push((message_id, position, msg.clone()));
                }
                out.push((position, msg));
            }
            Err(e) => {
                log::warn!("conversation_store: skip corrupt message in {conversation_id}: {e}")
            }
        }
    }
    scrub_tool_raw_output(conn, conversation_id, scrub);
    Ok(out)
}

/// Lightweight anchor probe: real user-turn anchors only. The SQL filters
/// `role='user' AND is_system_generated=0` using the materialized column, so no
/// content/payload deserialization happens and the partial index serves it.
/// Used by turn paging so a page load never materializes the full transcript.
pub(crate) fn load_anchor_probe(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Vec<AnchorProbeRow>> {
    let mut stmt = conn.prepare(
        "SELECT position
         FROM messages
         WHERE conversation_id = ?1 AND role = 'user' AND is_system_generated = 0
         ORDER BY position ASC",
    )?;
    let rows = stmt.query_map(params![conversation_id], |row| row.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(AnchorProbeRow { position: row? });
    }
    Ok(out)
}

/// SQLite `substr` budget before whitespace collapse (characters, UTF-8 DB).
const OUTLINE_CONTENT_PREFIX_CHARS: i64 = 240;

/// The one definition of "outline preview source": the bubble text when the row
/// carries one, otherwise a content prefix. Shared verbatim by the read query
/// and by `idx_messages_conv_outline`, because SQLite only serves an expression
/// index when the query expression matches it — so the two sides must stay
/// byte-identical (see `ensure_message_read_path_indexes`).
///
/// Changing [`OUTLINE_CONTENT_PREFIX_CHARS`] or this expression therefore needs
/// a schema step that drops/recreates the index; otherwise the query silently
/// falls back to reading `content`/`payload` from the table.
pub(crate) fn outline_preview_expr() -> String {
    format!(
        "COALESCE(NULLIF(TRIM(json_extract(payload, '$.uiBindings.bubbleText')), ''), substr(content, 1, {OUTLINE_CONTENT_PREFIX_CHARS}))"
    )
}
/// In-chat 导航 one-line label (including `…` when truncated).
const OUTLINE_PREVIEW_CHARS: usize = 36;

pub(crate) fn conversation_in_scope(
    conn: &Connection,
    conversation_id: &str,
    filter_uid: Option<&str>,
) -> Result<bool> {
    let n: i64 = match filter_uid {
        Some(uid) => conn.query_row(
            "SELECT COUNT(*) FROM conversations WHERE id = ?1 AND session_user_id = ?2",
            params![conversation_id, uid],
            |row| row.get(0),
        )?,
        None => conn.query_row(
            "SELECT COUNT(*) FROM conversations WHERE id = ?1",
            params![conversation_id],
            |row| row.get(0),
        )?,
    };
    Ok(n > 0)
}

pub(crate) fn conversation_nav_preview(content: &str) -> String {
    let collapsed = crate::text_util::collapse_whitespace(content);
    if collapsed.is_empty() {
        return "（无文字）".to_string();
    }
    crate::text_util::truncate_chars_fit(&collapsed, OUTLINE_PREVIEW_CHARS)
}

/// The in-chat 导航 read, pinned to `idx_messages_conv_outline`.
///
/// Index-only: that partial index keys on the conversation id, the `position`
/// order, and the preview expression itself, so the scan reads only rows that
/// actually become nav entries. `INDEXED BY` pins the plan on purpose — the
/// planner otherwise prefers the narrower `idx_messages_conv_lead_pos`, which
/// walks every lead row of the conversation and reads each payload just to test
/// the flags (seconds of I/O once a transcript reaches 150k rows).
pub(crate) fn outline_query_sql() -> String {
    format!(
        "SELECT message_id,
                {},
                is_milestone
         FROM messages INDEXED BY idx_messages_conv_outline
         WHERE conversation_id = ?1 AND role = 'user' AND is_system_generated = 0
         {SQL_LEAD_ROW_NOT_SCOPED}
         ORDER BY position ASC",
        outline_preview_expr()
    )
}

/// Full-session user-turn list for in-chat 导航. Same anchor filter as turn
/// paging (`role=user` and `is_system_generated=0`). Preview prefers
/// `uiBindings.bubbleText` so it matches the bubble; otherwise a content
/// prefix. Never loads tool blobs.
pub(crate) fn load_conversation_outline(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Vec<ConversationOutlineItem>> {
    let mut stmt = conn.prepare(&outline_query_sql())?;
    let rows = stmt.query_map(params![conversation_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (message_id, content, milestone) = row?;
        out.push(ConversationOutlineItem {
            message_id,
            preview: conversation_nav_preview(&content),
            milestone: milestone != 0,
        });
    }
    Ok(out)
}

/// Message ids the user marked as milestones. Full transcript replaces delete
/// every row, so callers snapshot these ids and restore them after insert.
pub(crate) fn snapshot_message_milestones(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT message_id FROM messages
         WHERE conversation_id = ?1 AND is_milestone != 0",
    )?;
    let rows = stmt.query_map(params![conversation_id], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

pub(crate) fn restore_message_milestones(
    conn: &Connection,
    conversation_id: &str,
    message_ids: &[String],
) -> Result<()> {
    if message_ids.is_empty() {
        return Ok(());
    }
    let mut restored = 0usize;
    for message_id in message_ids {
        let n = conn.execute(
            "UPDATE messages SET is_milestone = 1
             WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, message_id],
        )?;
        restored += n;
    }
    if restored != message_ids.len() {
        log::warn!(
            "conversation_store: restored {restored}/{} message milestones conversation_id={conversation_id}",
            message_ids.len()
        );
    } else {
        log::info!(
            "conversation_store: restored {restored} message milestones conversation_id={conversation_id}"
        );
    }
    Ok(())
}

/// Mark or clear a real lead user turn. System-generated and scoped rows are
/// not nav entries, so they cannot be milestones.
pub(crate) fn set_message_milestone(
    conn: &Connection,
    conversation_id: &str,
    message_id: &str,
    milestone: bool,
) -> Result<()> {
    let n = conn.execute(
        "UPDATE messages
         SET is_milestone = ?1
         WHERE conversation_id = ?2
           AND message_id = ?3
           AND role = 'user'
           AND is_system_generated = 0
           AND is_scoped = 0",
        params![i64::from(milestone), conversation_id, message_id],
    )?;
    if n == 0 {
        log::warn!(
            "conversation_store: set_message_milestone matched 0 rows conversation_id={conversation_id} message_id={message_id}"
        );
        anyhow::bail!("message is not a user turn");
    }
    log::info!(
        "conversation_store: set_message_milestone conversation_id={conversation_id} message_id={message_id} milestone={milestone}"
    );
    Ok(())
}

pub(crate) fn patch_agent_trace_json(
    conn: &Connection,
    conversation_id: &str,
    message_id: &str,
    agent_trace_json: &str,
) -> Result<usize> {
    let n = conn.execute(
        "UPDATE messages
         SET payload = json_set(payload, '$.agentTrace', json(?1))
         WHERE conversation_id = ?2 AND message_id = ?3
           AND json_valid(payload) = 1",
        params![agent_trace_json, conversation_id, message_id],
    )?;
    if n == 0 {
        log::warn!(
            "conversation_store: agent_trace json_set matched 0 rows conversation_id={conversation_id} message_id={message_id}"
        );
    }
    Ok(n)
}

/// `store_meta` flag: the one-shot historical interrupted-message repair has completed.
pub(crate) const INTERRUPTED_MESSAGE_REPAIR_META: &str = "interrupted_message_repair_v1";

/// Conversations whose `runs` rows were ever reconciled after a process restart
/// (`reconcile_interrupted` stamps `error = 'interrupted by server restart'`).
///
/// The stamp stays on the row forever, so this list is only for the one-shot
/// historical repair. Startup itself uses [`super::runs::non_terminal_conversation_ids`].
pub(crate) fn interrupted_conversation_ids(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT conversation_id FROM runs
         WHERE error LIKE 'interrupted by server restart%'",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(crate) fn interrupted_message_repair_done_in_conn(conn: &Connection) -> Result<bool> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![INTERRUPTED_MESSAGE_REPAIR_META],
            |row| row.get(0),
        )
        .optional()?;
    Ok(value.as_deref() == Some("1"))
}

pub(crate) fn mark_interrupted_message_repair_done_in_conn(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO store_meta(key, value) VALUES (?1, '1')
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![INTERRUPTED_MESSAGE_REPAIR_META],
    )?;
    Ok(())
}

/// Finalize assistant rows left looking live by a dead process.
///
/// A run killed mid-flight (server restart / crash) leaves the last persisted
/// snapshot at `status: "streaming"` with `toolCalls[].status` pending/running
/// (e.g. an `ask_user` whose waiter died with the process). Frontend hydration
/// treats such rows as a live turn, so reloads keep showing 「执行中」, and
/// cancel cannot clear them once the `runs` rows are already terminal.
///
/// Mirrors the frontend's `normalizeInterruptedMessages`: assistant
/// `streaming`/`pending` → `done`, in-flight tool calls → `failed`
/// (`error: "interrupted"`, `pending_approval` → `rejected`), agent traces →
/// `completed`. Skips conversations that still have a non-terminal run (a live
/// run's DB snapshot is legitimately streaming). Returns rows rewritten.
pub(crate) fn finalize_interrupted_messages_in_conn(
    conn: &Connection,
    conversation_id: &str,
) -> Result<u32> {
    let live_run = conn
        .query_row(
            "SELECT 1 FROM runs
             WHERE conversation_id = ?1 AND status IN ('queued', 'running')
             LIMIT 1",
            params![conversation_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if live_run {
        return Ok(0);
    }
    let mut stmt = conn.prepare(
        "SELECT message_id, payload FROM messages
         WHERE conversation_id = ?1
           AND role = 'assistant'
           AND json_valid(payload) = 1
           AND (
             json_extract(payload, '$.status') IN ('streaming', 'pending')
             OR EXISTS (
               SELECT 1 FROM json_each(payload, '$.toolCalls') AS tc
               WHERE json_extract(tc.value, '$.status') IN ('pending', 'running', 'pending_approval')
             )
             OR EXISTS (
               SELECT 1 FROM json_each(payload, '$.agentTrace') AS tr
               WHERE json_extract(tr.value, '$.status') IN ('pending', 'running', 'streaming')
             )
           )",
    )?;
    let rows: Vec<(String, String)> = stmt
        .query_map(params![conversation_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut fixed = 0u32;
    for (message_id, payload) in rows {
        let Ok(mut msg) = serde_json::from_str::<ChatMessage>(&payload) else {
            continue;
        };
        if !finalize_interrupted_assistant_message(&mut msg) {
            continue;
        }
        let Ok(next) = msg.to_store_payload_json() else {
            continue;
        };
        let n = conn.execute(
            "UPDATE messages SET payload = ?1 WHERE conversation_id = ?2 AND message_id = ?3",
            params![next, conversation_id, message_id],
        )?;
        fixed += n as u32;
    }
    if fixed > 0 {
        log::info!(
            "conversation_store: finalized {fixed} interrupted message row(s) conversation_id={conversation_id}"
        );
    }
    Ok(fixed)
}

fn is_blank(s: &str) -> bool {
    s.trim().is_empty()
}

fn finalize_interrupted_assistant_message(msg: &mut ChatMessage) -> bool {
    let mut changed = false;
    if msg.status == "streaming" || msg.status == "pending" {
        msg.status = "done".into();
        changed = true;
    }
    if let Some(tool_calls) = msg.tool_calls.as_mut() {
        for tc in tool_calls {
            changed |= finalize_interrupted_tool_call(tc);
        }
    }
    if let Some(traces) = msg.agent_trace.as_mut() {
        for trace in traces {
            if matches!(trace.status.as_str(), "running" | "streaming" | "pending") {
                trace.status = "completed".into();
                changed = true;
            }
            if let Some(session) = trace.session.as_mut() {
                if session.content_streaming {
                    session.content_streaming = false;
                    changed = true;
                }
                if let Some(tool_calls) = session.tool_calls.as_mut() {
                    for tc in tool_calls {
                        changed |= finalize_interrupted_tool_call(tc);
                    }
                }
            }
        }
    }
    changed
}

/// Background job handle JSON carried as a tool result (`{jobId, kind, ...}`),
/// mirroring `isBackgroundJobHandleResult` in `src/lib/toolCallDisplay.ts`.
fn background_handle_status(tc: &ToolCall) -> Option<String> {
    let result = tc.result.as_deref()?.trim();
    if !result.starts_with('{') {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(result).ok()?;
    let obj = value.as_object()?;
    let job_id = obj.get("jobId")?.as_str()?.trim();
    if job_id.is_empty() {
        return None;
    }
    let kind = obj.get("kind")?.as_str()?.trim();
    if kind != "subagent" && kind != "terminal" {
        return None;
    }
    if ["claimed", "stdout", "exitCode", "content"]
        .iter()
        .any(|key| obj.contains_key(*key))
    {
        return None;
    }
    obj.get("status")
        .and_then(|s| s.as_str())
        .map(|s| s.trim().to_lowercase())
}

fn finalize_interrupted_tool_call(tc: &mut ToolCall) -> bool {
    let in_flight = matches!(
        tc.status.as_str(),
        "running" | "pending" | "pending_approval"
    );
    if !in_flight {
        return false;
    }
    if tc.status == "pending_approval" {
        tc.status = "rejected".into();
        return true;
    }
    let handle = background_handle_status(tc);
    if let Some(handle) = handle.as_deref() {
        // Background job host (run_subagent background / terminal blockUntilMs):
        // its JobSupervisor entry died with the process, so trust the handle's
        // terminal state when it has one, otherwise mark it interrupted.
        let (status, fallback_error) = match handle {
            "completed" => ("success", None),
            "failed" => ("failed", Some("failed")),
            "cancelled" | "canceled" => ("failed", Some("cancelled")),
            _ => ("failed", Some("interrupted")),
        };
        tc.status = status.into();
        if status == "success" {
            tc.error = None;
        } else if tc.error.as_deref().map(is_blank).unwrap_or(true) {
            tc.error = fallback_error.map(str::to_string);
        }
        return true;
    }
    let has_result = tc.result.as_deref().is_some_and(|r| !r.trim().is_empty());
    tc.status = if has_result { "success" } else { "failed" }.into();
    if tc.status == "failed" && tc.error.as_deref().map(is_blank).unwrap_or(true) {
        tc.error = Some("interrupted".into());
    }
    true
}

/// Position of the first message row at or after `position` (any role). Used as
/// the exclusive end bound of `before` windows so assistant/tool rows after the
/// cursor are excluded too (the anchor probe only knows user rows).
pub(crate) fn first_position_at_or_after(
    conn: &Connection,
    conversation_id: &str,
    position: i64,
) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT MIN(position) FROM messages
         WHERE conversation_id = ?1 AND position >= ?2",
        params![conversation_id, position],
        |row| row.get::<_, Option<i64>>(0),
    )
    .map_err(Into::into)
}

/// Position of the first message row strictly after `position` (any role).
/// Used as the inclusive start of `after` windows toward the transcript tail.
pub(crate) fn first_position_after(
    conn: &Connection,
    conversation_id: &str,
    position: i64,
) -> Result<Option<i64>> {
    conn.query_row(
        "SELECT MIN(position) FROM messages
         WHERE conversation_id = ?1 AND position > ?2",
        params![conversation_id, position],
        |row| row.get::<_, Option<i64>>(0),
    )
    .map_err(Into::into)
}

/// Position of an arbitrary message row (any role), for `around` windows whose
/// target may be an assistant/tool row not present in the anchor probe.
pub(crate) fn message_position(
    conn: &Connection,
    conversation_id: &str,
    message_id: &str,
) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT position FROM messages
             WHERE conversation_id = ?1 AND message_id = ?2",
            params![conversation_id, message_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?)
}

/// Lead UI rows: `is_scoped = 0`. Soft-excluded (compressed) lead rows stay.
/// Do **not** use `context_included = 1` here — that column also drops compressed
/// history, which must remain visible and pageable in the transcript.
const SQL_LEAD_ROW_NOT_SCOPED: &str = "AND is_scoped = 0";

/// Load only the message rows inside `[start_position, end_position)` (ascending).
/// Still runs the legacy toolRawOutput scrub on the returned window.
pub(crate) fn load_messages_in_position_range(
    conn: &Connection,
    conversation_id: &str,
    start_position: i64,
    end_position: i64,
    include_scoped_sub_messages: bool,
) -> Result<Vec<(i64, ChatMessage)>> {
    let sql = if include_scoped_sub_messages {
        "SELECT message_id, position, payload, turn_elapsed_ms FROM messages
         WHERE conversation_id = ?1 AND position >= ?2 AND position < ?3
         ORDER BY position ASC"
            .to_string()
    } else {
        format!(
            "SELECT message_id, position, payload, turn_elapsed_ms FROM messages
         WHERE conversation_id = ?1 AND position >= ?2 AND position < ?3
         {SQL_LEAD_ROW_NOT_SCOPED}
         ORDER BY position ASC"
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(
        params![conversation_id, start_position, end_position],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        },
    )?;
    let mut out = Vec::new();
    let mut scrub: Vec<(String, i64, ChatMessage)> = Vec::new();
    for row in rows {
        let (message_id, position, payload, turn_elapsed_ms) = row?;
        match serde_json::from_str::<ChatMessage>(&payload) {
            Ok(mut msg) => {
                apply_turn_elapsed_column(&mut msg, turn_elapsed_ms);
                if msg.strip_tool_raw_output() {
                    scrub.push((message_id, position, msg.clone()));
                }
                out.push((position, msg));
            }
            Err(e) => {
                log::warn!("conversation_store: skip corrupt message in {conversation_id}: {e}")
            }
        }
    }
    scrub_tool_raw_output(conn, conversation_id, scrub);
    Ok(out)
}

/// Load scoped sub-agent rows for one spawn (UI expand after stub-only hydrate).
/// Prefer `agent_instance_id` (SpawnId). Legacy: `anchor + trace_id` when instance is absent.
pub fn load_scoped_sub_messages_for_trace(
    conn: &Connection,
    conversation_id: &str,
    anchor_message_id: &str,
    trace_id: &str,
    agent_instance_id: Option<&str>,
) -> Result<Vec<ChatMessage>> {
    let anchor = anchor_message_id.trim();
    let trace = trace_id.trim();
    let instance = agent_instance_id.map(str::trim).filter(|s| !s.is_empty());
    let payloads = if let Some(instance) = instance {
        // SpawnId is unique; skip json_extract. is_scoped excludes lead rows
        // that share agent_instance_id with the conversation lead thread.
        let mut stmt = conn.prepare(
            "SELECT payload FROM messages
             WHERE conversation_id = ?1 AND is_scoped = 1
               AND agent_instance_id = ?2
             ORDER BY position ASC",
        )?;
        let rows = stmt
            .query_map(params![conversation_id, instance], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        rows
    } else if !anchor.is_empty() && !trace.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT payload FROM messages
             WHERE conversation_id = ?1 AND is_scoped = 1
               AND trim(json_extract(payload, '$.anchorMessageId')) = ?2
               AND trim(json_extract(payload, '$.traceId')) = ?3
             ORDER BY position ASC",
        )?;
        let rows = stmt
            .query_map(params![conversation_id, anchor, trace], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        rows
    } else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(payloads.len());
    for payload in payloads {
        match serde_json::from_str::<ChatMessage>(&payload) {
            Ok(msg) => out.push(msg),
            Err(e) => {
                log::warn!(
                    "conversation_store: skip corrupt scoped message in {conversation_id}: {e}"
                );
            }
        }
    }
    Ok(out)
}

/// Lazy migration shared by all transcript loads: drop legacy multi‑MB
/// `toolRawOutput` blobs so the next load is cheap.
fn scrub_tool_raw_output(
    conn: &Connection,
    conversation_id: &str,
    scrub: Vec<(String, i64, ChatMessage)>,
) {
    for (message_id, position, msg) in scrub {
        let content = message_index_content(&msg);
        let payload = match msg.to_store_payload_json() {
            Ok(p) => p,
            Err(e) => {
                log::warn!(
                    "conversation_store: scrub toolRawOutput serialize failed conversation_id={conversation_id} message_id={message_id}: {e}"
                );
                continue;
            }
        };
        if let Err(e) = conn.execute(
            "UPDATE messages SET role = ?1, content = ?2, payload = ?3, created_at_ms = ?4, position = ?5
             WHERE conversation_id = ?6 AND message_id = ?7",
            params![
                role_str(&msg.role),
                content,
                payload,
                msg.created_at,
                position,
                conversation_id,
                message_id,
            ],
        ) {
            log::warn!(
                "conversation_store: scrub toolRawOutput rewrite failed conversation_id={conversation_id} message_id={message_id}: {e:#}"
            );
        } else {
            log::info!(
                "conversation_store: scrubbed toolRawOutput conversation_id={conversation_id} message_id={message_id}"
            );
        }
    }
}

/// Cursor for paginated conversation-meta reads. Sort order is
/// `(is_pinned DESC, updated_at_ms DESC, id DESC)`, so the cursor is the last
/// row of the previous page; the next page fetches rows strictly "before" it.
pub type MetaCursor = (i64, String);

fn cursor_pinned_from_conn(conn: &Connection, cursor: Option<&MetaCursor>) -> Result<i64> {
    match cursor {
        Some((_, id)) => Ok(conn
            .query_row(
                "SELECT is_pinned FROM conversations WHERE id = ?1",
                params![id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0)),
        None => Ok(0),
    }
}

pub fn load_project_page_from_conn(
    conn: &Connection,
    scope: &ListScope,
    cursor: Option<ProjectCursor>,
    limit: i64,
) -> Result<ProjectPage> {
    let limit = limit.clamp(1, 100);
    let filter_uid = scope.filter_uid();
    let (cursor_at, cursor_id) = cursor
        .as_ref()
        .map(|c| (Some(c.last_activity_at), Some(c.id.as_str())))
        .unwrap_or((None, None));
    let cursor_pinned = match cursor.as_ref() {
        Some(cursor) => {
            let pinned: Option<i64> = if let Some(uid) = filter_uid {
                conn.query_row(
                    "SELECT is_pinned FROM projects WHERE id = ?1 AND session_user_id = ?2",
                    params![cursor.id, uid],
                    |row| row.get(0),
                )
                .optional()?
            } else {
                conn.query_row(
                    "SELECT is_pinned FROM projects WHERE id = ?1",
                    params![cursor.id],
                    |row| row.get(0),
                )
                .optional()?
            };
            pinned.unwrap_or(0)
        }
        None => 0,
    };
    let mut stmt = conn.prepare(
        "WITH project_activity AS (
           SELECT p.*,
                  COALESCE(
                    (SELECT c.updated_at_ms
                     FROM conversations c
                     WHERE c.project_id = p.id
                     ORDER BY c.updated_at_ms DESC
                     LIMIT 1),
                    p.created_at_ms
                  ) AS last_activity_at_ms
           FROM projects p
           WHERE p.is_archived = 0
             AND (?5 IS NULL OR p.session_user_id = ?5)
         )
         SELECT id, name, workspace_root, is_default, is_pinned, is_archived,
                created_at_ms, updated_at_ms, session_user_id, last_activity_at_ms
         FROM project_activity
         WHERE 1 = 1
           AND (?1 IS NULL
             OR is_pinned < ?3
             OR (is_pinned = ?3
               AND (last_activity_at_ms < ?1
                 OR (last_activity_at_ms = ?1 AND id < ?2))))
         ORDER BY is_pinned DESC, last_activity_at_ms DESC, id DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        params![cursor_at, cursor_id, cursor_pinned, limit + 1, filter_uid],
        project_from_row,
    )?;
    let mut items = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    let has_more = items.len() > limit as usize;
    if has_more {
        items.pop();
    }
    let next_cursor = if has_more {
        items.last().map(|p| ProjectCursor {
            last_activity_at: p.last_activity_at,
            id: p.id.clone(),
        })
    } else {
        None
    };
    Ok(ProjectPage { items, next_cursor })
}

pub fn load_sidebar_projects_from_conn(
    conn: &Connection,
    scope: &ListScope,
) -> Result<Vec<Project>> {
    let filter_uid = scope.filter_uid();
    let mut stmt = conn.prepare(
        "SELECT p.id, p.name, p.workspace_root, p.is_default, p.is_pinned, p.is_archived,
                p.created_at_ms, p.updated_at_ms, p.session_user_id,
                COALESCE(
                  (SELECT c.updated_at_ms
                   FROM conversations c
                   WHERE c.project_id = p.id
                   ORDER BY c.updated_at_ms DESC
                   LIMIT 1),
                  p.created_at_ms
                ) AS last_activity_at_ms
         FROM projects p
         WHERE p.is_archived = 0
           AND (?1 IS NULL OR p.session_user_id = ?1)
         ORDER BY p.is_pinned DESC, last_activity_at_ms DESC, p.id DESC
         LIMIT 5",
    )?;
    let rows = stmt.query_map(params![filter_uid], project_from_row)?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(Into::into)
}

pub fn load_project_from_conn(
    conn: &Connection,
    id: &str,
    scope: &ListScope,
) -> Result<Option<Project>> {
    let filter_uid = scope.filter_uid();
    conn.query_row(
        "SELECT p.id, p.name, p.workspace_root, p.is_default, p.is_pinned, p.is_archived,
                p.created_at_ms, p.updated_at_ms, p.session_user_id,
                COALESCE(
                  (SELECT c.updated_at_ms
                   FROM conversations c
                   WHERE c.project_id = p.id
                   ORDER BY c.updated_at_ms DESC
                   LIMIT 1),
                  p.created_at_ms
                ) AS last_activity_at_ms
         FROM projects p
         WHERE p.id = ?1
           AND (?2 IS NULL OR p.session_user_id = ?2)",
        params![id, filter_uid],
        project_from_row,
    )
    .optional()
    .map_err(Into::into)
}

fn project_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let updated_at = row.get(7)?;
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        workspace_root: row.get(2)?,
        is_default: row.get::<_, i64>(3)? != 0,
        is_pinned: row.get::<_, i64>(4)? != 0,
        is_archived: row.get::<_, i64>(5)? != 0,
        created_at: row.get(6)?,
        updated_at,
        session_user_id: row.get(8).unwrap_or_default(),
        last_activity_at: row.get(9).unwrap_or(updated_at),
    })
}

pub fn load_project_metas_from_conn(
    conn: &Connection,
    project_id: &str,
    scope: &ListScope,
    cursor: Option<MetaCursor>,
    limit: i64,
) -> Result<Vec<ConversationMeta>> {
    let limit = limit.clamp(1, 500);
    let filter_uid = scope.filter_uid();
    let (cur_ts, cur_id): (Option<i64>, Option<&str>) = match &cursor {
        Some((ts, id)) => (Some(*ts), Some(id.as_str())),
        None => (None, None),
    };
    let cursor_pinned = cursor_pinned_from_conn(conn, cursor.as_ref())?;
    let mut stmt = conn.prepare(
        "SELECT id, title, created_at_ms, updated_at_ms, message_count, preview,
                skill_ids_json, tool_rounds_used,
                computer_monitor_id, project_id, workspace_root, workspace_user_set,
                workspace_inherit_disabled, lead_agent_id, performance_mode,
                session_user_id, is_pinned
         FROM conversations
         WHERE id NOT LIKE 'cron:%' AND id NOT LIKE 'webhook:%' AND id NOT LIKE 'cronjob-%'
           AND project_id = ?3
           AND (?6 IS NULL OR session_user_id = ?6)
           AND (?1 IS NULL
             OR is_pinned < ?5
             OR (is_pinned = ?5
               AND (updated_at_ms < ?1
                 OR (updated_at_ms = ?1 AND id < ?2))))
         ORDER BY is_pinned DESC, updated_at_ms DESC, id DESC LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        params![cur_ts, cur_id, project_id, limit, cursor_pinned, filter_uid],
        |row| {
            Ok(MetaRow {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                updated_at: row.get(3)?,
                message_count: row.get::<_, i64>(4)? as u32,
                preview: row.get(5)?,
                skill_ids_json: row.get(6)?,
                tool_rounds_used: row.get(7)?,
                computer_monitor_id: row.get(8)?,
                project_id: row.get(9)?,
                workspace_root: row.get(10)?,
                workspace_user_set: row.get::<_, i64>(11)? != 0,
                workspace_inherit_disabled: row.get::<_, i64>(12)? != 0,
                lead_agent_id: row.get(13)?,
                performance_mode: row.get(14)?,
                session_user_id: row.get(15)?,
                is_pinned: row.get::<_, i64>(16)? != 0,
            })
        },
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(meta_from_row(row?)?);
    }
    Ok(out)
}

/// Load conversation shells (no messages) with cursor pagination.
///
/// When `cursor` is `None`, returns the most recent page. Otherwise returns
/// rows strictly before `(is_pinned, updated_at_ms, id)` in DESC order. `limit`
/// is clamped to `[1, 500]` for safety. Logs an `info` line per call with the
/// row count and a `warn` per row with corrupt `skill_ids_json` (falls back
/// to `[]`).
///
/// `scope`: platform admin (`ListScope::All`) sees every user; otherwise only
/// conversations owned by that `session_user_id`.
pub fn load_metas_from_conn(
    conn: &Connection,
    scope: &ListScope,
    cursor: Option<MetaCursor>,
    limit: i64,
) -> Result<Vec<ConversationMeta>> {
    let limit = limit.clamp(1, 500);
    let filter_uid = scope.filter_uid();
    let cursor_pinned = cursor_pinned_from_conn(conn, cursor.as_ref())?;
    let mut stmt = conn.prepare(
        "SELECT id, title, created_at_ms, updated_at_ms, message_count, preview,
                skill_ids_json, tool_rounds_used,
                computer_monitor_id, project_id, workspace_root, workspace_user_set,
                workspace_inherit_disabled, lead_agent_id, performance_mode,
                session_user_id, is_pinned
         FROM conversations
         WHERE id NOT LIKE 'cron:%'
           AND id NOT LIKE 'webhook:%'
           AND id NOT LIKE 'cronjob-%'
           AND (?5 IS NULL OR session_user_id = ?5)
           AND (?1 IS NULL
             OR is_pinned < ?4
             OR (is_pinned = ?4
               AND (updated_at_ms < ?1
                 OR (updated_at_ms = ?1 AND id < ?2))))
         ORDER BY is_pinned DESC, updated_at_ms DESC, id DESC
         LIMIT ?3",
    )?;
    let (cur_ts, cur_id): (Option<i64>, Option<&str>) = match &cursor {
        Some((ts, id)) => (Some(*ts), Some(id.as_str())),
        None => (None, None),
    };
    let rows = stmt.query_map(
        params![cur_ts, cur_id, limit, cursor_pinned, filter_uid],
        |row| {
            Ok(MetaRow {
                id: row.get(0)?,
                title: row.get(1)?,
                created_at: row.get(2)?,
                updated_at: row.get(3)?,
                message_count: row.get::<_, i64>(4)? as u32,
                preview: row.get(5)?,
                skill_ids_json: row.get(6)?,
                tool_rounds_used: row.get(7)?,
                computer_monitor_id: row.get(8)?,
                project_id: row.get(9)?,
                workspace_root: row.get(10)?,
                workspace_user_set: row.get::<_, i64>(11)? != 0,
                workspace_inherit_disabled: row.get::<_, i64>(12)? != 0,
                lead_agent_id: row.get(13)?,
                performance_mode: row.get(14)?,
                session_user_id: row.get(15)?,
                is_pinned: row.get::<_, i64>(16)? != 0,
            })
        },
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(meta_from_row(row?)?);
    }
    log::info!(
        "conversation_store: load_metas scope={scope:?} cursor={:?} limit={} returned {} rows",
        cursor,
        limit,
        out.len()
    );
    Ok(out)
}

/// Load a single conversation meta row by id (O(log n) via the primary key).
/// Use this instead of `load_all_from_conn` when only one conversation is
/// needed (e.g. the chat-send persist hooks), so message deserialization is
/// avoided entirely.
pub fn load_meta_from_conn(conn: &Connection, id: &str) -> Result<Option<ConversationMeta>> {
    let r = conn
        .query_row(
            "SELECT id, title, created_at_ms, updated_at_ms, message_count, preview,
                    skill_ids_json, tool_rounds_used,
                    computer_monitor_id, project_id, workspace_root, workspace_user_set,
                    workspace_inherit_disabled, lead_agent_id, performance_mode,
                    session_user_id, is_pinned
             FROM conversations WHERE id = ?1",
            params![id],
            |row| {
                Ok(MetaRow {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    created_at: row.get(2)?,
                    updated_at: row.get(3)?,
                    message_count: row.get::<_, i64>(4)? as u32,
                    preview: row.get(5)?,
                    skill_ids_json: row.get(6)?,
                    tool_rounds_used: row.get(7)?,
                    computer_monitor_id: row.get(8)?,
                    project_id: row.get(9)?,
                    workspace_root: row.get(10)?,
                    workspace_user_set: row.get::<_, i64>(11)? != 0,
                    workspace_inherit_disabled: row.get::<_, i64>(12)? != 0,
                    lead_agent_id: row.get(13)?,
                    performance_mode: row.get(14)?,
                    session_user_id: row.get(15)?,
                    is_pinned: row.get::<_, i64>(16)? != 0,
                })
            },
        )
        .optional()?;
    let Some(r) = r else { return Ok(None) };
    let skill_ids: Vec<String> = match serde_json::from_str(&r.skill_ids_json) {
        Ok(v) => v,
        Err(e) => {
            log::warn!(
                "conversation_store: skip corrupt skill_ids_json for {}: {e}",
                r.id
            );
            Vec::new()
        }
    };
    Ok(Some(ConversationMeta {
        id: r.id,
        title: r.title,
        created_at: r.created_at,
        updated_at: r.updated_at,
        is_pinned: r.is_pinned,
        skill_ids,
        tool_rounds_used: r.tool_rounds_used,
        computer_monitor_id: r.computer_monitor_id,
        project_id: r.project_id,
        workspace_root: r.workspace_root,
        workspace_user_set: r.workspace_user_set,
        workspace_inherit_disabled: r.workspace_inherit_disabled,
        lead_agent_id: r.lead_agent_id,
        performance_mode: r.performance_mode,
        message_count: r.message_count,
        preview: r.preview,
        session_user_id: r.session_user_id,
    }))
}

/// Return all conversation ids (cheap; avoids loading messages). Used by save
/// paths to snapshot pre-write ids for deletion detection.
pub fn list_all_ids_from_conn(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT id FROM conversations")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    log::debug!(
        "conversation_store: list_all_ids returned {} ids",
        out.len()
    );
    Ok(out)
}

/// Return the most-recently-updated `workspace_root` among conversations other
/// than `exclude_id` with a non-empty workspace. Used by workspace inheritance
/// without loading any messages.
pub fn latest_other_workspace_root_from_conn(
    conn: &Connection,
    exclude_id: &str,
) -> Result<Option<String>> {
    let root: Option<String> = conn
        .query_row(
            "SELECT workspace_root FROM conversations
             WHERE id != ?1 AND workspace_root != ''
             ORDER BY updated_at_ms DESC, id DESC
             LIMIT 1",
            params![exclude_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(root.filter(|s| !s.trim().is_empty()))
}

struct MetaRow {
    id: String,
    title: String,
    created_at: i64,
    updated_at: i64,
    message_count: u32,
    preview: String,
    skill_ids_json: String,
    tool_rounds_used: u32,
    computer_monitor_id: Option<String>,
    project_id: Option<String>,
    workspace_root: String,
    workspace_user_set: bool,
    workspace_inherit_disabled: bool,
    lead_agent_id: String,
    performance_mode: Option<String>,
    session_user_id: String,
    is_pinned: bool,
}

fn meta_from_row(r: MetaRow) -> Result<ConversationMeta> {
    let skill_ids = match serde_json::from_str(&r.skill_ids_json) {
        Ok(v) => v,
        Err(e) => {
            log::warn!(
                "conversation_store: skip corrupt skill_ids_json for {}: {e}",
                r.id
            );
            Vec::new()
        }
    };
    Ok(ConversationMeta {
        id: r.id,
        title: r.title,
        created_at: r.created_at,
        updated_at: r.updated_at,
        is_pinned: r.is_pinned,
        skill_ids,
        tool_rounds_used: r.tool_rounds_used,
        computer_monitor_id: r.computer_monitor_id,
        project_id: r.project_id,
        workspace_root: r.workspace_root,
        workspace_user_set: r.workspace_user_set,
        workspace_inherit_disabled: r.workspace_inherit_disabled,
        lead_agent_id: r.lead_agent_id,
        performance_mode: r.performance_mode,
        message_count: r.message_count,
        preview: r.preview,
        session_user_id: r.session_user_id,
    })
}

pub fn replace_all_in_conn(conn: &Connection, list: &[Conversation]) -> Result<()> {
    for conv in list {
        upsert_conversation(conn, conv, true)?;
    }
    Ok(())
}

pub fn upsert_conversation(
    conn: &Connection,
    conv: &Conversation,
    replace_messages: bool,
) -> Result<bool> {
    let unchanged = conn
        .query_row(
            "SELECT updated_at_ms, message_count FROM conversations WHERE id = ?1",
            params![conv.id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?;
    if unchanged == Some((conv.updated_at, conv.messages.len() as i64)) {
        mint_lead_agent_instance_if_empty(conn, &conv.id)?;
        return Ok(false);
    }

    let preview = conversation_preview(&conv.messages);
    let skill_ids_json = serde_json::to_string(&conv.skill_ids)?;
    conn.execute(
        "INSERT INTO conversations (
           id, title, created_at_ms, updated_at_ms, message_count, preview,
           skill_ids_json, tool_rounds_used,
           computer_monitor_id, project_id, workspace_root, workspace_user_set, workspace_inherit_disabled,
           lead_agent_id, performance_mode, session_user_id, is_pinned
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
         ON CONFLICT(id) DO UPDATE SET
           title = excluded.title,
           created_at_ms = excluded.created_at_ms,
           updated_at_ms = excluded.updated_at_ms,
           preview = excluded.preview,
           skill_ids_json = excluded.skill_ids_json,
           tool_rounds_used = excluded.tool_rounds_used,
           computer_monitor_id = excluded.computer_monitor_id,
           project_id = excluded.project_id,
           workspace_root = excluded.workspace_root,
           workspace_user_set = excluded.workspace_user_set,
           workspace_inherit_disabled = excluded.workspace_inherit_disabled,
           lead_agent_id = excluded.lead_agent_id,
           performance_mode = excluded.performance_mode,
           session_user_id = CASE
             WHEN trim(excluded.session_user_id) != '' THEN excluded.session_user_id
             ELSE conversations.session_user_id
           END,
           is_pinned = excluded.is_pinned",
        params![
            conv.id,
            conv.title,
            conv.created_at,
            conv.updated_at,
            // `message_count` is trigger-maintained (`messages_count_ai/ad`);
            // the row starts empty and the INSERT loop below counts itself in.
            0i64,
            preview,
            skill_ids_json,
            conv.tool_rounds_used,
            conv.computer_monitor_id,
            conv.project_id,
            conv.workspace_root,
            i64::from(conv.workspace_user_set),
            i64::from(conv.workspace_inherit_disabled),
            conv.lead_agent_id,
            conv.performance_mode,
            conv.session_user_id,
            i64::from(conv.is_pinned),
        ],
    )?;
    mint_lead_agent_instance_if_empty(conn, &conv.id)?;

    if replace_messages {
        let milestones = snapshot_message_milestones(conn, &conv.id)?;
        conn.execute(
            "DELETE FROM messages WHERE conversation_id = ?1",
            params![conv.id],
        )?;
        for (pos, msg) in conv.messages.iter().enumerate() {
            let stamped;
            let msg = if let Some(owned) = stamp_new_lead_message(conn, &conv.id, msg)? {
                stamped = owned;
                &stamped
            } else {
                msg
            };
            let content = message_index_content(msg);
            let payload = msg.to_store_payload_json()?;
            conn.execute(
                "INSERT INTO messages (
                   conversation_id, message_id, role, content, payload, created_at_ms, position,
                   is_system_generated, context_included, tool_name, agent_instance_id, is_scoped,
                   origin
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                params![
                    conv.id,
                    msg.id,
                    role_str(&msg.role),
                    content,
                    payload,
                    msg.created_at,
                    pos as i64,
                    i64::from(is_system_generated_user_message(msg)),
                    context_included_column_value(msg),
                    persist_tool_name(msg),
                    persist_agent_instance_id(msg),
                    is_scoped_column_value(msg),
                    origin_column_value(msg),
                ],
            )?;
        }
        restore_message_milestones(conn, &conv.id, &milestones)?;
    }
    Ok(true)
}

pub fn message_index_content(msg: &ChatMessage) -> String {
    let base = match msg.role {
        Role::System => String::new(),
        Role::User | Role::Assistant => msg.content.trim().to_string(),
        Role::Tool => {
            let c = msg.content.trim();
            if c.is_empty() {
                String::new()
            } else if is_session_recall_tool_name(msg.tool_name.as_deref()) {
                let base = msg
                    .tool_name
                    .as_deref()
                    .map(tool_name_base)
                    .unwrap_or("session_search");
                if base == "session_read" {
                    SESSION_READ_INDEX_STUB.to_string()
                } else {
                    SESSION_SEARCH_INDEX_STUB.to_string()
                }
            } else {
                format!("[tool] {c}")
            }
        }
    };
    append_attachment_index_suffix(base, msg)
}

fn append_attachment_index_suffix(mut base: String, msg: &ChatMessage) -> String {
    let Some(atts) = msg.attachments.as_ref() else {
        return base;
    };
    for att in atts {
        let name = att.file_name.trim();
        let kind = att.kind.trim();
        if kind.is_empty() && name.is_empty() {
            continue;
        }
        let token = if name.is_empty() {
            format!("[attachment {kind}]")
        } else {
            format!("[attachment {kind} {name}]")
        };
        if base.is_empty() {
            base = token;
        } else {
            base.push(' ');
            base.push_str(&token);
        }
    }
    base
}

pub fn conversation_preview(messages: &[ChatMessage]) -> String {
    for msg in messages {
        if crate::models::is_scoped_sub_message(msg) {
            continue;
        }
        if matches!(msg.role, Role::User) {
            // 气泡展示原文优先（`<skill>` 注入块不进预览）。
            if let Some(bubble) = msg
                .ui_bindings
                .as_ref()
                .and_then(|b| b.bubble_text.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return truncate_chars(bubble, 160);
            }
            let content = crate::skills::inject::strip_trailing_skill_blocks(&msg.content);
            let t = content.trim();
            if !t.is_empty() {
                return truncate_chars(t, 160);
            }
        }
    }
    for msg in messages {
        if crate::models::is_scoped_sub_message(msg) {
            continue;
        }
        if matches!(msg.role, Role::Assistant) {
            let t = msg.content.trim();
            if !t.is_empty() {
                return truncate_chars(t, 160);
            }
        }
    }
    String::new()
}

pub(crate) fn truncate_chars(s: &str, max: usize) -> String {
    crate::text_util::truncate_chars_fit(s, max)
}

pub(crate) fn role_str(role: &Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

/// Test-only helper used by [`ConversationStore::save_all`] (test convenience
/// write path). Production deletion is explicit per-conversation.
#[cfg(test)]
pub fn delete_conversations_not_in(conn: &Connection, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let placeholders = (0..ids.len())
        .map(|i| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("DELETE FROM conversations WHERE id NOT IN ({placeholders})");
    let params: Vec<&dyn rusqlite::ToSql> = ids.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
    conn.execute(&sql, params.as_slice())?;
    Ok(())
}

/// Delete a single conversation row by id. Associated messages are removed
/// via the `messages.conversation_id` foreign-key `ON DELETE CASCADE`.
pub fn delete_conversation_from_conn(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM conversations WHERE id = ?1", params![id])?;
    Ok(())
}

#[cfg(test)]
pub fn sample_conv(id: &str, title: &str, user_text: &str) -> Conversation {
    Conversation {
        id: id.to_string(),
        title: title.to_string(),
        created_at: 1_700_000_000_000,
        updated_at: 1_700_000_100_000,
        is_pinned: false,
        messages: vec![
            msg("msg_u1", Role::User, user_text, 1_700_000_000_000),
            msg(
                "msg_a1",
                Role::Assistant,
                "Acknowledged.",
                1_700_000_001_000,
            ),
        ],
        skill_ids: vec![],
        tool_rounds_used: 0,
        computer_monitor_id: None,
        project_id: None,
        workspace_root: String::new(),
        workspace_user_set: false,
        workspace_inherit_disabled: false,
        lead_agent_id: crate::agents::DEFAULT_LEAD_AGENT_ID.to_string(),
        performance_mode: None,
        session_user_id: String::new(),
    }
}

#[cfg(test)]
pub fn msg(id: &str, role: Role, content: &str, created_at: i64) -> ChatMessage {
    ChatMessage {
        turn_elapsed_ms: None,
        id: id.into(),
        role,
        content: content.into(),
        status: "done".into(),
        created_at,
        tool_calls: None,
        tool_call_id: None,
        tool_name: None,
        error_message: None,
        reasoning: None,
        thoughts: None,
        headline: None,
        raw_content: None,
        tool_raw_output: None,
        agent_id: None,
        agent_instance_id: None,
        agent_name: None,
        agent_trace: None,
        images_base64: None,
        image_slot_labels: None,
        computer_round_screen_rel_path: None,
        ui_bindings: None,
        context_state: None,
        attachments: None,
        anchor_message_id: None,
        trace_id: None,
        task_id: None,
        spawn_depth: None,
        agent_chain: None,
    }
}

pub fn get_last_lead_prompt_tokens_from_conn(
    conn: &Connection,
    conversation_id: &str,
) -> Result<Option<u32>> {
    let value: Option<i64> = conn
        .query_row(
            "SELECT last_lead_prompt_tokens FROM conversations WHERE id = ?1",
            params![conversation_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(value.filter(|&v| v > 0).map(|v| v as u32))
}

pub fn set_last_lead_prompt_tokens_in_conn(
    conn: &Connection,
    conversation_id: &str,
    prompt_tokens: Option<u32>,
) -> Result<()> {
    let value: Option<i64> = prompt_tokens.map(|v| v as i64);
    let n = conn.execute(
        "UPDATE conversations SET last_lead_prompt_tokens = ?2 WHERE id = ?1",
        params![conversation_id, value],
    )?;
    if n == 0 {
        log::warn!(
            "conversation_store: set_last_lead_prompt_tokens skipped missing conversation_id={conversation_id}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod message_index_tests {
    use super::*;
    use crate::models::{MediaAttachment, Role};

    #[test]
    fn index_includes_attachment_tokens_when_content_empty() {
        let mut msg = msg("m1", Role::User, "", 0);
        msg.attachments = Some(vec![MediaAttachment {
            id: "a1".into(),
            kind: "image".into(),
            mime_type: "image/jpeg".into(),
            file_name: "id-card.jpg".into(),
            size_bytes: 1,
            storage_rel_path: None,
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        }]);
        assert_eq!(
            message_index_content(&msg),
            "[attachment image id-card.jpg]"
        );
    }

    #[test]
    fn session_search_tool_indexes_as_stub_not_body() {
        let dump = r#"{"success":true,"mode":"discovery","query":"发票","results":[],"count":0}"#;
        let mut tool = msg("t1", Role::Tool, dump, 0);
        tool.tool_name = Some("session_search".into());
        assert_eq!(message_index_content(&tool), SESSION_SEARCH_INDEX_STUB);
        assert!(is_session_search_tool_body(dump));
        assert!(is_session_search_tool_body(&format!("[tool] {dump}")));
        assert!(!is_session_search_tool_body(
            r#"{"exitCode":0,"success":true,"stdout":"ok"}"#
        ));
        let sorted_keys = format!(
            r#"{{"count":1,"mode":"discovery","query":"q","results":[{{"content":"{}"}}],"success":true}}"#,
            "x".repeat(8_000)
        );
        assert!(is_session_search_tool_body(&sorted_keys));
        let other = msg("t2", Role::Tool, r#"{"exitCode":0}"#, 0);
        assert!(message_index_content(&other).starts_with("[tool] "));
        assert!(is_session_search_tool_name(Some("session_search")));
        assert!(is_session_search_tool_name(Some("mcp.session_search")));
        assert!(is_session_search_tool_name(Some("session_read")));
        assert!(is_session_search_tool_name(Some("mcp.session_read")));
        assert!(!is_session_search_tool_name(Some("file_read")));
        assert!(!is_session_search_tool_name(None));
        let mut named = msg("t3", Role::Tool, r#"{"exitCode":0}"#, 0);
        named.tool_name = Some("plugin.session_search".into());
        assert_eq!(persist_tool_name(&named).as_deref(), Some("session_search"));
    }
}

#[cfg(test)]
mod interrupted_message_tests {
    use super::*;

    fn tc(id: &str, name: &str, status: &str, result: Option<&str>) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: "{}".into(),
            status: status.into(),
            result: result.map(str::to_string),
            error: None,
            duration_ms: None,
            risk_level: None,
            display_label: None,
            display_summary: None,
            resolved_arguments: None,
        }
    }

    #[test]
    fn finalize_clears_streaming_and_in_flight_tools() {
        let mut m = msg("a1", Role::Assistant, "partial", 0);
        m.status = "streaming".into();
        m.tool_calls = Some(vec![
            tc("t1", "ask_user", "pending", None),
            tc(
                "t2",
                "run_subagent",
                "running",
                Some(r#"{"jobId":"job-1","kind":"subagent","status":"running"}"#),
            ),
            tc(
                "t3",
                "run_subagent",
                "pending",
                Some(r#"{"jobId":"job-2","kind":"subagent","status":"completed"}"#),
            ),
            tc("t4", "file_write", "pending_approval", None),
        ]);
        assert!(finalize_interrupted_assistant_message(&mut m));
        assert_eq!(m.status, "done");
        let tcs = m.tool_calls.as_ref().unwrap();
        assert_eq!(tcs[0].status, "failed");
        assert_eq!(tcs[0].error.as_deref(), Some("interrupted"));
        assert_eq!(tcs[1].status, "failed");
        assert_eq!(tcs[1].error.as_deref(), Some("interrupted"));
        assert_eq!(tcs[2].status, "success");
        assert_eq!(tcs[3].status, "rejected");
    }

    #[test]
    fn finalize_leaves_finished_message_untouched() {
        let mut m = msg("a2", Role::Assistant, "ok", 0);
        m.tool_calls = Some(vec![tc("t1", "file_read", "success", Some("done"))]);
        assert!(!finalize_interrupted_assistant_message(&mut m));
        assert_eq!(m.status, "done");
    }
}
