//! Attachment manager: single entry point for stored attachments.
//!
//! New attachments are keyed by a globally unique 12-hex id and stored under
//! `data:attachments/{id[..4]}/{id}_{safe_name}` (the bucket is the id prefix,
//! never a conversation id). Metadata lives in the `attachments` table; legacy
//! `data:attachments/{conv}/{id}_{name}` files remain readable and are
//! backfilled into the table on first lookup.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::conversation_store::attachments::{
    AttachmentRecord, SOURCE_LEGACY, SOURCE_UPLOAD,
};
use crate::conversation_store::ConversationStore;
use crate::env::Environment;
use crate::models::MediaAttachment;
use crate::user_data_paths::UserRelPath;

use super::filename::{normalize_inbound_filename, safe_attachment_basename};
use super::scope::MediaScope;
use super::store::{
    attachment_dir_in_env, attachment_kind_for_name, ensure_composer_attachment_size, host_io,
    is_file_in, mime_from_path, next_short_attachment_id, SHORT_ATTACHMENT_ID_LEN,
};

/// True for a 12-character lowercase hex attachment id.
pub fn is_short_attachment_id(raw: &str) -> bool {
    raw.len() == SHORT_ATTACHMENT_ID_LEN && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strip the `pointer-media://` scheme (and leading `/`) from a media ref.
pub(crate) fn media_ref_rel(raw: &str) -> &str {
    raw.trim()
        .strip_prefix(super::path_hint::MEDIA_URI_SCHEME)
        .unwrap_or(raw.trim())
        .trim_start_matches('/')
}

/// `482af79dec0f_sample-envd.pdf` 匹配裸文件名 `sample-envd.pdf` 或完整 basename。
fn storage_basename_matches_id_prefix(att: &MediaAttachment, needle: &str) -> bool {
    let Some(base) = att
        .storage_rel_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .and_then(|p| p.rsplit('/').next())
    else {
        return false;
    };
    if base.eq_ignore_ascii_case(needle) {
        return true;
    }
    let prefix = format!("{}_", att.id);
    base.strip_prefix(&prefix)
        .is_some_and(|rest| rest.eq_ignore_ascii_case(needle))
}

fn normalize_id(raw: &str) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase();
    is_short_attachment_id(&id).then_some(id)
}

/// Lenient form used by legacy lookups: any non-empty hex prefix is allowed
/// (the old directory scan only required hex digits).
fn normalize_legacy_id(raw: &str) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(id)
}

fn normalize_source(source: &str) -> String {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        SOURCE_UPLOAD.to_string()
    } else {
        trimmed.to_string()
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Load a row from the global store. Returns `Ok(None)` for malformed ids.
pub fn load_attachment_record(id: &str) -> Result<Option<AttachmentRecord>> {
    let Some(id) = normalize_id(id) else {
        return Ok(None);
    };
    let store = crate::conversation_store::global_store()?;
    store.attachments_get(&id)
}

/// Whether `record` may be served for a conversation with `scope`.
pub(crate) fn record_visible_to_scope(record: &AttachmentRecord, scope: &MediaScope) -> bool {
    match scope {
        MediaScope::Anonymous { conversation_id } => {
            record.owner_conversation_id == *conversation_id
        }
        MediaScope::User {
            session_user_id,
            conversation_id,
        } => {
            record.owner_conversation_id == *conversation_id
                || (!session_user_id.is_empty() && record.owner_user_id == *session_user_id)
        }
    }
}

pub struct AttachmentManager {
    store: Arc<ConversationStore>,
}

impl AttachmentManager {
    /// Manager backed by the process-global conversation store.
    pub fn new() -> Result<Self> {
        Ok(Self {
            store: crate::conversation_store::global_store()?,
        })
    }

    /// Manager backed by an explicit store (tests / isolated stores).
    pub fn with_store(store: Arc<ConversationStore>) -> Self {
        Self { store }
    }

    /// Write bytes as a new attachment: file under `data:attachments/{bucket}/`
    /// + one `attachments` row. `source` defaults to `upload` when empty.
    pub fn create_bytes(
        &self,
        scope: &MediaScope,
        env: &dyn Environment,
        bytes: &[u8],
        file_name: &str,
        source: &str,
    ) -> Result<AttachmentRecord> {
        self.create_with(scope, env, bytes.len() as u64, file_name, source, |path| {
            env.write_file(path, bytes)
        })
    }

    /// Copy a host file into the attachment store.
    pub fn create_from_path(
        &self,
        scope: &MediaScope,
        env: &dyn Environment,
        source_path: &Path,
        file_name: &str,
        source: &str,
    ) -> Result<AttachmentRecord> {
        if scope.owner_conversation_id().trim().is_empty() {
            anyhow::bail!("conversation_id required");
        }
        let source_file = super::access::normalize_user_path(&source_path.to_string_lossy())
            .with_context(|| format!("normalize attachment source {}", source_path.display()))?;
        // 源是宿主文件选择器给出的路径（不在用户卷里）：只有宿主环境看得见。
        let io = host_io();
        if !is_file_in(io.as_ref(), &source_file) {
            anyhow::bail!("文件不存在: {}", source_file.display());
        }
        let display_name = {
            let trimmed = file_name.trim();
            if !trimmed.is_empty() {
                trimmed.to_string()
            } else {
                source_file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("attachment")
                    .to_string()
            }
        };
        let meta = io
            .metadata(&source_file)
            .with_context(|| format!("stat attachment source {}", source_file.display()))?;
        ensure_composer_attachment_size(meta.len, &display_name)?;
        self.create_with(scope, env, meta.len, &display_name, source, |path| {
            env.copy_from_host_file(&source_file, path)
        })
    }

    fn create_with<F>(
        &self,
        scope: &MediaScope,
        env: &dyn Environment,
        size_bytes: u64,
        file_name: &str,
        source: &str,
        write: F,
    ) -> Result<AttachmentRecord>
    where
        F: FnOnce(&Path) -> Result<()>,
    {
        let conversation_id = scope.owner_conversation_id();
        if conversation_id.trim().is_empty() {
            anyhow::bail!("attachments require a conversation id");
        }
        let data_root = env.data_root();
        if data_root.as_os_str().is_empty() {
            anyhow::bail!("执行环境缺少数据卷根，无法写入附件");
        }
        // Path uses the safe basename; the record keeps the original display name.
        let safe_name = safe_attachment_basename(file_name);
        let stored_name = if safe_name.is_empty() {
            "attachment".to_string()
        } else {
            safe_name
        };
        let display_name = {
            let normalized = normalize_inbound_filename(file_name);
            if normalized.is_empty() {
                stored_name.clone()
            } else {
                normalized
            }
        };

        let mut value = next_short_attachment_id();
        let mut allocated: Option<(String, PathBuf, String)> = None;
        for _ in 0..=0xFF_FFFF {
            let id = format!("{value:0width$x}", width = SHORT_ATTACHMENT_ID_LEN);
            let bucket = id[..4].to_string();
            let dir = data_root.join("attachments").join(&bucket);
            let path = dir.join(format!("{id}_{stored_name}"));
            let rel = format!("data:attachments/{bucket}/{id}_{stored_name}");
            if !env.exists(&path) && self.get(&id)?.is_none() {
                allocated = Some((id, path, rel));
                break;
            }
            value = (value + 1) & 0xFFFF_FFFF_FFFF;
        }
        let Some((id, path, rel)) = allocated else {
            anyhow::bail!("unable to allocate a unique 12-character attachment ID");
        };

        if let Some(dir) = path.parent() {
            env.create_dir_all(dir)
                .with_context(|| format!("create attachment dir {}", dir.display()))?;
        }
        if let Err(e) = write(&path) {
            let _ = env.remove_file(&path);
            return Err(e).with_context(|| format!("write attachment file {}", path.display()));
        }
        let record = AttachmentRecord {
            id: id.clone(),
            owner_user_id: scope.owner_user_id().to_string(),
            owner_conversation_id: scope.owner_conversation_id().to_string(),
            storage_rel_path: rel.clone(),
            file_name: display_name,
            kind: attachment_kind_for_name(&stored_name),
            mime_type: mime_from_path(&path),
            size_bytes,
            source: normalize_source(source),
            created_at_ms: now_ms(),
        };
        if let Err(e) = self.store.attachments_upsert(&record) {
            let _ = env.remove_file(&path);
            return Err(e).context("persist attachment metadata");
        }
        log::info!(
            "attachment created conv={} owner={} id={} source={} rel={} ({} bytes)",
            record.owner_conversation_id,
            record.owner_user_id,
            record.id,
            record.source,
            record.storage_rel_path,
            record.size_bytes
        );
        Ok(record)
    }

    /// Look up one attachment row by id.
    pub fn get(&self, id: &str) -> Result<Option<AttachmentRecord>> {
        let Some(id) = normalize_id(id) else {
            return Ok(None);
        };
        self.store.attachments_get(&id)
    }

    /// Resolve the host path of a stored attachment (only when the file exists).
    pub fn resolve_path(&self, id: &str) -> Result<Option<PathBuf>> {
        let Some(record) = self.get(id)? else {
            return Ok(None);
        };
        Ok(self.record_host_path(&record))
    }

    fn record_host_path(&self, record: &AttachmentRecord) -> Option<PathBuf> {
        let scope =
            MediaScope::for_owner(&record.owner_user_id, &record.owner_conversation_id).ok()?;
        let env = scope.host_env().ok()?;
        let stored = UserRelPath::decode(&record.storage_rel_path).ok()?;
        let root = match stored.root {
            crate::user_data_paths::UserRootKind::Home => env.home_root(),
            crate::user_data_paths::UserRootKind::Data => env.data_root(),
        };
        if root.as_os_str().is_empty() {
            return None;
        }
        let path = stored.join_host(env.home_root(), env.data_root());
        if !path.starts_with(&root) || !is_file_in(env.as_ref(), &path) {
            return None;
        }
        let canonical = env.canonicalize(&path).ok()?;
        canonical.starts_with(&root).then_some(canonical)
    }

    /// List attachments owned by a scope: all of the user's for [`MediaScope::User`],
    /// the anonymous conversation's for [`MediaScope::Anonymous`].
    pub fn list(&self, scope: &MediaScope) -> Result<Vec<AttachmentRecord>> {
        match scope {
            MediaScope::Anonymous { conversation_id } => {
                self.store.attachments_list_by_conversation(conversation_id)
            }
            MediaScope::User {
                session_user_id, ..
            } => self.store.attachments_list_by_owner_user(session_user_id),
        }
    }

    pub fn list_by_conversation(&self, conversation_id: &str) -> Result<Vec<AttachmentRecord>> {
        self.store.attachments_list_by_conversation(conversation_id)
    }

    /// Delete one attachment: remove the row and the stored file (best effort).
    pub fn delete(&self, id: &str) -> Result<bool> {
        let Some(id) = normalize_id(id) else {
            return Ok(false);
        };
        let Some(record) = self.store.attachments_get(&id)? else {
            return Ok(false);
        };
        self.remove_record_file(&record);
        self.store.attachments_delete(&id)
    }

    /// Delete every attachment owned by a conversation; returns how many rows went away.
    pub fn delete_by_conversation(&self, conversation_id: &str) -> Result<usize> {
        let records = self.store.attachments_delete_by_conversation(conversation_id)?;
        for record in &records {
            self.remove_record_file(record);
        }
        Ok(records.len())
    }

    fn remove_record_file(&self, record: &AttachmentRecord) {
        let Ok(scope) =
            MediaScope::for_owner(&record.owner_user_id, &record.owner_conversation_id)
        else {
            return;
        };
        let Ok(env) = scope.host_env() else {
            return;
        };
        let Ok(stored) = UserRelPath::decode(&record.storage_rel_path) else {
            return;
        };
        let path = stored.join_host(env.home_root(), env.data_root());
        if let Err(e) = env.remove_file(&path) {
            log::warn!(
                "attachment delete: remove {} failed: {e:#}",
                path.display()
            );
        }
    }

    /// Convert a stored row into the message-facing [`MediaAttachment`].
    pub fn to_media_attachment(&self, record: &AttachmentRecord) -> MediaAttachment {
        MediaAttachment {
            id: record.id.clone(),
            kind: record.kind.clone(),
            mime_type: record.mime_type.clone(),
            file_name: record.file_name.clone(),
            size_bytes: record.size_bytes,
            storage_rel_path: Some(record.storage_rel_path.clone()),
            content_base64: None,
            derived_text: None,
            local_abs_path: self
                .record_host_path(record)
                .map(|p| p.to_string_lossy().to_string()),
            remote_url: None,
            oss_object_key: None,
        }
    }

    /// Table lookup first (owner-checked), then legacy conversation-directory scan
    /// with lazy backfill into `attachments`. Returns the full record (incl. owner).
    pub fn find_record_for_conversation(
        &self,
        conversation_id: &str,
        raw_id: &str,
    ) -> Result<Option<AttachmentRecord>> {
        let Some(id) = normalize_legacy_id(raw_id) else {
            return Ok(None);
        };
        let scope = MediaScope::for_conversation(conversation_id)?;
        if is_short_attachment_id(&id) {
            if let Some(record) = self.store.attachments_get(&id)? {
                if record_visible_to_scope(&record, &scope) {
                    return Ok(Some(record));
                }
                return Ok(None);
            }
        }
        let Some(record) = self.legacy_lookup(&scope, conversation_id, &id)? else {
            return Ok(None);
        };
        self.store.attachments_upsert(&record)?;
        Ok(Some(record))
    }

    /// Table-only lookup by id, owner-checked against the conversation.
    /// No legacy directory scan and no backfill side effects.
    pub fn get_for_conversation(
        &self,
        conversation_id: &str,
        raw_id: &str,
    ) -> Result<Option<AttachmentRecord>> {
        let Some(id) = normalize_id(raw_id) else {
            return Ok(None);
        };
        let Some(record) = self.store.attachments_get(&id)? else {
            return Ok(None);
        };
        let scope = MediaScope::for_conversation(conversation_id)?;
        Ok(record_visible_to_scope(&record, &scope).then_some(record))
    }

    /// Message-facing lookup (table first, legacy scan + backfill fallback).
    pub fn find_for_conversation(
        &self,
        conversation_id: &str,
        raw_id: &str,
    ) -> Result<Option<MediaAttachment>> {
        Ok(self
            .find_record_for_conversation(conversation_id, raw_id)?
            .map(|record| self.to_media_attachment(&record)))
    }

    /// Message-facing lookup by attachment id (trimmed; empty → `None`).
    pub fn find_by_id(
        &self,
        conversation_id: &str,
        attachment_id: &str,
    ) -> Result<Option<MediaAttachment>> {
        let id = attachment_id.trim();
        if id.is_empty() {
            return Ok(None);
        }
        self.find_for_conversation(conversation_id, id)
    }

    /// Fallback lookup for `media_understand` `attachmentId` inside a cron job
    /// run: the attachment may be owned by the job's dedicated
    /// `cronjob-{job_id}` conversation while the turn runs in the job's origin
    /// conversation or its `cron:{job_id}:{date}` session.
    ///
    /// Access checks (all must hold):
    /// - the row exists and its owner conversation is `cronjob-{job_id}`;
    /// - that job exists and runs in the current conversation (origin, stable
    ///   `cron:{job_id}` key, or its daily session);
    /// - when both sides carry a user id, the attachment owner matches the
    ///   conversation's `session_user_id`.
    pub fn find_by_id_for_cron_runtime(
        &self,
        conversation_id: &str,
        attachment_id: &str,
    ) -> Result<Option<MediaAttachment>> {
        let Some(id) = normalize_id(attachment_id) else {
            return Ok(None);
        };
        let conv = conversation_id.trim();
        if conv.is_empty() {
            return Ok(None);
        }
        let Some(record) = self.store.attachments_get(&id)? else {
            return Ok(None);
        };
        let Some(job_id) = record
            .owner_conversation_id
            .strip_prefix("cronjob-")
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Ok(None);
        };
        let Some(job) = self.store.cron_jobs_get(job_id)? else {
            return Ok(None);
        };
        let origin_bound = job
            .origin_conversation_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|origin| origin == conv);
        let job_runs_here = origin_bound
            || job.conversation_id == conv
            || job.current_session_id.as_deref() == Some(conv)
            || conv == format!("cron:{job_id}")
            || conv.starts_with(&format!("cron:{job_id}:"));
        if !job_runs_here {
            return Ok(None);
        }
        let owner_uid = record.owner_user_id.trim();
        let conv_uid = self.store.session_user_id(conv).unwrap_or_default();
        if !owner_uid.is_empty() && !conv_uid.trim().is_empty() && owner_uid != conv_uid.trim() {
            return Ok(None);
        }
        Ok(Some(self.to_media_attachment(&record)))
    }

    /// Find the most recent attachment matching a `pointer-media://` ref (or a
    /// bare display name).
    ///
    /// Order: 12-hex id embedded in the ref (table + legacy scan, owner-checked)
    /// → message-JSON attachments of the conversation → `attachments` rows of
    /// the conversation (newest first).
    pub fn find_by_media_ref(
        &self,
        conversation_id: &str,
        media_ref: &str,
    ) -> Result<Option<MediaAttachment>> {
        let rel = media_ref_rel(media_ref);
        if rel.is_empty() {
            return Ok(None);
        }
        let tail_id = rel.rsplit('/').next().unwrap_or(rel);
        let candidate_id = super::store::short_attachment_id_from_sandbox_rel(rel).or_else(|| {
            let tail = tail_id.trim().to_ascii_lowercase();
            is_short_attachment_id(&tail).then_some(tail)
        });
        if let Some(id) = candidate_id {
            if let Some(att) = self.find_for_conversation(conversation_id, &id)? {
                return Ok(Some(att));
            }
        }
        let found = self.store.find_user_attachment(
            conversation_id,
            rel,
            tail_id,
            |att| {
                att.storage_rel_path
                    .as_deref()
                    .is_some_and(|p| p.trim() == rel)
                    || att.id == tail_id
                    || att
                        .storage_rel_path
                        .as_deref()
                        .is_some_and(|p| p.rsplit('/').next() == Some(tail_id))
                    || att.file_name.eq_ignore_ascii_case(tail_id)
                    || storage_basename_matches_id_prefix(att, tail_id)
                    || tail_id
                        .strip_prefix(&format!("{}_", att.id))
                        .is_some_and(|rest| !rest.is_empty())
            },
        )?;
        if found.is_some() {
            return Ok(found);
        }
        // Ask-card uploads live only in the attachments table (not in message JSON):
        // match bare display names / storage basenames against this conversation's rows.
        let records = self.list_by_conversation(conversation_id)?;
        for record in records.iter().rev() {
            let att = self.to_media_attachment(record);
            if att.file_name.eq_ignore_ascii_case(tail_id)
                || storage_basename_matches_id_prefix(&att, tail_id)
            {
                return Ok(Some(att));
            }
        }
        Ok(None)
    }

    /// Most recent user-message attachments for a conversation (message JSON).
    pub fn recent_user_attachments(
        &self,
        conversation_id: &str,
        min_count: usize,
    ) -> Result<Vec<MediaAttachment>> {
        self.store
            .load_recent_user_attachments(conversation_id, min_count)
    }

    fn legacy_lookup(
        &self,
        scope: &MediaScope,
        conversation_id: &str,
        id: &str,
    ) -> Result<Option<AttachmentRecord>> {
        let env = scope.write_env()?;
        let (dir, rel_base) = attachment_dir_in_env(env.as_ref(), conversation_id)?;
        let io = crate::env::io_for_path(&dir)?;
        if !io.exists(&dir) {
            return Ok(None);
        }
        let prefix = format!("{id}_");
        let Some(entry) = io
            .list_dir(&dir)?
            .into_iter()
            .find(|entry| !entry.is_dir && entry.name.starts_with(&prefix))
        else {
            return Ok(None);
        };
        let file_name = entry
            .name
            .split_once('_')
            .map(|(_, rest)| rest.to_string())
            .filter(|rest| !rest.is_empty())
            .unwrap_or_else(|| entry.name.clone());
        let size_bytes = io.metadata(&entry.path).map(|meta| meta.len).unwrap_or(0);
        Ok(Some(AttachmentRecord {
            id: id.to_string(),
            owner_user_id: scope.owner_user_id().to_string(),
            owner_conversation_id: scope.owner_conversation_id().to_string(),
            storage_rel_path: format!("{rel_base}/{}", entry.name),
            kind: attachment_kind_for_name(&file_name),
            mime_type: mime_from_path(&entry.path),
            file_name,
            size_bytes,
            source: SOURCE_LEGACY.to_string(),
            created_at_ms: now_ms(),
        }))
    }
}

/// Validate the `attachments` payload of a cron job create / update request.
///
/// Every attachment must carry a non-empty `storageRelPath` that resolves to a
/// stored attachment owned by the job's dedicated `cronjob-{job_id}`
/// conversation (that is the conversation uploads use for task attachments).
/// Errors name the offending entry so the API caller can surface them verbatim.
pub fn validate_cron_job_attachments(
    job_id: &str,
    attachments: &[MediaAttachment],
) -> Result<()> {
    if attachments.is_empty() {
        return Ok(());
    }
    let manager = AttachmentManager::new()?;
    let owner_conv = crate::conversation_store::cron_jobs::attachment_conversation_id(job_id);
    for (idx, att) in attachments.iter().enumerate() {
        let label = if att.file_name.trim().is_empty() {
            format!("attachments[{idx}]")
        } else {
            format!("attachments[{idx}] ({})", att.file_name.trim())
        };
        let Some(rel) = att
            .storage_rel_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            anyhow::bail!("{label}: storageRelPath is required");
        };
        let Some(found) = manager.find_by_media_ref(&owner_conv, rel)? else {
            anyhow::bail!("{label}: attachment not found in {owner_conv}: {rel}");
        };
        // `find_by_media_ref` is visible to the whole owner user; pin the row
        // to this job's own conversation.
        let belongs = manager
            .get(&found.id)?
            .is_some_and(|record| record.owner_conversation_id == owner_conv);
        if !belongs {
            anyhow::bail!("{label}: attachment does not belong to {owner_conv}: {rel}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::isolate_app_data_dir;

    fn global_manager() -> AttachmentManager {
        AttachmentManager::new().expect("global store")
    }

    fn anon_scope(conv: &str) -> MediaScope {
        MediaScope::for_owner("", conv).expect("anonymous scope")
    }

    #[test]
    fn create_bytes_writes_bucketed_layout_and_table_row() {
        let _data = isolate_app_data_dir();
        let scope = anon_scope("conv-manager-create");
        let env = scope.write_env().expect("write env");
        let manager = global_manager();

        let record = manager
            .create_bytes(&scope, env.as_ref(), b"hello", "report.txt", "upload")
            .expect("create bytes");
        assert!(is_short_attachment_id(&record.id), "id={}", record.id);
        assert_eq!(
            record.storage_rel_path,
            format!(
                "data:attachments/{}/{}_{}",
                &record.id[..4],
                record.id,
                "report.txt"
            )
        );
        assert_eq!(record.owner_user_id, "");
        assert_eq!(record.owner_conversation_id, "conv-manager-create");
        assert_eq!(record.file_name, "report.txt");
        assert_eq!(record.kind, "document");
        assert_eq!(record.mime_type, "text/plain");
        assert_eq!(record.size_bytes, 5);
        assert_eq!(record.source, "upload");
        assert!(record.created_at_ms > 0);

        // File lands in the id bucket (not a conversation directory).
        let stored = UserRelPath::decode(&record.storage_rel_path).expect("decode rel");
        let file = stored.join_host(env.home_root(), env.data_root());
        assert!(file.is_file(), "missing {}", file.display());
        assert_eq!(std::fs::read(&file).unwrap(), b"hello");

        // Row is persisted and queryable by id.
        let row = manager.get(&record.id).expect("get").expect("row");
        assert_eq!(row, record);

        // Host path resolution uses the record owner, not a conversation segment.
        let resolved = manager.resolve_path(&record.id).expect("resolve").expect("path");
        assert_eq!(std::fs::read(&resolved).unwrap(), b"hello");

        // Message-facing conversion carries rel + local path.
        let att = manager.to_media_attachment(&record);
        assert_eq!(att.id, record.id);
        assert_eq!(att.file_name, "report.txt");
        assert_eq!(att.storage_rel_path.as_deref(), Some(record.storage_rel_path.as_str()));
        assert!(att.local_abs_path.is_some());

        // Compat: media_abs_path_unscoped resolves the new layout through the table.
        let abs = crate::media::store::media_abs_path_unscoped(&record.storage_rel_path)
            .expect("unscoped resolve");
        assert_eq!(abs, resolved);

        // Bucket segment is not read as a conversation id.
        let decoded = UserRelPath::decode(&record.storage_rel_path).unwrap();
        assert_eq!(
            crate::media::store::conversation_segment_from_user_rel(&decoded),
            ""
        );
    }

    #[test]
    fn record_keeps_display_name_while_path_uses_safe_basename() {
        let _data = isolate_app_data_dir();
        let conv = "conv-manager-display";
        let scope = anon_scope(conv);
        let env = scope.write_env().expect("write env");
        let manager = global_manager();

        let record = manager
            .create_bytes(&scope, env.as_ref(), b"x", "../../evil clip.txt", "upload")
            .expect("create");
        // Record keeps the normalized display name; the file path is sanitized.
        assert_eq!(record.file_name, "evil clip.txt");
        assert!(
            record.storage_rel_path.ends_with("_evil_clip.txt"),
            "rel={}",
            record.storage_rel_path
        );
        assert_eq!(record.kind, "document");

        let found = manager
            .find_record_for_conversation(conv, &record.id)
            .unwrap()
            .expect("record found");
        assert_eq!(found.owner_conversation_id, conv);
        assert_eq!(found.file_name, "evil clip.txt");

        // Table-only lookup is owner-checked and has no legacy scan fallback.
        assert!(manager
            .get_for_conversation(conv, &record.id)
            .unwrap()
            .is_some());
        assert!(manager
            .get_for_conversation("conv-manager-display-other", &record.id)
            .unwrap()
            .is_none());
        assert!(manager
            .find_record_for_conversation("conv-manager-display-other", &record.id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn find_by_id_and_media_ref_resolve_through_manager() {
        let _data = isolate_app_data_dir();
        let conv = "conv-manager-lookup";
        let scope = anon_scope(conv);
        let env = scope.write_env().expect("write env");
        let manager = global_manager();
        let record = manager
            .create_bytes(&scope, env.as_ref(), b"hello", "ticket.pdf", "upload")
            .expect("create");

        let by_id = manager.find_by_id(conv, &record.id).unwrap().expect("by id");
        assert_eq!(by_id.id, record.id);
        assert_eq!(by_id.file_name, "ticket.pdf");
        assert!(manager.find_by_id(conv, "  ").unwrap().is_none());

        let ref_uri = format!("pointer-media://{}", record.storage_rel_path);
        let by_ref = manager
            .find_by_media_ref(conv, &ref_uri)
            .unwrap()
            .expect("by ref");
        assert_eq!(by_ref.id, record.id);
        // Owner check: another conversation cannot resolve the same ref.
        assert!(manager
            .find_by_media_ref("conv-manager-lookup-other", &ref_uri)
            .unwrap()
            .is_none());

        // Bare display name resolves from the table (not present in message JSON).
        let by_name = manager
            .find_by_media_ref(conv, "ticket.pdf")
            .unwrap()
            .expect("by name");
        assert_eq!(by_name.id, record.id);
        assert!(manager.find_by_media_ref(conv, "  ").unwrap().is_none());

        assert!(manager
            .recent_user_attachments(conv, 3)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn list_and_delete_roundtrip() {
        let _data = isolate_app_data_dir();
        let conv = "conv-manager-list";
        let scope = anon_scope(conv);
        let env = scope.write_env().expect("write env");
        let manager = global_manager();

        let a = manager
            .create_bytes(&scope, env.as_ref(), b"a", "a.txt", "")
            .expect("create a");
        let b = manager
            .create_bytes(&scope, env.as_ref(), b"bb", "b.png", "generated")
            .expect("create b");
        assert_eq!(a.source, "upload");
        assert_eq!(b.source, "generated");

        let listed = manager.list(&scope).expect("list");
        let ids: Vec<&str> = listed.iter().map(|r| r.id.as_str()).collect();
        assert!(ids.contains(&a.id.as_str()) && ids.contains(&b.id.as_str()));
        assert_eq!(manager.list_by_conversation(conv).unwrap().len(), 2);

        let a_path = manager.resolve_path(&a.id).unwrap().expect("a path");
        assert!(manager.delete(&a.id).expect("delete a"));
        assert!(!manager.delete(&a.id).expect("delete a again"));
        assert!(manager.get(&a.id).unwrap().is_none());
        assert!(!a_path.exists(), "file should be removed with the row");
        assert_eq!(manager.list(&scope).unwrap().len(), 1);

        assert_eq!(manager.delete_by_conversation(conv).expect("delete conv"), 1);
        assert!(manager.list(&scope).unwrap().is_empty());
        assert!(manager.resolve_path(&b.id).unwrap().is_none());
    }

    #[test]
    fn legacy_path_is_found_and_backfilled() {
        let _data = isolate_app_data_dir();
        let conv = "conv-manager-legacy";
        let scope = anon_scope(conv);
        let env = scope.write_env().expect("write env");
        let manager = global_manager();

        // Legacy layout: data:attachments/{conv}/{id}_{name} (no table row).
        let legacy_id = "abcdef123456";
        let dir = env.data_root().join("attachments").join(conv);
        std::fs::create_dir_all(&dir).unwrap();
        let legacy_file = dir.join(format!("{legacy_id}_ticket.pdf"));
        std::fs::write(&legacy_file, b"legacy-bytes").unwrap();
        assert!(manager.get(legacy_id).unwrap().is_none());

        let found = manager
            .find_for_conversation(conv, legacy_id)
            .expect("legacy lookup")
            .expect("legacy attachment");
        assert_eq!(found.id, legacy_id);
        assert_eq!(found.file_name, "ticket.pdf");
        assert_eq!(found.size_bytes, 12);
        assert_eq!(
            found.storage_rel_path.as_deref(),
            Some(format!("data:attachments/{conv}/{legacy_id}_ticket.pdf").as_str())
        );
        assert!(found.local_abs_path.is_some());

        // Lazy backfill wrote one row marked legacy.
        let row = manager.get(legacy_id).unwrap().expect("backfilled row");
        assert_eq!(row.source, "legacy");
        assert_eq!(row.owner_conversation_id, conv);

        // Legacy path resolution stays on the old conversation-segment route.
        let legacy_rel = format!("data:attachments/{conv}/{legacy_id}_ticket.pdf");
        let abs = crate::media::store::media_abs_path_unscoped(&legacy_rel)
            .expect("legacy unscoped resolve");
        assert_eq!(std::fs::read(&abs).unwrap(), b"legacy-bytes");
        let decoded = UserRelPath::decode(&legacy_rel).unwrap();
        assert_eq!(
            crate::media::store::conversation_segment_from_user_rel(&decoded),
            conv
        );
    }

    #[test]
    fn compat_wrapper_records_source_and_table_row() {
        let _data = isolate_app_data_dir();
        let conv = "conv-manager-source";
        let rel = crate::media::store::save_attachment_bytes_with_source(
            conv,
            b"png-bytes",
            "gen.png",
            "generated",
        )
        .expect("save with source");
        let id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel).expect("short id");
        let manager = global_manager();
        let row = manager.get(&id).unwrap().expect("row");
        assert_eq!(row.source, "generated");
        assert_eq!(row.kind, "image");
        assert_eq!(row.mime_type, "image/png");
        assert_eq!(row.owner_conversation_id, conv);
        assert_eq!(row.storage_rel_path, rel);

        // Default wrapper (no source argument) records `upload`.
        let rel = crate::media::store::save_attachment_bytes(conv, "ignored", b"txt", "a.txt")
            .expect("save default source");
        let id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel).expect("short id");
        assert_eq!(manager.get(&id).unwrap().expect("row").source, "upload");
    }

    #[test]
    fn legacy_lookup_does_not_leak_across_conversations() {
        let _data = isolate_app_data_dir();
        let conv = "conv-manager-owned";
        let scope = anon_scope(conv);
        let env = scope.write_env().expect("write env");
        let manager = global_manager();
        let record = manager
            .create_bytes(&scope, env.as_ref(), b"secret", "secret.txt", "upload")
            .expect("create");

        assert!(manager
            .find_for_conversation("conv-manager-other", &record.id)
            .expect("lookup other")
            .is_none());
        assert!(manager
            .find_for_conversation(conv, &record.id)
            .expect("lookup own")
            .is_some());
    }

    #[test]
    fn validate_cron_job_attachments_requires_job_owned_storage() {
        let _data = isolate_app_data_dir();
        let job_conv = crate::conversation_store::cron_jobs::attachment_conversation_id("job-val");
        let rel = crate::media::save_attachment_bytes(&job_conv, "ignored", b"data", "doc.txt")
            .expect("save");
        let id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel).expect("id");
        let att = MediaAttachment {
            id,
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: "doc.txt".into(),
            size_bytes: 4,
            storage_rel_path: Some(rel.clone()),
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        };
        validate_cron_job_attachments("job-val", std::slice::from_ref(&att)).expect("valid");

        // storageRelPath is required.
        let mut no_rel = att.clone();
        no_rel.storage_rel_path = Some("   ".into());
        let err = validate_cron_job_attachments("job-val", &[no_rel])
            .unwrap_err()
            .to_string();
        assert!(err.contains("storageRelPath is required"), "{err}");

        // Unknown ref is rejected with the owning conversation named.
        let mut unknown = att.clone();
        unknown.storage_rel_path = Some("data:attachments/0000/ffffffffffff_none.txt".into());
        let err = validate_cron_job_attachments("job-val", &[unknown])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not found in cronjob-job-val"), "{err}");

        // An attachment owned by another conversation cannot be attached.
        let other_rel =
            crate::media::save_attachment_bytes("cronjob-other", "ignored", b"x", "o.txt")
                .expect("save other");
        let mut foreign = att.clone();
        foreign.storage_rel_path = Some(other_rel);
        let err = validate_cron_job_attachments("job-val", &[foreign])
            .unwrap_err()
            .to_string();
        assert!(err.contains("not found in cronjob-job-val"), "{err}");
    }
}
