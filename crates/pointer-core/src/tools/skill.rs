use super::{ToolEntry, ToolHandler, ToolRegistry};
use crate::skills::{SkillRegistry, SkillRegistryStore};
use anyhow::anyhow;
use std::sync::Arc;

/// Doc for registry tool `skill`; keep in sync with `prompts/skill.md`.
const SKILL_MD: &str = include_str!("prompts/skill.md");
const SKILL_DOC_SOURCE: &str = "tools/prompts/skill.md";
/// Standalone schemas for flat skill tools (no `method` enum).
const SKILL_SCHEMA_YAML: &str = include_str!("prompts/skill.schema.yaml");

/// 技能归属的用户：**工具上下文优先**（`ToolContext` 已显式声明这次调用属于谁），
/// 其次同步紧作用域里的身份。
///
/// 拿不到身份就显式报错——绝不 `unwrap_or_default()` 落到 `for_user("")` 的匿名
/// 空桶（现场症状：`tool: 未找到 Skill: cwpt-reimburse-submit`）。
fn runtime_skills(store: &SkillRegistryStore) -> anyhow::Result<Arc<SkillRegistry>> {
    let uid = crate::tools::context::current_tool_context()
        .map(|ctx| ctx.session_user_id().to_string())
        .or_else(crate::session_user_env::current_session_user_id)
        .map(|uid| uid.trim().to_string())
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| {
            anyhow!("技能工具缺少会话身份（session_user_id）：拒绝回落到匿名技能桶")
        })?;
    Ok(store.for_user(&uid))
}

pub fn register_all(reg: &ToolRegistry, skill_store: Arc<SkillRegistryStore>) {
    let doc = super::tool_doc::doc_markdown_without_schema_fence(SKILL_MD);
    let schemas = super::tool_doc::load_tools_from_schema_yaml(SKILL_SCHEMA_YAML)
        .expect("skill.schema.yaml must be valid");
    let prompt = doc.trim().to_string();

    for (name, schema) in schemas {
        let store = skill_store.clone();
        let (risk, requires_approval) = if name == "skill_import" {
            ("medium", true)
        } else {
            ("low", false)
        };
        let handler: ToolHandler = match name.as_str() {
            "skill_read" => Arc::new(move |ctx, args| {
                let id = args
                    .get("skill_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("缺少 skill_id"))?;
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| {
                        anyhow!("缺少 path（读说明传 SKILL.md；读资源传 skill 相对路径）")
                    })?;
                runtime_skills(&store)?.read(ctx.io(), id, path)
            }),
            "skill_import" => Arc::new(move |ctx, args| {
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("缺少 path"))?;
                let resolved = SkillRegistry::resolve_import_source(ctx, path)?;
                let result = runtime_skills(&store)?.import_path(ctx.io(), &resolved)?;
                if result.imported.is_empty() {
                    let detail = if result.skipped.is_empty() {
                        "未导入任何 Skill".to_string()
                    } else {
                        format!(
                            "未导入任何 Skill；跳过 {} 项：{}",
                            result.skipped.len(),
                            result.skipped.join("; ")
                        )
                    };
                    return Err(anyhow!(detail));
                }
                Ok(serde_json::to_string(&result)?)
            }),
            _ => panic!("Unknown skill tool: {name}"),
        };

        let entry = ToolEntry::new(
            name.clone(),
            SKILL_DOC_SOURCE,
            risk,
            requires_approval,
            prompt.clone(),
            handler,
        )
        .with_schema(schema);
        let entry = if name == "skill_import" {
            entry.with_subagent_inheritance(false)
        } else {
            entry
        };
        reg.register(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SkillDef;
    use crate::session_user_env::SessionUserIdGuard;

    fn sample(id: &str, source: &str) -> SkillDef {
        SkillDef {
            id: id.into(),
            name: id.into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(source.into()),
            provenance: "org".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
        }
    }

    #[test]
    fn skill_tools_resolve_registry_for_session_user() {
        let store = SkillRegistryStore::new();
        store
            .for_user("alice")
            .register(sample("only-a", "/host/alice/skill"));
        store
            .for_user("bob")
            .register(sample("only-b", "/guest/bob/skill"));

        {
            let _g = SessionUserIdGuard::enter("bob".into());
            let reg = runtime_skills(&store).expect("session identity");
            assert!(reg.get("only-b").is_some());
            assert!(reg.get("only-a").is_none());
            assert_eq!(
                reg.get("only-b").unwrap().source.as_deref(),
                Some("/guest/bob/skill")
            );
        }
        {
            let _g = SessionUserIdGuard::enter("alice".into());
            let reg = runtime_skills(&store).expect("session identity");
            assert!(reg.get("only-a").is_some());
            assert!(reg.get("only-b").is_none());
        }
    }
}
