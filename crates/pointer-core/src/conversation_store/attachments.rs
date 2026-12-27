//! `attachments` table: metadata for stored attachments keyed by attachment id.
//!
//! One row per stored attachment (user uploads, generated media, webhook /
//! reply copies, audio). File bytes live on the user volume; this table only
//! keeps metadata + owner + storage relative path so lookups by id do not need
//! to scan a conversation directory. Legacy `data:attachments/{conv}/…` files
//! are backfilled lazily on first lookup (see `media::manager`).

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

/// Attachment sources recorded in the `source` column.
pub const SOURCE_UPLOAD: &str = "upload";
pub const SOURCE_GENERATED: &str = "generated";
pub const SOURCE_WEBHOOK: &str = "webhook";
pub const SOURCE_REPLY: &str = "reply";
pub const SOURCE_AUDIO: &str = "audio";
pub const SOURCE_LEGACY: &str = "legacy";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRecord {
    pub id: String,
    /// Session user id owning the attachment; empty = anonymous conversation.
    pub owner_user_id: String,
    /// Conversation the attachment was created for (empty if unknown).
    pub owner_conversation_id: String,
    /// `data:attachments/{id[..4]}/{id}_{name}` or legacy `data:attachments/{conv}/…`.
    pub storage_rel_path: String,
    pub file_name: String,
    pub kind: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub source: String,
    pub created_at_ms: i64,
}

/// Create the `attachments` table + owner indexes (idempotent). Called from
/// `init_schema` on every open so existing DBs pick it up without a version bump.
pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS attachments (
           id TEXT PRIMARY KEY,
           owner_user_id TEXT NOT NULL DEFAULT '',
           owner_conversation_id TEXT NOT NULL DEFAULT '',
           storage_rel_path TEXT NOT NULL,
           file_name TEXT NOT NULL,
           kind TEXT NOT NULL DEFAULT 'file',
           mime_type TEXT NOT NULL DEFAULT 'application/octet-stream',
           size_bytes INTEGER NOT NULL DEFAULT 0,
           source TEXT NOT NULL DEFAULT 'upload',
           created_at_ms INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_attachments_owner_user
           ON attachments(owner_user_id);
         CREATE INDEX IF NOT EXISTS idx_attachments_owner_conversation
           ON attachments(owner_conversation_id);",
    )?;
    Ok(())
}

const SELECT_COLUMNS: &str = "id, owner_user_id, owner_conversation_id, storage_rel_path, \
     file_name, kind, mime_type, size_bytes, source, created_at_ms";

fn record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AttachmentRecord> {
    let size: i64 = row.get(7)?;
    Ok(AttachmentRecord {
        id: row.get(0)?,
        owner_user_id: row.get(1)?,
        owner_conversation_id: row.get(2)?,
        storage_rel_path: row.get(3)?,
        file_name: row.get(4)?,
        kind: row.get(5)?,
        mime_type: row.get(6)?,
        size_bytes: size.max(0) as u64,
        source: row.get(8)?,
        created_at_ms: row.get(9)?,
    })
}

/// Insert or replace one attachment row.
pub fn upsert(conn: &Connection, record: &AttachmentRecord) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO attachments (
           id, owner_user_id, owner_conversation_id, storage_rel_path,
           file_name, kind, mime_type, size_bytes, source, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            record.id,
            record.owner_user_id,
            record.owner_conversation_id,
            record.storage_rel_path,
            record.file_name,
            record.kind,
            record.mime_type,
            record.size_bytes as i64,
            record.source,
            record.created_at_ms,
        ],
    )?;
    Ok(())
}

pub fn get(conn: &Connection, id: &str) -> Result<Option<AttachmentRecord>> {
    let sql = format!("SELECT {SELECT_COLUMNS} FROM attachments WHERE id = ?1");
    let row = conn
        .query_row(&sql, params![id], record_from_row)
        .optional()?;
    Ok(row)
}

pub fn list_by_conversation(conn: &Connection, conversation_id: &str) -> Result<Vec<AttachmentRecord>> {
    let sql = format!(
        "SELECT {SELECT_COLUMNS} FROM attachments
         WHERE owner_conversation_id = ?1
         ORDER BY created_at_ms ASC, id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![conversation_id], record_from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn list_by_owner_user(conn: &Connection, owner_user_id: &str) -> Result<Vec<AttachmentRecord>> {
    let sql = format!(
        "SELECT {SELECT_COLUMNS} FROM attachments
         WHERE owner_user_id = ?1
         ORDER BY created_at_ms ASC, id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![owner_user_id], record_from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Delete one row. Returns whether a row was removed.
pub fn delete(conn: &Connection, id: &str) -> Result<bool> {
    let affected = conn.execute("DELETE FROM attachments WHERE id = ?1", params![id])?;
    Ok(affected > 0)
}

/// Delete every row owned by a conversation and return the removed rows.
pub fn delete_by_conversation(conn: &Connection, conversation_id: &str) -> Result<Vec<AttachmentRecord>> {
    let rows = list_by_conversation(conn, conversation_id)?;
    if !rows.is_empty() {
        conn.execute(
            "DELETE FROM attachments WHERE owner_conversation_id = ?1",
            params![conversation_id],
        )?;
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        conn
    }

    fn sample(id: &str, conv: &str, user: &str) -> AttachmentRecord {
        AttachmentRecord {
            id: id.to_string(),
            owner_user_id: user.to_string(),
            owner_conversation_id: conv.to_string(),
            storage_rel_path: format!("data:attachments/{}/{id}_a.txt", &id[..4]),
            file_name: "a.txt".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            size_bytes: 3,
            source: SOURCE_UPLOAD.into(),
            created_at_ms: 10,
        }
    }

    #[test]
    fn upsert_get_list_delete_roundtrip() {
        let conn = mem();
        let a = sample("aaaa11112222", "conv-1", "user-1");
        let b = sample("bbbb33334444", "conv-1", "user-1");
        let c = sample("cccc55556666", "conv-2", "");
        upsert(&conn, &a).unwrap();
        upsert(&conn, &b).unwrap();
        upsert(&conn, &c).unwrap();

        assert_eq!(get(&conn, &a.id).unwrap().as_ref(), Some(&a));
        assert_eq!(list_by_conversation(&conn, "conv-1").unwrap(), vec![a.clone(), b.clone()]);
        assert_eq!(list_by_owner_user(&conn, "user-1").unwrap(), vec![a.clone(), b.clone()]);
        assert_eq!(list_by_owner_user(&conn, "").unwrap(), vec![c.clone()]);

        assert!(delete(&conn, &a.id).unwrap());
        assert!(!delete(&conn, &a.id).unwrap());
        assert!(get(&conn, &a.id).unwrap().is_none());

        let removed = delete_by_conversation(&conn, "conv-1").unwrap();
        assert_eq!(removed, vec![b]);
        assert!(list_by_conversation(&conn, "conv-1").unwrap().is_empty());
        assert_eq!(get(&conn, &c.id).unwrap(), Some(c));
    }

    #[test]
    fn ensure_schema_is_idempotent() {
        let conn = mem();
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        assert!(get(&conn, "missing").unwrap().is_none());
    }
}
