//! 用户斜杠技能（`/skill-id args`）解析。
//!
//! 用户消息以 `/` 开头且命中一个可调用技能时，返回该技能 id；技能正文由
//! [`crate::skills::inject`] 以 `<skill>` 块追加到用户消息末尾。找不到技能或
//! 技能不可调用时返回 `None`，普通消息不受影响。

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

/// 用户消息是 `/技能` 时返回命中的技能 id；不匹配 / 不可调用返回 `None`。
pub fn slash_skill_id(registry: &SkillRegistry, content: &str) -> Option<String> {
    let (command, _args) = parse_slash_command(content)?;
    find_slash_skill(registry, command).map(|skill| skill.id)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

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
    fn slash_skill_id_matches_id_and_name() {
        let reg = SkillRegistry::new();
        register_skill(&reg, "slash-demo", "Slash Demo", "/tmp/slash-demo");
        register_skill(&reg, "named-id", "Named", "/tmp/named");

        assert_eq!(
            slash_skill_id(&reg, "/slash-demo one two"),
            Some("slash-demo".into())
        );
        assert_eq!(
            slash_skill_id(&reg, "  /NAMED args"),
            Some("named-id".into())
        );
        assert_eq!(slash_skill_id(&reg, "/missing"), None);
        assert_eq!(slash_skill_id(&reg, "plain message"), None);
    }

    #[test]
    fn slash_skill_id_rejects_non_invocable() {
        let reg = SkillRegistry::new();
        reg.register(SkillDef {
            id: "private".into(),
            name: "Private".into(),
            user_invocable: false,
            ..Default::default()
        });
        assert_eq!(slash_skill_id(&reg, "/private"), None);
    }
}
