// 宿主访问门禁（docs/zh-CN/design/session-environment-context.md 阶段 1）：
// 技能层子树禁止裸碰宿主 fs / Path 判定 / dirs / tempfile，一律走 host:: 具名资源
// 或持有 Environment。合法例外必须在使用点 #[allow] 并写清用的是哪个资源。
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub mod builtin;
pub mod curator;
pub mod external;
pub mod external_probe;
pub mod inject;
pub mod migrate;
pub mod org_sync;
pub mod provenance;
pub mod runtime_dirs;
pub mod shared_link;
pub mod slash;
pub mod store;

pub use store::SkillRegistryStore;

/// Bundled skills shipped under repository `skills/`. Keep in sync with the `skills/` tree.
pub const BUNDLED_SKILL_IDS: &[&str] = &[
    "find-skills",
    "dev-env-setup",
    "skill-manager",
    "pointer-manager",
    "agent-browser",
];

use crate::models::{SkillDef, SkillImportResult};
use anyhow::{anyhow, Result};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

#[derive(Default)]
pub struct SkillRegistry {
    inner: RwLock<HashMap<String, SkillDef>>,
}

/// 技能原始正文（`<skill>` 块注入用，不带 `【Skill：…】` 装饰）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSkillInstructions {
    pub name: String,
    /// `SKILL.md` 的路径（按环境映射后的展示形态）；没有源目录时为 `None`。
    pub path: Option<String>,
    pub body: String,
}

impl SkillRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, def: SkillDef) {
        self.inner.write().insert(def.id.clone(), def);
    }

    /// 复制一份注册表快照。
    ///
    /// 会话级召唤（专家插件技能）加载到副本里，不动用户的基表；副本与基表互不影响。
    pub fn fork(&self) -> SkillRegistry {
        let g = self.inner.read();
        SkillRegistry {
            inner: RwLock::new(g.clone()),
        }
    }

    /// Rescan skill directories and refresh external skill metadata in the registry.
    /// Plugin-provided skills (`plugin_id` set) are preserved across rescans.
    ///
    /// Without a bound user environment, discovery roots are empty — skip the
    /// wipe so a boot-time or background reload does not erase skills loaded by
    /// a prior settings/session bind (settings UI would otherwise stay empty).
    pub fn reload_meta(
        &self,
        env: Option<&dyn crate::env::Environment>,
    ) -> anyhow::Result<usize> {
        if env.is_none() {
            let kept = self
                .inner
                .read()
                .values()
                .filter(|s| !s.builtin && s.plugin_id.is_none())
                .count();
            log::info!(
                "skill_registry: reload_meta skipped (no bound user env); keeping {kept} external skill(s)"
            );
            return Ok(kept);
        }
        let enabled = org_sync::enabled_skill_ids_current();
        self.reload_meta_with_enabled(env.expect("checked above"), &enabled)
    }

    /// 以目录缓存 + 已启用集合重建注册表。
    ///
    /// 平台技能（目录缓存里的条目）进注册表需要满足其一：员工显式启用，或是
    /// `activation = default_on`。员工关掉某个 `default_on` 技能只影响注入
    /// （`resolve_skill_ids` 读到该 agent 的 `off`），注册表仍保留它 —— 这样设置页
    /// 才能把它重新勾回来。员工自己导入的技能（不在目录里）与随包系统技能照旧。
    ///
    /// `default_enabled` 由 `external::manifest_to_skill` 按
    /// `org_sync::is_default_on` 填好；`resolve_skill_ids` 靠它决定是否把企业技能
    /// 并进 agent 的启用列表。
    fn reload_meta_with_enabled(
        &self,
        env: &dyn crate::env::Environment,
        enabled: &std::collections::HashSet<String>,
    ) -> anyhow::Result<usize> {
        let external = external::load_external_skills(env)?;
        let platform = org_sync::platform_skill_ids();
        // 目录条目的显示名/ slug 可能与包内 `SKILL.md` 的 name 不同；旧设置里
        // 还可能存的是显示名。按包所在目录的 slug 把别名也映射出来，避免已经
        // 下载好的平台技能因为 id 对不上被注册表过滤掉。
        let catalog_names: HashMap<String, String> = org_sync::read_catalog_cache(
            org_sync::PackageKind::Skill,
        )
        .into_iter()
        .filter_map(|item| {
            let slug = item.slug.trim().to_string();
            let name = item.name.trim().to_string();
            (!slug.is_empty() && !name.is_empty()).then_some((slug, name))
        })
        .collect();
        let mut external: Vec<_> = external
            .into_iter()
            .filter(|skill| {
                let slug = skill
                    .source
                    .as_deref()
                    .and_then(|source| Path::new(source).file_name())
                    .and_then(|name| name.to_str());
                let is_platform = platform.contains(&skill.id)
                    || slug.is_some_and(|slug| platform.contains(slug));
                if !is_platform || skill.default_enabled {
                    return true;
                }
                if enabled.contains(&skill.id) {
                    return true;
                }
                let Some(slug) = slug else {
                    return false;
                };
                enabled.contains(slug)
                    || catalog_names
                        .get(slug)
                        .is_some_and(|name| enabled.contains(name))
            })
            .collect();
        // 包内没有 display_name 时，用平台目录的中文名补齐展示名（slug 保持稳定键）。
        for skill in &mut external {
            if !skill.display_name.trim().is_empty() {
                continue;
            }
            let slug = skill
                .source
                .as_deref()
                .and_then(|source| Path::new(source).file_name())
                .and_then(|name| name.to_str());
            if let Some(name) = slug.and_then(|slug| catalog_names.get(slug)) {
                skill.display_name = name.clone();
            }
        }
        let count = external.len();
        let mut g = self.inner.write();
        g.retain(|_, s| s.builtin || s.plugin_id.is_some());
        for skill in external {
            g.insert(skill.id.clone(), skill);
        }
        log::info!("skill_registry: reload_meta loaded {count} external skill(s)");
        Ok(count)
    }

    /// 按会话归属的用户重载：**环境必须属于该用户**，否则报错。
    ///
    /// [`Self::reload_meta`] 在「没有绑定环境」时静默保留旧列表（启动 / 设置页
    /// 重扫需要这个语义）。回合里不能用那个语义：并发回合丢身份时它会保留上一个
    /// 用户的技能列表，等于把别人的技能当成自己的。这里把归属核对做成前置条件，
    /// 拿不到匹配的环境就显式失败，由调用方决定是否继续本回合。
    pub fn reload_meta_for(
        &self,
        session_user_id: &str,
        env: &dyn crate::env::Environment,
    ) -> anyhow::Result<usize> {
        if !crate::env::session_env::env_matches_session_user(env, session_user_id) {
            anyhow::bail!(
                "skill_registry: reload_meta_for 的执行环境与用户 {session_user_id} 不一致"
            );
        }
        let enabled = org_sync::enabled_skill_ids_for_user(session_user_id);
        self.reload_meta_with_enabled(env, &enabled)
    }

    /// Remove every skill provided by a plugin (plugin disable/uninstall lifecycle).
    /// Returns the number of removed skills.
    pub fn unregister_by_plugin(&self, plugin_id: &str) -> usize {
        let mut g = self.inner.write();
        let ids: Vec<String> = g
            .values()
            .filter(|s| s.plugin_id.as_deref() == Some(plugin_id))
            .map(|s| s.id.clone())
            .collect();
        let n = ids.len();
        for id in ids {
            g.remove(&id);
        }
        n
    }

    pub fn reload_external(
        &self,
        env: Option<&dyn crate::env::Environment>,
    ) -> anyhow::Result<()> {
        self.reload_meta(env).map(|_| ())
    }

    pub fn import_zip(
        &self,
        env: &dyn crate::env::Environment,
        bytes: &[u8],
    ) -> anyhow::Result<SkillImportResult> {
        let result = external::import_skill_zip(env, bytes)?;
        self.reload_meta(Some(env))?;
        Ok(result)
    }

    pub fn import_path(
        &self,
        env: &dyn crate::env::Environment,
        source: &Path,
    ) -> anyhow::Result<SkillImportResult> {
        let result = external::import_skill_path(env, source)?;
        self.reload_meta(Some(env))?;
        Ok(result)
    }

    pub fn resolve_import_source(
        ctx: &crate::session_ctx::SessionCtx,
        path: &str,
    ) -> anyhow::Result<PathBuf> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("path 不能为空"));
        }
        let p = Path::new(trimmed);
        if p.is_absolute() {
            return Ok(p.to_path_buf());
        }
        let root = crate::tools::file::resolve_tool_workspace_root(ctx)?;
        Ok(root.join(p))
    }

    pub fn list(&self) -> Vec<SkillDef> {
        let g = self.inner.read();
        let mut v: Vec<SkillDef> = g.values().cloned().collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    pub fn get(&self, id: &str) -> Option<SkillDef> {
        let g = self.inner.read();
        if let Some(skill) = g.get(id) {
            return Some(skill.clone());
        }
        let names = catalog_display_names();
        let resolved = resolve_skill_id_in_map(&g, id, &names)?;
        g.get(&resolved).cloned()
    }

    /// 把设置 / 召唤里存的技能 id 归一到注册表里的 canonical id。
    ///
    /// 平台技能目录按 slug 对齐，而旧设置可能存过显示名（如「贝壳找房」），
    /// 包内 `SKILL.md` 的 name 也可能与 slug 不同；这里统一映射到
    /// [`SkillDef::id`]。注册表里找不到的 id 原样保留，交给上层报 missing。
    pub fn canonicalize_ids(&self, ids: Vec<String>) -> Vec<String> {
        let g = self.inner.read();
        let names = catalog_display_names();
        let mut out: Vec<String> = ids
            .into_iter()
            .map(|id| resolve_skill_id_in_map(&g, &id, &names).unwrap_or(id))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// 单个 id 的 canonical 形式；注册表里没有则返回 `None`。
    pub fn resolve_id(&self, id: &str) -> Option<String> {
        let g = self.inner.read();
        let names = catalog_display_names();
        resolve_skill_id_in_map(&g, id, &names)
    }

    pub fn progressive_context(
        &self,
        env: &dyn crate::env::Environment,
        ids: &[String],
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        let g = self.inner.read();
        let names = catalog_display_names();
        let mut missing = Vec::new();
        let mut selected = Vec::new();
        for id in ids {
            match resolve_skill_id_in_map(&g, id, &names).and_then(|cid| g.get(&cid)) {
                Some(skill) => selected.push(skill),
                None => {
                    log::warn!(
                        "skill_resolve: missing id={id}（注册表里没有：检查启用列表、企业默认启用或包是否下载）"
                    );
                    missing.push(id.clone());
                }
            }
        }
        let mut prompts = Vec::new();
        if !ids.is_empty() {
            prompts.push(build_available_skills_prompt(env, &g, ids, &names));
        }

        let mut tools = vec!["skill_import".to_string(), "skill_read".to_string()];
        for s in selected {
            for t in &s.tool_names {
                if !tools.contains(t) {
                    tools.push(t.clone());
                }
            }
        }
        (prompts, tools, missing)
    }

    /// 注册表里企业标了 `activation = default_on` 的技能 id。
    ///
    /// `resolve_skill_ids` 用它把企业默认启用的技能并进各 agent 的启用列表。
    pub fn default_enabled_ids(&self) -> Vec<String> {
        self.inner
            .read()
            .values()
            .filter(|skill| skill.default_enabled)
            .map(|skill| skill.id.clone())
            .collect()
    }

    /// Read skill content.
    ///
    /// `path` is required: `SKILL.md` (or equivalent manifest name) for instructions;
    /// otherwise a skill-relative bundled resource path.
    pub fn read(
        &self,
        env: &dyn crate::env::Environment,
        id: &str,
        path: &str,
    ) -> Result<String> {
        let path = path.trim();
        if path.is_empty() {
            return Err(anyhow!(
                "缺少 path（读说明传 SKILL.md；读资源传 skill 相对路径）"
            ));
        }
        if external::is_skill_manifest_path(path) {
            let mut out = self.load_instructions(env, id)?;
            if let Some(hint) = self.missing_env_hint(id) {
                out.push_str(&hint);
            }
            Ok(out)
        } else {
            self.read_resource(env, id, path)
        }
    }

    /// 读取技能原始正文（Codex 同款 `<skill>` 块注入用）。
    ///
    /// 与 [`Self::read`] 不同：不包 `【Skill：…】` 装饰、不附凭证提示；
    /// 优先从源目录重新读 SKILL.md 并做 base dir 替换，没有源目录时回退
    /// 注册表缓存的 `system_prompt`。读取失败返回 `Err`，由调用方决定跳过。
    pub fn read_raw_instructions(
        &self,
        env: &dyn crate::env::Environment,
        id: &str,
    ) -> Result<RawSkillInstructions> {
        let skill = self
            .get(id)
            .ok_or_else(|| anyhow!("未找到 Skill: {id}"))?;
        let dir = skill
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let path = skill_manifest_path(env, &skill).map(|manifest| {
            let compact = compact_skill_location(env, &manifest);
            map_skill_location(env, &manifest, compact)
        });
        let (name, body) = match dir {
            Some(dir) => {
                let (disk_name, raw_body) =
                    external::read_skill_instructions_from_dir(env, Path::new(dir))
                        .map_err(|e| anyhow!("读取 Skill 失败 ({id}): {e:#}"))?;
                (
                    disk_name,
                    substitute_base_dir_in_skill_body(&raw_body, Path::new(dir)),
                )
            }
            None => (skill.name.clone(), skill.system_prompt.clone()),
        };
        Ok(RawSkillInstructions { name, path, body })
    }

    fn load_instructions(&self, env: &dyn crate::env::Environment, id: &str) -> Result<String> {
        let (fallback_name, skill_dir, track_usage, cached_body) = {
            let g = self.inner.read();
            let skill = g.get(id).ok_or_else(|| anyhow!("未找到 Skill: {id}"))?;
            let track = !skill.builtin
                && skill.source.as_deref().is_some_and(|s| {
                    s.contains(".pointer/skills") || s.contains(".pointer\\skills")
                });
            (
                skill.name.clone(),
                skill.source.clone(),
                track,
                skill.system_prompt.clone(),
            )
        };
        if track_usage {
            curator::record_skill_usage(Some(env), id);
        }

        // Hermes-aligned: re-read SKILL.md from disk each call so edits apply immediately.
        // Registry only keeps catalog metadata; `system_prompt` is intentionally empty.
        let (name, body) = match skill_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(dir) => external::read_skill_instructions_from_dir(env, Path::new(dir))
                .map_err(|e| anyhow!("读取 Skill 失败 ({id}): {e:#}"))?,
            None => (fallback_name, cached_body),
        };

        let body = skill_dir
            .as_deref()
            .map(|dir| substitute_base_dir_in_skill_body(&body, Path::new(dir)))
            .unwrap_or(body);
        let dir_line = skill_dir
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| format!("技能目录：{d}\n"))
            .unwrap_or_default();
        Ok(format!("【Skill：{}】\n{}{}", name, dir_line, body))
    }

    /// P0-10：`requires.env` / `primaryEnv` 中缺失的环境变量提示（不阻断读取）。
    fn missing_env_hint(&self, id: &str) -> Option<String> {
        let skill = self.get(id)?;
        let mut required: Vec<String> = skill.requires_env.clone();
        if let Some(primary) = &skill.primary_env {
            if !required.iter().any(|n| n == primary) {
                required.push(primary.clone());
            }
        }
        if required.is_empty() {
            return None;
        }
        let uid = crate::session_user_env::current_identity();
        let missing: Vec<String> = required
            .into_iter()
            .filter(|name| !skill_env_available(uid.as_deref(), &skill.id, name))
            .collect();
        if missing.is_empty() {
            return None;
        }
        Some(format!(
            "\n\n[凭证提示] 该技能声明需要环境变量 {}，当前未检测到（请配置后重试；读取内容不受影响）。",
            missing.join("、")
        ))
    }

    fn read_resource(
        &self,
        env: &dyn crate::env::Environment,
        id: &str,
        path: &str,
    ) -> Result<String> {
        let g = self.inner.read();
        let skill = g.get(id).ok_or_else(|| anyhow!("未找到 Skill: {id}"))?;
        let Some(root) = skill.source.as_deref() else {
            return Err(anyhow!("内置 Skill 没有关联资源目录"));
        };
        let root = Path::new(root);
        let full_path = safe_resource_join(root, Path::new(path))?;
        ensure_within_skill_dir(env, &full_path, root)?;
        // 一律走调用方给的 `env`：容器档位下 `skill.source` 是 guest 路径，
        // 宿主 `Path::is_file` / `fs::read_to_string` 看不到那棵树。
        if !env.metadata(&full_path).map(|m| m.is_file).unwrap_or(false) {
            return Err(anyhow!("Skill 资源不存在: {path}"));
        }
        env.read_to_string(&full_path).map_err(|e| {
            let binary = e.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::InvalidData)
            });
            if binary {
                anyhow!("Skill 资源不是文本文件: {path}")
            } else {
                e
            }
        })
    }
}

fn ensure_within_skill_dir(
    env: &dyn crate::env::Environment,
    path: &Path,
    root: &Path,
) -> Result<()> {
    let root_canon = env.canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let path_canon = env
        .canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf());
    if !path_canon.starts_with(&root_canon) {
        return Err(anyhow!("非法资源路径: {}", path.display()));
    }
    Ok(())
}

fn safe_resource_join(root: &Path, rel: &Path) -> Result<std::path::PathBuf> {
    let mut out = root.to_path_buf();
    for c in rel.components() {
        match c {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(anyhow!("非法资源路径: {}", rel.display())),
        }
    }
    Ok(out)
}

/// Absolute path to a skill's `SKILL.md` manifest (when `source` is the skill root dir).
pub fn skill_manifest_path(
    env: &dyn crate::env::Environment,
    skill: &SkillDef,
) -> Option<PathBuf> {
    let source = skill.source.as_deref()?.trim();
    if source.is_empty() {
        return None;
    }
    external::manifest_path_in_dir(env, Path::new(source))
        .or_else(|| Some(Path::new(source).join("SKILL.md")))
}

// 宿主访问例外：`~/` 前缀展开成宿主主目录（`host::user_home`）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
fn resolve_compact_home_prefixes(env: &dyn crate::env::Environment) -> Vec<PathBuf> {
    let mut homes = vec![env.home_root().to_path_buf()];
    if let Ok(app) = crate::host::app_data() {
        homes.push(app);
    }
    homes.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    homes
}

/// 技能索引里的 `<location>`：非 Host 档位要换成沙箱挂载点（`/skills/<name>/…`），
/// 否则 agent 会拿着宿主路径去 `terminal` 里读，沙箱内根本不存在。
fn map_skill_location(
    env: &dyn crate::env::Environment,
    manifest: &Path,
    compact: String,
) -> String {
    // 与 `tools::file::path::env_is_dir` 同一套约定：本线程绑定了会话环境就按它映射，
    // 没绑定（宿主侧拼 prompt / 单元测试）就保持宿主 compact 路径。
    // 不能用 `effective_env()`：沙箱部署下未绑定会拿到 `DeniedEnv`，映射表是空的，
    // 技能路径会被换成错的（或原样漏出宿主路径）。
    if env.kind() == crate::env::EnvKind::Local {
        return compact;
    }
    match env.path_map().to_agent(manifest) {
        Ok(guest) => guest.display().to_string(),
        // 未挂载的技能根（例如工作区外临时目录）保持原样，不做猜测。
        Err(_) => compact,
    }
}

/// Compact absolute paths for prompt injection (`~/…`), OpenClaw-aligned.
fn compact_skill_location(env: &dyn crate::env::Environment, path: &Path) -> String {
    compact_skill_location_with_prefixes(path, &resolve_compact_home_prefixes(env))
}

fn compact_skill_location_with_prefixes(path: &Path, homes: &[PathBuf]) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    for home in homes {
        let home_str = home.to_string_lossy().replace('\\', "/");
        let prefix = if home_str.ends_with('/') {
            home_str
        } else {
            format!("{home_str}/")
        };
        if normalized.starts_with(&prefix) {
            return format!("~/{}", normalized[prefix.len()..].trim_start_matches('/'));
        }
    }
    normalized
}

fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn catalog_display_names() -> HashMap<String, String> {
    org_sync::read_catalog_cache(org_sync::PackageKind::Skill)
        .into_iter()
        .filter_map(|item| {
            let slug = item.slug.trim().to_string();
            let name = item.name.trim().to_string();
            (!slug.is_empty() && !name.is_empty()).then_some((slug, name))
        })
        .collect()
}

/// 在注册表快照里按「直接 id → 包目录 slug → 目录显示名」找 canonical id。
fn resolve_skill_id_in_map(
    registry: &HashMap<String, SkillDef>,
    id: &str,
    catalog_names: &HashMap<String, String>,
) -> Option<String> {
    if registry.contains_key(id) {
        return Some(id.to_string());
    }
    for (canonical, skill) in registry {
        let Some(slug) = skill
            .source
            .as_deref()
            .and_then(|source| Path::new(source).file_name())
            .and_then(|name| name.to_str())
        else {
            continue;
        };
        if slug == id || catalog_names.get(slug).is_some_and(|name| name == id) {
            return Some(canonical.clone());
        }
    }
    None
}

fn build_available_skills_prompt(
    env: &dyn crate::env::Environment,
    registry: &HashMap<String, SkillDef>,
    ids: &[String],
    catalog_names: &HashMap<String, String>,
) -> String {
    let mut lines = vec![
        "Available skills (layer 1: frontmatter index).".to_string(),
        "Before replying: scan <available_skills> entries.".to_string(),
        "If a skill matches, call **`skill_read`** with **`skill_id`** equal to `<name>` and **`path`** `SKILL.md` (do not guess).".to_string(),
        "When a skill references a relative path or `{baseDir}`, resolve it against the skill directory (parent of `<location>`) and use absolute paths in **`terminal`**.".to_string(),
        "For bundled resources (`references/`, `assets/`, `scripts/`), call **`skill_read`** again with the same **`skill_id`** and that relative **`path`**.".to_string(),
        String::new(),
        "The following skills provide specialized instructions for specific tasks.".to_string(),
        "Use **`skill_read`** (`skill_id` + required **`path`**) to load instructions or resources when a task matches `<description>`.".to_string(),
        String::new(),
        "<available_skills>".to_string(),
    ];

    let mut installed: Vec<_> = ids
        .iter()
        .filter_map(|id| {
            resolve_skill_id_in_map(registry, id, catalog_names)
                .and_then(|canonical| registry.get(&canonical))
                .map(|skill| (id.as_str(), skill))
        })
        // P0-10：`disable-model-invocation` 与 `user-invocable=false` 的技能
        // 不进模型可见的 available_skills 提示；注册表条目保留，仍可显式 skill_read。
        .filter(|(_, s)| !s.disable_model_invocation && s.user_invocable)
        .collect();
    installed.sort_by(|a, b| a.1.name.cmp(&b.1.name));

    for (_id, skill) in installed {
        lines.push("  <skill>".to_string());
        lines.push(format!("    <name>{}</name>", escape_xml_attr(&skill.name)));
        lines.push(format!(
            "    <description>{}</description>",
            escape_xml_attr(&skill.description)
        ));
        if let Some(manifest) = skill_manifest_path(env, skill) {
            let location = map_skill_location(env, &manifest, compact_skill_location(env, &manifest));
            lines.push(format!(
                "    <location>{}</location>",
                escape_xml_attr(&location)
            ));
        } else {
            log::warn!(
                "skill_registry: skill {} missing source; omitting <location> from inject",
                skill.id
            );
        }
        lines.push("  </skill>".to_string());
    }

    for id in ids {
        if resolve_skill_id_in_map(registry, id, catalog_names).is_none() {
            lines.push("  <skill>".to_string());
            lines.push(format!("    <name>{}</name>", escape_xml_attr(id)));
            lines.push(
                "    <description>未安装 — skill_read 会失败；请 skill_import 或重启同步内置技能</description>".to_string(),
            );
            lines.push("  </skill>".to_string());
        }
    }

    lines.push("</available_skills>".to_string());
    lines.join("\n")
}

pub(crate) fn substitute_base_dir_in_skill_body(body: &str, skill_dir: &Path) -> String {
    let base = skill_dir.to_string_lossy();
    body.replace("{baseDir}", base.as_ref())
        .replace("${POINTER_SKILL_DIR}", base.as_ref())
        .replace("$POINTER_SKILL_DIR", base.as_ref())
}

/// 环境变量是否可用：进程环境非空，或当前身份下 secret_store 有值
/// （scope 取技能 id 或 `skill:<id>`）。读不到只当缺失，不报错。
fn skill_env_available(uid: Option<&str>, skill_id: &str, name: &str) -> bool {
    if std::env::var(name)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        return true;
    }
    let Some(uid) = uid.map(str::trim).filter(|u| !u.is_empty()) else {
        return false;
    };
    let scoped = format!("skill:{skill_id}");
    for scope in [skill_id, scoped.as_str()] {
        if crate::secret_store::get_secret(uid, scope, name)
            .ok()
            .flatten()
            .is_some_and(|v| !v.trim().is_empty())
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;
    use std::path::Path;

    #[test]
    fn is_skill_manifest_path_matches_skill_md() {
        assert!(external::is_skill_manifest_path("SKILL.md"));
        assert!(external::is_skill_manifest_path("skill.md"));
        assert!(external::is_skill_manifest_path("./SKILL.md"));
        assert!(!external::is_skill_manifest_path("references/guide.md"));
    }

    #[test]
    fn compact_skill_location_replaces_home_prefix() {
        let home = PathBuf::from("/Users/test");
        let path = PathBuf::from("/Users/test/.pointer/skills/pdf/SKILL.md");
        assert_eq!(
            compact_skill_location_with_prefixes(&path, &[home]),
            "~/.pointer/skills/pdf/SKILL.md"
        );
    }

    #[test]
    fn skill_manifest_path_joins_skill_md() {
        let skill = SkillDef {
            id: "pdf".into(),
            name: "pdf".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some("/tmp/skills/pdf".into()),
            provenance: "system".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        };
        assert_eq!(
            skill_manifest_path(crate::env::process_io().as_ref(), &skill).map(|p| p.to_string_lossy().into_owned()),
            Some("/tmp/skills/pdf/SKILL.md".into())
        );
    }

    #[test]
    fn progressive_context_includes_openclaw_style_location() {
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "demo".into(),
            name: "demo".into(),
            description: "Demo skill".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some("/tmp/demo-skill".into()),
            provenance: "system".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });
        let (prompts, tools, missing) = reg.progressive_context(crate::env::process_io().as_ref(), &["demo".into(), "ghost".into()]);
        assert_eq!(tools.len(), 2);
        assert_eq!(missing, vec!["ghost".to_string()], "注册表缺失的 id 要透出");
        let block = &prompts[0];
        assert!(block.contains("<available_skills>"));
        assert!(block.contains("<name>demo</name>"));
        assert!(block.contains("<location>/tmp/demo-skill/SKILL.md</location>"));
        assert!(block.contains("parent of `<location>`"));
    }

    #[test]
    fn read_raw_instructions_returns_plain_body_with_manifest_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("raw-demo");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: raw-demo\ndescription: d\n---\nUse {baseDir}/refs.\n",
        )
        .expect("write manifest");
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "raw-demo".into(),
            name: "raw-demo".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: "cached".into(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(skill_dir.to_string_lossy().into_owned()),
            provenance: "user".into(),
            mutable: true,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });
        let raw = reg
            .read_raw_instructions(crate::env::process_io().as_ref(), "raw-demo")
            .expect("raw instructions");
        assert_eq!(raw.name, "raw-demo");
        assert_eq!(
            raw.body.trim(),
            format!("Use {}/refs.", skill_dir.to_string_lossy())
        );
        assert!(!raw.body.contains("【Skill："), "不应带装饰：{}", raw.body);
        let path = raw.path.expect("manifest path");
        assert!(path.ends_with("SKILL.md"), "{path}");
    }

    #[test]
    fn read_raw_instructions_falls_back_to_system_prompt_and_errors_when_missing() {
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "cached-only".into(),
            name: "Cached Only".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: "cached body".into(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: true,
            resource_files: vec![],
            source: None,
            provenance: "system".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });
        let raw = reg
            .read_raw_instructions(crate::env::process_io().as_ref(), "cached-only")
            .expect("fallback body");
        assert_eq!(raw.name, "Cached Only");
        assert_eq!(raw.body, "cached body");
        assert!(raw.path.is_none());
        assert!(reg
            .read_raw_instructions(crate::env::process_io().as_ref(), "ghost")
            .is_err());
    }

    #[test]
    fn read_resource_reads_from_disk_without_cached_whitelist() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("demo-skill");
        fs::create_dir_all(skill_dir.join("references")).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: d\n---\nbody\n",
        )
        .expect("write manifest");
        fs::write(
            skill_dir.join("references/new.md"),
            "fresh reference content",
        )
        .expect("write reference");

        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "demo-skill".into(),
            name: "demo-skill".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: "body".into(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(skill_dir.to_string_lossy().into_owned()),
            provenance: "user".into(),
            mutable: true,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });

        let out = reg
            .read(crate::env::process_io().as_ref(), "demo-skill", "references/new.md")
            .expect("read resource");
        assert!(out.contains("fresh reference content"));
    }

    #[test]
    fn read_resource_uses_session_overlay_for_empty_org_mount_point() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());
        let shared = app.path().join("org-skills").join("overlay-skill");
        fs::create_dir_all(shared.join("references")).expect("shared skill");
        fs::write(
            shared.join("SKILL.md"),
            "---\nname: overlay-skill\ndescription: d\n---\nbody\n",
        )
        .expect("manifest");
        fs::write(shared.join("references/guide.md"), "overlay resource body")
            .expect("resource");

        let home = app.path().join("users").join("u1").join("home");
        let data = app.path().join("users").join("u1").join("data");
        let workspace = data.join("workspaces");
        let empty_org = home.join(".pointer").join("skills").join("org");
        fs::create_dir_all(&empty_org).expect("empty mount point");
        fs::create_dir_all(&workspace).expect("workspace");
        // Match LocalEnv PathMap guests (macOS /tmp → /private/tmp).
        let home = fs::canonicalize(&home).expect("canon home");
        let data = fs::canonicalize(&data).expect("canon data");
        let workspace = fs::canonicalize(&workspace).expect("canon workspace");
        let empty_org = home.join(".pointer").join("skills").join("org");

        let session = crate::env::SessionEnv::open_with(
            "u1/settings",
            home.clone(),
            data,
            workspace,
            None,
        )
        .expect("session env");
        let _guard = crate::env::EnvironmentGuard::enter(session);

        let skill_dir = empty_org.join("overlay-skill");
        // Host mount point stays empty — content only via PathMap overlay.
        assert!(
            !skill_dir.join("references/guide.md").is_file(),
            "host mount point must stay empty"
        );

        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "overlay-skill".into(),
            name: "overlay-skill".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(skill_dir.to_string_lossy().into_owned()),
            provenance: "org".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });

        let out = reg
            .read(crate::env::require_session().expect("bound session").environment().as_ref(), "overlay-skill", "references/guide.md")
            .expect("session overlay read");
        assert!(out.contains("overlay resource body"), "{out}");
        crate::storage::clear_test_app_data_dir();
    }

    #[test]
    fn read_resource_rejects_path_outside_skill_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("demo-skill");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo-skill\ndescription: d\n---\nbody\n",
        )
        .expect("write manifest");

        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "demo-skill".into(),
            name: "demo-skill".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: "body".into(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(skill_dir.to_string_lossy().into_owned()),
            provenance: "user".into(),
            mutable: true,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });

        let err = reg
            .read(crate::env::process_io().as_ref(), "demo-skill", "../outside.md")
            .expect_err("traversal");
        assert!(err.to_string().contains("非法"));
    }

    #[test]
    fn load_instructions_reads_skill_md_from_disk_not_cache() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("live-skill");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: live-skill\ndescription: d\n---\nversion one\n",
        )
        .expect("write v1");

        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "live-skill".into(),
            name: "live-skill".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: "stale cached body".into(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(skill_dir.to_string_lossy().into_owned()),
            provenance: "user".into(),
            mutable: true,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });

        let out1 = reg.read(crate::env::process_io().as_ref(), "live-skill", "SKILL.md").expect("read v1");
        assert!(out1.contains("version one"));
        assert!(!out1.contains("stale cached body"));

        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: live-skill\ndescription: d\n---\nversion two\n",
        )
        .expect("write v2");
        let out2 = reg.read(crate::env::process_io().as_ref(), "live-skill", "SKILL.md").expect("read v2");
        assert!(out2.contains("version two"));
        assert!(!out2.contains("version one"));
    }

    #[test]
    fn load_instructions_substitutes_base_dir_placeholder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("vid");
        fs::create_dir_all(skill_dir.join("scripts")).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: vid\ndescription: d\n---\nRun {baseDir}/scripts/frame.sh\n",
        )
        .expect("write manifest");

        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "vid".into(),
            name: "vid".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(skill_dir.to_string_lossy().into_owned()),
            provenance: "system".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });
        let out = reg.read(crate::env::process_io().as_ref(), "vid", "SKILL.md").expect("read");
        let expected = format!("{}/scripts/frame.sh", skill_dir.display());
        assert!(out.contains(&expected), "expected {expected} in {out}");
    }

    #[test]
    fn read_requires_non_empty_path() {
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "vid".into(),
            name: "vid".into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: "body".into(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some("/opt/skills/vid".into()),
            provenance: "system".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        });
        let err = reg.read(crate::env::process_io().as_ref(), "vid", "  ").expect_err("empty path");
        assert!(err.to_string().contains("缺少 path"));
    }

    #[test]
    fn default_enabled_includes_all_repo_bundled_skills() {
        let skills_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
        let mut dirs: Vec<String> = fs::read_dir(&skills_dir)
            .expect("skills dir")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
            .filter(|name| !name.starts_with('.'))
            .collect();
        dirs.sort();
        let mut expected: Vec<String> =
            BUNDLED_SKILL_IDS.iter().map(|s| (*s).to_string()).collect();
        expected.sort();
        assert_eq!(
            dirs, expected,
            "update BUNDLED_SKILL_IDS when adding skills/"
        );
    }

    // ── P0-10：调用开关 / 目录变量 / requires.env 提示 ──

    #[test]
    fn progressive_context_skips_hidden_and_non_invocable_skills() {
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "hidden".into(),
            name: "hidden".into(),
            description: "hidden from model".into(),
            disable_model_invocation: true,
            ..Default::default()
        });
        reg.register(SkillDef {
            id: "private".into(),
            name: "private".into(),
            description: "not user invocable".into(),
            user_invocable: false,
            ..Default::default()
        });
        reg.register(SkillDef {
            id: "visible".into(),
            name: "visible".into(),
            description: "visible".into(),
            ..Default::default()
        });
        let (prompts, _tools, missing) = reg.progressive_context(
            crate::env::process_io().as_ref(),
            &["hidden".into(), "private".into(), "visible".into()],
        );
        let joined = prompts.join("\n");
        assert!(joined.contains("<name>visible</name>"), "{joined}");
        assert!(!joined.contains("<name>hidden</name>"), "{joined}");
        assert!(!joined.contains("<name>private</name>"), "{joined}");
        assert!(missing.is_empty(), "missing: {missing:?}");
        // 注册表条目保留，显式读取仍可用。
        assert!(reg.get("hidden").is_some());
        assert!(reg.get("private").is_some());
    }

    #[test]
    fn skill_read_appends_missing_env_hint_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("needs-env");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: needs-env\ndescription: d\n---\nbody here\n",
        )
        .expect("write manifest");
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "needs-env".into(),
            name: "needs-env".into(),
            description: "d".into(),
            source: Some(skill_dir.to_string_lossy().into_owned()),
            requires_env: vec!["POINTER_P0_10_MISSING_ENV".into()],
            primary_env: Some("POINTER_P0_10_PRIMARY_ENV".into()),
            ..Default::default()
        });
        let out = reg
            .read(crate::env::process_io().as_ref(), "needs-env", "SKILL.md")
            .expect("read");
        assert!(out.contains("body here"), "读取不被阻断: {out}");
        assert!(out.contains("凭证提示"), "{out}");
        assert!(out.contains("POINTER_P0_10_MISSING_ENV"), "{out}");
        assert!(out.contains("POINTER_P0_10_PRIMARY_ENV"), "{out}");
    }

    #[test]
    fn skill_read_env_hint_satisfied_by_process_env_or_secret_store() {
        let _data = crate::test_support::isolate_app_data_dir();
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("has-env");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: has-env\ndescription: d\n---\nbody\n",
        )
        .expect("write manifest");
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "has-env".into(),
            name: "has-env".into(),
            description: "d".into(),
            source: Some(skill_dir.to_string_lossy().into_owned()),
            requires_env: vec!["POINTER_P0_10_SECRET_ENV".into()],
            ..Default::default()
        });
        // 无身份、无 secret：提示缺失。
        let before = reg
            .read(crate::env::process_io().as_ref(), "has-env", "SKILL.md")
            .expect("read");
        assert!(before.contains("凭证提示"), "{before}");

        // secret_store 当前身份下有值：不再提示。
        let uid = "p0-10-skill-env-user";
        crate::secret_store::put_secret(uid, "has-env", "POINTER_P0_10_SECRET_ENV", "v")
            .expect("put secret");
        let _identity = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let after = reg
            .read(crate::env::process_io().as_ref(), "has-env", "SKILL.md")
            .expect("read");
        assert!(!after.contains("凭证提示"), "{after}");

        // 进程环境变量也算可用（skill:<id> scope 同样识别）。
        drop(_identity);
        std::env::set_var("POINTER_P0_10_PROC_ENV", "1");
        let reg2 = SkillRegistry::new();
        reg2.register(SkillDef {
            id: "proc-env".into(),
            name: "proc-env".into(),
            description: "d".into(),
            source: Some(skill_dir.to_string_lossy().into_owned()),
            requires_env: vec!["POINTER_P0_10_PROC_ENV".into()],
            ..Default::default()
        });
        let out = reg2
            .read(crate::env::process_io().as_ref(), "proc-env", "SKILL.md")
            .expect("read");
        std::env::remove_var("POINTER_P0_10_PROC_ENV");
        assert!(!out.contains("凭证提示"), "{out}");
    }

    #[test]
    fn skill_body_substitutes_pointer_skill_dir_variables() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("vid");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: vid\ndescription: d\n---\nA $POINTER_SKILL_DIR/scripts/a.sh\nB ${POINTER_SKILL_DIR}/b.sh\nC {baseDir}/c.sh\n",
        )
        .expect("write manifest");
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "vid".into(),
            name: "vid".into(),
            description: "d".into(),
            source: Some(skill_dir.to_string_lossy().into_owned()),
            ..Default::default()
        });
        let out = reg
            .read(crate::env::process_io().as_ref(), "vid", "SKILL.md")
            .expect("read");
        let base = skill_dir.display().to_string();
        assert!(out.contains(&format!("{base}/scripts/a.sh")), "{out}");
        assert!(out.contains(&format!("{base}/b.sh")), "{out}");
        assert!(out.contains(&format!("{base}/c.sh")), "{out}");
        assert!(out.contains(&format!("技能目录：{base}")), "{out}");
        assert!(!out.contains("$POINTER_SKILL_DIR"), "{out}");
        assert!(!out.contains("${POINTER_SKILL_DIR}"), "{out}");
    }
}
