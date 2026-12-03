//! Skill library curator: auto maintenance of ~/.pointer/skills (stale markers / archive).

use super::external::skills_dir;
use crate::chat_service::AppState;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CURATOR_META_FILE: &str = "curator_meta.json";
const STALE_DAYS: u64 = 30;
const ARCHIVE_DAYS: u64 = 90;
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct CuratorMeta {
    #[serde(default, rename = "lastLlmRunMs")]
    last_llm_run_ms: i64,
    #[serde(default, rename = "lastMaintenanceMs")]
    last_maintenance_ms: i64,
    #[serde(default, rename = "skillUsageMs")]
    skill_usage_ms: std::collections::HashMap<String, i64>,
}

#[derive(Debug, Default)]
pub struct MaintenanceReport {
    pub stale_marked: Vec<String>,
    pub archived: Vec<String>,
}

/// 记录一次技能使用（写该用户 home 树下的 curator 元数据）。
///
/// `env` 由调用方显式给出：技能使用记录属于**那个用户**的树。没有环境就跳过——
/// 不写宿主 home，也不猜一个用户的树出来。
pub fn record_skill_usage(env: Option<&dyn crate::env::Environment>, skill_id: &str) {
    let Ok(mut meta) = load_meta(env) else {
        return;
    };
    meta.skill_usage_ms
        .insert(skill_id.trim().to_string(), now_ms());
    if let Err(e) = save_meta(env, &meta) {
        log::warn!("curator: record_skill_usage save failed: {e:#}");
    }
}

/// 技能库保洁只在桌面端有意义（设计稿 §3D）：服务端用户看不到归档结果，而每 30
/// 分钟为每个用户跑一次环境访问成本不低。判据用现有入口形态，不新造开关。
fn maintenance_runs_on(entry: crate::process_entry::ProcessEntry) -> bool {
    entry == crate::process_entry::ProcessEntry::Desktop
}

/// 一轮技能库保洁：按用户遍历，每个用户扫**自己的**技能库。
///
/// 服务端直接跳过（见 [`maintenance_runs_on`]）。桌面单用户下只有一个用户树，
/// 行为与「扫进程 home」时期一致，只是根换成该用户自己的库（技能发现 / 导入用的
/// 也是这个根）。
pub fn run_auto_maintenance() -> Result<MaintenanceReport> {
    let entry = crate::process_entry::current();
    if !maintenance_runs_on(entry) {
        log::debug!(
            "curator: entry={} 不跑技能库保洁（桌面端专属）",
            entry.as_str()
        );
        return Ok(MaintenanceReport::default());
    }
    Ok(run_maintenance_for_users(
        &crate::user_ctx::known_users_including_bound(),
    ))
}

/// 对每个用户跑一轮；单个用户环境建不出来时只记日志并跳过该用户——不能中断
/// 其余用户，也不能回落到宿主 home。
fn run_maintenance_for_users(users: &[String]) -> MaintenanceReport {
    let mut report = MaintenanceReport::default();
    for uid in users {
        match maintain_user_library(uid) {
            Ok(user_report) => {
                report.stale_marked.extend(user_report.stale_marked);
                report.archived.extend(user_report.archived);
            }
            Err(error) => log::warn!("curator: 用户 {uid} 技能库保洁失败: {error:#}"),
        }
    }
    report
}

/// 单个用户：绑定其执行环境，再扫该用户的技能库。
fn maintain_user_library(uid: &str) -> Result<MaintenanceReport> {
    let user = crate::user_ctx::get_or_create(uid)?;
    if user.kind() != crate::env::EnvKind::Local {
        // 归档是宿主侧目录搬迁；沙箱档位下 home_root 是 guest 路径，搬不动。
        return Err(anyhow!(
            "技能库保洁只支持本机档位（当前 {:?}）",
            user.kind()
        ));
    }
    let session = crate::env::SessionEnv::wrap(uid, "", user.io_arc())?;
    let _identity = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
    let env_handle = session.environment();
    let _env = crate::env::EnvironmentGuard::enter(session);
    maintain_bound_user_library(env_handle.as_ref())
}

/// 当前绑定用户的技能库保洁：根与技能发现 / 导入同一个（`skills/user`）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)] // 技能库在该用户 home 树（UserCtx）下，归档是宿主侧目录搬迁。
fn maintain_bound_user_library(env: &dyn crate::env::Environment) -> Result<MaintenanceReport> {
    let root = skills_dir(env)?;
    let archive_root = root
        .parent()
        .map(|base| base.join(".archive"))
        .ok_or_else(|| anyhow!("技能库 {} 没有父目录，无法定位归档目录", root.display()))?;
    fs::create_dir_all(&archive_root)?;
    let mut meta = load_meta(Some(env))?;
    let now = now_ms();
    let mut report = MaintenanceReport::default();

    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if !is_managed_skill_dir(env, &path) {
            continue;
        }
        let last_used = meta
            .skill_usage_ms
            .get(name)
            .copied()
            .unwrap_or_else(|| dir_mtime_ms(&path).unwrap_or(now));
        let age_days = ((now - last_used).max(0) as u64) / (DAY_MS as u64);
        if age_days >= ARCHIVE_DAYS {
            let dest = archive_root.join(name);
            if dest.exists() {
                fs::remove_dir_all(&dest)?;
            }
            fs::rename(&path, &dest)?;
            meta.skill_usage_ms.remove(name);
            report.archived.push(name.to_string());
            log::info!("curator: archived skill {name} (unused {age_days}d)");
        } else if age_days >= STALE_DAYS {
            let marker = path.join(".pointer-stale");
            if !marker.exists() {
                fs::write(&marker, format!("marked_at_ms={now}\n"))?;
                report.stale_marked.push(name.to_string());
                log::info!("curator: marked stale skill {name} (unused {age_days}d)");
            }
        }
    }

    meta.last_maintenance_ms = now;
    save_meta(Some(env), &meta)?;
    if !report.stale_marked.is_empty() || !report.archived.is_empty() {
        log::info!(
            "curator: maintenance stale={} archived={}",
            report.stale_marked.len(),
            report.archived.len()
        );
    }
    Ok(report)
}

fn is_managed_skill_dir(env: &dyn crate::env::Environment, dir: &Path) -> bool {
    super::external::is_skill_package_dir(env, dir)
}

// 宿主访问例外：技能元数据落在用户 home 树（`UserCtx`）的 `.pointer` 下，与技能库同归属。
fn meta_path(env: Option<&dyn crate::env::Environment>) -> Result<PathBuf> {
    let env = env
        .ok_or_else(|| anyhow!("技能库元数据需要绑定用户环境（没有环境就不写宿主 home）"))?;
    Ok(env.home_root().join(".pointer").join(CURATOR_META_FILE))
}

// 宿主访问例外：技能元数据文件在 `host::skills_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn load_meta(env: Option<&dyn crate::env::Environment>) -> Result<CuratorMeta> {
    let path = meta_path(env)?;
    if !path.exists() {
        return Ok(CuratorMeta::default());
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

// 宿主访问例外：技能元数据文件在 `host::skills_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn save_meta(env: Option<&dyn crate::env::Environment>, meta: &CuratorMeta) -> Result<()> {
    let path = meta_path(env)?;
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(meta)?;
    fs::write(&tmp, raw)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

// 宿主访问例外：技能元数据文件在 `host::skills_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn dir_mtime_ms(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn start_background_loop(state: Arc<AppState>) {
    let _ = state;
    tokio::spawn(async move {
        if let Err(e) = run_auto_maintenance() {
            log::warn!("curator: startup maintenance failed: {e:#}");
        }
        let mut interval = tokio::time::interval(Duration::from_secs(1800));
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(e) = run_auto_maintenance() {
                log::warn!("curator: periodic maintenance failed: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    // 测试代码直接建宿主临时目录（用户树 / 技能库夹具）。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]

    use super::*;

    fn seed_user(uid: &str) -> (tempfile::TempDir, PathBuf) {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("home");
        let data = base.path().join("data");
        let workspace = base.path().join("workspace");
        for dir in [&home, &data, &workspace] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::create_dir_all(home.join(".pointer").join("skills").join("user")).unwrap();
        // 登记该用户的 local 环境：`user_ctx::get_or_create` 直接命中，不碰真实用户树。
        let _ = crate::env::session_env::remember_user_env_for_test(uid, &home, &data, &workspace);
        (base, home)
    }

    fn write_skill(skills: &Path, id: &str) {
        let dir = skills.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {id}\ndescription: demo\n---\n"),
        )
        .unwrap();
    }

    fn write_usage(home: &Path, entries: &[(&str, i64)]) {
        let pointer = home.join(".pointer");
        std::fs::create_dir_all(&pointer).unwrap();
        let usage: std::collections::BTreeMap<&str, i64> = entries.iter().copied().collect();
        let raw = serde_json::json!({ "skillUsageMs": usage });
        std::fs::write(
            pointer.join(CURATOR_META_FILE),
            serde_json::to_vec(&raw).unwrap(),
        )
        .unwrap();
    }

    /// 桌面端才跑：判据是进程入口形态（服务端用户看不到归档结果）。
    #[test]
    fn maintenance_is_desktop_only() {
        use crate::process_entry::ProcessEntry;
        assert!(maintenance_runs_on(ProcessEntry::Desktop));
        assert!(!maintenance_runs_on(ProcessEntry::Server));
    }

    /// 每个用户扫自己的库：A 的「30 天未用」标记落在 A 的树里，B 的「90 天未用」
    /// 归档到 B 的树里，互不串树，也不写进程 home。
    #[test]
    fn maintenance_runs_per_user_on_their_own_library() {
        let stale_uid = "curator-stale-user";
        let old_uid = "curator-archive-user";
        let (_stale_base, stale_home) = seed_user(stale_uid);
        let (_old_base, old_home) = seed_user(old_uid);
        let stale_skills = stale_home.join(".pointer").join("skills").join("user");
        let old_skills = old_home.join(".pointer").join("skills").join("user");
        write_skill(&stale_skills, "stale-skill");
        write_skill(&old_skills, "old-skill");
        write_skill(&old_skills, "fresh-skill");
        write_usage(&stale_home, &[("stale-skill", now_ms() - 40 * DAY_MS)]);
        write_usage(
            &old_home,
            &[
                ("old-skill", now_ms() - 100 * DAY_MS),
                ("fresh-skill", now_ms()),
            ],
        );

        let report = run_maintenance_for_users(&[stale_uid.to_string(), old_uid.to_string()]);
        crate::user_ctx::evict(stale_uid);
        crate::user_ctx::evict(old_uid);

        assert_eq!(report.stale_marked, vec!["stale-skill".to_string()]);
        assert_eq!(report.archived, vec!["old-skill".to_string()]);
        assert!(
            stale_skills.join("stale-skill").join(".pointer-stale").exists(),
            "A 的过期技能应标记在 A 的库里"
        );
        assert!(
            !old_skills.join("old-skill").exists(),
            "B 的超期技能应被归档出 B 的库"
        );
        assert!(
            old_home
                .join(".pointer")
                .join("skills")
                .join(".archive")
                .join("old-skill")
                .exists(),
            "归档目录在 B 自己的技能库下"
        );
        assert!(
            !old_skills.join("fresh-skill").join(".pointer-stale").exists(),
            "在用技能不应被标记"
        );
        assert!(
            !stale_home
                .join(".pointer")
                .join("skills")
                .join(".archive")
                .join("old-skill")
                .exists(),
            "B 的归档不应落到 A 的树里"
        );
    }

    /// 服务端（`entry=server`）不跑技能库保洁：进程 home 下的技能库一个字节都不碰。
    ///
    /// 用例即判据：旧实现扫的是进程 home（`~/.pointer/skills`），会在那里建
    /// `.archive` 并写 `curator_meta.json`。
    #[test]
    fn server_entry_does_not_touch_the_process_home_library() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let home = tempfile::tempdir().unwrap();
        let _home = crate::storage::TestPointerHome::set(home.path());
        let skills = home.path().join("skills");
        std::fs::create_dir_all(skills.join("legacy-skill")).unwrap();
        std::fs::write(
            skills.join("legacy-skill").join("SKILL.md"),
            "---\nname: legacy-skill\ndescription: demo\n---\n",
        )
        .unwrap();

        let report = run_auto_maintenance().expect("maintenance");

        assert!(report.stale_marked.is_empty() && report.archived.is_empty());
        assert!(
            !skills.join(".archive").exists(),
            "服务端不应在进程 home 下建归档目录"
        );
        assert!(
            !home.path().join("curator_meta.json").exists(),
            "服务端不应写宿主技能元数据"
        );
    }
}
