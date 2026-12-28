//! Adapter between `media_understand` `refs` and attachment lookup.
//!
//! All attachment lookups go through [`AttachmentManager`]; attachment path
//! resolution for audio caching stays behind [`audio_storage_for_path`].
//! `tools/media_understand/dispatch.rs` consumes [`ResolvedMediaInput`] values
//! and never touches attachment storage directly.

use std::path::Path;

use anyhow::{anyhow, Result};
use serde_json::Value;

use crate::conversation_store::attachments::AttachmentRecord;
use crate::media::audio::AudioStorageContext;
use crate::media::manager::AttachmentManager;
use crate::media::manifest::{attachment_local_abs_path, attachment_ref_uri};
use crate::media::media_ref::resolve_media_ref;
use crate::media::ref_input::{
    parse_ref_inputs_loose, validate_ref_inputs_for_mode, MediaRefInput,
};
use crate::media::store::{conversation_media_abs_to_rel, parse_conversation_media_ids};
use crate::models::MediaAttachment;

/// One `refs` entry resolved to something the core dispatcher can read.
#[derive(Debug, Clone)]
pub struct ResolvedMediaInput {
    /// Ref string passed to `resolve_media_ref` / `read_media_ref_bytes`.
    pub raw: String,
    /// Attachment display name when known, else the basename of `raw`.
    pub file_name: String,
    /// Attachment `remoteUrl` (IM inbound video), non-empty when present.
    pub remote_url: Option<String>,
    /// Attachment kind (`image` / `video` / `audio` / `document` / `file`).
    pub kind: Option<String>,
    /// Attachment id when the input resolved to a stored attachment.
    pub attachment_id: Option<String>,
    /// Stored attachment `storageRelPath`, when any.
    pub storage_rel_path: Option<String>,
    /// Audio cache context (owner conversation + attachment id), when known.
    pub audio_storage: Option<AudioStorageContext>,
}

fn attachment_media_ref(att: &MediaAttachment) -> Option<String> {
    att.storage_rel_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(attachment_ref_uri)
        .or_else(|| attachment_local_abs_path(att))
}

fn attachment_candidates(conversation_id: &str, raw: &str) -> String {
    let needle_name = Path::new(raw.trim())
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or(raw.trim())
        .to_ascii_lowercase();
    let manager = match AttachmentManager::new() {
        Ok(manager) => manager,
        Err(error) => {
            log::warn!(
                "media_understand: attachment candidates failed conversation_id={conversation_id}: {error:#}"
            );
            return String::new();
        }
    };
    let mut attachments = match manager.recent_user_attachments(conversation_id, 3) {
        Ok(attachments) => attachments,
        Err(error) => {
            log::warn!(
                "media_understand: attachment candidates failed conversation_id={conversation_id}: {error:#}"
            );
            return String::new();
        }
    };
    // Ask-card uploads live in the attachments table, not in message JSON.
    match manager.list_by_conversation(conversation_id) {
        Ok(records) => {
            for record in records {
                let att = manager.to_media_attachment(&record);
                if !attachments.iter().any(|existing| existing.id == att.id) {
                    attachments.push(att);
                }
            }
        }
        Err(error) => {
            log::warn!(
                "media_understand: attachment table candidates failed conversation_id={conversation_id}: {error:#}"
            );
        }
    }
    attachments.sort_by_key(|att| {
        let name = att.file_name.to_ascii_lowercase();
        if name == needle_name {
            0
        } else if raw.contains(&att.id) || name.contains(&needle_name) {
            1
        } else {
            2
        }
    });
    attachments.dedup_by(|a, b| a.id == b.id);
    let candidates: Vec<String> = attachments
        .into_iter()
        .filter_map(|att| {
            attachment_media_ref(&att).map(|media_ref| {
                format!(
                    "attachmentId={} fileName={} ref={media_ref}",
                    att.id, att.file_name
                )
            })
        })
        .take(3)
        .collect();
    if candidates.is_empty() {
        String::new()
    } else {
        format!(
            "\nCurrent-conversation attachment candidates:\n- {}",
            candidates.join("\n- ")
        )
    }
}

/// Look up an attachment id for the current conversation, falling back to a
/// guarded cron-job lookup: task attachments live under `cronjob-{job_id}`,
/// while the turn runs in the job's origin conversation or `cron:{job_id}:date`.
fn find_attachment_by_id(
    manager: &AttachmentManager,
    conversation_id: &str,
    id: &str,
) -> Result<Option<MediaAttachment>> {
    if let Some(att) = manager.find_by_id(conversation_id, id)? {
        return Ok(Some(att));
    }
    manager.find_by_id_for_cron_runtime(conversation_id, id)
}

/// File-name hints used for mode inference (before the mode is known).
pub fn mode_name_hints(conversation_id: &str, inputs: &[MediaRefInput]) -> Result<Vec<String>> {
    let mut hints = Vec::with_capacity(inputs.len());
    for input in inputs {
        match input {
            MediaRefInput::Ref(raw) => hints.push(raw.clone()),
            MediaRefInput::AttachmentId(id) => {
                let manager = AttachmentManager::new()?;
                let attachment = find_attachment_by_id(&manager, conversation_id, id)?
                    .ok_or_else(|| {
                        anyhow!(
                            "attachmentId not found in current conversation: {id}{}",
                            attachment_candidates(conversation_id, id)
                        )
                    })?;
                let mut hint = attachment.file_name.clone();
                if hint.trim().is_empty() {
                    if let Some(path) = attachment_local_abs_path(&attachment) {
                        hint = path;
                    } else if let Some(rel) = attachment.storage_rel_path.as_deref() {
                        hint = rel.to_string();
                    }
                }
                hints.push(hint);
            }
        }
    }
    Ok(hints)
}

/// True for a lone file name (no path separators / URI scheme), as models often emit.
fn is_bare_media_file_name(raw: &str) -> bool {
    let t = raw.trim();
    !t.is_empty() && !t.contains('/') && !t.contains('\\') && !t.contains(':')
}

/// Audio cache context for a resolved (non-attachment) path under
/// `conversation-media/`. Stored attachments carry their own context.
pub fn audio_storage_for_path(path: &Path) -> Option<AudioStorageContext> {
    conversation_media_abs_to_rel(path).map(|rel| {
        let (conv, id) =
            parse_conversation_media_ids(&rel).unwrap_or((String::new(), String::new()));
        AudioStorageContext {
            storage_rel_path: Some(rel),
            conversation_id: conv,
            attachment_id: id,
        }
    })
}

/// Resolve `refs` for `mode` into readable media inputs.
///
/// Preserves the existing resolution order: `attachmentId` → attachment; bare
/// file name → attachment first; string ref → `resolve_media_ref` first, then
/// attachment.
pub fn resolve_inputs(
    conversation_id: &str,
    args: &Value,
    mode: &str,
) -> Result<Vec<ResolvedMediaInput>> {
    let inputs = validate_ref_inputs_for_mode(parse_ref_inputs_loose(args)?, mode)?;
    inputs
        .into_iter()
        .map(|input| match input {
            MediaRefInput::AttachmentId(id) => resolve_attachment_id(conversation_id, &id),
            MediaRefInput::Ref(raw) => resolve_ref(conversation_id, &raw),
        })
        .collect()
}

fn resolve_attachment_id(conversation_id: &str, id: &str) -> Result<ResolvedMediaInput> {
    let manager = AttachmentManager::new()?;
    let attachment = find_attachment_by_id(&manager, conversation_id, id)?.ok_or_else(|| {
        anyhow!(
            "attachmentId not found in current conversation: {id}{}",
            attachment_candidates(conversation_id, id)
        )
    })?;
    let raw = attachment_media_ref(&attachment)
        .ok_or_else(|| anyhow!("attachmentId {id} has no resolvable local attachment ref"))?;
    let record = manager
        .find_record_for_conversation(conversation_id, &attachment.id)
        .ok()
        .flatten()
        // Cron-runtime fallback: the attachment belongs to `cronjob-{job_id}`
        // (access already checked by `find_attachment_by_id`), so its record
        // carries the right owner conversation for audio caching.
        .or_else(|| manager.get(&attachment.id).ok().flatten());
    Ok(build_resolved(
        conversation_id,
        raw,
        Some(&attachment),
        record.as_ref(),
    ))
}

fn resolve_ref(conversation_id: &str, raw: &str) -> Result<ResolvedMediaInput> {
    // Models often pass a bare file name. Remap attachments first so we do not
    // probe `resolve_media_ref` (and warn) on expected misses.
    if is_bare_media_file_name(raw) {
        let manager = AttachmentManager::new()?;
        if let Some(att) = manager.find_by_media_ref(conversation_id, raw)? {
            let raw_ref = attachment_media_ref(&att).ok_or_else(|| {
                anyhow!("media ref {raw} matched an attachment without a storage path")
            })?;
            let record = lookup_record(Some(&manager), conversation_id, &att);
            return Ok(build_resolved(
                conversation_id,
                raw_ref,
                Some(&att),
                record.as_ref(),
            ));
        }
    }
    if resolve_media_ref(raw).is_ok() {
        let manager = AttachmentManager::new().ok();
        let att = manager
            .as_ref()
            .and_then(|m| m.find_by_media_ref(conversation_id, raw).ok().flatten());
        let record = att
            .as_ref()
            .and_then(|a| lookup_record(manager.as_ref(), conversation_id, a));
        return Ok(build_resolved(
            conversation_id,
            raw.to_string(),
            att.as_ref(),
            record.as_ref(),
        ));
    }
    let manager = AttachmentManager::new()?;
    if let Some(att) = manager.find_by_media_ref(conversation_id, raw)? {
        let raw_ref = attachment_media_ref(&att).ok_or_else(|| {
            anyhow!("media ref {raw} matched an attachment without a storage path")
        })?;
        let record = lookup_record(Some(&manager), conversation_id, &att);
        return Ok(build_resolved(
            conversation_id,
            raw_ref,
            Some(&att),
            record.as_ref(),
        ));
    }
    Err(anyhow!(
        "media ref not found: {raw}{}",
        attachment_candidates(conversation_id, raw)
    ))
}

/// Table-only record lookup (owner-checked, no legacy scan side effects).
fn lookup_record(
    manager: Option<&AttachmentManager>,
    conversation_id: &str,
    att: &MediaAttachment,
) -> Option<AttachmentRecord> {
    let manager = manager?;
    if att.id.trim().is_empty() {
        return None;
    }
    manager
        .get_for_conversation(conversation_id, &att.id)
        .ok()
        .flatten()
}

fn build_resolved(
    conversation_id: &str,
    raw: String,
    attachment: Option<&MediaAttachment>,
    record: Option<&AttachmentRecord>,
) -> ResolvedMediaInput {
    let file_name = match attachment {
        Some(att) => att.file_name.clone(),
        None => Path::new(raw.trim())
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("attachment")
            .to_string(),
    };
    let remote_url = attachment
        .and_then(|att| att.remote_url.clone())
        .filter(|s| !s.trim().is_empty());
    let storage_rel_path = record.map(|r| r.storage_rel_path.clone()).or_else(|| {
        attachment
            .and_then(|att| att.storage_rel_path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    let attachment_id = record.map(|r| r.id.clone()).or_else(|| {
        attachment
            .map(|att| att.id.clone())
            .filter(|id| !id.trim().is_empty())
    });
    let audio_storage = match (record, attachment_id.as_deref(), storage_rel_path.as_deref()) {
        (Some(record), _, _) => Some(AudioStorageContext {
            storage_rel_path: Some(record.storage_rel_path.clone()),
            conversation_id: record.owner_conversation_id.clone(),
            attachment_id: record.id.clone(),
        }),
        (None, Some(id), Some(rel)) => Some(AudioStorageContext {
            storage_rel_path: Some(rel.to_string()),
            conversation_id: conversation_id.to_string(),
            attachment_id: id.to_string(),
        }),
        _ => None,
    };
    ResolvedMediaInput {
        raw,
        file_name,
        remote_url,
        kind: attachment
            .map(|att| att.kind.clone())
            .filter(|k| !k.trim().is_empty()),
        attachment_id,
        storage_rel_path,
        audio_storage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::isolate_app_data_dir;
    use serde_json::json;

    fn save(conv: &str, name: &str, bytes: &[u8]) -> (String, String) {
        let rel = crate::media::save_attachment_bytes(conv, "ignored", bytes, name)
            .expect("save attachment");
        let id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel)
            .expect("short id");
        (id, rel)
    }

    #[test]
    fn attachment_id_resolves_to_ref_with_metadata_and_audio_context() {
        let _data = isolate_app_data_dir();
        let conv = "conv-ref-attachment";
        let (id, rel) = save(conv, "voice.mp3", b"bytes");
        let args = json!({"refs": [{"attachmentId": id}], "goal": "x"});

        let inputs = resolve_inputs(conv, &args, "audio").expect("resolve");
        assert_eq!(inputs.len(), 1);
        let input = &inputs[0];
        assert_eq!(input.raw, format!("pointer-media://{rel}"));
        assert_eq!(input.file_name, "voice.mp3");
        assert_eq!(input.kind.as_deref(), Some("audio"));
        assert_eq!(input.attachment_id.as_deref(), Some(id.as_str()));
        assert_eq!(input.storage_rel_path.as_deref(), Some(rel.as_str()));
        assert_eq!(input.remote_url, None);
        let audio = input.audio_storage.as_ref().expect("audio context");
        assert_eq!(audio.storage_rel_path.as_deref(), Some(rel.as_str()));
        assert_eq!(audio.conversation_id, conv);
        assert_eq!(audio.attachment_id, id);

        // Mode hints use the attachment display name.
        let loose = parse_ref_inputs_loose(&args).unwrap();
        assert_eq!(
            mode_name_hints(conv, &loose).unwrap(),
            vec!["voice.mp3".to_string()]
        );
    }

    #[test]
    fn unknown_attachment_id_errors_with_table_candidates() {
        let _data = isolate_app_data_dir();
        let conv = "conv-ref-missing";
        let (id, rel) = save(conv, "report.pdf", b"pdf");

        let args = json!({"refs": [{"attachmentId": "ffffffffffff"}], "goal": "x"});
        let err = mode_name_hints(conv, &parse_ref_inputs_loose(&args).unwrap())
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("attachmentId not found in current conversation: ffffffffffff"),
            "unexpected: {err}"
        );
        assert!(
            err.contains("Current-conversation attachment candidates:"),
            "unexpected: {err}"
        );
        assert!(
            err.contains(&format!("attachmentId={id} fileName=report.pdf ref=pointer-media://{rel}")),
            "unexpected: {err}"
        );

        let err = resolve_inputs(conv, &args, "pdf").unwrap_err().to_string();
        assert!(err.contains("attachmentId not found in current conversation"), "{err}");
    }

    #[test]
    fn pointer_media_ref_resolves_attachment_metadata() {
        let _data = isolate_app_data_dir();
        let conv = "conv-ref-pointer-media";
        let (id, rel) = save(conv, "photo.png", b"png");
        let ref_uri = format!("pointer-media://{rel}");
        let args = json!({"refs": [ref_uri], "goal": "x"});

        let inputs = resolve_inputs(conv, &args, "image").expect("resolve");
        let input = &inputs[0];
        assert_eq!(input.raw, ref_uri);
        assert_eq!(input.file_name, "photo.png");
        assert_eq!(input.kind.as_deref(), Some("image"));
        assert_eq!(input.attachment_id.as_deref(), Some(id.as_str()));
        assert_eq!(input.storage_rel_path.as_deref(), Some(rel.as_str()));
        assert!(input.audio_storage.is_some());
    }

    #[test]
    fn bare_file_name_maps_to_attachment_ref() {
        let _data = isolate_app_data_dir();
        let conv = "conv-ref-bare-name";
        let (id, rel) = save(conv, "report.pdf", b"pdf");
        let args = json!({"refs": ["report.pdf"], "goal": "x"});

        let inputs = resolve_inputs(conv, &args, "pdf").expect("resolve");
        let input = &inputs[0];
        assert_eq!(input.raw, format!("pointer-media://{rel}"));
        assert_eq!(input.file_name, "report.pdf");
        assert_eq!(input.attachment_id.as_deref(), Some(id.as_str()));
    }

    #[test]
    fn plain_local_path_ref_passes_through_without_attachment() {
        let data = isolate_app_data_dir();
        let raw = "generated-media/conv-ref-local/demo.png".to_string();
        let file = data.dir().join(&raw);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"png").unwrap();
        let args = json!({"refs": [raw], "goal": "x"});

        let inputs = resolve_inputs("conv-ref-local", &args, "image").expect("resolve");
        let input = &inputs[0];
        assert_eq!(input.raw, raw);
        assert_eq!(input.file_name, "demo.png");
        assert_eq!(input.kind, None);
        assert_eq!(input.attachment_id, None);
        assert_eq!(input.remote_url, None);
    }

    #[test]
    fn missing_ref_errors_with_candidates() {
        let _data = isolate_app_data_dir();
        let conv = "conv-ref-missing-name";
        let (id, _rel) = save(conv, "notes.txt", b"txt");
        let args = json!({"refs": ["no-such-file.pdf"], "goal": "x"});

        let err = resolve_inputs(conv, &args, "pdf").unwrap_err().to_string();
        assert!(err.starts_with("media ref not found: no-such-file.pdf"), "{err}");
        assert!(err.contains(&format!("attachmentId={id}")), "{err}");
    }

    fn seed_cron_job(job_id: &str, origin: Option<&str>) {
        let store = crate::conversation_store::global_store().expect("global store");
        assert!(store
            .cron_jobs_insert(&crate::conversation_store::cron_jobs::NewCronJob {
                expert_id: None,
                skill_ids: &[],
                attachments: &[],
                id: job_id,
                label: "job",
                cron_expr: "0 0 9 * * *",
                schedule_kind: crate::conversation_store::cron_jobs::SCHEDULE_KIND_CRON,
                schedule_raw: None,
                next_run_at_ms: None,
                conversation_id: "",
                origin_conversation_id: origin,
                prompt_text: "p",
                lead_agent_id: None,
                enabled: true,
                deliver: None,
                owner_user_id: None,
                performance_mode: None,
                overlap_policy: None,
            })
            .expect("insert job"));
    }

    /// Cron task attachments live under `cronjob-{job_id}`; `media_understand`
    /// must resolve their `attachmentId` from the job's runtime session (origin
    /// conversation or `cron:{job_id}:{date}`), and reject other conversations.
    #[test]
    fn cron_task_attachment_id_resolves_from_job_session_and_origin() {
        let _data = isolate_app_data_dir();
        let job_id = "job-att-ref";
        let att_conv = crate::conversation_store::cron_jobs::attachment_conversation_id(job_id);
        let (id, rel) = save(&att_conv, "report.pdf", b"pdf");
        seed_cron_job(job_id, Some("conv-origin-att"));
        let args = json!({"refs": [{"attachmentId": id}], "goal": "x"});

        let session = format!("cron:{job_id}:20261227");
        let inputs = resolve_inputs(&session, &args, "pdf").expect("resolve from cron session");
        assert_eq!(inputs[0].attachment_id.as_deref(), Some(id.as_str()));
        assert_eq!(inputs[0].storage_rel_path.as_deref(), Some(rel.as_str()));
        assert_eq!(inputs[0].raw, format!("pointer-media://{rel}"));
        let audio = inputs[0].audio_storage.as_ref().expect("audio context");
        assert_eq!(audio.conversation_id, att_conv);

        let inputs = resolve_inputs("conv-origin-att", &args, "pdf").expect("resolve from origin");
        assert_eq!(inputs[0].attachment_id.as_deref(), Some(id.as_str()));

        let err = resolve_inputs("conv-other-att", &args, "pdf")
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with("attachmentId not found in current conversation"),
            "{err}"
        );
    }
}
