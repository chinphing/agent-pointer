# Attachment storage

English | [简体中文](../../zh-CN/developer/attachment-storage.md)

New attachments are written by `AttachmentManager` into the user data volume
(`data:` root), not into `conversation-media/` or `generated-media/`. Metadata
lives in a single `attachments` table — there is **no reference table and no
reference counting**.

## Layout

New attachments are bucketed by attachment id:

```text
data:attachments/{id[..4]}/{id}_{safe_name}
```

- `id`: 12 lowercase hexadecimal characters, globally unique, and the persisted
  `MediaAttachment.id`.
- `{id[..4]}`: the first four characters of the id. It is only a bucket prefix
  and **never a conversation id**.
- `{safe_name}`: result of `safe_attachment_basename(file_name)` (strips path
  components, replaces spaces with `_`, drops control characters); falls back
  to `attachment` when empty.

The host path comes from the user volume environment:

```text
{user_data_root}/attachments/{bucket}/{id}_{safe_name}
```

`storageRelPath` is a user-volume relative path with a root prefix, for example:

```text
data:attachments/0a1b/0a1b2c3d4e5f_report.pdf
```

Resolve `storageRelPath` to an absolute path only when a file API needs one; do
not derive a path from a display filename. `media_abs_path`,
`media_abs_path_unscoped`, and the server media ownership check resolve bucketed
paths by looking up the owner in the `attachments` table
(`conversation_segment_from_user_rel` returns an empty string for bucketed
paths, so the bucket is never treated as a conversation id).

## `attachments` table

| Column | Type | Notes |
|--------|------|-------|
| `id` | TEXT PK | 12-hex attachment id |
| `owner_user_id` | TEXT | Signed-in user id; empty string for anonymous conversations |
| `owner_conversation_id` | TEXT | Owning conversation id |
| `storage_rel_path` | TEXT | `data:attachments/...` stored path |
| `file_name` | TEXT | Original display name (`normalize_inbound_filename`, keeps spaces); the on-disk name still uses `safe_attachment_basename` |
| `kind` | TEXT | `image` / `video` / `audio` / `document` / `file` |
| `mime_type` | TEXT | Inferred from the stored file name |
| `size_bytes` | INTEGER | Byte length |
| `source` | TEXT | `upload` / `generated` / `webhook` / `reply` / `audio` / `legacy` |
| `created_at_ms` | INTEGER | Creation time (milliseconds) |

Indexes: `idx_attachments_owner_user (owner_user_id)`,
`idx_attachments_owner_conversation (owner_conversation_id)`.

## Read/write entry points

- `media::manager::AttachmentManager`: `create_bytes` / `create_from_path` /
  `get` / `resolve_path` / `list` / `list_by_conversation` / `delete` /
  `delete_by_conversation` / `find_for_conversation` (returns `MediaAttachment`)
  / `find_record_for_conversation` / `get_for_conversation` (returns the
  `AttachmentRecord`, including owner ids).
- `media::scope::MediaScope`: `User { session_user_id, conversation_id }` or
  `Anonymous { conversation_id }`; decides owner and read/write environments.
- Compatibility wrappers `media::store::{save_attachment_bytes,
  save_attachment_bytes_in, save_attachment_from_path,
  save_attachment_from_path_in}` keep their signatures and delegate to the
  manager (default `source=upload`); use `*_with_source` to tag the source.
- `media::attachment_ref`: adapter that resolves attachment ids / `pointer-media`
  refs for `media_understand`; the core dispatcher only consumes
  `ResolvedMediaInput`.

## Allocation

The writer allocates a 12-hex id (starting from a random 48-bit value, advancing
to the next hex value on collision), verifies that neither the file nor a table
row exists, writes the file, then upserts the `attachments` row; if the row
write fails the file is removed. Ids are globally unique across desktop, web,
and channel writes sharing the same user data volume.

## Desktop upload

Desktop Composer prefers **path copy** when the user picks or drops a local file:

1. Chip preview uses `convertFileSrc` for images (no full-file base64).
2. Host command `save_chat_attachment_from_path` streams the file into the
   attachment store (`media::store::save_attachment_from_path` → `AttachmentManager`).
3. Legacy `save_chat_attachment` (base64 IPC) remains for paste/`File` fallbacks
   and older drafts without a local path.

Do not reintroduce whole-file base64 on the desktop pick/drop path — it doubles
memory and IPC cost for large attachments.

## Web upload

`POST /api/chat/save-attachment` accepts **multipart/form-data**:

| Field | Required | Notes |
|-------|----------|--------|
| `conversationId` | yes | Session id |
| `attachmentId` | yes | Client attachment id (short id assigned on save) |
| `fileName` | yes* | Optional if multipart filename is present |
| `file` | yes | Raw file bytes |

Non-video uploads are capped by the user setting **`attachmentUploadMaxBytes`**
(Settings → system → attachment upload). Default **100 MB**, allowed range
**1–512 MB**. The HTTP route body limit is the range ceiling plus multipart
overhead; the configured value is what actually accepts or rejects a file.
Video still uses the OSS / 5 GB path and is not limited by this setting.

Prefer uploading when the user adds the file (Composer), then send chat with
`storageRelPath` only. Composer and `sendChat` auto-retry transient failures
up to 3 attempts.

## Compatibility

- Legacy attachments under `data:attachments/{conversation_id}/{id}_{name}`
  remain readable: `AttachmentManager::find_for_conversation` checks the
  `attachments` table first (owner-checked), then scans the legacy conversation
  directory; on hit it lazily backfills a row (`source=legacy`, `file_name`
  taken from the directory file name only). Legacy files are not moved.
- Historical `conversation-media/` and `generated-media/` files remain
  readable and are not migrated automatically.
- No reference table / reference counts: `delete` removes the row and file by
  id; `delete_by_conversation` removes the rows and files owned by a
  conversation.
