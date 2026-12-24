use super::{ToolEntry, ToolHandler, ToolRegistry};
use crate::skills::{SkillRegistry, SkillRegistryStore};
use anyhow::anyhow;
use std::sync::Arc;

/// Doc for registry tool `skill`; keep in sync with `prompts/skill.md`.
const SKILL_MD: &str = include_str!("prompts/skill.md");
const SKILL_DOC_SOURCE: &str = "tools/prompts/skill.md";
/// Standalone schemas for flat skill tools (no `method` enum).
const SKILL_SCHEMA_YAML: &str = include_str!("prompts/skill.schema.yaml");

/// 技能归属的用户：**只认分发点显式传下来的会话上下文**（`SessionCtx`）。
///
/// 身份在工具分发入口建立一次，随 `ctx` 传到这里；不再回读线程绑定 / 回合快照。
/// 拿不到身份就显式报错——绝不 `unwrap_or_default()` 落到 `for_user("")` 的匿名
/// 空桶（现场症状：`tool: 未找到 Skill: cwpt-reimburse-submit`）。
fn runtime_skills(
    ctx: &crate::session_ctx::SessionCtx,
    store: &SkillRegistryStore,
) -> anyhow::Result<Arc<SkillRegistry>> {
    let uid = session_uid(ctx)?;
    // 会话级召唤的 overlay 优先：专家插件的技能只挂在当前会话上，不能跨会话读到。
    Ok(store.for_conversation(uid, ctx.conversation_id()))
}

/// 导入目标：用户基表。会话 overlay 只是回合快照，写进去下一回合就丢了。
fn runtime_base_skills(
    ctx: &crate::session_ctx::SessionCtx,
    store: &SkillRegistryStore,
) -> anyhow::Result<Arc<SkillRegistry>> {
    Ok(store.for_user(session_uid(ctx)?))
}

fn session_uid(ctx: &crate::session_ctx::SessionCtx) -> anyhow::Result<&str> {
    let uid = ctx.user_id().trim();
    if uid.is_empty() {
        anyhow::bail!("技能工具缺少会话身份（session_user_id）：拒绝回落到匿名技能桶");
    }
    Ok(uid)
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
                runtime_skills(ctx, &store)?.read(ctx.io(), id, path)
            }),
            "skill_import" => Arc::new(move |ctx, args| {
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow!("缺少 path"))?;
                let resolved = SkillRegistry::resolve_import_source(ctx, path)?;
                let result = runtime_base_skills(ctx, &store)?.import_path(ctx.io(), &resolved)?;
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

    /// 显式构造一个会话上下文：身份随 ctx 传进 `runtime_skills`，不再读线程槽。
    fn ctx_for(uid: &str) -> crate::session_ctx::SessionCtx {
        ctx_for_conversation(uid, "")
    }

    fn ctx_for_conversation(uid: &str, conversation_id: &str) -> crate::session_ctx::SessionCtx {
        let dir = std::env::temp_dir();
        let session =
            crate::env::SessionEnv::open_roots(uid, &dir, &dir, &dir).expect("test session");
        crate::session_ctx::SessionCtx::new(session.environment(), uid, conversation_id, dir)
    }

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
            ..Default::default()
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
            let reg = runtime_skills(&ctx_for("bob"), &store).expect("session identity");
            assert!(reg.get("only-b").is_some());
            assert!(reg.get("only-a").is_none());
            assert_eq!(
                reg.get("only-b").unwrap().source.as_deref(),
                Some("/guest/bob/skill")
            );
        }
        {
            let reg = runtime_skills(&ctx_for("alice"), &store).expect("session identity");
            assert!(reg.get("only-a").is_some());
            assert!(reg.get("only-b").is_none());
        }
    }

    /// 会话召唤的 overlay 优先于用户基表，且只对那一个会话生效。
    #[test]
    fn skill_read_resolves_conversation_overlay() {
        let store = SkillRegistryStore::new();
        let base = store.for_user("alice");
        base.register(sample("base-skill", "/host/alice/base"));
        let overlay = Arc::new(base.fork());
        overlay.register(sample("expert-skill", "/host/alice/expert"));
        store.set_conversation_overlay("conv-expert", overlay);

        let summoned = runtime_skills(&ctx_for_conversation("alice", "conv-expert"), &store)
            .expect("session identity");
        assert!(summoned.get("expert-skill").is_some());
        assert!(summoned.get("base-skill").is_some());

        let other = runtime_skills(&ctx_for_conversation("alice", "conv-other"), &store)
            .expect("session identity");
        assert!(other.get("expert-skill").is_none());
        assert!(other.get("base-skill").is_some());
    }
}
