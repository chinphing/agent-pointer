//! Chunked attachment upload staging for `POST /api/chat/save-attachment`.
//!
//! Chunks are appended to `<temp>/pointer-attachment-uploads/<conv>/<att>.part`.
//! A small `.done` marker keeps the final `storageRelPath` so a retried last
//! chunk (server wrote the file but the response was lost) is idempotent.

use anyhow::{Context, Result};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Frontend sends 4 MiB chunks; cap generously to reject malformed requests.
pub const MAX_CHUNK_BYTES: u64 = 16 * 1024 * 1024;

pub fn temp_root() -> PathBuf {
    pointer_core::host::temp().join("pointer-attachment-uploads")
}

fn upload_key(conversation_id: &str, attachment_id: &str) -> Result<(String, String)> {
    let conv = pointer_core::storage::sanitize_storage_dir_segment(conversation_id.trim());
    let att = pointer_core::storage::sanitize_storage_dir_segment(attachment_id.trim());
    if conv.is_empty() || att.is_empty() {
        anyhow::bail!("conversationId and attachmentId required");
    }
    Ok((conv, att))
}

fn part_path(root: &Path, conv: &str, att: &str) -> PathBuf {
    root.join(conv).join(format!("{att}.part"))
}

fn done_path(root: &Path, conv: &str, att: &str) -> PathBuf {
    root.join(conv).join(format!("{att}.done"))
}

/// Returns the stored path when this upload already finalized.
pub fn completed_upload(
    root: &Path,
    conversation_id: &str,
    attachment_id: &str,
) -> Result<Option<String>> {
    let (conv, att) = upload_key(conversation_id, attachment_id)?;
    let path = done_path(root, &conv, &att);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let text = text.trim().to_string();
            Ok((!text.is_empty()).then_some(text))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("read upload marker {}", path.display())),
    }
}

/// Appends one chunk at `offset`. Replaying an already-applied chunk is a no-op.
/// Returns the byte offset the client should continue from.
pub fn append_chunk(
    root: &Path,
    conversation_id: &str,
    attachment_id: &str,
    offset: u64,
    total_size: u64,
    chunk: &[u8],
) -> Result<u64> {
    let (conv, att) = upload_key(conversation_id, attachment_id)?;
    if chunk.is_empty() {
        anyhow::bail!("attachment chunk is empty");
    }
    if chunk.len() as u64 > MAX_CHUNK_BYTES {
        anyhow::bail!("attachment chunk is too large");
    }
    if offset > total_size {
        anyhow::bail!("upload_offset_invalid: offset {offset} exceeds total {total_size}");
    }
    let end = offset
        .checked_add(chunk.len() as u64)
        .context("upload offset overflow")?;
    if end > total_size {
        anyhow::bail!("upload_offset_invalid: chunk end {end} exceeds total {total_size}");
    }

    let dir = root.join(&conv);
    fs::create_dir_all(&dir)
        .with_context(|| format!("create upload staging dir {}", dir.display()))?;
    let part = part_path(root, &conv, &att);

    if offset == 0 {
        // A fresh upload with the same attachment id replaces any previous attempt.
        let _ = fs::remove_file(done_path(root, &conv, &att));
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .with_context(|| format!("create upload part {}", part.display()))?;
        file.write_all(chunk)
            .with_context(|| format!("write upload part {}", part.display()))?;
        file.flush()
            .with_context(|| format!("flush upload part {}", part.display()))?;
        return Ok(end);
    }

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&part)
        .with_context(|| format!("upload_offset_mismatch: missing part for offset {offset}"))?;
    let current = file.metadata()?.len();
    if current < offset {
        anyhow::bail!("upload_offset_mismatch: have {current}, want {offset}");
    }
    if current >= end {
        // Duplicate chunk: a previous attempt persisted it but its response was lost.
        return Ok(current);
    }
    if current > offset {
        // Interrupted write left a partial tail; rewind to the requested offset.
        file.set_len(offset)?;
    }
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(chunk)
        .with_context(|| format!("write upload part {}", part.display()))?;
    file.flush()
        .with_context(|| format!("flush upload part {}", part.display()))?;
    Ok(end)
}

/// Validates the staged size, hands the bytes to the normal attachment store,
/// and records the result for idempotent retries.
pub fn finalize_upload(
    root: &Path,
    conversation_id: &str,
    attachment_id: &str,
    file_name: &str,
    total_size: u64,
) -> Result<String> {
    if let Some(done) = completed_upload(root, conversation_id, attachment_id)? {
        return Ok(done);
    }
    let (conv, att) = upload_key(conversation_id, attachment_id)?;
    let part = part_path(root, &conv, &att);
    let meta = fs::metadata(&part)
        .with_context(|| format!("upload_offset_mismatch: missing part {}", part.display()))?;
    if meta.len() != total_size {
        anyhow::bail!(
            "upload_size_mismatch: have {}, want {total_size}",
            meta.len()
        );
    }
    let bytes = fs::read(&part)
        .with_context(|| format!("read upload part {}", part.display()))?;
    let storage_rel_path =
        pointer_core::media::save_attachment_bytes(conversation_id, attachment_id, &bytes, file_name)?;
    let done = done_path(root, &conv, &att);
    fs::write(&done, &storage_rel_path)
        .with_context(|| format!("write upload marker {}", done.display()))?;
    let _ = fs::remove_file(&part);
    Ok(storage_rel_path)
}

/// Removes stale `.part` / `.done` files. Called on server startup.
pub fn cleanup_stale(root: &Path, max_age: Duration) -> Result<usize> {
    let now = SystemTime::now();
    let mut removed = 0;
    let convs = match fs::read_dir(root) {
        Ok(iter) => iter,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err).with_context(|| format!("read {}", root.display())),
    };
    for conv in convs.flatten() {
        if !conv.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let entries = match fs::read_dir(conv.path()) {
            Ok(iter) => iter,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = match entry.metadata() {
                Ok(meta) if meta.is_file() => meta,
                _ => continue,
            };
            let age = meta
                .modified()
                .ok()
                .and_then(|mtime| now.duration_since(mtime).ok())
                .unwrap_or(Duration::ZERO);
            if age >= max_age && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        let _ = fs::remove_dir(conv.path());
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_root(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "pointer-attachment-upload-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn appends_chunks_and_replays_idempotently() {
        let root = test_root("append");
        let next = append_chunk(&root, "conv-1", "att-1", 0, 10, b"hello").unwrap();
        assert_eq!(next, 5);

        let next = append_chunk(&root, "conv-1", "att-1", 5, 10, b"world").unwrap();
        assert_eq!(next, 10);
        assert_eq!(fs::read(part_path(&root, "conv-1", "att-1")).unwrap(), b"helloworld");

        // Retrying the last chunk after a lost response must not append twice.
        let next = append_chunk(&root, "conv-1", "att-1", 5, 10, b"world").unwrap();
        assert_eq!(next, 10);
        assert_eq!(fs::read(part_path(&root, "conv-1", "att-1")).unwrap(), b"helloworld");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn truncates_partial_tail_before_retrying_chunk() {
        let root = test_root("partial");
        append_chunk(&root, "conv-1", "att-1", 0, 10, b"hello").unwrap();
        let part = part_path(&root, "conv-1", "att-1");
        let file = OpenOptions::new().write(true).open(&part).unwrap();
        file.set_len(7).unwrap();
        drop(file);

        let next = append_chunk(&root, "conv-1", "att-1", 5, 10, b"world").unwrap();
        assert_eq!(next, 10);
        assert_eq!(fs::read(&part).unwrap(), b"helloworld");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_offset_gap_and_size_mismatch() {
        let root = test_root("reject");
        let err = append_chunk(&root, "conv-1", "att-1", 5, 10, b"world").unwrap_err();
        assert!(err.to_string().contains("upload_offset_mismatch"));

        append_chunk(&root, "conv-1", "att-1", 0, 10, b"hello").unwrap();
        let err = finalize_upload(&root, "conv-1", "att-1", "a.txt", 10).unwrap_err();
        assert!(err.to_string().contains("upload_size_mismatch"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn completed_marker_short_circuits_finalize_and_cleanup_removes_stale_files() {
        let root = test_root("done");
        append_chunk(&root, "conv-1", "att-1", 0, 5, b"hello").unwrap();
        let done = done_path(&root, "conv-1", "att-1");
        fs::write(&done, "data:attachments/conv-1/a.txt").unwrap();
        assert_eq!(
            completed_upload(&root, "conv-1", "att-1").unwrap().as_deref(),
            Some("data:attachments/conv-1/a.txt")
        );
        assert_eq!(
            finalize_upload(&root, "conv-1", "att-1", "a.txt", 999).unwrap(),
            "data:attachments/conv-1/a.txt"
        );
        assert_eq!(cleanup_stale(&root, Duration::ZERO).unwrap(), 2);
        assert!(!root.join("conv-1").exists());

        let _ = fs::remove_dir_all(&root);
    }
}
