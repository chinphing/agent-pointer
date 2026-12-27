# 附件存储

[English](../../en/developer/attachment-storage.md) | 简体中文

新附件由 `AttachmentManager` 写入用户数据卷（`data:` 根），不写入
`conversation-media/` 或 `generated-media/`。元数据只存一张 `attachments` 表，
**没有引用表，也没有引用计数**。

## 布局

新附件按附件 id 分桶：

```text
data:attachments/{id[..4]}/{id}_{safe_name}
```

- `id`：12 位小写十六进制，全局唯一，同时是持久化的 `MediaAttachment.id`。
- `{id[..4]}`：id 前 4 位，只用来分桶，**不是会话 id**。
- `{safe_name}`：`safe_attachment_basename(file_name)` 的结果（去掉路径、
  空格换成 `_`、过滤控制字符）；为空时回退为 `attachment`。

宿主上的实际位置由用户卷环境给出：

```text
{user_data_root}/attachments/{bucket}/{id}_{safe_name}
```

`storageRelPath` 是带根前缀的用户卷相对路径，例如：

```text
data:attachments/0a1b/0a1b2c3d4e5f_report.pdf
```

只有文件 API 需要路径时才把 `storageRelPath` 解析成绝对路径；不要从显示文件名
反推路径。`media_abs_path` / `media_abs_path_unscoped` / 服务端媒体归属校验对
分桶路径按 id 查 `attachments` 表取 owner（`conversation_segment_from_user_rel`
对分桶路径返回空串，不会把 bucket 当会话 id）。

## 元数据表 `attachments`

| 字段 | 类型 | 说明 |
|------|------|------|
| `id` | TEXT PK | 12 位小写十六进制附件 id |
| `owner_user_id` | TEXT | 所属登录用户 id；匿名会话为空串 |
| `owner_conversation_id` | TEXT | 所属会话 id |
| `storage_rel_path` | TEXT | `data:attachments/...` 存储路径 |
| `file_name` | TEXT | 原始显示名（`normalize_inbound_filename`，保留空格等）；磁盘文件名仍用 `safe_attachment_basename` |
| `kind` | TEXT | `image` / `video` / `audio` / `document` / `file` |
| `mime_type` | TEXT | 由存储文件名推断 |
| `size_bytes` | INTEGER | 字节数 |
| `source` | TEXT | `upload` / `generated` / `webhook` / `reply` / `audio` / `legacy` |
| `created_at_ms` | INTEGER | 创建时间（毫秒） |

索引：`idx_attachments_owner_user (owner_user_id)`、
`idx_attachments_owner_conversation (owner_conversation_id)`。

## 读写入口

- `media::manager::AttachmentManager`：`create_bytes` / `create_from_path` /
  `get` / `resolve_path` / `list` / `list_by_conversation` / `delete` /
  `delete_by_conversation` / `find_for_conversation`（返回 `MediaAttachment`）/
  `find_record_for_conversation` / `get_for_conversation`（返回 `AttachmentRecord`，
  含 owner）。
- `media::scope::MediaScope`：`User { session_user_id, conversation_id }` 或
  `Anonymous { conversation_id }`，决定 owner 与读写环境。
- 兼容包装 `media::store::{save_attachment_bytes, save_attachment_bytes_in,
  save_attachment_from_path, save_attachment_from_path_in}` 保留原签名，内部走
  manager（默认 `source=upload`）；需要标注来源时用 `*_with_source`。
- `media::attachment_ref`：`media_understand` 的附件 id / `pointer-media` ref
  解析适配层；核心分派只消费 `ResolvedMediaInput`。

## Allocation

写入时先分配 12 位 hex id（随机 48 位起步，冲突则递增到下一个 hex 值），
确认文件与表行都不存在后写文件、再 upsert `attachments` 行；写行失败会删除刚写的
文件。id 全局唯一，跨桌面、Web 与渠道写入共用同一套用户数据卷。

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

- 旧附件布局 `data:attachments/{conversation_id}/{id}_{name}` 仍可读：
  `AttachmentManager::find_for_conversation` 先查 `attachments` 表（带 owner
  校验），未命中再扫旧会话目录；命中后懒回填一行（`source=legacy`，
  `file_name` 只从目录文件名取）。旧文件不自动搬迁。
- 历史 `conversation-media/`、`generated-media/` 文件保持可读，不自动迁移。
- 没有引用表 / 引用计数：`delete` 按 id 删除表行与文件，
  `delete_by_conversation` 删除该会话名下的行与文件。
