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

/// 技能目录搬进三桶后，纠正悬空的工作区引用。
///
/// `projects.workspace_root` / `conversations.workspace_root` 存的是技能目录的
/// 绝对路径。迁移只搬目录、不搬引用，项目就会撞上 `workspaceRoot does not exist`。
/// 这里按「目标桶里确实有同名技能」把引用改过去；桶里没有的（技能被删、只在别的
/// 环境）保持原样——不做猜测，也不碰 sandbox / worktree 这类非技能工作区。
///
/// 幂等：源路径还在就跳过，第二次启动是 no-op。
pub fn repair_workspace_references_after_migration() -> Result<()> {
    let base = pointer_skills_dir()?;
    let store = match crate::conversation_store::global_store() {
        Ok(store) => store,
        // 会话库还没就绪不算错误：下次启动再修。
        Err(err) => {
            log::debug!("skills migrate: skip workspace remap ({err:#})");
            return Ok(());
        }
    };
    let fixed = repair_workspace_references_in(crate::env::process_io().as_ref(), store.as_ref(), &base)?;
    if fixed > 0 {
        log::info!("skills migrate: remapped {fixed} workspace reference(s)");
    }
    Ok(())
}

/// [`repair_workspace_references_after_migration`] 的可注入版本：单测直接给库与根。
fn repair_workspace_references_in(
    io: &dyn crate::env::Environment,
    store: &crate::conversation_store::ConversationStore,
    base: &Path,
) -> Result<usize> {
    let org = base.join(ORG_BUCKET);
    let mut prefixes = vec![base.to_string_lossy().into_owned()];
    // 历史行有 `~/...` 契约形态；绝对前缀匹配不到，单独算一次。
    if let Some(rel) = base.strip_prefix(user_home().as_path()).ok() {
        prefixes.push(format!("~/{}", rel.to_string_lossy()));
    }
    let mut fixed = 0;
    for prefix in prefixes {
        for root in store.workspace_roots_under(&prefix)? {
            let trimmed = root.trim();
            if trimmed.is_empty() {
                continue;
            }
            let source = expand_tilde(trimmed);
            // 源路径还在：没搬过，或者用户自己又建了一个，都不动。
            if io.exists(&source) {
                continue;
            }
            let Ok(rel) = source.strip_prefix(base) else {
                continue;
            };
            // 已经在桶里的（`user/`、`org/`、`system/`、`.archive/`）不重映射。
            let first = rel
                .components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .unwrap_or_default();
            if first.starts_with('.') || matches!(first.as_str(), USER_BUCKET | ORG_BUCKET | SYSTEM_BUCKET)
            {
                continue;
            }
            let target = org.join(rel);
            if !io.exists(&target) {
                // 桶里也没有：技能确实不在了，留着原样让用户自己决定。
                continue;
            }
            let to = rebase_prefix(trimmed, &source, &target);
            fixed += store.rewrite_workspace_root(trimmed, &to)?;
            log::info!("skills migrate: workspace {trimmed} → {to}");
        }
    }
    Ok(fixed)
}

/// 用户主目录（`~` 的落点）。取不到时退化成空路径（调用方按「不可用」处理）。
fn user_home() -> PathBuf {
    crate::storage::pointer_home_dir_no_create()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default()
}

/// `~/x` → 绝对路径；其余原样返回。
fn expand_tilde(raw: &str) -> PathBuf {
    let Some(rest) = raw.strip_prefix("~/") else {
        return PathBuf::from(raw);
    };
    let home = user_home();
    if home.as_os_str().is_empty() {
        return PathBuf::from(raw);
    }
    home.join(rest)
}

/// 按 `source` → `target` 的对应关系改写 `raw` 的前缀，保留原来的 `~/` 形态。
fn rebase_prefix(raw: &str, source: &Path, target: &Path) -> String {
    let suffix = expand_tilde(raw)
        .strip_prefix(source)
        .unwrap_or(Path::new(""))
        .to_path_buf();
    let rebased = target.join(suffix);
    if raw.starts_with("~/") {
        let home = user_home();
        if let Ok(rel) = rebased.strip_prefix(&home) {
            return format!("~/{}", rel.to_string_lossy());
        }
    }
    rebased.to_string_lossy().into_owned()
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

    /// 技能搬进 `org/` 后，指向老扁平路径的项目/会话工作区必须跟着改。
    #[test]
    fn dangling_skill_workspace_is_remapped_to_bucket() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("skills");
        let org_skill = base.join(ORG_BUCKET).join("cwpt-demo");
        write_skill(&org_skill, "cwpt-demo", "body");
        // 迁移前的扁平路径：目录已经不在。
        let stale = base.join("cwpt-demo");
        assert!(!stale.exists());

        let store = crate::conversation_store::ConversationStore::open_in_dir(dir.path())
            .expect("open store");
        store
            .create_project("cwpt-demo", &stale.to_string_lossy(), "u-remap")
            .expect("create project");
        store
            .save_meta_all(&[crate::models::ConversationMeta {
                id: "conv-remap".into(),
                title: "t".into(),
                created_at: 1,
                updated_at: 1,
                is_pinned: false,
                skill_ids: Vec::new(),
                tool_rounds_used: 0,
                computer_monitor_id: None,
                project_id: None,
                workspace_root: stale.to_string_lossy().into_owned(),
                workspace_user_set: true,
                workspace_inherit_disabled: false,
                lead_agent_id: "general".into(),
                performance_mode: None,
                message_count: 0,
                preview: String::new(),
                session_user_id: "u-remap".into(),
            }])
            .expect("save meta");

        let fixed = repair_workspace_references_in(crate::env::process_io().as_ref(), &store, &base).expect("repair");
        assert_eq!(fixed, 2, "项目和会话各改一行");
        assert!(
            store
                .workspace_roots_under(&stale.to_string_lossy())
                .expect("query stale")
                .is_empty(),
            "老路径不该再有引用"
        );
        let moved = store
            .workspace_roots_under(&org_skill.to_string_lossy())
            .expect("query org");
        assert_eq!(moved.len(), 1, "{moved:?}");
    }

    /// 老路径还在（没搬过 / 用户自己又建了）就不能动。
    #[test]
    fn live_workspace_is_not_remapped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("skills");
        let live = base.join("still-here");
        write_skill(&live, "still-here", "body");
        // 桶里也有一份：光看「org 下有」不足以判定该改。
        write_skill(&base.join(ORG_BUCKET).join("still-here"), "still-here", "body");

        let store = crate::conversation_store::ConversationStore::open_in_dir(dir.path())
            .expect("open store");
        store
            .create_project("still-here", &live.to_string_lossy(), "u-keep")
            .expect("create project");

        let fixed = repair_workspace_references_in(crate::env::process_io().as_ref(), &store, &base).expect("repair");
        assert_eq!(fixed, 0, "源目录还在就不该动");
    }

    /// 桶里没有同名技能：技能确实不在了，保持原样，不做猜测。
    #[test]
    fn missing_bucket_target_is_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("skills");
        fs::create_dir_all(&base).expect("mkdir base");
        let stale = base.join("gone-forever");

        let store = crate::conversation_store::ConversationStore::open_in_dir(dir.path())
            .expect("open store");
        store
            .create_project("gone-forever", &stale.to_string_lossy(), "u-gone")
            .expect("create project");

        let fixed = repair_workspace_references_in(crate::env::process_io().as_ref(), &store, &base).expect("repair");
        assert_eq!(fixed, 0, "桶里没有同名技能就不猜");
        assert_eq!(
            store
                .workspace_roots_under(&stale.to_string_lossy())
                .expect("query")
                .len(),
            1,
            "原引用必须保留"
        );
    }

    /// 沙箱工作区不在技能根下，任何情况下都不碰。
    #[test]
    fn sandbox_workspace_is_never_touched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("skills");
        fs::create_dir_all(&base).expect("mkdir base");
        let sandbox = dir.path().join("session-sandboxes").join("abc");

        let store = crate::conversation_store::ConversationStore::open_in_dir(dir.path())
            .expect("open store");
        store
            .create_project("sb", &sandbox.to_string_lossy(), "u-sb")
            .expect("create project");

        let fixed = repair_workspace_references_in(crate::env::process_io().as_ref(), &store, &base).expect("repair");
        assert_eq!(fixed, 0, "沙箱工作区不在技能根下，不该被碰");
    }
}
