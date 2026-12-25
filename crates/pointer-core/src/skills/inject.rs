//! 技能引用的 Codex 同款 `<skill>` 块注入。
//!
//! 用户本轮显式引用的技能（输入框 chip 或 `/技能`）正文以 `<skill>` 块追加到
//! 用户消息末尾：`<name>` 技能名、`<path>` SKILL.md 路径、块内为技能正文。
//! 块是用户消息的一部分，随消息持久化，模型在历史里看到的是「用户引用了技能」
//! 而不是一段系统提示；下一轮不带引用时不会自动延续。

/// 稳定系统规则：说明用户消息末尾 `<skill>` 块的含义与生效范围。
///
/// 文本不随轮次 / 技能变化，保证系统提示前缀稳定（可缓存）。
pub const EXPLICIT_SKILL_SYSTEM_RULE: &str = "用户消息末尾可能出现 `<skill>` 块：`<name>` 是技能名，`<path>` 是该技能 `SKILL.md` 的路径，块内是技能正文。这些技能由用户在本轮显式引用，只对本轮生效；除非用户在后续消息中再次引用，否则不要延续使用该技能。技能正文里提到的相对路径资源以 `<path>` 所在目录为基准。";

const SKILL_OPEN: &str = "<skill>";
const SKILL_CLOSE: &str = "</skill>";

/// 格式化单个技能块（Codex 同款）。
///
/// `path` 为空时仍保留空的 `<path></path>` 行，块头结构保持稳定，便于剥离时识别。
pub fn format_skill_block(name: &str, path: Option<&str>, body: &str) -> String {
    let path = path.map(str::trim).unwrap_or_default();
    format!(
        "{SKILL_OPEN}\n<name>{}</name>\n<path>{}</path>\n{}\n{SKILL_CLOSE}\n",
        name.trim(),
        path,
        body.trim()
    )
}

/// 若 `candidate` 以标准 `<skill>` 块结尾，返回该块的起始字节位置。
///
/// 只认块头含 `<name>`、`<path>` 两行的结构；正文中间或普通文本里的
/// `<skill>` / `</skill>` 不匹配。
fn trailing_skill_block_start(candidate: &str) -> Option<usize> {
    if !candidate.ends_with(SKILL_CLOSE) {
        return None;
    }
    let head = &candidate[..candidate.len() - SKILL_CLOSE.len()];
    let mut search_end = head.len();
    while search_end > 0 {
        let pos = head[..search_end].rfind(SKILL_OPEN)?;
        let inner = head[pos + SKILL_OPEN.len()..].trim_start_matches(['\r', '\n']);
        let mut lines = inner.lines();
        let name_line = lines.next().unwrap_or_default();
        let path_line = lines.next().unwrap_or_default();
        let header_ok = name_line.starts_with("<name>")
            && name_line.ends_with("</name>")
            && path_line.starts_with("<path>")
            && path_line.ends_with("</path>");
        if header_ok {
            return Some(pos);
        }
        search_end = pos;
    }
    None
}

/// 剥掉消息末尾连续的 `<skill>` 块。
///
/// 没有可剥的块时原样返回（不修剪空白）；有块时返回去掉尾部空白后的原文。
pub fn strip_trailing_skill_blocks(content: &str) -> &str {
    let mut end = content.trim_end().len();
    let mut changed = false;
    loop {
        let candidate = &content[..end];
        match trailing_skill_block_start(candidate) {
            Some(pos) => {
                end = content[..pos].trim_end().len();
                changed = true;
            }
            None => break,
        }
    }
    if changed {
        &content[..end]
    } else {
        content
    }
}

/// 把 `blocks` 追加到 `base` 末尾：先剥旧块，再按空行拼接新块。
///
/// 幂等：对同一组块重复调用结果不变。
pub fn append_skill_blocks(base: &str, blocks: &[String]) -> String {
    let stripped = strip_trailing_skill_blocks(base);
    if blocks.is_empty() {
        return stripped.to_string();
    }
    let mut out = stripped.to_string();
    for block in blocks {
        let block = block.trim();
        if block.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_codex_style_skill_block() {
        let block = format_skill_block("demo-skill", Some("/skills/demo/SKILL.md"), "Do the thing.\n");
        assert_eq!(
            block,
            "<skill>\n<name>demo-skill</name>\n<path>/skills/demo/SKILL.md</path>\nDo the thing.\n</skill>\n"
        );
    }

    #[test]
    fn format_keeps_empty_path_line() {
        let block = format_skill_block("demo", None, "body");
        assert!(block.contains("<path></path>"), "{block}");
    }

    #[test]
    fn appends_multiple_blocks_separated_by_blank_line() {
        let b1 = format_skill_block("a", Some("/a/SKILL.md"), "body a");
        let b2 = format_skill_block("b", Some("/b/SKILL.md"), "body b");
        let out = append_skill_blocks("帮我看下", &[b1.clone(), b2.clone()]);
        assert!(out.starts_with("帮我看下\n\n<skill>\n<name>a</name>"), "{out}");
        assert!(out.contains("\n</skill>\n\n<skill>\n<name>b</name>"), "{out}");
        assert!(out.ends_with("</skill>"));
    }

    #[test]
    fn append_is_idempotent() {
        let b1 = format_skill_block("a", Some("/a/SKILL.md"), "body a");
        let b2 = format_skill_block("b", Some("/b/SKILL.md"), "body b");
        let once = append_skill_blocks("帮我看看", &[b1.clone(), b2.clone()]);
        let twice = append_skill_blocks(&once, &[b1, b2]);
        assert_eq!(once, twice);
    }

    #[test]
    fn strip_removes_only_trailing_blocks() {
        let b1 = format_skill_block("a", Some("/a/SKILL.md"), "body a");
        let content = append_skill_blocks("帮我看下", &[b1]);
        assert_eq!(strip_trailing_skill_blocks(&content), "帮我看下");
    }

    #[test]
    fn strip_leaves_mid_text_skill_untouched() {
        let mid = "示例：\n<skill>\n<name>x</name>\n<path>/x/SKILL.md</path>\nbody\n</skill>\n\n后面还有文字";
        assert_eq!(strip_trailing_skill_blocks(mid), mid);

        let prose = "说明一下 </skill> 这个标签";
        assert_eq!(strip_trailing_skill_blocks(prose), prose);
    }

    #[test]
    fn strip_leaves_plain_content_untouched() {
        assert_eq!(strip_trailing_skill_blocks("普通消息"), "普通消息");
        assert_eq!(strip_trailing_skill_blocks("普通消息\n"), "普通消息\n");
    }
}
