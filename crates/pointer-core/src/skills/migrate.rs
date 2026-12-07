//! 升级一次性迁移：扁平技能目录 → 三桶（`user` / `org` / `system`）。
//!
//! 桌面升级前的技能直接躺在 `{pointer_home}/skills/<id>`；升级后技能发现只认
//! `user` / `org` / `system` 三个桶（见 [`super::external::skill_roots`]），扁平目录
//! 会「消失」。桌面壳启动时把它们一次性搬进桶里，幂等：搬完之后桶根不再有扁平目录，
//! 第二次调用是 no-op。
//!
//! 规则（对桶根下每个直接子目录 `<id>`）：
//!
//! 1. 跳过 `.` 开头的（`.archive`、`.usage.json`）与三个桶本身；
//! 2. 没有 `SKILL.md` 的目录不动（用户可能在里面放了别的东西）；
//! 3. `{app_data}/skills/<id>` 存在且 SKILL.md 哈希相同 → 系统技能的冗余副本，
//!    移到 `.archive/<id>.migrated-<毫秒>`；
//! 4. 其余一律移到 `org/<id>`；`org/<id>` 已存在时源目录进 `.archive`（不覆盖）。
//!
//! 只搬不删：任何情况都不 `remove`，最差也只是改名进 `.archive`。

use anyhow::Result;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::external::{manifest_path_in_dir, pointer_skills_dir, system_skills_dir};
use super::provenance::skill_dir_hash;

/// 个人技能桶（发现 / 导入 / 保洁读写的那一份）。
const USER_BUCKET: &str = "user";
/// 企业技能桶（桌面端整目录软链到 `{app_data}/org-skills`）。
const ORG_BUCKET: &str = "org";
/// 随包系统技能桶（桌面端整目录软链到 `{app_data}/skills`）。
const SYSTEM_BUCKET: &str = "system";
/// 迁移归档目录（不参与发现：`.` 开头 + [`super::external::is_ignored_skill_dir`]）。
const ARCHIVE_DIR: &str = ".archive";
/// 技能使用记录（pin / agent-created 标记），跟着 `skills_dir` 走。
const USAGE_JSON: &str = ".usage.json";

/// 桌面壳启动：把扁平技能一次性迁进三桶。幂等，失败只 warn（调用方不挡启动）。
///
/// 只对 [`crate::process_entry::ProcessEntry::Desktop`] 生效——服务端入口有自己的
/// 用户树布局（`ensure_user_layout`），不共享这套扁平目录历史。
pub fn migrate_flat_skills_into_buckets() -> Result<()> {
    let io = crate::env::process_io();
    migrate_flat_skills_into_buckets_in(io.as_ref(), crate::process_entry::current())
}

/// [`migrate_flat_skills_into_buckets`] 的可注入版本：IO 与环境入口都显式传入，
/// 单测不必改进程全局入口。
fn migrate_flat_skills_into_buckets_in(
    io: &dyn crate::env::Environment,
    entry: crate::process_entry::ProcessEntry,
) -> Result<()> {
    if entry != crate::process_entry::ProcessEntry::Desktop {
        return Ok(());
    }
    let base = pointer_skills_dir()?;
    // 现场排查用：迁移紧跟在建桶之后，崩在两者之间时日志要能区分。
    log::info!(
        "skills migrate: scanning {} for flat skill dirs",
        base.display()
    );

    migrate_usage_json(io, &base);

    let entries = match io.list_dir(&base) {
        Ok(entries) => entries,
        Err(err) => {
            // 桶根读不到就当没有扁平技能：迁移不该让启动失败。
            log::warn!(
                "skills migrate: cannot list {} ({err:#})",
                base.display()
            );
            return Ok(());
        }
    };
    // 系统技能根拿不到（极端环境）就当「没有系统副本」，其余照旧进 org。
    let system_root = system_skills_dir().ok();

    for entry in entries {
        // 软链也算候选：`metadata` 走 `symlink_metadata`，指向目录的软链 `is_dir`
        // 是 false。用户把技能软链进桶根是常见做法，不能漏（下面还有 SKILL.md 校验）。
        if !(entry.is_dir || entry.is_symlink) {
            continue;
        }
        let id = entry.name.as_str();
        if id.starts_with('.') || matches!(id, USER_BUCKET | ORG_BUCKET | SYSTEM_BUCKET) {
            continue;
        }
        if manifest_path_in_dir(io, &entry.path).is_none() {
            // 不是技能目录：用户可能在这里放了别的东西，原地不动。
            continue;
        }
        if let Err(err) = migrate_one(io, &base, system_root.as_deref(), id, &entry.path) {
            // 单个技能搬不动不挡其它技能，也不挡启动。
            log::warn!("skills migrate: {id} failed ({err:#})");
        }
    }
    log::info!("skills migrate: done");
    Ok(())
}

/// 迁移单个扁平技能目录。
fn migrate_one(
    io: &dyn crate::env::Environment,
    base: &Path,
    system_root: Option<&Path>,
    id: &str,
    source: &Path,
) -> Result<()> {
    if is_installed_system_copy(io, system_root, id, source) {
        let target = archive_target(io, base, id)?;
        io.rename(source, &target)?;
        log::info!("skills migrate: {id} → .archive (identical system copy installed)");
        return Ok(());
    }

    let org_bucket = base.join(ORG_BUCKET);
    let target = org_bucket.join(id);
    if io.exists(&target) {
        let archived = archive_target(io, base, id)?;
        io.rename(source, &archived)?;
        log::info!("skills migrate: {id} → .archive ({ORG_BUCKET} bucket already has it)");
        return Ok(());
    }
    io.create_dir_all(&org_bucket)?;
    io.rename(source, &target)?;
    log::info!("skills migrate: {id} → {ORG_BUCKET} (personal skill)");
    Ok(())
}

/// `{app_data}/skills/<id>` 是否就是这个扁平目录的**同一份**内容（系统技能冗余副本）。
///
/// 任何一侧读不到 / 算不出哈希都按「不是」处理：判不准就不归档，宁可进 `org`。
fn is_installed_system_copy(
    io: &dyn crate::env::Environment,
    system_root: Option<&Path>,
    id: &str,
    source: &Path,
) -> bool {
    let Some(root) = system_root else {
        return false;
    };
    let installed = root.join(id);
    if !io.exists(&installed) {
        return false;
    }
    let Ok(installed_io) = crate::env::io_for_path(&installed) else {
        return false;
    };
    let (Ok(installed_hash), Ok(flat_hash)) = (
        skill_dir_hash(installed_io.as_ref(), &installed),
        skill_dir_hash(io, source),
    ) else {
        return false;
    };
    installed_hash == flat_hash
}

/// `.usage.json` 跟着新的 `skills_dir`（`{pointer_home}/skills/user`）走。
///
/// 目标已存在时**不动**源文件：那是升级后已经写过的新记录，覆盖会丢用户标记。
fn migrate_usage_json(io: &dyn crate::env::Environment, base: &Path) {
    let source = base.join(USAGE_JSON);
    if !io.exists(&source) {
        return;
    }
    let user_bucket = base.join(USER_BUCKET);
    let target = user_bucket.join(USAGE_JSON);
    if io.exists(&target) {
        log::info!(
            "skills migrate: {USAGE_JSON} left in place ({USER_BUCKET}/{USAGE_JSON} already exists)"
        );
        return;
    }
    match io
        .create_dir_all(&user_bucket)
        .and_then(|()| io.rename(&source, &target))
    {
        Ok(()) => log::info!("skills migrate: {USAGE_JSON} → {USER_BUCKET}/{USAGE_JSON}"),
        Err(err) => log::warn!("skills migrate: {USAGE_JSON} failed ({err:#})"),
    }
}

/// `.archive/<id>.migrated-<毫秒>`；同毫秒撞名时追加序号，绝不覆盖已有归档。
fn archive_target(io: &dyn crate::env::Environment, base: &Path, id: &str) -> Result<PathBuf> {
    let archive = base.join(ARCHIVE_DIR);
    io.create_dir_all(&archive)?;
    let stamp = now_millis();
    let mut candidate = archive.join(format!("{id}.migrated-{stamp}"));
    let mut seq = 1_u32;
    while io.exists(&candidate) {
        seq += 1;
        candidate = archive.join(format!("{id}.migrated-{stamp}-{seq}"));
    }
    Ok(candidate)
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]

    use super::*;
    use crate::process_entry::ProcessEntry;
    use std::fs;

    fn write_skill(dir: &Path, name: &str, body: &str) {
        fs::create_dir_all(dir).expect("mkdir skill");
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\n{body}\n"),
        )
        .expect("write SKILL.md");
    }

    /// 扁平桶根 `{pointer_home}/skills`；`POINTER_SKILLS_DIR` 被进程环境覆盖时跳过。
    fn skills_base(home: &Path) -> Option<PathBuf> {
        let overridden = std::env::var("POINTER_SKILLS_DIR")
            .map(|raw| !raw.trim().is_empty())
            .unwrap_or(false);
        if overridden {
            eprintln!("skip: POINTER_SKILLS_DIR 已在进程环境里设置");
            return None;
        }
        Some(home.join("skills"))
    }

    /// 按**桌面入口**跑一次迁移。
    ///
    /// 进程入口默认是 Server（`process_entry::current()`），而它又是全局状态——
    /// 用例里直接改成 Desktop 会和并行跑的其它用例互相污染，所以显式把入口传进去。
    fn migrate_desktop() {
        let io = crate::env::process_io();
        migrate_flat_skills_into_buckets_in(io.as_ref(), ProcessEntry::Desktop).expect("migrate");
    }

    fn archive_entries(base: &Path) -> Vec<String> {
        let archive = base.join(ARCHIVE_DIR);
        let Ok(entries) = fs::read_dir(&archive) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// 系统技能的冗余副本（哈希相同）→ `.archive`，`org` 里没有。
    #[test]
    fn identical_system_copy_is_archived() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        write_skill(&base.join("flat-sys"), "flat-sys", "same body");
        let system = system_skills_dir().expect("system skills dir");
        write_skill(&system.join("flat-sys"), "flat-sys", "same body");

        migrate_desktop();

        assert!(!base.join("flat-sys").exists(), "扁平目录必须被搬走");
        assert!(
            !base.join(ORG_BUCKET).join("flat-sys").exists(),
            "系统副本不该进 org"
        );
        let archived = archive_entries(&base);
        assert_eq!(archived.len(), 1, "{archived:?}");
        assert!(
            archived[0].starts_with("flat-sys.migrated-"),
            "{archived:?}"
        );
        assert!(base
            .join(ARCHIVE_DIR)
            .join(&archived[0])
            .join("SKILL.md")
            .is_file());
    }

    /// 两处都没有的个人技能 → `org`。
    #[test]
    fn personal_skill_moves_to_org_bucket() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        write_skill(&base.join("my-skill"), "my-skill", "mine");

        migrate_desktop();

        assert!(!base.join("my-skill").exists());
        let moved = base.join(ORG_BUCKET).join("my-skill").join("SKILL.md");
        assert!(moved.is_file(), "个人技能必须落进 org 桶");
        assert!(archive_entries(&base).is_empty(), "不该归档");

        // 升级后照常可用：发现链扫三桶，搬进 org 的技能必须被扫到。
        let io = crate::env::process_io();
        let discovered = crate::skills::external::load_external_skills(io.as_ref()).expect("scan");
        assert!(
            discovered.iter().any(|skill| skill.id == "my-skill"),
            "{discovered:?}"
        );
    }

    /// 改过的系统技能（同 id、哈希不同）→ `org`，不当冗余副本。
    #[test]
    fn modified_system_skill_moves_to_org_bucket() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        write_skill(&base.join("tweaked"), "tweaked", "user edited body");
        let system = system_skills_dir().expect("system skills dir");
        write_skill(&system.join("tweaked"), "tweaked", "shipped body");

        migrate_desktop();

        assert!(base
            .join(ORG_BUCKET)
            .join("tweaked")
            .join("SKILL.md")
            .is_file());
        assert!(archive_entries(&base).is_empty(), "改过的不该归档");
    }

    /// 冲突：`org/<id>` 已存在 → 源目录进 `.archive`，`org/<id>` 内容不变。
    #[test]
    fn existing_org_entry_is_not_overwritten() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        write_skill(&base.join("dup"), "dup", "flat copy");
        let org_copy = base.join(ORG_BUCKET).join("dup");
        write_skill(&org_copy, "dup", "org copy");

        migrate_desktop();

        let kept = fs::read_to_string(org_copy.join("SKILL.md")).expect("read org copy");
        assert!(kept.contains("org copy"), "org 已有内容不能被覆盖: {kept}");
        assert!(!base.join("dup").exists());
        let archived = archive_entries(&base);
        assert_eq!(archived.len(), 1, "{archived:?}");
        assert!(archived[0].starts_with("dup.migrated-"), "{archived:?}");
    }

    /// 没有 `SKILL.md` 的目录原地不动（用户可能放了别的东西）。
    #[test]
    fn dir_without_skill_md_stays_put() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        let other = base.join("not-a-skill");
        fs::create_dir_all(&other).expect("mkdir");
        fs::write(other.join("notes.txt"), b"keep me").expect("write");

        migrate_desktop();

        assert!(other.join("notes.txt").is_file(), "非技能目录不得搬走");
        assert!(!base.join(ORG_BUCKET).join("not-a-skill").exists());
        assert!(archive_entries(&base).is_empty());
    }

    /// 幂等：连跑两次，第二次 no-op（归档只有一条，桶里内容不变）。
    #[test]
    fn second_run_is_a_noop() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        write_skill(&base.join("mine"), "mine", "body");
        write_skill(&base.join("sysdup"), "sysdup", "same");
        let system = system_skills_dir().expect("system skills dir");
        write_skill(&system.join("sysdup"), "sysdup", "same");

        migrate_desktop();
        let archived_first = archive_entries(&base);
        migrate_desktop();

        assert_eq!(
            archive_entries(&base),
            archived_first,
            "第二次不得新增归档"
        );
        assert!(base.join(ORG_BUCKET).join("mine").join("SKILL.md").is_file());
        assert!(!base.join("mine").exists());
        assert!(!base.join("sysdup").exists());
    }

    /// `.usage.json` 跟着新的 `skills_dir` 走：桶根 → `user/.usage.json`。
    #[test]
    fn usage_json_moves_into_user_bucket() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        fs::create_dir_all(&base).expect("mkdir base");
        let usage = "{\"skills\":{\"pinned-skill\":{\"pinned\":true}}}";
        fs::write(base.join(USAGE_JSON), usage).expect("write usage");

        migrate_desktop();

        assert!(!base.join(USAGE_JSON).exists(), "桶根不应再有 usage");
        let moved = fs::read_to_string(base.join(USER_BUCKET).join(USAGE_JSON))
            .expect("read migrated usage");
        assert!(moved.contains("pinned-skill"), "{moved}");
    }

    /// 软链到目录的扁平技能也要搬：`metadata` 不跟软链，只按 `is_dir` 判会漏掉。
    #[cfg(unix)]
    #[test]
    fn symlinked_flat_skill_is_migrated() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        let real = tmp.path().join("elsewhere").join("linked-skill");
        write_skill(&real, "linked-skill", "linked body");
        fs::create_dir_all(&base).expect("mkdir base");
        std::os::unix::fs::symlink(&real, base.join("linked-skill")).expect("symlink");

        migrate_desktop();

        assert!(
            base.join(ORG_BUCKET)
                .join("linked-skill")
                .join("SKILL.md")
                .is_file(),
            "软链技能必须落进 org 桶"
        );
        assert!(!base.join("linked-skill").exists(), "桶根不应再有软链");
    }

    /// 服务端入口不跑迁移：扁平目录原地不动（它有自己的 `ensure_user_layout`）。
    #[test]
    fn server_entry_skips_migration() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("pointer-home");
        let _home = crate::storage::TestPointerHome::set(home.clone());
        let Some(base) = skills_base(&home) else {
            return;
        };

        write_skill(&base.join("server-skill"), "server-skill", "body");
        let io = crate::env::process_io();
        migrate_flat_skills_into_buckets_in(io.as_ref(), ProcessEntry::Server).expect("migrate");

        assert!(
            base.join("server-skill").join("SKILL.md").is_file(),
            "服务端入口不得搬动扁平技能"
        );
    }
}
