//! 用户斜杠技能（`/skill-id args`）展开。
//!
//! 用户消息以 `/` 开头且命中一个可调用技能时，读取该技能的 `SKILL.md` 正文，
//! 生成一段回合级系统提示块（不修改用户消息本身，也不写入历史）。找不到技能、
//! 技能不可调用或读取失败时静默返回 `None`，普通消息不受影响。

use crate::env::Environment;
use crate::models::SkillDef;
use crate::skills::SkillRegistry;

/// 解析消息开头的 `/command args`。
///
/// 返回 `(command, args)`：`command` 是 `/` 之后第一个空白前的非空片段，
/// `args` 是其余部分（去掉前导空白）。消息不以 `/` 开头或命令为空时返回 `None`。
pub fn parse_slash_command(content: &str) -> Option<(&str, &str)> {
    let trimmed = content.trim_start();
    let rest = trimmed.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let command = &rest[..end];
    if command.is_empty() {
        return None;
    }
    Some((command, rest[end..].trim_start()))
}

/// 按 id 精确匹配，再按 name（不区分大小写）匹配；只接受 `user_invocable` 的技能。
pub fn find_slash_skill(registry: &SkillRegistry, command: &str) -> Option<SkillDef> {
    if let Some(skill) = registry.get(command) {
        return skill.user_invocable.then_some(skill);
    }
    registry
        .list()
        .into_iter()
        .find(|skill| skill.user_invocable && skill.name.eq_ignore_ascii_case(command))
}

/// 格式化注入块：command 包装（名称 / 参数）+ 技能目录 + 技能正文。
pub fn format_slash_skill_block(skill: &SkillDef, command: &str, args: &str, body: &str) -> String {
    let mut block = String::new();
    block.push_str(&format!("<command-message>{}</command-message>\n", skill.name));
    block.push_str(&format!("<command-name>/{}</command-name>\n", command));
    block.push_str(&format!("<command-args>{}</command-args>\n", args));
    if let Some(dir) = skill
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        block.push_str(&format!("Base directory for this skill: {dir}\n"));
    }
    block.push('\n');
    block.push_str(body.trim());
    block.push('\n');
    block
}

/// 会话召唤技能（chip 选中）时生成系统提示块。
pub fn format_summoned_skill_block(skill: &SkillDef, body: &str) -> String {
    let mut block = String::new();
    block.push_str(&format!("<skill name=\"{}\">\n", skill.name));
    if let Some(dir) = skill
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        block.push_str(&format!("Base directory for this skill: {dir}\n"));
    }
    block.push('\n');
    block.push_str(body.trim());
    block.push_str("\n</skill>\n");
    block
}

/// 用户消息是 `/技能` 时生成系统提示块；不匹配 / 不可调用 / 读取失败返回 `None`。
pub fn slash_skill_system_block(
    registry: &SkillRegistry,
    env: &dyn Environment,
    content: &str,
) -> Option<String> {
    let (command, args) = parse_slash_command(content)?;
    let skill = find_slash_skill(registry, command)?;
    let body = registry.read(env, &skill.id, "SKILL.md").ok()?;
    Some(format_slash_skill_block(&skill, command, args, &body))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    fn register_skill(reg: &SkillRegistry, id: &str, name: &str, dir: &str) {
        reg.register(SkillDef {
            id: id.into(),
            name: name.into(),
            description: "d".into(),
            source: Some(dir.into()),
            ..Default::default()
        });
    }

    #[test]
    fn parses_command_and_args() {
        assert_eq!(parse_slash_command("/foo"), Some(("foo", "")));
        assert_eq!(
            parse_slash_command("/foo bar baz"),
            Some(("foo", "bar baz"))
        );
        assert_eq!(
            parse_slash_command("  /foo\n arg1 "),
            Some(("foo", "arg1 "))
        );
    }

    #[test]
    fn ignores_non_slash_or_empty_command() {
        assert_eq!(parse_slash_command("hello /foo"), None);
        assert_eq!(parse_slash_command("/ foo"), None);
        assert_eq!(parse_slash_command(""), None);
    }

    #[test]
    fn finds_skill_by_id_then_name_and_rejects_non_invocable() {
        let reg = SkillRegistry::new();
        register_skill(&reg, "my-skill", "My Skill", "/tmp/x");
        register_skill(&reg, "private", "Private Skill", "/tmp/y");
        reg.register(SkillDef {
            id: "private".into(),
            name: "Private Skill".into(),
            user_invocable: false,
            ..Default::default()
        });

        assert_eq!(find_slash_skill(&reg, "my-skill").map(|s| s.id), Some("my-skill".into()));
        assert_eq!(find_slash_skill(&reg, "my skill").map(|s| s.id), Some("my-skill".into()));
        assert_eq!(find_slash_skill(&reg, "private").map(|s| s.id), None);
        assert_eq!(find_slash_skill(&reg, "Private Skill").map(|s| s.id), None);
        assert_eq!(find_slash_skill(&reg, "missing").map(|s| s.id), None);
    }

    #[test]
    fn formats_summoned_skill_block() {
        let skill = SkillDef {
            id: "demo".into(),
            name: "Demo".into(),
            source: Some("/tmp/demo".into()),
            ..Default::default()
        };
        let block = format_summoned_skill_block(&skill, "Do the thing.\n");
        assert!(block.contains("<skill name=\"Demo\">"), "{block}");
        assert!(block.contains("Base directory for this skill: /tmp/demo"), "{block}");
        assert!(block.contains("Do the thing."), "{block}");
        assert!(block.contains("</skill>"), "{block}");
    }

    #[test]
    fn expands_slash_skill_into_system_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill_dir = dir.path().join("slash-demo");
        fs::create_dir_all(&skill_dir).expect("mkdir");
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: slash-demo\ndescription: demo\n---\nDo the demo thing.\n",
        )
        .expect("write manifest");
        let reg = SkillRegistry::new();
        register_skill(
            &reg,
            "slash-demo",
            "Slash Demo",
            &skill_dir.to_string_lossy(),
        );
        let env = crate::env::process_io();
        let block = slash_skill_system_block(&reg, env.as_ref(), "/slash-demo one two")
            .expect("slash skill block");
        assert!(block.contains("<command-message>Slash Demo</command-message>"), "{block}");
        assert!(block.contains("<command-name>/slash-demo</command-name>"), "{block}");
        assert!(block.contains("<command-args>one two</command-args>"), "{block}");
        assert!(
            block.contains(&format!(
                "Base directory for this skill: {}",
                skill_dir.to_string_lossy()
            )),
            "{block}"
        );
        assert!(block.contains("Do the demo thing."), "{block}");

        assert!(slash_skill_system_block(&reg, env.as_ref(), "/missing").is_none());
        assert!(slash_skill_system_block(&reg, env.as_ref(), "plain message").is_none());
    }

    #[test]
    fn non_invocable_skill_is_not_expanded() {
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "private".into(),
            name: "Private".into(),
            user_invocable: false,
            ..Default::default()
        });
        let env = crate::env::process_io();
        assert!(slash_skill_system_block(&reg, env.as_ref(), "/private").is_none());
    }
}
