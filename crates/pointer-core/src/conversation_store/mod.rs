//! Canonical SQLite conversation store (Hermes-style) with embedded FTS search.

mod agent_recall;
pub mod app_secrets;
pub mod attachments;
mod background_host_merge;
mod cjk_fts;
pub mod cron_jobs;
mod db;
pub mod im_session;
mod message_page;
mod migrate;
pub mod origin;
mod persist;
pub mod runs;
mod search;
mod session_user;
#[cfg(test)]
mod tests;
pub mod webhook_sources;
mod write;

pub use message_page::{
    load_messages_page, LoadMessagesPageOpts, MessagePage, DEFAULT_MESSAGE_PAGE_TURNS,
};
pub use persist::mint_lead_agent_instance_if_empty;
pub use write::AppendedMessageRow;

pub use session_user::{normalize_session_user_id, ListScope};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use crate::host::app_data;
use crate::models::{
    ChatMessage, Conversation, ConversationMeta, ConversationOutlineItem, ConversationSearchHit,
    Project, ProjectCreationResult, ProjectCursor, ProjectPage,
};

const DB_FILE: &str = "conversations.db";
const SCHEMA_VERSION: i32 = 28;

static GLOBAL: OnceLock<Arc<ConversationStore>> = OnceLock::new();

pub fn conversation_preview(messages: &[ChatMessage]) -> String {
    persist::conversation_preview(messages)
}

/// One finished turn from the legacy frontend `pointer.chat.turn-elapsed.v1`
/// blob: the anchor user message plus the span measured for it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnElapsedBackfillEntry {
    pub conversation_id: String,
    pub message_id: String,
    pub elapsed_ms: i64,
}

/// Outcome of [`ConversationStore::backfill_turn_elapsed_ms`].
///
/// `skipped` counts rows that were missing or already had a span — the two are
/// not distinguished, because a second lookup per entry would double the cost
/// of a one-shot migration for no product decision.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnElapsedBackfillReport {
    pub received: usize,
    pub updated: usize,
    pub skipped: usize,
    pub already_done: bool,
    pub duration_ms: u64,
}

fn normalize_turn_elapsed_entries(
    entries: Vec<TurnElapsedBackfillEntry>,
) -> Vec<TurnElapsedBackfillEntry> {
    let mut seen = std::collections::HashSet::new();
    let mut normalized = Vec::with_capacity(entries.len());
    for entry in entries {
        let conversation_id = entry.conversation_id.trim();
        let message_id = entry.message_id.trim();
        if conversation_id.is_empty() || message_id.is_empty() {
            continue;
        }
        if !seen.insert((conversation_id.to_string(), message_id.to_string())) {
            continue;
        }
        normalized.push(TurnElapsedBackfillEntry {
            conversation_id: conversation_id.to_string(),
            message_id: message_id.to_string(),
            elapsed_ms: entry.elapsed_ms.max(0),
        });
    }
    normalized
}

pub struct ConversationStore {
    db: db::DbHandle,
}

impl ConversationStore {
    pub fn open_default() -> Result<Arc<Self>> {
        let path = app_data()?.join(DB_FILE);
        let store = Self::open(path).map(Arc::new)?;
        // Detached: startup only pays one `store_meta` primary-key read. The
        // repair itself runs chunked in the background (no-op once flagged).
        store.spawn_message_count_backfill();
        // Historical leftover streaming rows are repaired off the startup path.
        // The stamp on `runs.error` is permanent, so scanning those conversations
        // on every launch re-reads hundreds of MB of JSON in multi-GB stores.
        store.spawn_historical_interrupted_message_repair();
        Ok(store)
    }

    pub fn open(path: PathBuf) -> Result<Self> {
        // 测试进程会并发打开同一个库；`sqlite3_auto_extension` 的 cjk 扩展在
        // `sqlite3_open` 内部读 schema，撞上别人的 `init_schema` 写锁就报
        // `cannot get fts5_api pointer`。生产只有一个 `GLOBAL` 连接，不会并发。
        #[cfg(test)]
        let _serialize = crate::test_support::sqlite_open_lock();
        cjk_fts::ensure_registered()?;
        let db = db::DbHandle::open(&path)?;
        db.with_conn(|conn| {
            init_schema(conn)?;
            ensure_fts_schema(conn)?;
            // Runs after the FTS schema so a rebuild/creation above is already
            // in place; on an existing DB this only upgrades the trigger DDL.
            ensure_messages_au_trigger(conn)
        })?;
        let store = Self { db };
        let canonical = app_data()?.join(DB_FILE);
        if path == canonical {
            let json_path = migrate::default_json_path()?;
            store.db.with_conn(|conn| {
                migrate::migrate_json_if_needed(conn, &json_path)?;
                migrate::migrate_channel_histories_if_needed(conn)?;
                Ok(())
            })?;
        }
        log::info!("conversation_store: opened {}", path.display());
        Ok(store)
    }

    pub fn load_all(&self) -> Result<Vec<Conversation>> {
        self.db.with_conn(|conn| persist::load_all_from_conn(conn))
    }

    pub fn load_messages(&self, conversation_id: &str) -> Result<Vec<ChatMessage>> {
        self.db
            .with_conn(|conn| persist::load_messages(conn, conversation_id))
    }

    /// One transcript row. Prefer this over [`Self::load_messages`] when patching a single id.
    pub fn load_message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<ChatMessage>> {
        self.db
            .with_conn(|conn| persist::load_message_by_id(conn, conversation_id, message_id))
    }

    /// Tool result row for `toolCallId`, earliest position first.
    pub fn load_tool_message_by_call_id(
        &self,
        conversation_id: &str,
        tool_call_id: &str,
    ) -> Result<Option<ChatMessage>> {
        self.db.with_conn(|conn| {
            persist::load_tool_message_by_call_id(conn, conversation_id, tool_call_id)
        })
    }

    /// First tool row whose stored `content` contains `needle`.
    pub fn load_first_tool_message_containing(
        &self,
        conversation_id: &str,
        needle: &str,
    ) -> Result<Option<ChatMessage>> {
        self.db.with_conn(|conn| {
            persist::load_first_tool_message_containing(conn, conversation_id, needle)
        })
    }

    /// First assistant row that issued `tool_name` with `tool_call_id`.
    pub fn load_assistant_message_with_tool_call(
        &self,
        conversation_id: &str,
        tool_call_id: &str,
        tool_name: &str,
    ) -> Result<Option<ChatMessage>> {
        self.db.with_conn(|conn| {
            persist::load_assistant_message_with_tool_call(
                conn,
                conversation_id,
                tool_call_id,
                tool_name,
            )
        })
    }

    /// Lead user turn ids after `turn_id` (no full payload deserialize).
    pub fn load_subsequent_lead_turn_ids(
        &self,
        conversation_id: &str,
        turn_id: &str,
    ) -> Result<Vec<String>> {
        self.db.with_conn(|conn| {
            persist::load_subsequent_lead_turn_ids(conn, conversation_id, turn_id)
        })
    }

    /// Latest real lead user message id. Skips scoped and synthetic user rows.
    pub fn load_latest_real_lead_user_message_id(
        &self,
        conversation_id: &str,
    ) -> Result<Option<String>> {
        self.db
            .with_conn(|conn| persist::load_latest_real_lead_user_message_id(conn, conversation_id))
    }

    /// Last non-empty assistant `content` (not `rawContent`).
    pub fn load_last_assistant_content(&self, conversation_id: &str) -> Result<Option<String>> {
        self.db
            .with_conn(|conn| persist::load_last_assistant_content(conn, conversation_id))
    }

    /// Last assistant body for outbound delivery: `rawContent`, then `content`.
    pub fn load_last_assistant_outbound_text(
        &self,
        conversation_id: &str,
    ) -> Result<Option<String>> {
        self.db
            .with_conn(|conn| persist::load_last_assistant_outbound_text(conn, conversation_id))
    }

    /// Newest user attachment whose payload contains `needle` or `alt_needle`.
    pub fn find_user_attachment(
        &self,
        conversation_id: &str,
        needle: &str,
        alt_needle: &str,
        matches: impl Fn(&crate::models::MediaAttachment) -> bool,
    ) -> Result<Option<crate::models::MediaAttachment>> {
        self.db.with_conn(|conn| {
            persist::find_user_attachment(conn, conversation_id, needle, alt_needle, matches)
        })
    }

    /// Recent user attachments, newest first, until `min_count`.
    pub fn load_recent_user_attachments(
        &self,
        conversation_id: &str,
        min_count: usize,
    ) -> Result<Vec<crate::models::MediaAttachment>> {
        self.db.with_conn(|conn| {
            persist::load_recent_user_attachments(conn, conversation_id, min_count)
        })
    }

    pub fn attachments_get(&self, id: &str) -> Result<Option<attachments::AttachmentRecord>> {
        self.db.with_conn(|conn| attachments::get(conn, id))
    }

    pub fn attachments_upsert(&self, record: &attachments::AttachmentRecord) -> Result<()> {
        self.db
            .execute_write(|conn| attachments::upsert(conn, record))
    }

    pub fn attachments_list_by_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<attachments::AttachmentRecord>> {
        self.db
            .with_conn(|conn| attachments::list_by_conversation(conn, conversation_id))
    }

    pub fn attachments_list_by_owner_user(
        &self,
        owner_user_id: &str,
    ) -> Result<Vec<attachments::AttachmentRecord>> {
        self.db
            .with_conn(|conn| attachments::list_by_owner_user(conn, owner_user_id))
    }

    pub fn attachments_delete(&self, id: &str) -> Result<bool> {
        self.db.execute_write(|conn| attachments::delete(conn, id))
    }

    pub fn attachments_delete_by_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<attachments::AttachmentRecord>> {
        self.db
            .execute_write(|conn| attachments::delete_by_conversation(conn, conversation_id))
    }

    /// Full DB row count plus lead LLM working-set messages (`included`, non-scoped).
    pub fn load_lead_working_messages(
        &self,
        conversation_id: &str,
    ) -> Result<(Vec<ChatMessage>, u32)> {
        self.db
            .with_conn(|conn| persist::load_lead_working_messages(conn, conversation_id))
    }

    /// Turn-windowed messages for UI hydration (`limit_turns` / `before` / `around`).
    pub fn load_messages_page(
        &self,
        conversation_id: &str,
        opts: &LoadMessagesPageOpts,
    ) -> Result<MessagePage> {
        self.db
            .with_conn(|conn| load_messages_page(conn, conversation_id, opts))
    }

    /// Scoped sub-agent transcript rows for one trace (on-demand UI expand).
    pub fn load_scoped_sub_messages_for_trace(
        &self,
        conversation_id: &str,
        anchor_message_id: &str,
        trace_id: &str,
        agent_instance_id: Option<&str>,
    ) -> Result<Vec<ChatMessage>> {
        self.db.with_conn(|conn| {
            persist::load_scoped_sub_messages_for_trace(
                conn,
                conversation_id,
                anchor_message_id,
                trace_id,
                agent_instance_id,
            )
        })
    }

    /// Replace `payload.agentTrace` on one message without rewriting the rest of the row.
    pub fn patch_message_agent_trace(
        &self,
        conversation_id: &str,
        message_id: &str,
        agent_trace_json: &str,
    ) -> Result<usize> {
        self.db.with_conn(|conn| {
            persist::patch_agent_trace_json(conn, conversation_id, message_id, agent_trace_json)
        })
    }

    /// Cursor-paginated meta-only list (no messages). Sort order is
    /// `(is_pinned DESC, updated_at_ms DESC, id DESC)`. Pass `None` for the first page.
    pub fn load_metas(
        &self,
        scope: &ListScope,
        cursor: Option<persist::MetaCursor>,
        limit: i64,
    ) -> Result<Vec<ConversationMeta>> {
        self.db
            .with_conn(|conn| persist::load_metas_from_conn(conn, scope, cursor, limit))
    }

    /// Load one conversation's meta by id (no messages). O(log n) via PK.
    pub fn load_meta(&self, id: &str) -> Result<Option<ConversationMeta>> {
        self.db
            .with_conn(|conn| persist::load_meta_from_conn(conn, id))
    }

    pub fn load_projects(
        &self,
        scope: &ListScope,
        cursor: Option<ProjectCursor>,
        limit: i64,
    ) -> Result<ProjectPage> {
        self.db
            .with_conn(|conn| persist::load_project_page_from_conn(conn, scope, cursor, limit))
    }

    pub fn load_sidebar_projects(&self, scope: &ListScope) -> Result<Vec<Project>> {
        self.db
            .with_conn(|conn| persist::load_sidebar_projects_from_conn(conn, scope))
    }

    pub fn load_project(&self, id: &str, scope: &ListScope) -> Result<Option<Project>> {
        self.db
            .with_conn(|conn| persist::load_project_from_conn(conn, id, scope))
    }

    pub fn load_project_metas(
        &self,
        project_id: &str,
        scope: &ListScope,
        cursor: Option<persist::MetaCursor>,
        limit: i64,
    ) -> Result<Vec<ConversationMeta>> {
        self.db.with_conn(|conn| {
            if persist::load_project_from_conn(conn, project_id, scope)?.is_none() {
                anyhow::bail!("project not found");
            }
            // Project conversations: admin sees all under the project; user scope
            // still filters by session_user_id so mixed-owner legacy rows stay hidden.
            persist::load_project_metas_from_conn(conn, project_id, scope, cursor, limit)
        })
    }

    pub fn create_project(
        &self,
        name: &str,
        workspace_root: &str,
        session_user_id: &str,
    ) -> Result<ProjectCreationResult> {
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("project name is required");
        }
        let workspace_root = normalize_workspace_root(workspace_root);
        if workspace_root.is_empty() {
            anyhow::bail!("project workspace root is required");
        }
        let uid = session_user::normalize_session_user_id(session_user_id).to_string();
        let now = chrono::Utc::now().timestamp_millis();
        let project = Project {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            workspace_root: workspace_root.clone(),
            is_default: false,
            is_pinned: false,
            is_archived: false,
            created_at: now,
            updated_at: now,
            last_activity_at: now,
            session_user_id: uid.clone(),
        };
        let mut result = self.db.execute_write(|conn| {
            let existing = conn
                .query_row(
                    "SELECT id, name, workspace_root, is_default, is_pinned, is_archived,
                            created_at_ms, updated_at_ms, session_user_id
                     FROM projects
                     WHERE session_user_id = ?1
                       AND rtrim(trim(workspace_root), '/\\') = ?2
                     ORDER BY is_archived ASC, updated_at_ms DESC, id DESC
                     LIMIT 1",
                    params![uid, workspace_root],
                    project_from_row,
                )
                .optional()?;
            if let Some(existing) = existing {
                return Ok(ProjectCreationResult {
                    project: existing,
                    reused_existing: true,
                });
            }
            conn.execute(
                "INSERT INTO projects (id, name, workspace_root, is_default, is_pinned, is_archived,
                                      created_at_ms, updated_at_ms, session_user_id)
                 VALUES (?1, ?2, ?3, 0, 0, 0, ?4, ?4, ?5)",
                params![
                    project.id,
                    project.name,
                    project.workspace_root,
                    now,
                    uid
                ],
            )?;
            Ok(ProjectCreationResult {
                project: project.clone(),
                reused_existing: false,
            })
        })?;
        if result.reused_existing {
            let scope = ListScope::User(uid.clone());
            if let Some(project) = self.db.with_conn(|conn| {
                persist::load_project_from_conn(conn, &result.project.id, &scope)
            })? {
                result.project = project;
            }
            log::info!(
                "conversation_store: reused project id={} session_user_id={uid}",
                result.project.id
            );
        } else {
            log::info!(
                "conversation_store: created project id={} session_user_id={uid}",
                result.project.id
            );
        }
        Ok(result)
    }

    pub fn update_project(
        &self,
        id: &str,
        session_user_id: &str,
        name: Option<&str>,
        workspace_root: Option<&str>,
        is_pinned: Option<bool>,
        is_archived: Option<bool>,
    ) -> Result<Project> {
        let uid = session_user::normalize_session_user_id(session_user_id).to_string();
        if is_archived == Some(true) {
            let is_default: Option<i64> = self.db.with_conn(|conn| {
                Ok(conn
                    .query_row(
                        "SELECT is_default FROM projects WHERE id = ?1 AND session_user_id = ?2",
                        params![id, uid],
                        |row| row.get(0),
                    )
                    .optional()?)
            })?;
            if is_default == Some(1) {
                anyhow::bail!("default project cannot be archived");
            }
            if is_default.is_none() {
                anyhow::bail!("project not found");
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        self.db.execute_write(|conn| {
            let changed = conn.execute(
                "UPDATE projects SET
                   name = COALESCE(?2, name), workspace_root = COALESCE(?3, workspace_root),
                   is_pinned = COALESCE(?4, is_pinned), is_archived = COALESCE(?5, is_archived),
                   updated_at_ms = ?6
                 WHERE id = ?1 AND session_user_id = ?7",
                params![
                    id,
                    name.map(str::trim),
                    workspace_root.map(str::trim),
                    is_pinned.map(i64::from),
                    is_archived.map(i64::from),
                    now,
                    uid
                ],
            )?;
            if changed == 0 {
                anyhow::bail!("project not found");
            }
            Ok(())
        })?;
        self.db.with_conn(|conn| {
            let scope = ListScope::User(uid);
            persist::load_project_from_conn(conn, id, &scope)?
                .ok_or_else(|| anyhow::anyhow!("project not found"))
        })
    }

    pub fn delete_project(&self, id: &str, session_user_id: &str) -> Result<()> {
        let uid = session_user::normalize_session_user_id(session_user_id).to_string();
        // Read before the rows are gone; best-effort so a query failure never
        // blocks the delete (an orphan tree is later cleaned by prune).
        let victims = self.project_conversation_workspaces(id).unwrap_or_default();
        self.db.execute_write(|conn| {
            let default: Option<i64> = conn
                .query_row(
                    "SELECT is_default FROM projects WHERE id = ?1 AND session_user_id = ?2",
                    params![id, uid],
                    |r| r.get(0),
                )
                .optional()?;
            match default {
                None => anyhow::bail!("project not found"),
                Some(v) if v != 0 => anyhow::bail!("default project cannot be deleted"),
                _ => {}
            }
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM conversations WHERE project_id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            // Project deletion is confirmed by the UI and intentionally removes
            // its conversations only. The workspace directory is never touched —
            // except a managed worktree created by this app for one of them.
            conn.execute(
                "DELETE FROM conversations WHERE project_id = ?1",
                params![id],
            )?;
            conn.execute(
                "DELETE FROM projects WHERE id = ?1 AND session_user_id = ?2",
                params![id, uid],
            )?;
            log::info!(
                "conversation_store: deleted project id={id} session_user_id={uid} conversations={count}"
            );
            Ok(())
        })?;
        for (conversation_id, workspace_root) in victims {
            remove_worktree_for_deleted_conversation(&conversation_id, &workspace_root);
        }
        Ok(())
    }

    /// Conversation ids and workspace roots owned by a project.
    ///
    /// Read before deleting the project: after the rows are gone there is no way
    /// to find the managed worktrees they were pointing at.
    fn project_conversation_workspaces(&self, project_id: &str) -> Result<Vec<(String, String)>> {
        self.db.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT id, workspace_root FROM conversations WHERE project_id = ?1")?;
            let rows = stmt.query_map(params![project_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Cheap list of all conversation ids (no message deserialization).
    pub fn list_all_ids(&self) -> Result<Vec<String>> {
        self.db
            .with_conn(|conn| persist::list_all_ids_from_conn(conn))
    }

    /// Most-recently-updated `workspace_root` among conversations other than
    /// `exclude_id` with a non-empty workspace. `None` when no candidate.
    pub fn latest_other_workspace_root(&self, exclude_id: &str) -> Result<Option<String>> {
        self.db
            .with_conn(|conn| persist::latest_other_workspace_root_from_conn(conn, exclude_id))
    }

    /// Last lead-agent LLM round `prompt_tokens` (API-reported, includes system/tools).
    pub fn get_last_lead_prompt_tokens(&self, conversation_id: &str) -> Result<Option<u32>> {
        self.db
            .with_conn(|conn| persist::get_last_lead_prompt_tokens_from_conn(conn, conversation_id))
    }

    pub fn set_last_lead_prompt_tokens(
        &self,
        conversation_id: &str,
        prompt_tokens: Option<u32>,
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            persist::set_last_lead_prompt_tokens_in_conn(conn, conversation_id, prompt_tokens)
        })
    }

    pub fn session_user_id(&self, conversation_id: &str) -> Result<String> {
        self.db
            .with_conn(|conn| session_user::session_user_id_in_conn(conn, conversation_id))
    }

    pub fn set_session_user_id(&self, conversation_id: &str, user_id: &str) -> Result<()> {
        self.db.execute_write(|conn| {
            session_user::set_session_user_id_in_conn(conn, conversation_id, user_id)
        })
    }

    /// Find the most recently active IM desktop conversation for a channel peer
    /// (`session_user_id` = peer). Used to mirror cron/IM deliveries into the
    /// same transcript the user will reply into (Feishu chat_id ≠ open_id).
    pub fn find_im_desktop_for_channel_peer(
        &self,
        channel: &str,
        account_id: &str,
        owner_segment: Option<&str>,
        peer_user_id: &str,
    ) -> Result<Option<(String, String)>> {
        self.db.with_conn(|conn| {
            session_user::find_im_desktop_for_channel_peer_in_conn(
                conn,
                channel,
                account_id,
                owner_segment,
                peer_user_id,
            )
        })
    }

    pub fn ensure_session_user_id(&self, conversation_id: &str, candidate: &str) -> Result<String> {
        self.db.execute_write(|conn| {
            session_user::ensure_session_user_id_in_conn(conn, conversation_id, candidate)
        })
    }

    /// Full-conversation import/upsert. **Test-only since 2026-08**: the legacy
    /// FE/server `save_conversations` API was removed (production logs never
    /// showed `save_all_legacy_import` after the append-migration). Unit tests
    /// still use this as a convenience write path.
    #[cfg(test)]
    pub fn save_all(&self, list: &[Conversation]) -> Result<()> {
        // Snapshot old IDs before the write so we can detect deletions.
        let old_ids: Vec<String> = self.list_all_ids().unwrap_or_default();
        let new_ids: Vec<String> = list.iter().map(|c| c.id.clone()).collect();
        let total_messages: usize = list.iter().map(|c| c.messages.len()).sum();
        log::info!(
            "conversation_store: save_all_test_only conversations={} total_messages={} deleted_absent={}",
            list.len(),
            total_messages,
            old_ids
                .iter()
                .filter(|id| !new_ids.contains(id))
                .count()
        );

        self.db.execute_write(|conn| {
            persist::delete_conversations_not_in(conn, &new_ids)?;
            let mut written = 0u32;
            for conv in list {
                if persist::upsert_conversation(conn, conv, true)? {
                    written += 1;
                }
            }
            if written > 0 {
                log::info!(
                    "conversation_store: save_all_test_only upserted {written}/{} conversations",
                    list.len()
                );
            }
            Ok(())
        })?;
        for id in &new_ids {
            crate::conversation_session::note_transcript_mutated(id);
        }
        for id in &old_ids {
            if !new_ids.contains(id) {
                crate::conversation_session::drop_conversation(id);
            }
        }

        // Clean up sandbox directories for deleted conversations.
        let deleted_ids: Vec<&str> = old_ids
            .iter()
            .filter(|id| !new_ids.contains(id))
            .map(|s| s.as_str())
            .collect();
        for id in &deleted_ids {
            if let Err(e) = crate::session_sandbox::SessionSandbox::cleanup_for_conversation(id) {
                log::warn!("session_sandbox cleanup failed for {id}: {e}");
            }
            crate::env::session_env::release(id);
        }

        Ok(())
    }

    /// P1: sync conversation shell fields only; messages are untouched.
    /// Pure upsert — does NOT delete conversations absent from `metas`.
    /// Deletion is handled explicitly via [`ConversationStore::delete_conversation`].
    pub fn save_meta_all(&self, metas: &[ConversationMeta]) -> Result<()> {
        self.save_meta_all_with_platform_user(metas, None)
    }

    /// Like [`Self::save_meta_all`], but binds empty `session_user_id` rows to
    /// `platform_user_id` when the desktop/web user is logged in.
    pub fn save_meta_all_with_platform_user(
        &self,
        metas: &[ConversationMeta],
        platform_user_id: Option<&str>,
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            if let Some(uid) = platform_user_id.filter(|s| !s.trim().is_empty()) {
                for meta in metas {
                    if let Err(e) =
                        session_user::ensure_session_user_id_in_conn(conn, &meta.id, uid)
                    {
                        log::warn!(
                            "session_user_id ensure on meta save failed conv={}: {e:#}",
                            meta.id
                        );
                    }
                }
            }
            write::save_meta_all_in_conn(conn, metas)?;
            // A first conversation learns the platform user id before its
            // workspace event arrives. Reconcile again on every meta save so
            // that first resolved sandbox becomes that user's default project
            // without requiring an application restart.
            if let Some(uid) = platform_user_id.filter(|s| !s.trim().is_empty()) {
                reconcile_default_project_for_user(conn, uid)?;
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Adopt the conversation owner's default project for a conversation that
    /// was created without a workspace (e.g. `POST /api/chat`).
    ///
    /// Writes both `workspace_root` (same form the UI stores) and `project_id`,
    /// so the sidebar workspace panel is never blank. Idempotent: a
    /// conversation that already has a workspace is left untouched, which makes
    /// this safe to call on every run start.
    ///
    /// Ownership comes from the conversation row's own `session_user_id` — pass
    /// that, never the signed-in viewer.
    pub fn adopt_default_project_if_unset(
        &self,
        conversation_id: &str,
        session_user_id: &str,
    ) -> Result<bool> {
        let uid = session_user::normalize_session_user_id(session_user_id);
        if uid.is_empty() {
            return Ok(false);
        }
        self.db.execute_write(|conn| {
            let unset: bool = conn
                .query_row(
                    "SELECT 1 FROM conversations
                     WHERE id = ?1
                       AND (workspace_root IS NULL OR trim(workspace_root) = '')
                       AND trim(session_user_id) = ?2
                     LIMIT 1",
                    params![conversation_id, uid],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !unset {
                return Ok(false);
            }
            let Some((project_id, display)) = ensure_default_project_for_user(conn, uid)? else {
                return Ok(false);
            };
            let updated = conn.execute(
                "UPDATE conversations SET workspace_root = ?2, project_id = ?1
                 WHERE id = ?3
                   AND (workspace_root IS NULL OR trim(workspace_root) = '')",
                params![project_id, display, conversation_id],
            )?;
            if updated > 0 {
                log::info!(
                    "conversation_store: adopted default workspace for conversation_id={conversation_id} \
                     session_user_id={uid} workspace={display}"
                );
            }
            Ok(updated > 0)
        })
    }

    /// Explicitly delete one conversation and its messages, and clean up its
    /// sandbox directory and managed worktree. Use this instead of relying on
    /// `save_meta_all` to diff against a (now paginated, incomplete) in-memory list.
    pub fn delete_conversation(&self, id: &str) -> Result<()> {
        // Read before the row is gone: the workspace path is the only handle we
        // have on the conversation's checkout.
        let workspace_root = self.workspace_root(id).unwrap_or_default();
        self.db
            .execute_write(|conn| persist::delete_conversation_from_conn(conn, id))?;
        crate::conversation_session::drop_conversation(id);
        log::info!("conversation_store: deleted conversation id={id}");
        if let Err(e) = crate::session_sandbox::SessionSandbox::cleanup_for_conversation(id) {
            log::warn!("session_sandbox cleanup failed for {id}: {e}");
        }
        // Conversation-scoped resources (console, desktop lease, execution ctx).
        crate::conversation_execution::release_conversation_resources(id);
        // 容器按绑定粒度处理：匿名会话（`c:`）销毁，登录用户（`u:`）只摘绑定，
        // 容器继续服务该用户的其他会话和后续会话。
        crate::env::session_env::release_for_deleted_conversation(id);
        remove_worktree_for_deleted_conversation(id, &workspace_root);
        Ok(())
    }

    /// P0: append messages not yet present in the DB.
    ///
    /// Crate-private: external crates must use [`crate::conversation_session`].
    pub(crate) fn append_missing_messages(
        &self,
        conversation_id: &str,
        messages: &[ChatMessage],
    ) -> Result<Vec<AppendedMessageRow>> {
        let appended = self.db.execute_write(|conn| {
            write::append_missing_messages_in_conn(conn, conversation_id, messages)
        })?;
        // Only a real write invalidates the working-set cache; re-reporting the
        // position of rows already on disk must stay a no-op.
        if appended.iter().any(|row| row.appended) {
            crate::conversation_session::note_transcript_mutated(conversation_id);
        }
        Ok(appended)
    }

    /// Drop transient rows (a failed turn's error card) from the transcript.
    ///
    /// Crate-private: external crates must use [`crate::conversation_session`].
    pub(crate) fn delete_messages(
        &self,
        conversation_id: &str,
        message_ids: &[String],
    ) -> Result<u32> {
        let deleted = self.db.execute_write(|conn| {
            write::delete_messages_in_conn(conn, conversation_id, message_ids)
        })?;
        if deleted > 0 {
            crate::conversation_session::note_transcript_mutated(conversation_id);
        }
        Ok(deleted)
    }

    /// Ensure a dedicated cron session row exists for a cron job. Creates the
    /// `cron:{job_id}` conversation meta with the given title on first fire.
    /// Cron sessions are isolated from the user's interactive sessions: they are
    /// excluded from the sidebar/pagination queries and are only reachable via
    /// the cron job management UI.
    pub fn ensure_cron_session(&self, conversation_id: &str, title: &str) -> Result<()> {
        self.db.execute_write(|conn| {
            write::ensure_conversation_row_with_title(conn, conversation_id, Some(title))
        })
    }

    /// Resolve the active webhook session for `:src` (daily rollover or per-delivery).
    pub fn resolve_webhook_ingress_session(
        &self,
        src: &str,
        delivery_id: Option<&str>,
    ) -> Result<String> {
        self.db.execute_write(|conn| {
            webhook_sources::resolve_ingress_session_id(
                conn,
                src,
                &chrono::Local::now(),
                delivery_id,
            )
        })
    }

    /// Record explicit webhook session id from multipart upload (keeps trigger aligned).
    pub fn adopt_webhook_upload_session(&self, src: &str, conversation_id: &str) -> Result<()> {
        self.db.execute_write(|conn| {
            webhook_sources::adopt_upload_session(conn, src, conversation_id, &chrono::Local::now())
        })
    }

    pub fn webhook_sources_get(
        &self,
        src: &str,
    ) -> Result<Option<webhook_sources::WebhookSourceRecord>> {
        self.db.with_conn(|conn| webhook_sources::get(conn, src))
    }

    pub fn webhook_sources_ensure_row(&self, src: &str) -> Result<()> {
        let now_ms = chrono::Local::now().timestamp_millis();
        self.db
            .with_conn(|conn| webhook_sources::ensure_row(conn, src, now_ms))
    }

    pub fn webhook_sources_delete(&self, src: &str) -> Result<bool> {
        self.db.with_conn(|conn| webhook_sources::delete(conn, src))
    }

    pub fn webhook_sources_set_auth_header_name(
        &self,
        src: &str,
        auth_header_name: Option<&str>,
    ) -> Result<()> {
        self.db
            .with_conn(|conn| webhook_sources::set_auth_header_name(conn, src, auth_header_name))
    }

    pub fn webhook_sources_auth_header_name(&self, src: &str) -> Result<Option<String>> {
        self.db
            .with_conn(|conn| webhook_sources::auth_header_name(conn, src))
    }

    pub fn webhook_sources_set_session_mode(
        &self,
        src: &str,
        mode: webhook_sources::WebhookSessionMode,
    ) -> Result<()> {
        self.db
            .with_conn(|conn| webhook_sources::set_session_mode(conn, src, mode))
    }

    pub fn webhook_sources_session_mode(
        &self,
        src: &str,
    ) -> Result<webhook_sources::WebhookSessionMode> {
        self.db
            .with_conn(|conn| webhook_sources::session_mode(conn, src))
    }

    pub(crate) fn upsert_message_no_refresh(
        &self,
        conversation_id: &str,
        msg: &ChatMessage,
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            write::upsert_message_no_refresh_in_conn(conn, conversation_id, msg)
        })?;
        crate::conversation_session::note_transcript_mutated(conversation_id);
        Ok(())
    }

    pub fn flush_conversation_meta(&self, conversation_id: &str, preview: &str) -> Result<()> {
        self.db.execute_write(|conn| {
            write::flush_conversation_meta_in_conn(conn, conversation_id, preview)
        })
    }

    pub fn message_count(&self, conversation_id: &str) -> Result<u32> {
        self.db
            .with_conn(|conn| write::stored_message_count_in_conn(conn, conversation_id))
    }

    /// `COUNT(*)` ground truth for one conversation.
    ///
    /// Verification channel only — the hot paths use [`Self::message_count`].
    pub fn verify_message_count(&self, conversation_id: &str) -> Result<u32> {
        self.db
            .with_conn(|conn| write::message_count_in_conn(conn, conversation_id))
    }

    /// Recompute `conversations.message_count` from `COUNT(*)` for one
    /// conversation and return the repaired value.
    ///
    /// Repair channel for drift (dropped trigger, out-of-band writer). Idempotent.
    pub fn repair_message_count(&self, conversation_id: &str) -> Result<u32> {
        self.db
            .execute_write(|conn| write::repair_message_count_in_conn(conn, conversation_id))
    }

    /// One-shot, idempotent repair of `conversations.message_count` for the whole
    /// database. Returns how many rows actually changed.
    ///
    /// Non-blocking by construction: a few conversations per write transaction
    /// with a pause in between, so a multi-GB store never sees one long
    /// `UPDATE … SELECT COUNT(*)` pass and startup never waits for it (see
    /// [`Self::spawn_message_count_backfill`]). Re-running is cheap and safe: the
    /// `store_meta` flag short-circuits it and an already-consistent row is not
    /// rewritten.
    pub fn backfill_message_counts_once(&self) -> Result<u32> {
        /// Conversations repaired per write transaction.
        const CHUNK: usize = 8;
        /// Pause between chunks so the single write connection stays responsive.
        const YIELD_MS: u64 = 20;
        let Some(ids) = self.db.with_conn(|conn| {
            if write::message_count_backfill_done_in_conn(conn)? {
                return Ok(None);
            }
            let mut stmt = conn.prepare("SELECT id FROM conversations")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            Ok(Some(rows.collect::<rusqlite::Result<Vec<String>>>()?))
        })?
        else {
            return Ok(0);
        };
        let total = ids.len();
        let mut repaired = 0u32;
        let mut chunks = ids.chunks(CHUNK).peekable();
        while let Some(chunk) = chunks.next() {
            repaired += self
                .db
                .execute_write(|conn| write::repair_message_counts_in_conn(conn, chunk))?;
            if chunks.peek().is_some() {
                std::thread::sleep(std::time::Duration::from_millis(YIELD_MS));
            }
        }
        self.db
            .execute_write(write::mark_message_count_backfill_done_in_conn)?;
        log::info!(
            "conversation_store: message_count backfill conversations={total} repaired={repaired}"
        );
        Ok(repaired)
    }

    /// Detached kick-off for [`Self::backfill_message_counts_once`].
    ///
    /// Startup pays only a `store_meta` primary-key read plus a thread spawn; the
    /// repair runs in the background, chunked. No-op once the flag is set.
    ///
    /// Skipped under `cfg(test)` so unit tests never race a detached writer
    /// against their own assertions — they call the synchronous version instead.
    pub fn spawn_message_count_backfill(self: &Arc<Self>) {
        if cfg!(test) {
            return;
        }
        match self
            .db
            .with_conn(write::message_count_backfill_done_in_conn)
        {
            Ok(false) => {}
            Ok(true) => return,
            Err(error) => {
                log::warn!(
                    "conversation_store: message count backfill flag read failed: {error:#}"
                );
                return;
            }
        }
        let store = self.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("message-count-backfill".to_string())
            .spawn(move || match store.backfill_message_counts_once() {
                Ok(n) => {
                    log::info!("conversation_store: message_count backfill finished repaired={n}")
                }
                Err(e) => log::warn!("conversation_store: message_count backfill failed: {e:#}"),
            })
        {
            log::warn!("conversation_store: message_count backfill thread spawn failed: {e}");
        }
    }

    pub fn count_duplicate_positions(&self, conversation_id: &str) -> Result<u32> {
        self.db
            .execute_write(|conn| write::count_duplicate_positions_in_conn(conn, conversation_id))
    }

    pub fn stored_conversation_preview(&self, conversation_id: &str) -> Result<String> {
        self.db
            .execute_write(|conn| write::stored_preview_in_conn(conn, conversation_id))
    }

    /// P2a: ordered upsert without deleting orphan rows (compression / trim).
    /// When DB has rows absent from `messages` (soft-exclude), positions of existing
    /// ids are preserved and new ids are inserted near neighbors (or appended).
    ///
    /// Crate-private: external crates must use [`crate::conversation_session`].
    pub(crate) fn sync_messages_ordered_with_meta(
        &self,
        conversation_id: &str,
        messages: &[ChatMessage],
        preview: &str,
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            write::sync_messages_ordered_with_meta_in_conn(conn, conversation_id, messages, preview)
        })?;
        crate::conversation_session::note_transcript_mutated(conversation_id);
        Ok(())
    }

    /// Soft-exclude payloads + shift suffix + insert summary at the cut point.
    ///
    /// Crate-private: external crates must use [`crate::conversation_session`].
    pub(crate) fn persist_context_compression(
        &self,
        conversation_id: &str,
        excluded_messages: &[ChatMessage],
        summary: &ChatMessage,
        insert_before_message_id: &str,
        preview: &str,
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            write::persist_context_compression_in_conn(
                conn,
                conversation_id,
                excluded_messages,
                summary,
                insert_before_message_id,
                preview,
            )
        })?;
        crate::conversation_session::note_transcript_mutated(conversation_id);
        Ok(())
    }

    /// Soft-exclude sub-agent rows in place and insert a scoped summary.
    /// Does not publish the lead working set.
    pub(crate) fn persist_sub_agent_compression(
        &self,
        conversation_id: &str,
        excluded_messages: &[ChatMessage],
        summary: &ChatMessage,
        insert_before_message_id: &str,
        anchor_message_id: &str,
        agent_instance_id: &str,
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            write::persist_sub_agent_compression_in_conn(
                conn,
                conversation_id,
                excluded_messages,
                summary,
                insert_before_message_id,
                anchor_message_id,
                agent_instance_id,
            )
        })?;
        crate::conversation_session::note_transcript_mutated(conversation_id);
        Ok(())
    }

    /// P2b: replace full transcript from client-held messages.
    ///
    /// Crate-private: used by store unit tests and legacy in-crate paths.
    /// External crates use `save_all` for full-conversation import.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn replace_messages(
        &self,
        conversation_id: &str,
        messages: &[ChatMessage],
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            write::replace_messages_in_conn(conn, conversation_id, messages)
        })?;
        crate::conversation_session::note_transcript_mutated(conversation_id);
        Ok(())
    }

    pub fn upsert_meta(&self, meta: &ConversationMeta) -> Result<()> {
        self.db
            .execute_write(|conn| write::upsert_conversation_meta(conn, meta))
    }

    pub fn workspace_root(&self, conversation_id: &str) -> Result<String> {
        self.db.with_conn(|conn| {
            let root: Option<String> = conn
                .query_row(
                    "SELECT workspace_root FROM conversations WHERE id = ?1",
                    rusqlite::params![conversation_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(root.unwrap_or_default())
        })
    }

    /// Whether the conversation row still exists (used to keep live worktrees).
    pub fn conversation_exists(&self, conversation_id: &str) -> Result<bool> {
        self.db.with_conn(|conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM conversations WHERE id = ?1",
                    rusqlite::params![conversation_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
    }

    pub fn workspace_user_set(&self, conversation_id: &str) -> Result<bool> {
        self.db.with_conn(|conn| {
            let flag: Option<i64> = conn
                .query_row(
                    "SELECT workspace_user_set FROM conversations WHERE id = ?1",
                    rusqlite::params![conversation_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(flag.unwrap_or(0) != 0)
        })
    }

    pub fn workspace_inherit_disabled(&self, conversation_id: &str) -> Result<bool> {
        self.db.with_conn(|conn| {
            let flag: Option<i64> = conn
                .query_row(
                    "SELECT workspace_inherit_disabled FROM conversations WHERE id = ?1",
                    rusqlite::params![conversation_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(flag.unwrap_or(0) != 0)
        })
    }

    /// 引用了 `prefix` 之下路径的全部工作区（projects + conversations 去重）。
    ///
    /// 技能目录搬家后要靠它找悬空引用：`workspace_root` 存的是绝对路径，个别
    /// 历史行是 `~/` 契约形态，所以调用方按需传两种前缀各查一次。
    pub fn workspace_roots_under(&self, prefix: &str) -> Result<Vec<String>> {
        let prefix = prefix.trim();
        if prefix.is_empty() {
            return Ok(Vec::new());
        }
        self.db.with_conn(|conn| {
            let like = format!("{prefix}%");
            let mut out = std::collections::BTreeSet::new();
            for sql in [
                "SELECT DISTINCT workspace_root FROM projects
             WHERE workspace_root IS NOT NULL AND trim(workspace_root) != ''
               AND (workspace_root = ?1 OR workspace_root LIKE ?2)",
                "SELECT DISTINCT workspace_root FROM conversations
             WHERE workspace_root IS NOT NULL AND trim(workspace_root) != ''
               AND (workspace_root = ?1 OR workspace_root LIKE ?2)",
            ] {
                let mut stmt = conn.prepare(sql)?;
                let rows = stmt.query_map(rusqlite::params![prefix, like], |row| {
                    row.get::<_, String>(0)
                })?;
                for root in rows {
                    out.insert(root?);
                }
            }
            Ok(out.into_iter().collect())
        })
    }

    /// 把两张表里等于 `from` 的工作区改成 `to`，返回改动行数。
    ///
    /// 只做等值替换：形态不对的行原样保留，交给调用方判断。
    pub fn rewrite_workspace_root(&self, from: &str, to: &str) -> Result<usize> {
        if from == to {
            return Ok(0);
        }
        self.db.execute_write(|conn| {
            let mut changed = conn.execute(
                "UPDATE projects SET workspace_root = ?2 WHERE workspace_root = ?1",
                rusqlite::params![from, to],
            )?;
            changed += conn.execute(
                "UPDATE conversations SET workspace_root = ?2 WHERE workspace_root = ?1",
                rusqlite::params![from, to],
            )?;
            Ok(changed)
        })
    }

    pub fn patch_session_agent(&self, conversation_id: &str, lead_agent_id: &str) -> Result<()> {
        self.db.execute_write(|conn| {
            write::patch_session_agent_in_conn(conn, conversation_id, lead_agent_id)
        })
    }

    /// 读会话级召唤的专家插件 id（空串 / 空白归一为 `None`）。
    pub fn session_summons_expert_id(&self, conversation_id: &str) -> Result<Option<String>> {
        self.db.with_conn(|conn| {
            let expert_id: Option<String> = conn
                .query_row(
                    "SELECT summon_expert_id FROM conversations WHERE id = ?1",
                    rusqlite::params![conversation_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            Ok(expert_id
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty()))
        })
    }

    /// 写会话级召唤的专家插件 id（`None` → NULL = 未召唤专家）。
    pub fn patch_session_summons_expert_id(
        &self,
        conversation_id: &str,
        expert_id: Option<&str>,
    ) -> Result<()> {
        self.db.execute_write(|conn| {
            write::patch_session_summons_in_conn(conn, conversation_id, expert_id)
        })
    }

    /// Set IM sidebar title when the row is new or still uses the default placeholder.
    pub fn load_im_session(&self, base_conv_id: &str) -> Result<im_session::ImSessionState> {
        self.db
            .execute_write(|conn| im_session::load_im_session_in_conn(conn, base_conv_id))
    }

    pub fn save_im_session(
        &self,
        base_conv_id: &str,
        state: &im_session::ImSessionState,
    ) -> Result<()> {
        self.db
            .execute_write(|conn| im_session::save_im_session_in_conn(conn, base_conv_id, state))
    }

    pub fn touch_im_interaction(&self, base_conv_id: &str) -> Result<()> {
        self.db
            .execute_write(|conn| im_session::touch_im_interaction_in_conn(conn, base_conv_id))
    }

    pub fn ensure_im_title(
        &self,
        conversation_id: &str,
        sender_name: Option<&str>,
        first_user_text: Option<&str>,
    ) -> Result<()> {
        let Some(title) = crate::channel_outbound::im_conversation_title(
            conversation_id,
            sender_name,
            first_user_text,
        ) else {
            return Ok(());
        };
        self.db.execute_write(|conn| {
            write::patch_title_if_default_in_conn(conn, conversation_id, &title)
        })
    }

    pub fn dispatch_search_tool(&self, args: &serde_json::Value) -> Result<String> {
        agent_recall::dispatch_tool(&self.db, args)
    }

    pub fn dispatch_read_tool(&self, args: &serde_json::Value) -> Result<String> {
        agent_recall::dispatch_read_tool(&self.db, args)
    }

    pub fn ensure_lead_agent_instance(&self, conversation_id: &str) -> Result<String> {
        self.db
            .execute_write(|conn| write::ensure_lead_agent_instance_in_conn(conn, conversation_id))
    }

    /// Sidebar search: FTS over full message bodies (+ title/preview supplement).
    pub fn search_conversations(
        &self,
        scope: &ListScope,
        query: &str,
        limit: i64,
    ) -> Result<Vec<ConversationSearchHit>> {
        search::search_conversations_for_ui(&self.db, scope, query, limit)
    }

    pub fn list_conversation_search_matches(
        &self,
        scope: &ListScope,
        conversation_id: &str,
        query: &str,
    ) -> Result<Vec<crate::models::ConversationSearchMatch>> {
        search::list_conversation_search_matches(&self.db, scope, conversation_id, query)
    }

    /// Full-session real user turns for in-chat 导航 (preview only).
    pub fn list_conversation_outline(
        &self,
        scope: &ListScope,
        conversation_id: &str,
    ) -> Result<Vec<ConversationOutlineItem>> {
        let conversation_id = conversation_id.trim();
        if conversation_id.is_empty() {
            return Ok(Vec::new());
        }
        // Read path shares the single write connection mutex: split the wait for
        // that mutex from the SQL itself so `phase_timing` can tell "slow query"
        // from "blocked behind an in-flight write".
        let (rows, timing) = self.db.with_conn_timed(|conn| {
            if !persist::conversation_in_scope(conn, conversation_id, scope.filter_uid())? {
                anyhow::bail!("conversation not found");
            }
            persist::load_conversation_outline(conn, conversation_id)
        })?;
        let lock_wait_ms = timing.wait.as_millis();
        let sql_ms = timing.held.as_millis();
        crate::logging::log_phase_elapsed_extra(
            "outline_store",
            conversation_id,
            lock_wait_ms + sql_ms,
            &format!(
                "lock_wait_ms={lock_wait_ms} sql_ms={sql_ms} rows={}",
                rows.len()
            ),
        );
        Ok(rows)
    }

    /// Mark or clear a real lead user turn as a nav milestone.
    pub fn set_message_milestone(
        &self,
        scope: &ListScope,
        conversation_id: &str,
        message_id: &str,
        milestone: bool,
    ) -> Result<()> {
        let conversation_id = conversation_id.trim();
        if conversation_id.is_empty() {
            log::warn!("conversation_store: set_message_milestone skipped; empty conversation_id");
            anyhow::bail!("conversation not found");
        }
        let message_id = message_id.trim();
        if message_id.is_empty() {
            log::warn!(
                "conversation_store: set_message_milestone skipped; empty message_id conversation_id={conversation_id}"
            );
            anyhow::bail!("message id is empty");
        }
        let conversation_id = conversation_id.to_string();
        let message_id = message_id.to_string();
        self.db.execute_write(move |conn| {
            if !persist::conversation_in_scope(conn, &conversation_id, scope.filter_uid())? {
                anyhow::bail!("conversation not found");
            }
            persist::set_message_milestone(conn, &conversation_id, &message_id, milestone)
        })
    }

    /// Record the finished turn's AI work span on its anchor user message.
    ///
    /// Called once per `run_chat` (after the transcript is persisted, before
    /// `StreamEvent::Done`). First write wins — see
    /// [`write::set_turn_elapsed_ms_in_conn`]. Timing is supplementary UI
    /// metadata, so a missing row is a warning, not an error.
    pub fn set_turn_elapsed_ms(
        &self,
        conversation_id: &str,
        message_id: &str,
        elapsed_ms: i64,
    ) -> Result<bool> {
        let conversation_id = conversation_id.trim();
        let message_id = message_id.trim();
        if conversation_id.is_empty() || message_id.is_empty() {
            log::warn!(
                "conversation_store: set_turn_elapsed_ms skipped; empty id conversation_id={conversation_id:?} message_id={message_id:?}"
            );
            return Ok(false);
        }
        let conversation_id = conversation_id.to_string();
        let message_id = message_id.to_string();
        self.db.execute_write(move |conn| {
            write::set_turn_elapsed_ms_in_conn(conn, &conversation_id, &message_id, elapsed_ms)
        })
    }

    /// One-shot migration of the legacy frontend turn-elapsed blob into
    /// `messages.turn_elapsed_ms`.
    ///
    /// Idempotent: `store_meta` key [`write::TURN_ELAPSED_BACKFILL_META`]
    /// short-circuits a replay (`already_done = true`), and every row write is
    /// still "first write wins" (`turn_elapsed_ms IS NULL`), so a batch can
    /// never replace a span the backend already measured. Empty ids and
    /// duplicate pairs are dropped; negative spans clamp to 0. The whole batch
    /// runs in one write transaction — rows and flag land together or not at
    /// all, so a failure leaves the flag unset for the next launch.
    pub fn backfill_turn_elapsed_ms(
        &self,
        entries: Vec<TurnElapsedBackfillEntry>,
    ) -> Result<TurnElapsedBackfillReport> {
        let started = std::time::Instant::now();
        let entries = normalize_turn_elapsed_entries(entries);
        let received = entries.len();
        let (updated, already_done) = self
            .db
            .execute_write(move |conn| write::backfill_turn_elapsed_ms_in_conn(conn, &entries))?;
        let report = TurnElapsedBackfillReport {
            received,
            updated: updated as usize,
            skipped: received.saturating_sub(updated as usize),
            already_done,
            duration_ms: started.elapsed().as_millis() as u64,
        };
        log::info!(
            "conversation_store: turn_elapsed backfill received={} updated={} skipped={} already_done={} duration_ms={}",
            report.received,
            report.updated,
            report.skipped,
            report.already_done,
            report.duration_ms
        );
        Ok(report)
    }

    /// Alias for tool registration / tests.
    pub fn dispatch_tool(&self, args: &serde_json::Value) -> Result<String> {
        self.dispatch_search_tool(args)
    }

    // ---- runs table (dispatcher) ----

    /// Insert a new run row with `status = queued`. Returns false if a row
    /// with the same `run_id` already exists (INSERT OR IGNORE).
    pub fn runs_insert_queued(
        &self,
        run_id: &str,
        conversation_id: &str,
        trigger_source: crate::dispatcher::TriggerSource,
        trigger_meta_json: &str,
        idempotency_key: Option<&str>,
    ) -> Result<bool> {
        self.db.execute_write(|conn| {
            runs::insert_queued(
                conn,
                run_id,
                conversation_id,
                trigger_source,
                trigger_meta_json,
                idempotency_key,
            )
        })
    }

    pub fn runs_find_by_idempotency_key(&self, key: &str) -> Result<Option<(String, String)>> {
        self.db
            .with_conn(|conn| runs::find_by_idempotency_key(conn, key))
    }

    pub fn runs_set_status(
        &self,
        run_id: &str,
        status: runs::RunStatus,
        error: Option<&str>,
    ) -> Result<()> {
        self.db
            .execute_write(|conn| runs::set_status(conn, run_id, status, error))
    }

    pub fn runs_get(&self, run_id: &str) -> Result<Option<runs::RunRecord>> {
        self.db.with_conn(|conn| runs::get(conn, run_id))
    }

    pub fn runs_list_queued(&self, limit: usize) -> Result<Vec<runs::RunRecord>> {
        self.db
            .with_conn(|conn| runs::list_by_status(conn, "queued", limit))
    }

    pub fn runs_list_non_terminal_for_conversation(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> Result<Vec<runs::RunRecord>> {
        self.db
            .with_conn(|conn| runs::list_non_terminal_by_conversation(conn, conversation_id, limit))
    }

    /// Cancel queued/running rows left over from a prior process (no live task),
    /// then finalize the assistant rows those dead runs left looking live
    /// (`streaming` / pending tool calls), so reloads stop reviving 「执行中」.
    ///
    /// Only conversations that still had a non-terminal run at the start of this
    /// call are scanned. Historical `interrupted by server restart` stamps stay
    /// on `runs` forever and must not pull every past conversation back into the
    /// startup path.
    pub fn runs_reconcile_interrupted(&self) -> Result<u32> {
        self.db.execute_write(|conn| {
            let conv_ids = runs::non_terminal_conversation_ids(conn)?;
            let n = runs::reconcile_interrupted(conn)?;
            let mut fixed = 0u32;
            for conv_id in &conv_ids {
                fixed += persist::finalize_interrupted_messages_in_conn(conn, conv_id)?;
            }
            log::info!(
                "conversation_store: startup interrupted repair conversations={} finalized={fixed}",
                conv_ids.len()
            );
            Ok(n)
        })
    }

    /// One-shot repair of leftover `streaming` / pending rows in conversations
    /// whose runs were interrupted by an earlier process restart.
    ///
    /// Idempotent via `store_meta`. Each conversation is its own write
    /// transaction so a multi-GB store never holds the startup lock. Returns
    /// how many message rows were rewritten (`0` when the flag is already set).
    pub fn repair_historical_interrupted_messages_once(&self) -> Result<u32> {
        let Some(conv_ids) = self.db.with_conn(|conn| {
            if persist::interrupted_message_repair_done_in_conn(conn)? {
                return Ok(None);
            }
            Ok(Some(persist::interrupted_conversation_ids(conn)?))
        })?
        else {
            return Ok(0);
        };
        let mut fixed = 0u32;
        for conv_id in &conv_ids {
            fixed += self.db.execute_write(|conn| {
                persist::finalize_interrupted_messages_in_conn(conn, conv_id)
            })?;
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        self.db
            .execute_write(persist::mark_interrupted_message_repair_done_in_conn)?;
        log::info!(
            "conversation_store: historical interrupted message repair conversations={} finalized={fixed}",
            conv_ids.len()
        );
        Ok(fixed)
    }

    /// Detached kick-off for [`Self::repair_historical_interrupted_messages_once`].
    ///
    /// Delayed so dispatcher startup reconcile and the first UI hydrate are not
    /// competing with a historical JSON scan. No-op under `cfg(test)`.
    pub fn spawn_historical_interrupted_message_repair(self: &Arc<Self>) {
        if cfg!(test) {
            return;
        }
        let done = self
            .db
            .with_conn(persist::interrupted_message_repair_done_in_conn);
        match done {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => {
                log::warn!(
                    "conversation_store: historical interrupted message repair flag read failed: {e:#}"
                );
                return;
            }
        }
        let store = self.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("interrupted-msg-repair".to_string())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(2));
                match store.repair_historical_interrupted_messages_once() {
                    Ok(n) => log::info!(
                        "conversation_store: historical interrupted message repair finished finalized={n}"
                    ),
                    Err(e) => log::warn!(
                        "conversation_store: historical interrupted message repair failed: {e:#}"
                    ),
                }
            })
        {
            log::warn!(
                "conversation_store: historical interrupted message repair thread spawn failed: {e}"
            );
        }
    }

    /// Finalize stale live-looking assistant rows for one conversation when no
    /// run is active (e.g. cancel after a restart already reconciled `runs`).
    pub fn finalize_interrupted_messages_for_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<u32> {
        let id = conversation_id.trim();
        if id.is_empty() {
            return Ok(0);
        }
        self.db
            .execute_write(|conn| persist::finalize_interrupted_messages_in_conn(conn, id))
    }

    // ---- cron_jobs (Phase 5 scheduler) ----

    pub fn cron_jobs_insert(&self, job: &cron_jobs::NewCronJob<'_>) -> Result<bool> {
        self.db.with_conn(|conn| cron_jobs::insert(conn, job))
    }

    pub fn cron_jobs_list_due(&self, now_ms: i64) -> Result<Vec<cron_jobs::CronJobRecord>> {
        self.db.with_conn(|conn| cron_jobs::list_due(conn, now_ms))
    }

    pub fn cron_jobs_list_all(&self) -> Result<Vec<cron_jobs::CronJobRecord>> {
        self.db.with_conn(|conn| cron_jobs::list_all(conn))
    }

    pub fn cron_jobs_get(&self, id: &str) -> Result<Option<cron_jobs::CronJobRecord>> {
        self.db.with_conn(|conn| cron_jobs::get(conn, id))
    }

    pub fn cron_jobs_mark_ran<Z: chrono::TimeZone>(
        &self,
        id: &str,
        ran_at: chrono::DateTime<Z>,
    ) -> Result<()> {
        self.db
            .with_conn(|conn| cron_jobs::mark_ran(conn, id, ran_at))
    }

    pub fn cron_jobs_set_enabled(&self, id: &str, enabled: bool) -> Result<bool> {
        self.db
            .with_conn(|conn| cron_jobs::set_enabled(conn, id, enabled))
    }

    pub fn cron_jobs_set_current_session_id(&self, id: &str, session_id: &str) -> Result<()> {
        self.db
            .with_conn(|conn| cron_jobs::set_current_session_id(conn, id, session_id))
    }

    pub fn cron_jobs_delete(&self, id: &str) -> Result<bool> {
        self.db.with_conn(|conn| cron_jobs::delete(conn, id))
    }

    pub fn cron_jobs_update_job(
        &self,
        id: &str,
        fields: &cron_jobs::UpdateCronJob<'_>,
    ) -> Result<bool> {
        self.db
            .with_conn(|conn| cron_jobs::update_job(conn, id, fields))
    }

    pub fn cron_jobs_update_deliver(&self, id: &str, deliver: Option<&str>) -> Result<bool> {
        self.db
            .with_conn(|conn| cron_jobs::update_deliver(conn, id, deliver))
    }

    pub fn cron_jobs_update_origin_conversation_id(
        &self,
        id: &str,
        origin_conversation_id: Option<&str>,
    ) -> Result<bool> {
        self.db.with_conn(|conn| {
            cron_jobs::update_origin_conversation_id(conn, id, origin_conversation_id)
        })
    }

    pub fn cron_jobs_find_by_session_id(
        &self,
        session_id: &str,
    ) -> Result<Option<cron_jobs::CronJobRecord>> {
        self.db
            .with_conn(|conn| cron_jobs::find_by_session_id(conn, session_id))
    }

    /// Validate that `conversation_id` can be used as a cron job's origin
    /// conversation. The row must exist; when both the conversation and the
    /// caller carry an owner identity they must match, and a missing owner on
    /// the conversation is stamped with the caller's identity (first-wins).
    pub fn cron_jobs_validate_origin_conversation(
        &self,
        conversation_id: &str,
        owner_user_id: Option<&str>,
    ) -> Result<String> {
        let id = conversation_id.trim();
        if id.is_empty() {
            anyhow::bail!("origin conversation id is empty");
        }
        if !self.conversation_exists(id)? {
            anyhow::bail!("origin conversation not found: {id}");
        }
        let owner = owner_user_id.map(str::trim).filter(|s| !s.is_empty());
        if let Some(owner) = owner {
            let existing = self.session_user_id(id)?;
            let existing = existing.trim();
            if !existing.is_empty() && existing != owner {
                anyhow::bail!("origin conversation {id} belongs to another user");
            }
            if existing.is_empty() {
                self.ensure_session_user_id(id, owner)?;
            }
        }
        Ok(id.to_string())
    }

    pub fn cron_jobs_update_performance_mode(&self, id: &str, mode: Option<&str>) -> Result<bool> {
        self.db
            .with_conn(|conn| cron_jobs::update_performance_mode(conn, id, mode))
    }

    pub fn cron_jobs_update_overlap_policy(&self, id: &str, policy: Option<&str>) -> Result<bool> {
        self.db
            .with_conn(|conn| cron_jobs::update_overlap_policy(conn, id, policy))
    }

    pub fn cron_jobs_set_last_delivery_error(&self, id: &str, err: Option<&str>) -> Result<()> {
        self.db
            .with_conn(|conn| cron_jobs::set_last_delivery_error(conn, id, err))
    }

    // ---- app_secrets (encrypted app-level secrets, e.g. webhook token) ----

    pub fn app_secret_get(&self, label: &str) -> Result<Option<Vec<u8>>> {
        self.db.with_conn(|conn| app_secrets::get(conn, label))
    }

    pub fn app_secret_has(&self, label: &str) -> Result<bool> {
        self.db.with_conn(|conn| app_secrets::has(conn, label))
    }

    /// First-write-only insert. Returns false if a secret already exists.
    pub fn app_secret_try_insert(&self, label: &str, value: &[u8]) -> Result<bool> {
        self.db
            .with_conn(|conn| app_secrets::try_insert(conn, label, value))
    }

    pub fn app_secret_delete(&self, label: &str) -> Result<bool> {
        self.db.with_conn(|conn| app_secrets::delete(conn, label))
    }

    pub fn app_secret_list_by_prefix(&self, prefix: &str) -> Result<Vec<(String, i64)>> {
        self.db
            .with_conn(|conn| app_secrets::list_by_prefix(conn, prefix))
    }

    #[cfg(test)]
    pub fn sync_conversations(&self, convs: &[Conversation]) -> Result<()> {
        self.save_all(convs)
    }

    /// Test-only entry for the startup reconcile: the same function the store
    /// runs over every known user when it opens the database.
    #[cfg(test)]
    pub fn reconcile_default_projects(&self) -> Result<()> {
        self.db.execute_write(reconcile_defaults_for_known_users)
    }

    #[cfg(test)]
    pub fn dispatch_tool_for_test(&self, args: &serde_json::Value) -> Result<String> {
        self.dispatch_search_tool(args)
    }

    #[cfg(test)]
    pub fn dispatch_read_tool_for_test(&self, args: &serde_json::Value) -> Result<String> {
        self.dispatch_read_tool(args)
    }

    #[cfg(test)]
    pub fn message_agent_instance_id_col(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<Option<String>> {
        self.db.with_conn(|conn| {
            conn.query_row(
                "SELECT agent_instance_id FROM messages
             WHERE conversation_id = ?1 AND message_id = ?2",
                rusqlite::params![conversation_id, message_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
            .map(|v: Option<Option<String>>| v.flatten())
        })
    }
    #[cfg(test)]
    pub fn open_in_dir(dir: &std::path::Path) -> Result<Self> {
        Self::open(dir.join(DB_FILE))
    }
}

#[cfg(test)]
// Test hook: make `global_store` fail on the current thread until dropped.
//
// Mirrors `crate::storage::TestAppDataUnavailable`: thread-local, so a test can
// prove "store unavailable → `Err`, not an anonymous/empty answer" without
// disturbing tests running on other threads.
thread_local! {
    static TEST_STORE_UNAVAILABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct TestStoreUnavailable;

#[cfg(test)]
impl TestStoreUnavailable {
    pub(crate) fn set() -> Self {
        TEST_STORE_UNAVAILABLE.with(|flag| flag.set(true));
        Self
    }
}

#[cfg(test)]
impl Drop for TestStoreUnavailable {
    fn drop(&mut self) {
        TEST_STORE_UNAVAILABLE.with(|flag| flag.set(false));
    }
}

pub fn global_store() -> Result<Arc<ConversationStore>> {
    #[cfg(test)]
    if TEST_STORE_UNAVAILABLE.with(std::cell::Cell::get) {
        return Err(anyhow::anyhow!(
            "会话库不可用（测试钩子：global store 不可用）"
        ));
    }
    if let Some(store) = GLOBAL.get() {
        return Ok(store.clone());
    }
    let store = ConversationStore::open_default()?;
    let _ = GLOBAL.set(store.clone());
    Ok(store)
}

fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_version (
           version INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS store_meta (
           key TEXT PRIMARY KEY,
           value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS conversations (
           id TEXT PRIMARY KEY,
           title TEXT NOT NULL,
           created_at_ms INTEGER NOT NULL,
           updated_at_ms INTEGER NOT NULL,
           message_count INTEGER NOT NULL DEFAULT 0,
           preview TEXT NOT NULL DEFAULT '',
           skill_ids_json TEXT NOT NULL DEFAULT '[]',
           tool_rounds_used INTEGER NOT NULL DEFAULT 0,
           tool_rounds_used_supervisor INTEGER NOT NULL DEFAULT 0,
           computer_monitor_id TEXT,
           workspace_root TEXT NOT NULL DEFAULT '',
           workspace_user_set INTEGER NOT NULL DEFAULT 0,
           workspace_inherit_disabled INTEGER NOT NULL DEFAULT 0,
           lead_agent_id TEXT NOT NULL DEFAULT 'general',
           agent_mode TEXT NOT NULL DEFAULT 'single',
           performance_mode TEXT,
           im_session_epoch INTEGER NOT NULL DEFAULT 0,
           im_active_conversation_id TEXT,
           im_last_interaction_at_ms INTEGER NOT NULL DEFAULT 0,
           session_user_id TEXT NOT NULL DEFAULT '',
           is_pinned INTEGER NOT NULL DEFAULT 0,
           lead_agent_instance_id TEXT
         );
         CREATE TABLE IF NOT EXISTS messages (
           id INTEGER PRIMARY KEY,
           conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
           message_id TEXT NOT NULL,
           role TEXT NOT NULL,
           content TEXT NOT NULL,
           payload TEXT NOT NULL,
           created_at_ms INTEGER NOT NULL,
           position INTEGER NOT NULL,
           is_system_generated INTEGER NOT NULL DEFAULT 0,
           context_included INTEGER NOT NULL DEFAULT 1,
           tool_name TEXT,
           agent_instance_id TEXT,
           is_scoped INTEGER NOT NULL DEFAULT 0,
           is_milestone INTEGER NOT NULL DEFAULT 0,
           UNIQUE(conversation_id, message_id)
         );
         CREATE INDEX IF NOT EXISTS idx_conversations_updated
           ON conversations(updated_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_messages_conv_pos
           ON messages(conversation_id, position);",
    )?;
    // `runs` table lives in the same db; idempotent CREATE.
    runs::ensure_schema(conn)?;
    cron_jobs::ensure_schema(conn)?;
    webhook_sources::ensure_schema(conn)?;
    app_secrets::ensure_schema(conn)?;
    attachments::ensure_schema(conn)?;
    let version: Option<i32> = conn
        .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
            row.get(0)
        })
        .optional()?;
    if version.is_none() {
        conn.execute(
            "INSERT INTO schema_version(version) VALUES (?1)",
            [SCHEMA_VERSION],
        )?;
    }
    migrate_schema_columns(conn)?;
    // Always-run: existing DBs already at SCHEMA_VERSION still need new columns.
    add_column_if_missing(
        conn,
        "conversations",
        "is_pinned",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(conn, "conversations", "lead_agent_instance_id", "TEXT")?;
    // 会话级召唤的专家插件 id（NULL = 未召唤专家）。只持久化专家选择；
    // 技能引用（skill_ids）仍是一次性回合输入，不落库。
    add_column_if_missing(conn, "conversations", "summon_expert_id", "TEXT")?;
    // v21 messages anchor flag — same always-run guard for DBs that somehow
    // reached the version without the column (schema_version was pre-written).
    add_column_if_missing(
        conn,
        "messages",
        "is_system_generated",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_conv_anchor
           ON messages(conversation_id, position) WHERE role = 'user' AND is_system_generated = 0;",
    )?;
    // v22: materialized lead-context flag (mirrors is_context_included).
    add_column_if_missing(
        conn,
        "messages",
        "context_included",
        "INTEGER NOT NULL DEFAULT 1",
    )?;
    crate::conversation_store::persist::backfill_context_included(conn)?;
    add_column_if_missing(conn, "messages", "tool_name", "TEXT")?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_conv_included_pos
           ON messages(conversation_id, position) WHERE context_included = 1;",
    )?;
    ensure_messages_agent_instance_id(conn)?;
    ensure_messages_is_scoped(conn)?;
    crate::conversation_store::persist::backfill_thread_context_identity(conn)?;
    // v27: message provenance (`messages.origin`). Records who authored a user
    // row — `human` / `im` / `webhook` / `host_*` / `agent_scoped` /
    // `synthetic`. NULL = not classified: legacy rows stay NULL (no backfill by
    // design) and a write that cannot prove provenance stays NULL instead of
    // guessing "human". `is_system_generated` is derived from this column (a
    // human-authored row is a turn anchor, everything else is not).
    add_column_if_missing(conn, "messages", "origin", "TEXT")?;
    // v28: authoritative AI work span of a turn, in ms. Written once by
    // `run_chat` on the turn's anchor user message; column-only (never in
    // `payload`) so transcript upserts and full replaces cannot resurrect a
    // stale value from a client-held copy. NULL = unknown (legacy rows, turns
    // that never finished, non-anchor rows).
    add_column_if_missing(conn, "messages", "turn_elapsed_ms", "INTEGER")?;
    // User-set nav milestone. Kept off the message payload so ordinary
    // transcript upserts do not clear it. Full replaces snapshot/restore it.
    add_column_if_missing(
        conn,
        "messages",
        "is_milestone",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    // After column migrations, create indexes that depend on newer columns.
    ensure_conversations_user_updated_index(conn)?;
    // Per-conversation read paths (导航大纲 / lead working set) — same reason:
    // they filter on columns added by the migrations above.
    ensure_message_read_path_indexes(conn)?;
    // `conversations.message_count` is trigger-maintained from here on; the
    // column read replaces the per-call `COUNT(*)` on the send/turn paths.
    ensure_message_count_triggers(conn)?;
    ensure_projects_schema(conn)?;
    // project_id is added in ensure_projects_schema; pin indexes need it.
    ensure_conversations_pinned_updated_index(conn)?;
    Ok(())
}

/// Project migration is intentionally gated by the `projects` table itself,
/// rather than the shared schema version. This allows an app upgrade to safely
/// add project support even when an older build already advanced that version.
fn ensure_projects_schema(conn: &Connection) -> Result<()> {
    let exists: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'projects' LIMIT 1",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    add_column_if_missing(conn, "conversations", "project_id", "TEXT")?;
    if !exists {
        conn.execute_batch(
            "CREATE TABLE projects (
               id TEXT PRIMARY KEY,
               name TEXT NOT NULL,
               workspace_root TEXT NOT NULL DEFAULT '',
               is_default INTEGER NOT NULL DEFAULT 0,
               is_pinned INTEGER NOT NULL DEFAULT 0,
               is_archived INTEGER NOT NULL DEFAULT 0,
               created_at_ms INTEGER NOT NULL,
               updated_at_ms INTEGER NOT NULL,
               session_user_id TEXT NOT NULL DEFAULT ''
             );",
        )?;
        log::info!("conversation_store: created projects table");
    }
    add_column_if_missing(conn, "projects", "is_pinned", "INTEGER NOT NULL DEFAULT 0")?;
    add_column_if_missing(
        conn,
        "projects",
        "is_archived",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(
        conn,
        "projects",
        "session_user_id",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    // Recover databases opened by an intermediate build that created the table
    // before project backfill existed. A populated table is authoritative and
    // is never re-migrated.
    let project_count: i64 =
        conn.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))?;
    if project_count == 0 {
        log::info!(
            "conversation_store: projects table is empty; backfilling historical conversations"
        );
        migrate_projects_from_conversations(conn)?;
    }
    reconcile_defaults_for_known_users(conn)?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_conversations_project_updated
           ON conversations(project_id, updated_at_ms DESC);
         CREATE INDEX IF NOT EXISTS idx_projects_session_user
           ON projects(session_user_id, is_archived, is_pinned DESC, updated_at_ms DESC);",
    )?;
    Ok(())
}

fn migrate_projects_from_conversations(conn: &Connection) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    let mut uids = std::collections::BTreeSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT trim(session_user_id) FROM conversations
             WHERE id NOT LIKE 'cron:%' AND id NOT LIKE 'webhook:%' AND id NOT LIKE 'im:%' AND id NOT LIKE 'cronjob-%'",
        )?;
        for uid in stmt.query_map([], |row| row.get::<_, String>(0))? {
            uids.insert(uid?);
        }
    }
    if uids.is_empty() {
        uids.insert(String::new());
    }

    let mut project_total = 0usize;
    let mut assigned_total = 0usize;
    for uid in uids {
        let default_root = if uid.is_empty() {
            String::new()
        } else {
            crate::user_data_paths::default_workspace_host_path(&uid, "")?
                .to_string_lossy()
                .into_owned()
        };
        let default_id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO projects (id, name, workspace_root, is_default, is_pinned, is_archived,
                                  created_at_ms, updated_at_ms, session_user_id)
             VALUES (?1, '默认项目', ?2, 1, 0, 0, ?3, ?3, ?4)",
            params![default_id, default_root, now, uid],
        )?;
        project_total += 1;

        let mut roots = std::collections::BTreeSet::new();
        {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT trim(workspace_root) FROM conversations
                 WHERE id NOT LIKE 'cron:%' AND id NOT LIKE 'webhook:%' AND id NOT LIKE 'im:%' AND id NOT LIKE 'cronjob-%'
                   AND trim(session_user_id) = ?1
                   AND trim(workspace_root) != '' AND trim(workspace_root) != ?2",
            )?;
            for root in stmt.query_map(params![uid, default_root], |row| row.get::<_, String>(0))? {
                roots.insert(root?);
            }
        }
        for root in roots {
            let id = uuid::Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO projects (id, name, workspace_root, is_default, is_pinned, is_archived,
                                      created_at_ms, updated_at_ms, session_user_id)
                 VALUES (?1, ?2, ?3, 0, 0, 0, ?4, ?4, ?5)",
                params![id, project_name_for_root(&root), root, now, uid],
            )?;
            project_total += 1;
        }

        assigned_total += conn.execute(
            "UPDATE conversations SET project_id = ?1
             WHERE id NOT LIKE 'cron:%' AND id NOT LIKE 'webhook:%' AND id NOT LIKE 'im:%' AND id NOT LIKE 'cronjob-%'
               AND trim(session_user_id) = ?3
               AND (trim(workspace_root) = '' OR trim(workspace_root) = ?2)",
            params![default_id, default_root, uid],
        )?;
        assigned_total += conn.execute(
            "UPDATE conversations SET project_id = (
               SELECT id FROM projects p
               WHERE p.session_user_id = trim(conversations.session_user_id)
                 AND p.workspace_root = trim(conversations.workspace_root)
               LIMIT 1
             )
             WHERE id NOT LIKE 'cron:%' AND id NOT LIKE 'webhook:%' AND id NOT LIKE 'im:%' AND id NOT LIKE 'cronjob-%'
               AND trim(session_user_id) = ?1
               AND trim(workspace_root) != '' AND trim(workspace_root) != ?2",
            params![uid, default_root],
        )?;
    }
    log::info!(
        "conversation_store: project migration projects={project_total} assigned={assigned_total}"
    );
    Ok(())
}

fn reconcile_defaults_for_known_users(conn: &Connection) -> Result<()> {
    let mut uids = std::collections::BTreeSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT trim(session_user_id) FROM conversations
             WHERE trim(session_user_id) != ''
               AND id NOT LIKE 'cron:%' AND id NOT LIKE 'webhook:%' AND id NOT LIKE 'im:%' AND id NOT LIKE 'cronjob-%'",
        )?;
        for uid in stmt.query_map([], |row| row.get::<_, String>(0))? {
            uids.insert(uid?);
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT trim(session_user_id) FROM projects
             WHERE trim(session_user_id) != ''",
        )?;
        for uid in stmt.query_map([], |row| row.get::<_, String>(0))? {
            uids.insert(uid?);
        }
    }
    for uid in uids {
        reconcile_default_project_for_user(conn, &uid)?;
    }
    Ok(())
}

/// Ensure the signed-in user has exactly one default project, and adopt it for
/// conversations that were created without a workspace.
fn reconcile_default_project_for_user(conn: &Connection, session_user_id: &str) -> Result<()> {
    let Some((project_id, display)) = ensure_default_project_for_user(conn, session_user_id)?
    else {
        return Ok(());
    };
    let uid = session_user::normalize_session_user_id(session_user_id);
    // `display` 与界面选择工作区同一口径：本地档位宿主路径，沙箱档位
    // guest `~/.pointer/workspaces/default`。写死宿主路径会让同一用户出现两种形态。
    // 接口创建的会话（POST /api/chat 等）没有工作区，右侧工作区面板因此空白。
    // 归属只认会话行自己的 `session_user_id`，绝不按当前登录者回填。
    let adopted = conn.execute(
        "UPDATE conversations SET workspace_root = ?2, project_id = ?1
         WHERE (workspace_root IS NULL OR trim(workspace_root) = '')
           AND trim(session_user_id) = ?3",
        params![project_id, display, uid],
    )?;
    if adopted > 0 {
        log::info!(
            "conversation_store: adopted default workspace for {adopted} conversation(s) \
             session_user_id={uid} workspace={display}"
        );
    }
    // 历史上按「宿主路径」写进会话的默认工作区（沙箱档位下会被
    // `SelectedHost` 拒掉）就地纠正成当前档位的写法。按路径形状认
    // `.../.pointer/workspaces/default`，用户自己选的项目目录不动。
    {
        let host_default = crate::user_data_paths::default_workspace_host_path(uid, "")?
            .to_string_lossy()
            .into_owned();
        let mut fixed = 0;
        if !host_default.is_empty() && host_default != display {
            fixed += conn.execute(
                "UPDATE conversations SET workspace_root = ?1
                 WHERE workspace_root = ?2 AND trim(session_user_id) = ?3",
                params![display, host_default, uid],
            )?;
        }
        // 去哈希之前的行用的是 `u<hash>` 用户目录，路径对不上当前 key，只能按形状认。
        fixed += conn.execute(
            "UPDATE conversations SET workspace_root = ?1
             WHERE trim(session_user_id) = ?2
               AND workspace_root != ?1
               AND (workspace_root LIKE '%/.pointer/workspaces/default'
                    OR workspace_root LIKE '%\\.pointer\\workspaces\\default')",
            params![display, uid],
        )?;
        if fixed > 0 {
            log::info!(
                "conversation_store: normalized {fixed} conversation workspace(s) \
                 session_user_id={uid} -> {display}"
            );
        }
    }
    conn.execute(
        "UPDATE conversations SET project_id = ?1
         WHERE workspace_root = ?2 AND trim(session_user_id) = ?3",
        params![project_id, display, uid],
    )?;
    log::info!(
        "conversation_store: reconciled default project session_user_id={uid} workspace={display}"
    );
    Ok(())
}

/// Ensure the signed-in user has exactly one default project pointing at their
/// `users/{user_key}/home/.pointer/workspaces/default` directory. Returns the project id
/// plus its host workspace root.
fn ensure_default_project_for_user(
    conn: &Connection,
    session_user_id: &str,
) -> Result<Option<(String, String)>> {
    let uid = session_user::normalize_session_user_id(session_user_id);
    if uid.is_empty() {
        return Ok(None);
    }
    // 默认项目存的是「界面看到的那个路径」：本地档位宿主路径，沙箱档位
    // guest `~/.pointer/workspaces/default`。写死宿主路径会让沙箱档位下的新建
    // 会话带着宿主路径进来，被 `SelectedHost` 校验直接拒掉。
    let root = crate::workspace_service::default_project_workspace_display(uid)?;
    if root.is_empty() {
        return Ok(None);
    }
    let now = chrono::Utc::now().timestamp_millis();

    // 默认项目只认一种写法：`~/.pointer/workspaces/default`。历史行写的是宿主
    // 绝对路径（`/Users/x/.pointer/workspaces/default`），形状一样却不是同一个
    // 字符串——不归一会让同一个默认项目在列表里变成两行。用户自己选的项目目录
    // 形状不同，不会被这条 SQL 碰到。
    conn.execute(
        "UPDATE projects SET workspace_root = ?1, updated_at_ms = ?2
         WHERE trim(session_user_id) = ?3
           AND workspace_root != ?1
           AND (workspace_root LIKE '%/.pointer/workspaces/default'
                OR workspace_root LIKE '%\\.pointer\\workspaces\\default')",
        params![root, now, uid],
    )?;

    // One-shot alignment: an existing default project keeps its row id but moves
    // to the current default workspace. Only `is_default = 1` rows are touched —
    // folders the user picked themselves stay where they are. Idempotent.
    let stale_default: Option<(String, String)> = conn
        .query_row(
            "SELECT id, workspace_root FROM projects
             WHERE session_user_id = ?1 AND is_default = 1 AND workspace_root != ?2
             LIMIT 1",
            params![uid, root],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((id, old)) = stale_default {
        conn.execute(
            "UPDATE projects SET workspace_root = ?2, updated_at_ms = ?3 WHERE id = ?1",
            params![id, root, now],
        )?;
        log::info!("project: default workspace updated {uid} {old} -> {root}");
    }

    let by_root: Option<String> = conn
        .query_row(
            "SELECT id FROM projects
             WHERE session_user_id = ?1 AND workspace_root = ?2
             ORDER BY is_default DESC, updated_at_ms DESC, id DESC
             LIMIT 1",
            params![uid, root],
            |row| row.get(0),
        )
        .optional()?;

    let project_id = match by_root {
        Some(id) => id,
        None => {
            // Claim legacy unowned project that already points at this sandbox.
            let orphan: Option<String> = conn
                .query_row(
                    "SELECT id FROM projects
                     WHERE session_user_id = '' AND workspace_root = ?1
                     ORDER BY is_default DESC, updated_at_ms DESC, id DESC
                     LIMIT 1",
                    params![root],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = orphan {
                conn.execute(
                    "UPDATE projects SET session_user_id = ?2, name = '默认项目', updated_at_ms = ?3
                     WHERE id = ?1",
                    params![id, uid, now],
                )?;
                log::info!(
                    "conversation_store: claimed legacy default project id={id} for session_user_id={uid}"
                );
                id
            } else {
                let existing_default: Option<String> = conn
                    .query_row(
                        "SELECT id FROM projects
                         WHERE session_user_id = ?1 AND is_default != 0
                         LIMIT 1",
                        params![uid],
                        |row| row.get(0),
                    )
                    .optional()?;
                match existing_default {
                    Some(id) => {
                        conn.execute(
                            "UPDATE projects SET name = '默认项目', workspace_root = ?2, updated_at_ms = ?3
                             WHERE id = ?1",
                            params![id, root, now],
                        )?;
                        id
                    }
                    None => {
                        let id = uuid::Uuid::new_v4().to_string();
                        conn.execute(
                            "INSERT INTO projects (id, name, workspace_root, is_default, is_pinned,
                                                  is_archived, created_at_ms, updated_at_ms, session_user_id)
                             VALUES (?1, '默认项目', ?2, 1, 0, 0, ?3, ?3, ?4)",
                            params![id, root, now, uid],
                        )?;
                        id
                    }
                }
            }
        }
    };

    conn.execute(
        "UPDATE projects SET is_default = 0
         WHERE session_user_id = ?1 AND is_default != 0 AND id != ?2",
        params![uid, project_id],
    )?;
    conn.execute(
        "UPDATE projects SET name = '默认项目', is_default = 1, workspace_root = ?2, updated_at_ms = ?3
         WHERE id = ?1",
        params![project_id, root, now],
    )?;
    Ok(Some((project_id, root)))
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
        last_activity_at: updated_at,
    })
}

fn normalize_workspace_root(root: &str) -> String {
    root.trim().trim_end_matches(['/', '\\']).to_string()
}

fn project_name_for_root(root: &str) -> String {
    let normalized = root.trim_end_matches(['/', '\\']);
    normalized
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("Default project")
        .to_string()
}

fn migrate_schema_columns(conn: &Connection) -> Result<()> {
    let version: i32 = conn
        .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
            row.get(0)
        })
        .unwrap_or(1);
    if version >= SCHEMA_VERSION {
        return Ok(());
    }
    add_column_if_missing(
        conn,
        "conversations",
        "lead_agent_id",
        "TEXT NOT NULL DEFAULT 'general'",
    )?;
    add_column_if_missing(
        conn,
        "conversations",
        "agent_mode",
        "TEXT NOT NULL DEFAULT 'single'",
    )?;
    add_column_if_missing(
        conn,
        "conversations",
        "im_session_epoch",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(conn, "conversations", "im_active_conversation_id", "TEXT")?;
    add_column_if_missing(
        conn,
        "conversations",
        "workspace_user_set",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(
        conn,
        "conversations",
        "workspace_inherit_disabled",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    add_column_if_missing(
        conn,
        "conversations",
        "im_last_interaction_at_ms",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    // v10: cron jobs track the active cron session id (advanced on daily
    // rollover). Existing rows backfill to NULL — the scheduler lazily sets it
    // on the next fire.
    add_column_if_missing(conn, "cron_jobs", "current_session_id", "TEXT")?;
    // v17: cron jobs carry an optional `deliver` string (Run → IM 出站总线).
    // Empty/NULL means no IM push after the run; otherwise the ImDeliverHook
    // parses it (e.g. "feishu", "feishu:ou_xxx", "feishu:group:chatid",
    // comma-separated, "all") and routes the final reply to IM. Backfills to
    // NULL for existing rows (no behavior change).
    add_column_if_missing(conn, "cron_jobs", "deliver", "TEXT")?;
    // v18: track last IM delivery failure for cron jobs (cleared on success).
    add_column_if_missing(conn, "cron_jobs", "last_delivery_error", "TEXT")?;
    // origin conversation binding: when set, scheduled runs execute in this
    // user conversation (continuing context) instead of an isolated cron
    // session. NULL keeps the legacy behaviour.
    add_column_if_missing(conn, "cron_jobs", "origin_conversation_id", "TEXT")?;
    // v19: one-shot schedules (Hermes-aligned soft-complete).
    add_column_if_missing(
        conn,
        "cron_jobs",
        "schedule_kind",
        "TEXT NOT NULL DEFAULT 'cron'",
    )?;
    add_column_if_missing(conn, "cron_jobs", "schedule_raw", "TEXT")?;
    webhook_sources::ensure_schema(conn)?;
    add_column_if_missing(conn, "webhook_sources", "auth_header_name", "TEXT")?;
    add_column_if_missing(
        conn,
        "webhook_sources",
        "session_mode",
        "TEXT NOT NULL DEFAULT 'per_delivery'",
    )?;
    add_column_if_missing(conn, "conversations", "last_lead_prompt_tokens", "INTEGER")?;
    add_column_if_missing(
        conn,
        "conversations",
        "session_user_id",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    // v20: sidebar conversation pin state (pinned first, then updated_at).
    add_column_if_missing(
        conn,
        "conversations",
        "is_pinned",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    // v23: per-conversation performance tier override (Composer picker).
    // NULL = no override → global agentPerformanceModes default applies.
    add_column_if_missing(conn, "conversations", "performance_mode", "TEXT")?;
    // v24: lead agent thread id. One id per conversation; not rotated on agent switch.
    add_column_if_missing(conn, "conversations", "lead_agent_instance_id", "TEXT")?;
    // 会话级召唤的专家插件 id（NULL = 未召唤专家）；重启后由 AppState 懒加载恢复。
    add_column_if_missing(conn, "conversations", "summon_expert_id", "TEXT")?;
    // v21: materialized turn-anchor flag on messages. Backfill only touches
    // user rows that should be flagged (idempotent + store_meta gated);
    // afterwards writes compute it at insert time.
    add_column_if_missing(
        conn,
        "messages",
        "is_system_generated",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    crate::conversation_store::persist::backfill_is_system_generated(conn)?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_conv_anchor
           ON messages(conversation_id, position) WHERE role = 'user' AND is_system_generated = 0;",
    )?;
    // v22: lead LLM working-set flag. Set-based JSON backfill (store_meta gated);
    // writes compute it at insert/upsert time.
    add_column_if_missing(
        conn,
        "messages",
        "context_included",
        "INTEGER NOT NULL DEFAULT 1",
    )?;
    crate::conversation_store::persist::backfill_context_included(conn)?;
    add_column_if_missing(conn, "messages", "tool_name", "TEXT")?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_conv_included_pos
           ON messages(conversation_id, position) WHERE context_included = 1;",
    )?;
    // v25: materialize payload.agentInstanceId for instance-scoped recall.
    ensure_messages_agent_instance_id(conn)?;
    ensure_messages_is_scoped(conn)?;
    crate::conversation_store::persist::backfill_thread_context_identity(conn)?;
    // v27: message provenance (`messages.origin`). `is_system_generated` is
    // derived from it — a human-authored row is a turn anchor, everything the
    // host injected is not. NULL = unclassified (legacy rows are NOT
    // backfilled; an unprovable write stays NULL rather than guessing human).
    add_column_if_missing(conn, "messages", "origin", "TEXT")?;
    // v28: turn work span on the anchor user message (see `init_schema`).
    add_column_if_missing(conn, "messages", "turn_elapsed_ms", "INTEGER")?;
    conn.execute(
        "UPDATE conversations SET session_user_id = trim(session_user_id)
         WHERE session_user_id != trim(session_user_id)",
        [],
    )?;
    ensure_conversations_user_updated_index(conn)?;
    conn.execute(
        "UPDATE conversations SET im_last_interaction_at_ms = updated_at_ms
         WHERE im_last_interaction_at_ms = 0 AND updated_at_ms > 0",
        [],
    )?;
    conn.execute(
        "UPDATE schema_version SET version = ?1",
        params![SCHEMA_VERSION],
    )?;
    log::info!("conversation_store: migrated schema to v{}", SCHEMA_VERSION);
    Ok(())
}

fn ensure_conversations_user_updated_index(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_conversations_user_updated
         ON conversations(session_user_id, updated_at_ms DESC);",
    )?;
    Ok(())
}

/// Indexes for the two per-conversation reads that run on every transcript
/// open: the in-chat 导航 outline and the lead working set.
///
/// Both queries filter on `conversation_id` plus materialized flags and then
/// need a handful of columns. Without an index that starts with those flags the
/// planner walks every row of the conversation and reads each payload to test
/// them — at 150k messages that is several seconds per conversation switch.
///
/// * `idx_messages_conv_outline` also carries the preview expression itself
///   ([`persist::outline_preview_expr`]), so the outline query is served from
///   the index alone and never touches `messages` table pages. The expression
///   must stay byte-identical to the one in `load_conversation_outline`; if it
///   ever changes, drop this index (rename it) so it is rebuilt.
/// * `idx_messages_conv_working_pos` narrows the working-set scan to the rows
///   admitted to the lead context; their payloads are still read because the
///   working set needs the bodies.
fn ensure_message_read_path_indexes(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS idx_messages_conv_outline
           ON messages(conversation_id, position, is_milestone, message_id,
                       {})
           WHERE role = 'user' AND is_system_generated = 0 AND is_scoped = 0;
         CREATE INDEX IF NOT EXISTS idx_messages_conv_working_pos
           ON messages(conversation_id, is_scoped, context_included, position);",
        crate::conversation_store::persist::outline_preview_expr()
    ))?;
    Ok(())
}

fn ensure_conversations_pinned_updated_index(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_conversations_pinned_updated
           ON conversations(is_pinned DESC, updated_at_ms DESC, id DESC);
         CREATE INDEX IF NOT EXISTS idx_conversations_project_pinned_updated
           ON conversations(project_id, is_pinned DESC, updated_at_ms DESC, id DESC);",
    )?;
    Ok(())
}

fn ensure_messages_agent_instance_id(conn: &Connection) -> Result<()> {
    add_column_if_missing(conn, "messages", "agent_instance_id", "TEXT")?;
    crate::conversation_store::persist::backfill_agent_instance_id_column(conn)?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_conv_instance_pos
           ON messages(conversation_id, agent_instance_id, position)
           WHERE agent_instance_id IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_messages_agent_instance_id
           ON messages(agent_instance_id)
           WHERE agent_instance_id IS NOT NULL;",
    )?;
    Ok(())
}

fn ensure_messages_is_scoped(conn: &Connection) -> Result<()> {
    add_column_if_missing(conn, "messages", "is_scoped", "INTEGER NOT NULL DEFAULT 0")?;
    crate::conversation_store::persist::backfill_is_scoped(conn)?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_messages_conv_lead_pos
           ON messages(conversation_id, position) WHERE is_scoped = 0;",
    )?;
    Ok(())
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    column_def: &str,
) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in rows {
        if name? == column {
            return Ok(());
        }
    }
    conn.execute(
        &format!("ALTER TABLE {table} ADD COLUMN {column} {column_def}"),
        [],
    )?;
    Ok(())
}

fn ensure_fts_schema(conn: &Connection) -> Result<()> {
    const TOKENIZER: &str = "cjk_bigram";
    /// `role` is tokenized so sidebar MATCH can use `NOT {role}: tool`.
    const SCHEMA: &str = "role_indexed";

    let tokenizer: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = 'fts_tokenizer'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let schema: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = 'fts_schema'",
            [],
            |row| row.get(0),
        )
        .optional()?;

    let schema_ok = tokenizer.as_deref() == Some(TOKENIZER)
        && schema.as_deref() == Some(SCHEMA)
        && fts_table_exists(conn)?;
    let index_empty = fts_docsize_empty(conn)?;
    let has_messages = messages_exist(conn)?;

    if schema_ok && !(index_empty && has_messages) {
        return Ok(());
    }

    if !schema_ok && fts_table_exists(conn)? {
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS messages_ai;
             DROP TRIGGER IF EXISTS messages_ad;
             DROP TRIGGER IF EXISTS messages_au;
             DROP TABLE IF EXISTS messages_fts;",
        )?;
        log::info!("conversation_store: rebuilding FTS tokenizer={TOKENIZER} schema={SCHEMA}");
        create_fts_table(conn)?;
    } else if !fts_table_exists(conn)? {
        create_fts_table(conn)?;
    } else {
        log::warn!("conversation_store: FTS index empty while messages exist; rebuilding in place");
    }

    rebuild_fts_index(conn)?;
    if has_messages && fts_docsize_empty(conn)? {
        anyhow::bail!("FTS rebuild left an empty index while messages exist");
    }

    conn.execute(
        "INSERT INTO store_meta(key, value) VALUES ('fts_tokenizer', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![TOKENIZER],
    )?;
    conn.execute(
        "INSERT INTO store_meta(key, value) VALUES ('fts_schema', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![SCHEMA],
    )?;
    Ok(())
}

fn fts_docsize_empty(conn: &Connection) -> Result<bool> {
    if !fts_table_exists(conn)? {
        return Ok(true);
    }
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM messages_fts_docsize", [], |row| {
            row.get(0)
        })
        .optional()?
        .unwrap_or(0);
    Ok(n == 0)
}

fn messages_exist(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row("SELECT EXISTS(SELECT 1 FROM messages LIMIT 1)", [], |row| {
        row.get(0)
    })?;
    Ok(n != 0)
}

fn rebuild_fts_index(conn: &Connection) -> Result<()> {
    let n = conn.execute(
        "INSERT INTO messages_fts(messages_fts) VALUES('rebuild')",
        [],
    )?;
    log::info!("conversation_store: FTS rebuilt from messages, rows={n}");
    Ok(())
}

fn fts_table_exists(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='messages_fts'",
        [],
        |row| row.get(0),
    )?;
    Ok(n > 0)
}

/// `store_meta` key holding the applied revision of the `message_count` triggers.
const MESSAGE_COUNT_TRIGGER_META: &str = "message_count_triggers";
/// Bump when the trigger bodies below change, so existing DBs pick up the new ones.
const MESSAGE_COUNT_TRIGGER_REV: &str = "1";

/// Keep `conversations.message_count` in step with the transcript row count via
/// triggers, so the hot read path is a primary-key lookup instead of a
/// `COUNT(*)` over the conversation's whole index range.
///
/// Same shape as the FTS `messages_ai/ad/au` triggers above: `AFTER INSERT`
/// bumps the parent row, `AFTER DELETE` drops it.
///
/// * `INSERT … ON CONFLICT DO UPDATE` fires the UPDATE trigger only, so
///   re-writing an existing row never double counts (and we add no UPDATE
///   trigger at all).
/// * `UPDATE messages SET position = position + 1` and the other in-place
///   payload updates are count-neutral by construction.
/// * Scope is the full transcript — scoped sub-agent rows included — exactly
///   like the `COUNT(*)` this replaces.
///
/// Versioned through `store_meta` (like `fts_tokenizer`) so the DDL runs once
/// per revision instead of on every open.
fn ensure_message_count_triggers(conn: &Connection) -> Result<()> {
    let rev: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![MESSAGE_COUNT_TRIGGER_META],
            |row| row.get(0),
        )
        .optional()?;
    if rev.as_deref() == Some(MESSAGE_COUNT_TRIGGER_REV) && message_count_triggers_exist(conn)? {
        return Ok(());
    }
    conn.execute_batch(
        "DROP TRIGGER IF EXISTS messages_count_ai;
         DROP TRIGGER IF EXISTS messages_count_ad;
         CREATE TRIGGER messages_count_ai AFTER INSERT ON messages BEGIN
           UPDATE conversations SET message_count = message_count + 1
           WHERE id = new.conversation_id;
         END;
         CREATE TRIGGER messages_count_ad AFTER DELETE ON messages BEGIN
           UPDATE conversations SET message_count = MAX(message_count - 1, 0)
           WHERE id = old.conversation_id;
         END;",
    )?;
    conn.execute(
        "INSERT INTO store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![MESSAGE_COUNT_TRIGGER_META, MESSAGE_COUNT_TRIGGER_REV],
    )?;
    log::info!(
        "conversation_store: message_count triggers installed rev={MESSAGE_COUNT_TRIGGER_REV}"
    );
    Ok(())
}

fn message_count_triggers_exist(conn: &Connection) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master
          WHERE type = 'trigger'
            AND name IN ('messages_count_ai', 'messages_count_ad')",
        [],
        |row| row.get(0),
    )?;
    Ok(n == 2)
}

/// Canonical `messages_au` body, shared by table creation and the upgrade path
/// in [`ensure_messages_au_trigger`].
///
/// `UPDATE OF` matches the `SET` column list, not whether the value changed, so
/// `UPDATE messages SET content = content` still re-indexes (see the test that
/// locks that in). The three `UNINDEXED` columns stay listed: they are stored in
/// the FTS row, so they must not drift either.
const MESSAGES_AU_TRIGGER_SQL: &str = "CREATE TRIGGER IF NOT EXISTS messages_au
   AFTER UPDATE OF content, conversation_id, message_id, role ON messages
 BEGIN
   INSERT INTO messages_fts(messages_fts, rowid, content, conversation_id, message_id, role)
   VALUES ('delete', old.id, old.content, old.conversation_id, old.message_id, old.role);
   INSERT INTO messages_fts(rowid, content, conversation_id, message_id, role)
   VALUES (new.id, new.content, new.conversation_id, new.message_id, new.role);
 END;";

/// Whitespace-normalized fragment that identifies the narrow form inside
/// `sqlite_master.sql` (a stale wide trigger is `AFTER UPDATE ON messages`).
const MESSAGES_AU_TRIGGER_NARROW: &str =
    "AFTER UPDATE OF content, conversation_id, message_id, role ON messages";

/// `store_meta` key holding the applied revision of the `messages_au` trigger.
const MESSAGES_AU_TRIGGER_META: &str = "messages_au_trigger";
/// Bump when [`MESSAGES_AU_TRIGGER_SQL`] changes, so existing DBs pick it up.
const MESSAGES_AU_TRIGGER_REV: &str = "2";

/// Narrow `messages_au` to the columns that actually feed the FTS row, and
/// upgrade databases created before the narrowing on their first open.
///
/// The trigger used to be `AFTER UPDATE ON messages`, so every in-place column
/// write (`is_milestone`, `context_included`, `is_scoped`, `origin`,
/// `turn_elapsed_ms`, …) paid a `'delete'` + re-insert of the row's whole
/// `content` through the `cjk_bigram` tokenizer.
///
/// Versioned through `store_meta` like the `message_count` triggers, but the
/// stored SQL is verified too: a DB whose trigger still has the wide body is
/// upgraded even when the revision key already claims the current revision.
///
/// Only the definition changes — the index contents stay valid, so nothing is
/// rebuilt here.
fn ensure_messages_au_trigger(conn: &Connection) -> Result<()> {
    if !fts_table_exists(conn)? {
        return Ok(());
    }
    let rev: Option<String> = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = ?1",
            params![MESSAGES_AU_TRIGGER_META],
            |row| row.get(0),
        )
        .optional()?;
    if rev.as_deref() == Some(MESSAGES_AU_TRIGGER_REV) && messages_au_trigger_is_narrow(conn)? {
        return Ok(());
    }
    conn.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS messages_au;\n{MESSAGES_AU_TRIGGER_SQL}"
    ))?;
    conn.execute(
        "INSERT INTO store_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![MESSAGES_AU_TRIGGER_META, MESSAGES_AU_TRIGGER_REV],
    )?;
    log::info!(
        "conversation_store: messages_au narrowed to UPDATE OF rev={MESSAGES_AU_TRIGGER_REV}"
    );
    Ok(())
}

/// True when `messages_au` is the narrow `UPDATE OF` form (a missing trigger
/// reads as `false`, so the caller reinstalls it).
fn messages_au_trigger_is_narrow(conn: &Connection) -> Result<bool> {
    let sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'messages_au'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(sql
        .map(|sql| {
            sql.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .contains(MESSAGES_AU_TRIGGER_NARROW)
        })
        .unwrap_or(false))
}

fn create_fts_table(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
           content,
           conversation_id UNINDEXED,
           message_id UNINDEXED,
           role,
           content='messages',
           content_rowid='id',
           tokenize='cjk_bigram'
         );
         CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
           INSERT INTO messages_fts(rowid, content, conversation_id, message_id, role)
           VALUES (new.id, new.content, new.conversation_id, new.message_id, new.role);
         END;
         CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
           INSERT INTO messages_fts(messages_fts, rowid, content, conversation_id, message_id, role)
           VALUES ('delete', old.id, old.content, old.conversation_id, old.message_id, old.role);
         END;",
    )?;
    conn.execute_batch(MESSAGES_AU_TRIGGER_SQL)?;
    Ok(())
}

/// Release the managed worktree of a conversation that was just deleted.
///
/// Best-effort by design: the conversation row is already gone, so a refused
/// removal (uncommitted or ignored content) must not fail the delete. The tree is
/// then left on disk and its owner record points at a dead conversation, which
/// means the next prune may clean it once it is clean — the path is logged so it
/// stays discoverable in the meantime.
fn remove_worktree_for_deleted_conversation(conversation_id: &str, workspace_root: &str) {
    let path = workspace_root.trim();
    if path.is_empty() {
        return;
    }
    match crate::worktree::session::remove_for_conversation(conversation_id, path) {
        Ok(Some(root)) => log::info!(
            "worktree: removed {} with conversation {conversation_id}",
            root.display()
        ),
        Ok(None) => {}
        Err(error) => log::warn!(
            "worktree: kept {path} after deleting conversation {conversation_id}: {error:#}"
        ),
    }
}
