//! 技能包版本：zip 校验、落盘、发布、下发。
//!
//! 校验口径与客户端保持一致（`crates/pointer-core/src/skills/external.rs`）：
//! 包 ≤ 20 MiB、单条目 ≤ 5 MiB、禁止绝对路径与 `..`、必须含 `SKILL.md`。
//! admin 不依赖 pointer-core，所以常量在这里独立定义——**改一处要同步另一处**，
//! 已在 `docs/zh-CN/design/enterprise-admin-console.md` 标注。

use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use sqlx::{Any, Row};
use zip::ZipArchive;

use crate::db::{now_ts, random_id, sha256_hex, AdminStore};
use crate::resources::{self, KIND_CONNECTOR, KIND_PLUGIN, KIND_SKILL};

pub const MAX_ZIP_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: u64 = 5 * 1024 * 1024;
/// 插件的单条目上限放宽：可能带 sidecar 二进制。
pub const MAX_PLUGIN_ENTRY_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 2_000;
pub const MANIFEST_NAME: &str = "SKILL.md";
/// 插件包的必备清单（与客户端 `PLUGIN_MANIFEST_FILE` 一致）。
pub const PLUGIN_MANIFEST_NAME: &str = "pointer-plugin.toml";
/// 连接器包的必备清单：zip 根目录至少命中其中一个。
pub const CONNECTOR_MANIFEST_NAMES: &[&str] = &["mcp.json", "cli.json"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillVersion {
    pub id: String,
    pub resource_id: String,
    pub version: String,
    pub dir_hash: String,
    pub size_bytes: i64,
    pub uploaded_by: Option<String>,
    pub created_at: i64,
    pub is_current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipSummary {
    /// 整个 zip 的 sha256（客户端用它判断是否需要重新下载）。
    pub dir_hash: String,
    pub size_bytes: i64,
    pub entries: usize,
    /// 包内头像原始字节（规则同客户端 `plugin_avatar_path`：
    /// `avatars/` 下按文件名排序第一张 png/jpg/jpeg/webp/svg，回退 `assets/avatar.png`）。
    pub avatar: Option<Vec<u8>>,
}

const AVATAR_DIR: &str = "avatars/";
const AVATAR_FALLBACK: &str = "assets/avatar.png";
const AVATAR_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "svg"];

/// 头像候选：返回 `(优先级, 排序键)`。`avatars/` 下的直接图片优先于 `assets/avatar.png`。
fn avatar_candidate_rank(normalized: &str) -> Option<(u8, String)> {
    if let Some(rest) = normalized.strip_prefix(AVATAR_DIR) {
        if !rest.is_empty() && !rest.contains('/') {
            let is_image = rest
                .rsplit_once('.')
                .map(|(_, ext)| AVATAR_EXTS.contains(&ext.to_ascii_lowercase().as_str()))
                .unwrap_or(false);
            if is_image {
                return Some((0, normalized.to_string()));
            }
        }
    }
    if normalized == AVATAR_FALLBACK {
        return Some((1, normalized.to_string()));
    }
    None
}

fn normalize_entry(name: &str) -> String {
    let mut s = name.replace('\\', "/");
    while s.starts_with("./") {
        s = s[2..].to_string();
    }
    s
}

/// 校验 zip 并算出内容哈希。任何可疑条目都直接拒绝，不做「尽力而为」。
///
/// `kind` 决定「必备清单文件」与「单条目上限」：
/// - 技能：必须有 `SKILL.md`，单条目 ≤ 5 MiB（纯文本 + 脚本）；
/// - 插件：必须有 `pointer-plugin.toml`，单条目 ≤ 20 MiB（可能带二进制/MCP sidecar）；
/// - 连接器：zip 根目录至少含 `mcp.json` 或 `cli.json`，单条目上限沿用插件口径
///   （连接器可带 CLI 依赖/二进制资源）。
pub fn inspect_zip(bytes: &[u8], kind: &str) -> Result<ZipSummary> {
    if bytes.is_empty() {
        return Err(anyhow!("zip 为空"));
    }
    if bytes.len() > MAX_ZIP_BYTES {
        return Err(anyhow!(
            "zip 超过 {} MiB 上限",
            MAX_ZIP_BYTES / 1024 / 1024
        ));
    }

    let is_connector = kind == KIND_CONNECTOR;
    let manifest_name = if kind == KIND_PLUGIN {
        PLUGIN_MANIFEST_NAME
    } else if is_connector {
        // 连接器没有单一清单文件：下面按根目录 `mcp.json` / `cli.json` 判定。
        ""
    } else {
        MANIFEST_NAME
    };
    // 连接器与插件共用放宽后的单条目上限（可能带 sidecar / CLI 资源）。
    let max_entry = if kind == KIND_PLUGIN || is_connector {
        MAX_PLUGIN_ENTRY_BYTES
    } else {
        MAX_ENTRY_BYTES
    };

    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| anyhow!("不是合法的 zip：{e}"))?;
    if archive.len() > MAX_ENTRIES {
        return Err(anyhow!("条目数超过 {MAX_ENTRIES} 上限"));
    }

    let mut entries = 0usize;
    let mut has_manifest = false;
    // 头像：`avatars/` 下按文件名排序第一张图片，回退 `assets/avatar.png`。
    let mut avatar: Option<(u8, String, Vec<u8>)> = None;

    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| anyhow!("读取 zip 条目失败：{e}"))?;

        // zip 9 起 name() 返回 Result<Cow<str>, ZipError>：先取成 String。
        // 后面 entry 会被可变借用（read_to_end），不能再持有它的引用。
        let entry_name = entry
            .name()
            .map(|n| n.to_string())
            .unwrap_or_else(|_| "<非法条目名>".to_string());

        // enclosed_name() 对绝对路径与 `..` 返回 None —— 路径穿越的第一道闸。
        let safe_path = entry
            .enclosed_name()
            .ok_or_else(|| anyhow!("zip 内含非法路径：{entry_name}"))?;
        let normalized = normalize_entry(&safe_path.to_string_lossy());
        if normalized.split('/').any(|part| part == "..") {
            return Err(anyhow!("zip 内含非法路径：{entry_name}"));
        }

        if entry.is_dir() {
            continue;
        }
        if entry.size() > max_entry {
            return Err(anyhow!(
                "条目 {entry_name} 超过 {} MiB 上限",
                max_entry / 1024 / 1024
            ));
        }
        // 真正读一遍：防「声明 1 KB、实际解出 1 GB」的 zip 炸弹。
        let mut sink = Vec::new();
        let mut limited = (&mut entry).take(max_entry + 1);
        limited
            .read_to_end(&mut sink)
            .map_err(|e| anyhow!("读取条目 {entry_name} 失败：{e}"))?;
        if sink.len() as u64 > max_entry {
            return Err(anyhow!("条目 {entry_name} 解压后超限"));
        }

        // 复用这一遍读取顺手抽出头像：只保留最终选中的那一份字节。
        if let Some((rank, key)) = avatar_candidate_rank(&normalized) {
            let replace = match &avatar {
                None => true,
                Some((best_rank, best_key, _)) => {
                    (rank, key.as_str()) < (*best_rank, best_key.as_str())
                }
            };
            if replace {
                avatar = Some((rank, key, std::mem::take(&mut sink)));
            }
        }

        if is_connector {
            // 连接器清单必须直接位于 zip 根目录（`sub/mcp.json` 不算）。
            if CONNECTOR_MANIFEST_NAMES.contains(&normalized.as_str()) {
                has_manifest = true;
            }
        } else if safe_path
            .file_name()
            .map(|n| n.to_string_lossy() == manifest_name)
            .unwrap_or(false)
        {
            has_manifest = true;
        }
        entries += 1;
    }

    if entries == 0 {
        return Err(anyhow!("zip 里没有文件"));
    }
    if !has_manifest {
        if is_connector {
            return Err(anyhow!(
                "连接器包根目录必须至少包含 {}",
                CONNECTOR_MANIFEST_NAMES.join(" 或 ")
            ));
        }
        return Err(anyhow!("包内必须包含 {manifest_name}"));
    }

    Ok(ZipSummary {
        dir_hash: sha256_hex(bytes),
        size_bytes: bytes.len() as i64,
        entries,
        avatar: avatar.map(|(_, _, bytes)| bytes),
    })
}

fn normalize_version(raw: &str) -> Result<String> {
    let version = raw.trim();
    if version.is_empty() {
        return Err(anyhow!("版本号不能为空"));
    }
    if version.chars().count() > 32 {
        return Err(anyhow!("版本号过长（最多 32 字符）"));
    }
    if version
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        return Err(anyhow!("版本号不能包含空白或 / \\ ? #"));
    }
    Ok(version.to_string())
}

/// 解析严格的 X.Y.Z 版本号；非三段数字（或带前导 0）返回 None。
fn parse_semver_parts(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let major = parse_semver_part(parts.next()?)?;
    let minor = parse_semver_part(parts.next()?)?;
    let patch = parse_semver_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_semver_part(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // 拒绝 `01` 这类非规范写法，避免把旧数据当成另一个版本参与比较。
    if raw.len() > 1 && raw.starts_with('0') {
        return None;
    }
    raw.parse::<u64>().ok()
}

/// 下一个 patch 版本号：新资源从 `1.0.0` 起；否则取现有 X.Y.Z 数值最大者，
/// patch 位 +1（若候选已存在则继续 +1）。非 X.Y.Z 版本号忽略。
pub fn next_patch_version(existing: &[String]) -> String {
    let max = existing
        .iter()
        .filter_map(|v| parse_semver_parts(v.trim()))
        .max();
    let Some((major, minor, patch)) = max else {
        return "1.0.0".to_string();
    };
    let mut next_patch = patch;
    loop {
        let Some(bumped) = next_patch.checked_add(1) else {
            return format!("{major}.{minor}.{next_patch}");
        };
        next_patch = bumped;
        let candidate = format!("{major}.{minor}.{next_patch}");
        if !existing.iter().any(|v| v.trim() == candidate) {
            return candidate;
        }
    }
}

fn blob_rel_path(resource_id: &str, version: &str) -> String {
    format!("skills/{resource_id}/{version}.zip")
}

/// 头像独立文件相对路径：`avatars/<resource_id>/<version>.avatar`。
///
/// 版本号只禁止 `/ \ ? #` 与空白，可能是 `..`；加 `.avatar` 后缀后
/// `..` 会变成 `...avatar` 这样的普通文件名，不会变成上级目录。
fn avatar_rel_path(resource_id: &str, version: &str) -> String {
    format!("avatars/{resource_id}/{version}.avatar")
}

/// 头像独立文件路径。
pub fn avatar_path(data_dir: &Path, resource_id: &str, version: &str) -> PathBuf {
    data_dir.join(avatar_rel_path(resource_id, version))
}

/// 头像文件是否已落盘。
pub fn has_avatar(data_dir: &Path, resource_id: &str, version: &str) -> bool {
    avatar_path(data_dir, resource_id, version).is_file()
}

/// 按文件头识别头像 MIME（独立头像文件没有扩展名可依赖）。
pub fn avatar_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if looks_like_svg(bytes) {
        return "image/svg+xml";
    }
    "application/octet-stream"
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(512)];
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    text.starts_with("<svg")
        || (text.starts_with("<?xml") && text.to_ascii_lowercase().contains("<svg"))
}

/// 原子写入头像文件：先写同目录 `.part` 再 rename。
fn write_avatar(data_dir: &Path, resource_id: &str, version: &str, bytes: &[u8]) -> Result<()> {
    let path = avatar_path(data_dir, resource_id, version);
    let parent = path.parent().ok_or_else(|| anyhow!("非法的头像存储路径"))?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!("{version}.avatar.{}.part", std::process::id()));
    let write_result = (|| -> Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// 读取独立头像文件；不存在返回 `None`。不读 zip。
pub fn read_avatar(
    data_dir: &Path,
    resource_id: &str,
    version: &str,
) -> Result<Option<(Vec<u8>, &'static str)>> {
    let path = avatar_path(data_dir, resource_id, version);
    // 文件不存在直接返回 None：不要拿未 canonicalize 的路径去和 canonical root 比。
    if !path.is_file() {
        return Ok(None);
    }
    // 兜底：不允许读到 data_dir 之外。
    let canonical_root = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
    if !canonical.starts_with(&canonical_root) {
        return Err(anyhow!("非法的存储路径"));
    }
    match std::fs::read(&canonical) {
        Ok(bytes) => {
            let mime = avatar_mime(&bytes);
            Ok(Some((bytes, mime)))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// 上传一个版本：先校验，再落盘，最后写库。
pub async fn add_version(
    store: &AdminStore,
    data_dir: &Path,
    resource_id: &str,
    version: &str,
    bytes: &[u8],
    uploaded_by: Option<&str>,
) -> Result<SkillVersion> {
    let version = normalize_version(version)?;

    let resource = resources::get(store, resource_id)
        .await?
        .ok_or_else(|| anyhow!("资源不存在：{resource_id}"))?;
    if resource.kind != KIND_SKILL
        && resource.kind != KIND_PLUGIN
        && resource.kind != KIND_CONNECTOR
    {
        return Err(anyhow!("只有技能、插件或连接器资源可以上传版本"));
    }

    let summary = inspect_zip(bytes, &resource.kind)?;

    let existing = store.sql(
        "SELECT id FROM resource_versions WHERE resource_id = ? AND version = ?",
    );
    if sqlx::query::<Any>(sqlx::AssertSqlSafe(existing.as_str()))
        .bind(resource_id)
        .bind(&version)
        .fetch_optional(store.pool())
        .await?
        .is_some()
    {
        return Err(anyhow!("版本 {version} 已存在"));
    }

    let rel = blob_rel_path(resource_id, &version);
    let absolute = data_dir.join(&rel);
    if let Some(parent) = absolute.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // 先写临时文件再改名：中途失败不会留下半个包。
    let tmp = absolute.with_extension("zip.part");
    let write_result = (|| -> Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, &absolute)?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    // 头像独立落盘（不建表）：与 zip 同版本；失败时回滚已写入的 zip。
    if let Some(avatar) = summary.avatar.as_deref() {
        if let Err(err) = write_avatar(data_dir, resource_id, &version, avatar) {
            let _ = std::fs::remove_file(&absolute);
            return Err(err);
        }
    }

    let id = random_id();
    let insert = store.sql(
        "INSERT INTO resource_versions
         (id, resource_id, version, dir_hash, blob_path, size_bytes, uploaded_by, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    );
    let inserted = sqlx::query::<Any>(sqlx::AssertSqlSafe(insert.as_str()))
        .bind(&id)
        .bind(resource_id)
        .bind(&version)
        .bind(&summary.dir_hash)
        .bind(&rel)
        .bind(summary.size_bytes)
        .bind(uploaded_by)
        .bind(now_ts())
        .execute(store.pool())
        .await;
    if let Err(err) = inserted {
        let _ = std::fs::remove_file(&absolute);
        let _ = std::fs::remove_file(avatar_path(data_dir, resource_id, &version));
        return Err(err.into());
    }

    Ok(SkillVersion {
        id,
        resource_id: resource_id.to_string(),
        version,
        dir_hash: summary.dir_hash,
        size_bytes: summary.size_bytes,
        uploaded_by: uploaded_by.map(str::to_string),
        created_at: now_ts(),
        is_current: false,
    })
}

pub async fn list_versions(
    store: &AdminStore,
    resource_id: &str,
) -> Result<Vec<SkillVersion>> {
    let sql = store.sql(
        "SELECT id, resource_id, version, dir_hash, size_bytes, uploaded_by, created_at
         FROM resource_versions WHERE resource_id = ? ORDER BY created_at DESC",
    );
    let rows = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(resource_id)
        .fetch_all(store.pool())
        .await?;

    let current: Option<String> = resources::get(store, resource_id)
        .await?
        .and_then(|r| r.current_version_id);

    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: String = row.try_get(0)?;
        out.push(SkillVersion {
            is_current: current.as_deref() == Some(id.as_str()),
            id,
            resource_id: row.try_get(1)?,
            version: row.try_get(2)?,
            dir_hash: row.try_get(3)?,
            size_bytes: row.try_get(4)?,
            uploaded_by: row.try_get(5)?,
            created_at: row.try_get(6)?,
        });
    }
    Ok(out)
}

pub async fn get_version(store: &AdminStore, version_id: &str) -> Result<Option<SkillVersion>> {
    let sql = store.sql(
        "SELECT id, resource_id, version, dir_hash, size_bytes, uploaded_by, created_at
         FROM resource_versions WHERE id = ?",
    );
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(version_id)
        .fetch_optional(store.pool())
        .await?;
    let Some(row) = row else { return Ok(None) };
    let resource_id: String = row.try_get(1)?;
    let current: Option<String> = resources::get(store, &resource_id)
        .await?
        .and_then(|r| r.current_version_id);
    let id: String = row.try_get(0)?;
    Ok(Some(SkillVersion {
        is_current: current.as_deref() == Some(id.as_str()),
        id,
        resource_id,
        version: row.try_get(2)?,
        dir_hash: row.try_get(3)?,
        size_bytes: row.try_get(4)?,
        uploaded_by: row.try_get(5)?,
        created_at: row.try_get(6)?,
    }))
}

/// 发布：把该版本设为 current，并顺带启用资源（未发布 = 员工拿不到）。
pub async fn publish(store: &AdminStore, resource_id: &str, version_id: &str) -> Result<()> {
    let version = get_version(store, version_id)
        .await?
        .ok_or_else(|| anyhow!("版本不存在：{version_id}"))?;
    if version.resource_id != resource_id {
        return Err(anyhow!("版本不属于该资源"));
    }
    let sql = store.sql(
        "UPDATE resources SET current_version_id = ?, enabled = 1, updated_at = ? WHERE id = ?",
    );
    let changed = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(version_id)
        .bind(now_ts())
        .bind(resource_id)
        .execute(store.pool())
        .await?
        .rows_affected();
    if changed == 0 {
        return Err(anyhow!("资源不存在：{resource_id}"));
    }
    Ok(())
}

pub async fn delete_version(
    store: &AdminStore,
    data_dir: &Path,
    version_id: &str,
) -> Result<bool> {
    let Some(version) = get_version(store, version_id).await? else {
        return Ok(false);
    };
    if version.is_current {
        return Err(anyhow!("当前发布版本不能删除，请先发布其它版本"));
    }
    let sql = store.sql("SELECT blob_path FROM resource_versions WHERE id = ?");
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(version_id)
        .fetch_optional(store.pool())
        .await?;
    if let Some(row) = row {
        let rel: Option<String> = row.try_get(0)?;
        if let Some(rel) = rel {
            let _ = std::fs::remove_file(data_dir.join(rel));
        }
    }
    // 头像独立文件随版本一起删除。
    let _ = std::fs::remove_file(avatar_path(data_dir, &version.resource_id, &version.version));
    let del = store.sql("DELETE FROM resource_versions WHERE id = ?");
    let changed = sqlx::query::<Any>(sqlx::AssertSqlSafe(del.as_str()))
        .bind(version_id)
        .execute(store.pool())
        .await?
        .rows_affected();
    Ok(changed > 0)
}

pub async fn read_blob(data_dir: &Path, version_id: &str, store: &AdminStore) -> Result<Vec<u8>> {
    let sql = store.sql("SELECT blob_path FROM resource_versions WHERE id = ?");
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(version_id)
        .fetch_optional(store.pool())
        .await?
        .ok_or_else(|| anyhow!("版本不存在：{version_id}"))?;
    let rel: Option<String> = row.try_get(0)?;
    let rel = rel.ok_or_else(|| anyhow!("版本没有对应的文件"))?;
    let path = data_dir.join(&rel);
    // 兜底：即便库里被写脏，也不允许读到 data_dir 之外。
    let canonical_root = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    let canonical = path.canonicalize().unwrap_or(path.clone());
    if !canonical.starts_with(&canonical_root) {
        return Err(anyhow!("非法的存储路径"));
    }
    Ok(std::fs::read(canonical)?)
}

/// 头像回填统计。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AvatarBackfillReport {
    pub scanned: usize,
    pub written: usize,
    pub skipped: usize,
    pub failed: usize,
}

/// 幂等回填技能 / 插件 / 连接器版本头像：扫 `resource_versions`，缺头像文件的
/// 打开对应 zip 一次并落盘。
///
/// 只在启动时跑一次（幂等），**不**放在头像 URL 首次访问里（访问头像绝不能解压 zip）。
/// 已有头像文件的版本直接跳过；没有头像的包下次启动会再检查一遍。
pub async fn backfill_avatars(store: &AdminStore, data_dir: &Path) -> Result<AvatarBackfillReport> {
    let sql = store.sql(
        "SELECT rv.resource_id, rv.version, rv.blob_path, r.kind
           FROM resource_versions rv
           JOIN resources r ON r.id = rv.resource_id
          WHERE r.kind IN (?, ?, ?)
          ORDER BY rv.created_at ASC, rv.id ASC",
    );
    let rows = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(KIND_SKILL)
        .bind(KIND_PLUGIN)
        .bind(KIND_CONNECTOR)
        .fetch_all(store.pool())
        .await?;
    let mut report = AvatarBackfillReport::default();
    for row in rows {
        report.scanned += 1;
        let resource_id: String = row.try_get(0)?;
        let version: String = row.try_get(1)?;
        let blob_path: Option<String> = row.try_get(2)?;
        let kind: String = row.try_get(3)?;
        if has_avatar(data_dir, &resource_id, &version) {
            report.skipped += 1;
            continue;
        }
        let Some(blob_path) = blob_path else {
            report.skipped += 1;
            continue;
        };
        let bytes = match std::fs::read(data_dir.join(&blob_path)) {
            Ok(bytes) => bytes,
            Err(err) => {
                log::warn!("头像回填：读取 {resource_id}/{version} 的 zip 失败：{err}");
                report.failed += 1;
                continue;
            }
        };
        match inspect_zip(&bytes, &kind) {
            Ok(summary) => match summary.avatar.as_deref() {
                Some(avatar) => match write_avatar(data_dir, &resource_id, &version, avatar) {
                    Ok(()) => report.written += 1,
                    Err(err) => {
                        log::warn!("头像回填：写入 {resource_id}/{version} 失败：{err:#}");
                        report.failed += 1;
                    }
                },
                None => report.skipped += 1,
            },
            Err(err) => {
                log::warn!("头像回填：解析 {resource_id}/{version} 的 zip 失败：{err:#}");
                report.failed += 1;
            }
        }
    }
    Ok(report)
}

/// 找到某技能资源下、指定版本号的版本记录。
pub async fn find_version(
    store: &AdminStore,
    resource_id: &str,
    version: &str,
) -> Result<Option<SkillVersion>> {
    let sql = store.sql(
        "SELECT id FROM resource_versions WHERE resource_id = ? AND version = ?",
    );
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(resource_id)
        .bind(version)
        .fetch_optional(store.pool())
        .await?;
    let Some(row) = row else { return Ok(None) };
    let id: String = row.try_get(0)?;
    get_version(store, &id).await
}

/// 构造一个「只含 SKILL.md」的最小合法 zip，供测试与冒烟使用。
pub fn build_test_zip(manifest: &str, extra: &[(&str, &str)]) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut buffer = Vec::new();
    {
        let cursor = Cursor::new(&mut buffer);
        let mut writer = zip::ZipWriter::new(cursor);
        let options = SimpleFileOptions::default();
        writer.start_file(MANIFEST_NAME, options).expect("start manifest");
        writer.write_all(manifest.as_bytes()).expect("write manifest");
        for (name, body) in extra {
            writer.start_file(*name, options).expect("start entry");
            writer.write_all(body.as_bytes()).expect("write entry");
        }
        writer.finish().expect("finish zip");
    }
    buffer
}

pub fn build_zip_with_entries(entries: &[(&str, &str)]) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut buffer = Vec::new();
    {
        let cursor = Cursor::new(&mut buffer);
        let mut writer = zip::ZipWriter::new(cursor);
        let options = SimpleFileOptions::default();
        for (name, body) in entries {
            writer.start_file(*name, options).expect("start entry");
            writer.write_all(body.as_bytes()).expect("write entry");
        }
        writer.finish().expect("finish zip");
    }
    buffer
}

/// 与 `build_zip_with_entries` 相同，但条目内容是原始字节（测试里放 PNG 头像等）。
pub fn build_zip_with_raw_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    let mut buffer = Vec::new();
    {
        let cursor = Cursor::new(&mut buffer);
        let mut writer = zip::ZipWriter::new(cursor);
        let options = SimpleFileOptions::default();
        for (name, body) in entries {
            writer.start_file(*name, options).expect("start entry");
            writer.write_all(body).expect("write entry");
        }
        writer.finish().expect("finish zip");
    }
    buffer
}

/// 测试用最小 PNG 字节（只要求文件头可被识别）。
pub fn test_png(tag: &[u8]) -> Vec<u8> {
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    out.extend_from_slice(tag);
    out
}

pub fn temp_data_dir(tag: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("pointer-admin-test-{tag}-{}", random_id()));
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::{self, KIND_PROVIDER};
    use crate::schema::DEFAULT_TENANT;

    async fn store() -> AdminStore {
        AdminStore::connect_in_memory().await.expect("store")
    }

    async fn skill(store: &AdminStore, slug: &str) -> String {
        resources::create(
            store,
            DEFAULT_TENANT,
            KIND_SKILL,
            slug,
            slug,
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("skill")
        .id
    }

    #[test]
    fn valid_zip_passes_and_hashes_content() {
        let zip = build_test_zip("# demo", &[("references/a.md", "hello")]);
        let summary = inspect_zip(&zip, KIND_SKILL).expect("inspect");
        assert_eq!(summary.entries, 2);
        assert_eq!(summary.size_bytes, zip.len() as i64);
        assert_eq!(summary.dir_hash.len(), 64);
        assert_eq!(summary.dir_hash, sha256_hex(&zip));
    }

    #[test]
    fn next_patch_version_starts_at_one_zero_zero() {
        assert_eq!(next_patch_version(&[]), "1.0.0");
        // 非 X.Y.Z 版本号不参与计算
        let only_weird = vec!["v2".to_string(), "latest".to_string(), "1.0".to_string()];
        assert_eq!(next_patch_version(&only_weird), "1.0.0");
    }

    #[test]
    fn next_patch_version_bumps_max_patch_and_skips_taken() {
        let existing = vec!["1.0.0".to_string()];
        assert_eq!(next_patch_version(&existing), "1.0.1");

        let mixed = vec![
            "1.0.9".to_string(),
            "1.2.3".to_string(),
            "1.1.9".to_string(),
            "v9.9.9".to_string(),
        ];
        assert_eq!(next_patch_version(&mixed), "1.2.4");

        // 候选已存在（如历史里跳着传过）时继续 +1
        let gap = vec![
            "1.0.0".to_string(),
            "1.0.1".to_string(),
            "1.0.2".to_string(),
        ];
        assert_eq!(next_patch_version(&gap), "1.0.3");
    }

    #[test]
    fn plugin_zip_requires_plugin_manifest_not_skill_md() {
        // 插件包只有 pointer-plugin.toml，没有 SKILL.md。
        let plugin_zip = build_zip_with_entries(&[(
            "pointer-plugin.toml",
            "[plugin]\nid = \"com.example.demo\"\nname = \"示例\"\nversion = \"1.0.0\"\n",
        )]);
        let summary = inspect_zip(&plugin_zip, KIND_PLUGIN).expect("插件包应被接受");
        assert!(summary.size_bytes > 0);

        // 同一个包按技能上传必须被拒（没有 SKILL.md）。
        let err = inspect_zip(&plugin_zip, KIND_SKILL).expect_err("技能包必须有 SKILL.md");
        assert!(err.to_string().contains("SKILL.md"));

        // 反过来：只有 SKILL.md 的包按插件上传也要被拒。
        let skill_zip = build_test_zip("---\nname: demo\ndescription: d\n---\n", &[]);
        inspect_zip(&skill_zip, KIND_SKILL).expect("技能包合法");
        let err = inspect_zip(&skill_zip, KIND_PLUGIN).expect_err("插件包必须有 pointer-plugin.toml");
        assert!(err.to_string().contains("pointer-plugin.toml"));
    }

    #[test]
    fn plugin_zip_allows_larger_entries_than_skill() {
        // 6 MiB 的 sidecar：技能上限 5 MiB 会拒，插件上限 20 MiB 应放行。
        let big = "x".repeat(6 * 1024 * 1024);
        let zip = build_zip_with_entries(&[
            (
                "pointer-plugin.toml",
                "[plugin]\nid = \"com.example.big\"\nname = \"大\"\nversion = \"1.0.0\"\n",
            ),
            ("bin/sidecar", big.as_str()),
        ]);
        inspect_zip(&zip, KIND_PLUGIN).expect("插件单条目 6 MiB 应放行");

        let skill_zip = build_test_zip(
            "---\nname: demo\ndescription: d\n---\n",
            &[("assets/big.bin", big.as_str())],
        );
        let err = inspect_zip(&skill_zip, KIND_SKILL).expect_err("技能单条目超 5 MiB 应拒");
        assert!(err.to_string().contains("上限"));
    }

    #[test]
    fn zip_without_manifest_is_rejected() {
        let zip = build_zip_with_entries(&[("readme.txt", "hi")]);
        let err = inspect_zip(&zip, KIND_SKILL).expect_err("no manifest");
        assert!(err.to_string().contains("SKILL.md"), "got: {err}");
    }

    #[test]
    fn connector_zip_accepts_mcp_or_cli_at_root() {
        let mcp = build_zip_with_entries(&[(
            "mcp.json",
            r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.com/mcp"}}}"#,
        )]);
        inspect_zip(&mcp, KIND_CONNECTOR).expect("根目录 mcp.json 应被接受");

        let cli = build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        inspect_zip(&cli, KIND_CONNECTOR).expect("根目录 cli.json 应被接受");

        let both = build_zip_with_entries(&[
            ("mcp.json", "{}"),
            ("cli.json", "{}"),
            ("skills/demo/SKILL.md", "# demo"),
        ]);
        inspect_zip(&both, KIND_CONNECTOR).expect("两者都有也应被接受");

        // 技能包没有 mcp.json / cli.json，不能当连接器上传。
        let skill_zip = build_test_zip("# demo", &[]);
        let err = inspect_zip(&skill_zip, KIND_CONNECTOR).expect_err("技能包缺连接器清单");
        assert!(err.to_string().contains("mcp.json"), "got: {err}");
    }

    #[test]
    fn connector_zip_requires_manifest_at_root() {
        // 清单藏在子目录里不算：客户端只认包根目录。
        let nested = build_zip_with_entries(&[("demo/mcp.json", "{}")]);
        let err = inspect_zip(&nested, KIND_CONNECTOR).expect_err("根目录缺清单应拒绝");
        assert!(err.to_string().contains("mcp.json"), "got: {err}");

        let unrelated = build_zip_with_entries(&[("readme.md", "hi")]);
        assert!(inspect_zip(&unrelated, KIND_CONNECTOR).is_err());
    }

    #[tokio::test]
    async fn connector_resource_accepts_version_upload() {
        let store = store().await;
        let data_dir = temp_data_dir("connector");
        let rid = resources::create(
            &store,
            DEFAULT_TENANT,
            KIND_CONNECTOR,
            "feishu",
            "飞书",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("connector")
        .id;
        let zip = build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        let version = add_version(&store, &data_dir, &rid, "1.0.0", &zip, None)
            .await
            .expect("connector version");
        publish(&store, &rid, &version.id).await.expect("publish");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn path_traversal_is_rejected() {
        let zip = build_zip_with_entries(&[("../evil.txt", "x")]);
        assert!(inspect_zip(&zip, KIND_SKILL).is_err());
    }

    #[test]
    fn absolute_path_is_rejected() {
        let zip = build_zip_with_entries(&[("/etc/passwd", "x")]);
        assert!(inspect_zip(&zip, KIND_SKILL).is_err());
    }

    #[test]
    fn empty_bytes_are_rejected() {
        assert!(inspect_zip(&[], KIND_SKILL).is_err());
    }

    #[test]
    fn garbage_is_not_a_zip() {
        assert!(inspect_zip(b"not a zip at all", KIND_SKILL).is_err());
    }

    #[test]
    fn version_normalization() {
        assert_eq!(normalize_version(" 1.2.0 ").expect("ok"), "1.2.0");
        assert!(normalize_version("").is_err());
        assert!(normalize_version("1 2").is_err());
        assert!(normalize_version("../x").is_err());
        assert!(normalize_version(&"9".repeat(33)).is_err());
    }

    #[tokio::test]
    async fn add_list_publish_flow() {
        let store = store().await;
        let data_dir = temp_data_dir("flow");
        let rid = skill(&store, "travel").await;
        let zip = build_test_zip("# travel", &[]);

        let v1 = add_version(&store, &data_dir, &rid, "1.0.0", &zip, Some("admin"))
            .await
            .expect("add v1");
        assert!(!v1.is_current);
        assert!(data_dir.join(blob_rel_path(&rid, "1.0.0")).exists());

        let err = add_version(&store, &data_dir, &rid, "1.0.0", &zip, None)
            .await
            .expect_err("duplicate");
        assert!(err.to_string().contains("已存在"), "got: {err}");

        publish(&store, &rid, &v1.id).await.expect("publish");
        let listed = list_versions(&store, &rid).await.expect("list");
        assert_eq!(listed.len(), 1);
        assert!(listed[0].is_current);

        let resource = resources::get(&store, &rid).await.expect("get").expect("present");
        assert!(resource.enabled, "发布后应自动启用");
        assert_eq!(resource.current_version_id.as_deref(), Some(v1.id.as_str()));

        let blob = read_blob(&data_dir, &v1.id, &store).await.expect("read");
        assert_eq!(blob, zip);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn current_version_cannot_be_deleted() {
        let store = store().await;
        let data_dir = temp_data_dir("del");
        let rid = skill(&store, "travel").await;
        let zip = build_test_zip("# x", &[]);
        let v1 = add_version(&store, &data_dir, &rid, "1.0.0", &zip, None)
            .await
            .expect("v1");
        publish(&store, &rid, &v1.id).await.expect("publish");

        assert!(delete_version(&store, &data_dir, &v1.id).await.is_err());

        let v2 = add_version(&store, &data_dir, &rid, "1.1.0", &zip, None)
            .await
            .expect("v2");
        publish(&store, &rid, &v2.id).await.expect("publish v2");
        assert!(delete_version(&store, &data_dir, &v1.id).await.expect("delete v1"));
        assert!(!data_dir.join(blob_rel_path(&rid, "1.0.0")).exists());

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn only_skill_resources_accept_versions() {
        let store = store().await;
        let data_dir = temp_data_dir("kind");
        let provider = resources::create(
            &store,
            DEFAULT_TENANT,
            KIND_PROVIDER,
            "qwen",
            "qwen",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("provider");
        let zip = build_test_zip("# x", &[]);
        let err = add_version(&store, &data_dir, &provider.id, "1.0.0", &zip, None)
            .await
            .expect_err("not a skill");
        assert!(err.to_string().contains("技能"), "got: {err}");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    async fn connector(store: &AdminStore, slug: &str) -> String {
        resources::create(
            store,
            DEFAULT_TENANT,
            KIND_CONNECTOR,
            slug,
            slug,
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("connector")
        .id
    }

    #[test]
    fn connector_zip_extracts_avatar_from_sorted_avatars_dir() {
        let a = test_png(b"a");
        let b = test_png(b"b");
        let fallback = test_png(b"fallback");
        let zip = build_zip_with_raw_entries(&[
            ("cli.json", br#"{"init":[]}"#),
            ("avatars/b.png", &b),
            ("avatars/a.png", &a),
            ("avatars/notes.txt", b"not an image"),
            ("assets/avatar.png", &fallback),
        ]);
        let summary = inspect_zip(&zip, KIND_CONNECTOR).expect("inspect");
        assert_eq!(summary.avatar.as_deref(), Some(a.as_slice()));
    }

    #[test]
    fn connector_zip_falls_back_to_assets_avatar() {
        let fallback = test_png(b"fallback");
        let zip = build_zip_with_raw_entries(&[
            ("cli.json", br#"{"init":[]}"#),
            ("avatars/readme.txt", b"no image"),
            ("assets/avatar.png", &fallback),
        ]);
        let summary = inspect_zip(&zip, KIND_CONNECTOR).expect("inspect");
        assert_eq!(summary.avatar.as_deref(), Some(fallback.as_slice()));

        let no_avatar = build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        let summary = inspect_zip(&no_avatar, KIND_CONNECTOR).expect("inspect");
        assert!(summary.avatar.is_none());
    }

    #[test]
    fn avatar_mime_sniffs_magic_bytes() {
        assert_eq!(avatar_mime(&test_png(b"x")), "image/png");
        assert_eq!(avatar_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");
        assert_eq!(
            avatar_mime(b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            "image/webp"
        );
        assert_eq!(
            avatar_mime(b"<?xml version=\"1.0\"?><svg xmlns=\"x\"></svg>"),
            "image/svg+xml"
        );
        assert_eq!(avatar_mime(b"<svg></svg>"), "image/svg+xml");
        assert_eq!(avatar_mime(b"plain"), "application/octet-stream");
    }

    #[tokio::test]
    async fn add_version_persists_avatar_and_delete_removes_it() {
        let store = store().await;
        let data_dir = temp_data_dir("avatar");
        let rid = connector(&store, "feishu").await;
        let png = test_png(b"feishu");
        let zip = build_zip_with_raw_entries(&[
            ("cli.json", br#"{"init":[]}"#),
            ("avatars/feishu.png", &png),
        ]);
        let v1 = add_version(&store, &data_dir, &rid, "1.0.0", &zip, None)
            .await
            .expect("add");
        assert!(has_avatar(&data_dir, &rid, "1.0.0"));
        assert!(!data_dir.join(blob_rel_path(&rid, "1.0.0")).with_extension("zip.part").exists());

        let (bytes, mime) = read_avatar(&data_dir, &rid, "1.0.0")
            .expect("read")
            .expect("present");
        assert_eq!(bytes, png);
        assert_eq!(mime, "image/png");

        // 删除版本后头像文件一并删除，read_avatar 返回 None。
        publish(&store, &rid, &v1.id).await.expect("publish");
        let v2_zip = build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        let v2 = add_version(&store, &data_dir, &rid, "1.1.0", &v2_zip, None)
            .await
            .expect("v2");
        publish(&store, &rid, &v2.id).await.expect("publish v2");
        assert!(delete_version(&store, &data_dir, &v1.id).await.expect("del"));
        assert!(!has_avatar(&data_dir, &rid, "1.0.0"));
        assert!(read_avatar(&data_dir, &rid, "1.0.0").expect("read").is_none());
        // 无头像的版本不会生成空头像文件。
        assert!(!has_avatar(&data_dir, &rid, "1.1.0"));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn dotdot_version_avatar_stays_inside_avatar_dir() {
        let store = store().await;
        let data_dir = temp_data_dir("avatar-dotdot");
        let rid = connector(&store, "dotdot").await;
        let png = test_png(b"dotdot");
        let zip = build_zip_with_raw_entries(&[
            ("cli.json", br#"{"init":[]}"#),
            ("avatars/dotdot.png", &png),
        ]);
        add_version(&store, &data_dir, &rid, "..", &zip, None)
            .await
            .expect("add ..");
        let path = avatar_path(&data_dir, &rid, "..");
        assert!(path.is_file(), "头像应落在 avatars/<rid>/...avatar: {}", path.display());
        assert_eq!(
            path.parent(),
            Some(data_dir.join("avatars").join(&rid).as_path())
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn backfill_avatars_writes_missing_and_is_idempotent() {
        let store = store().await;
        let data_dir = temp_data_dir("avatar-backfill");
        let rid = connector(&store, "feishu").await;
        let png = test_png(b"backfill");
        let zip = build_zip_with_raw_entries(&[
            ("cli.json", br#"{"init":[]}"#),
            ("assets/avatar.png", &png),
        ]);
        add_version(&store, &data_dir, &rid, "1.0.0", &zip, None)
            .await
            .expect("add");

        // 模拟历史版本：头像文件不存在（旧数据只有 zip）。
        std::fs::remove_file(avatar_path(&data_dir, &rid, "1.0.0")).expect("remove avatar");
        assert!(!has_avatar(&data_dir, &rid, "1.0.0"));

        let report = backfill_avatars(&store, &data_dir).await.expect("backfill");
        assert_eq!(report.scanned, 1);
        assert_eq!(report.written, 1);
        assert_eq!(report.failed, 0);
        let (bytes, mime) = read_avatar(&data_dir, &rid, "1.0.0").expect("read").expect("present");
        assert_eq!(bytes, png);
        assert_eq!(mime, "image/png");

        // 再跑一次：已存在则跳过，不重写。
        let again = backfill_avatars(&store, &data_dir).await.expect("backfill again");
        assert_eq!(again.scanned, 1);
        assert_eq!(again.written, 0);
        assert_eq!(again.skipped, 1);

        // 技能与插件也参与回填（同一套头像抽取规则）：带 avatars/ 的写头像，
        // 没头像的只计 skipped。
        let sid = skill(&store, "travel").await;
        let skill_zip = build_zip_with_raw_entries(&[
            ("SKILL.md", b"# travel"),
            ("avatars/travel.png", &png),
        ]);
        add_version(&store, &data_dir, &sid, "1.0.0", &skill_zip, None)
            .await
            .expect("skill");
        let pid = resources::create(
            &store,
            DEFAULT_TENANT,
            KIND_PLUGIN,
            "expert",
            "专家",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("plugin")
        .id;
        let plugin_zip = build_zip_with_raw_entries(&[
            ("pointer-plugin.toml", "id = \"expert\"\nname = \"expert\"\n".as_bytes()),
            ("assets/avatar.png", &png),
        ]);
        add_version(&store, &data_dir, &pid, "1.0.0", &plugin_zip, None)
            .await
            .expect("plugin version");
        let sid_plain = skill(&store, "plain").await;
        add_version(
            &store,
            &data_dir,
            &sid_plain,
            "1.0.0",
            &build_test_zip("# p", &[]),
            None,
        )
        .await
        .expect("plain skill");
        // 模拟历史版本：add_version 已经落过头像，回填前先删掉。
        std::fs::remove_file(avatar_path(&data_dir, &sid, "1.0.0")).expect("remove skill avatar");
        std::fs::remove_file(avatar_path(&data_dir, &pid, "1.0.0")).expect("remove plugin avatar");
        assert!(!has_avatar(&data_dir, &sid, "1.0.0"));
        assert!(!has_avatar(&data_dir, &pid, "1.0.0"));

        let third = backfill_avatars(&store, &data_dir).await.expect("backfill third");
        assert_eq!(third.scanned, 4);
        assert_eq!(third.written, 2);
        assert_eq!(third.skipped, 2);
        assert_eq!(third.failed, 0);
        assert!(has_avatar(&data_dir, &sid, "1.0.0"));
        assert!(has_avatar(&data_dir, &pid, "1.0.0"));
        assert!(!has_avatar(&data_dir, &sid_plain, "1.0.0"));
        let (skill_bytes, skill_mime) = read_avatar(&data_dir, &sid, "1.0.0")
            .expect("read skill avatar")
            .expect("skill avatar present");
        assert_eq!(skill_bytes, png);
        assert_eq!(skill_mime, "image/png");

        // 全部已有头像（或确实没有头像）：再跑不重写。
        let fourth = backfill_avatars(&store, &data_dir).await.expect("backfill fourth");
        assert_eq!(fourth.scanned, 4);
        assert_eq!(fourth.written, 0);
        assert_eq!(fourth.skipped, 4);

        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
