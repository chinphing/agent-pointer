//! Hermes-style IM `ask_user`: block the same turn and resolve via inbound intercept.

use crate::channel_outbound::im_base_conversation_id;
use crate::tools::ask_user::{AskUserArgs, AskUserKind, AskUserQuestion};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// Hermes-style clarify body: question + numbered options + reply hint.
///
/// Multi-question asks number the questions and keep each question's options
/// numbered from 1, with a reply hint of the form `1=2`. IM replies are free
/// text anyway (`parse_im_ask_user_reply` never rejects), the numbering only
/// makes the reply short enough to type on a phone.
pub fn format_im_clarify_message(args: &AskUserArgs) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(heading) = args.heading() {
        lines.push(heading);
        lines.push(String::new());
    }
    if let Some(intro) = args.intro.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        lines.push(intro.to_string());
        lines.push(String::new());
    }
    for (i, question) in args.questions.iter().enumerate() {
        let n = i + 1;
        let id = if question.id.is_empty() {
            String::new()
        } else {
            format!("{} ", question.id)
        };
        lines.push(format!("{n}) {id}{}", question.title.trim()));
        match question.kind {
            AskUserKind::Enum => {
                let picked = enum_defaults(question);
                for (j, opt) in question.options.iter().enumerate() {
                    // IM has no highlight or checkmark: mark the pre-filled
                    // option in the list itself, so the index to reply with
                    // sits right next to the label the user just read.
                    let mark = if picked.iter().any(|value| *value == opt.answer_value()) {
                        "（默认）"
                    } else {
                        ""
                    };
                    lines.push(format!("   {}. {}{mark}", j + 1, opt.label));
                }
                if question.allow_other {
                    lines.push("   （也可以直接说你的答案）".into());
                }
            }
            AskUserKind::String => lines.push("   （回复文字）".into()),
            AskUserKind::Number => match question.unit.as_deref() {
                Some(unit) => lines.push(format!("   （回复数字，单位 {unit}）")),
                None => lines.push("   （回复数字）".into()),
            },
            AskUserKind::Boolean => lines.push("   （回复 是 / 否）".into()),
            AskUserKind::Date => lines.push("   （回复日期，如 2026-12-03）".into()),
        }
        // The card pre-fills the control itself; IM has no control, so a
        // default outside the option list has to be spelled out.
        if question.kind != AskUserKind::Enum {
            if let Some(text) = scalar_default(question) {
                lines.push(format!("   （默认：{text}）"));
            }
        }
        // IM has no file picker. Say so here rather than letting the user pick
        // 「上传材料」and silently end up with no attachment.
        if question.accepts_files() {
            lines.push("   （附件需要在桌面端或网页端上传）".into());
        }
        lines.extend(detail_lines(question));
        lines.push(String::new());
    }
    if let Some(outro) = args.outro.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        lines.push(outro.to_string());
        lines.push(String::new());
    }
    lines.push("请回复「问题=答案」，如 1=2；未答的可以稍后再补。".into());
    lines.join("\n")
}

/// Pre-selected answers, already canonicalised by `parse_args` (option values,
/// never labels or indices).
fn enum_defaults(question: &AskUserQuestion) -> Vec<&str> {
    match question.default.as_ref() {
        Some(Value::String(text)) => vec![text.as_str()],
        Some(Value::Array(items)) => items.iter().filter_map(|item| item.as_str()).collect(),
        _ => Vec::new(),
    }
}

/// `default` for the kinds that have no option list to mark.
fn scalar_default(question: &AskUserQuestion) -> Option<String> {
    match question.default.as_ref()? {
        Value::String(text) => Some(text.trim().to_string()).filter(|text| !text.is_empty()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(if *flag { "是" } else { "否" }.to_string()),
        _ => None,
    }
}

/// IM has no details toggle, so `detail` is appended inline — indented under
/// its question, line breaks kept (WeChat renders them), and capped so one
/// long explanation cannot swallow the chat.
const IM_DETAIL_MAX_CHARS: usize = 300;

fn detail_lines(question: &AskUserQuestion) -> Vec<String> {
    let detail = question
        .detail
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    if detail.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut budget = IM_DETAIL_MAX_CHARS;
    for raw in detail.lines() {
        let text = raw.trim();
        if text.is_empty() {
            continue;
        }
        let taken: String = text.chars().take(budget).collect();
        budget = budget.saturating_sub(taken.chars().count());
        if lines.is_empty() {
            lines.push(format!("   详情：{taken}"));
        } else {
            // Align under the text after「详情：」(3 spaces + 3 chars).
            lines.push(format!("         {taken}"));
        }
        if budget == 0 {
            lines.push("         …".into());
            break;
        }
    }
    lines
}

/// Default wait for a reply, desktop and IM alike (Hermes gateway clarify
/// timeout ≈ 600s).
///
/// There is deliberately no "wait forever" case: a run that blocks on an
/// unanswered ask leaves the conversation stuck in「生成中」with nothing to
/// release it. The card stays usable after the wait expires, so the answer
/// simply arrives as a new message on the next turn.
pub const DEFAULT_ASK_USER_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct ImAskUserPending {
    pub tool_call_id: String,
    pub desktop_conversation_id: String,
    pub args: AskUserArgs,
}

#[derive(Default)]
pub struct ImAskUserRegistry {
    /// Keyed by IM **base** conversation id (no `@s{epoch}` suffix).
    by_base_conv: Mutex<HashMap<String, ImAskUserPending>>,
}

impl ImAskUserRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        desktop_conversation_id: &str,
        tool_call_id: &str,
        args: AskUserArgs,
    ) -> String {
        let base = im_base_conversation_id(desktop_conversation_id);
        let pending = ImAskUserPending {
            tool_call_id: tool_call_id.to_string(),
            desktop_conversation_id: desktop_conversation_id.to_string(),
            args,
        };
        if let Some(prev) = self
            .by_base_conv
            .lock()
            .unwrap()
            .insert(base.clone(), pending)
        {
            log::warn!(
                "im_ask_user: replaced pending for base_conv={base} prev_tool={}",
                prev.tool_call_id
            );
        } else {
            log::info!("im_ask_user: registered base_conv={base} tool_call_id={tool_call_id}");
        }
        base
    }

    pub fn take(&self, base_conversation_id: &str) -> Option<ImAskUserPending> {
        self.by_base_conv
            .lock()
            .unwrap()
            .remove(base_conversation_id)
    }

    pub fn peek(&self, base_conversation_id: &str) -> Option<ImAskUserPending> {
        self.by_base_conv
            .lock()
            .unwrap()
            .get(base_conversation_id)
            .cloned()
    }

    pub fn clear_for_desktop(&self, desktop_conversation_id: &str) {
        let base = im_base_conversation_id(desktop_conversation_id);
        if self.by_base_conv.lock().unwrap().remove(&base).is_some() {
            log::info!("im_ask_user: cleared base_conv={base} (desktop end/cancel)");
        }
    }

    pub fn clear_for_base(&self, base_conversation_id: &str) -> Option<ImAskUserPending> {
        let removed = self
            .by_base_conv
            .lock()
            .unwrap()
            .remove(base_conversation_id);
        if removed.is_some() {
            log::info!("im_ask_user: cleared base_conv={base_conversation_id}");
        }
        removed
    }

    /// Clear every pending whose base or desktop id matches `conversation_id`.
    pub fn clear_matching(&self, conversation_id: &str) -> Vec<ImAskUserPending> {
        let base = im_base_conversation_id(conversation_id);
        let mut guard = self.by_base_conv.lock().unwrap();
        let keys: Vec<String> = guard
            .iter()
            .filter(|(k, v)| {
                k.as_str() == conversation_id
                    || k.as_str() == base
                    || v.desktop_conversation_id == conversation_id
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::new();
        for k in keys {
            if let Some(p) = guard.remove(&k) {
                out.push(p);
            }
        }
        out
    }
}

/// Parse an IM free-text reply into selected option labels / free-text answers.
///
/// Hermes text fallback: map `1` / `1.` → option label when possible; otherwise
/// pass the raw reply through (including free-form answers). Never reject a
/// non-empty reply — the model interprets `user_response` / `selected`.
///
/// Multi-select: comma / Chinese comma / whitespace tokens; each token is
/// mapped the same way. If any token is empty after split, treat the whole
/// string as one free-text answer.
pub fn parse_im_ask_user_reply(args: &AskUserArgs, raw: &str) -> Result<Vec<String>, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("请回复选项编号、选项原文，或直接说明你的选择。".into());
    }
    Ok(parse_multi_question_reply(args, text))
}

/// Multi-question reply: `1=2` / `M1=选项` / bare text (falls into the first
/// unanswered question). Returns `id=value` entries for the runtime.
fn parse_multi_question_reply(args: &AskUserArgs, text: &str) -> Vec<String> {
    let items = args.items();
    let mut answers: Vec<(String, String)> = Vec::new();
    let tokens: Vec<&str> = text
        .split(|c: char| c == ',' || c == '，' || c == ';' || c == '；' || c == '\n')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for token in tokens {
        let (key, raw_value) = match token.split_once('=') {
            Some((left, right)) => (left.trim().to_string(), right.trim()),
            None => (String::new(), token),
        };
        if raw_value.is_empty() {
            continue;
        }
        let target = if key.is_empty() {
            let taken: Vec<&str> = answers.iter().map(|(k, _)| k.as_str()).collect();
            items
                .iter()
                .map(|(id, _)| id.clone())
                .find(|id| {
                    let multi = args
                        .questions
                        .iter()
                        .find(|q| &q.id == id)
                        .map(|q| q.multi_select)
                        .unwrap_or(false);
                    // A multi-select question keeps collecting bare tokens.
                    multi || !taken.contains(&id.as_str())
                })
        } else if let Some(index) = key.parse::<usize>().ok().filter(|n| (1..=items.len()).contains(n))
        {
            Some(items[index - 1].0.clone())
        } else {
            items
                .iter()
                .map(|(id, _)| id.clone())
                .find(|id| id.eq_ignore_ascii_case(&key))
        };
        let Some(id) = target else { continue };
        let question = args.questions.iter().find(|q| q.id == id);
        let value = match question {
            Some(question) if question.kind == AskUserKind::Enum => {
                resolve_option(question, raw_value)
            }
            _ => raw_value.to_string(),
        };
        let multi = question.map(|q| q.multi_select).unwrap_or(false);
        if multi {
            if !answers.contains(&(id.clone(), value.clone())) {
                answers.push((id, value));
            }
        } else {
            answers.retain(|(existing, _)| existing != &id);
            answers.push((id, value));
        }
    }
    answers
        .into_iter()
        .map(|(id, value)| format!("{id}={value}"))
        .collect()
}

/// Map `2` / `2.` / option label / machine value onto the option's label.
fn resolve_option(question: &AskUserQuestion, token: &str) -> String {
    let trimmed = token
        .trim()
        .trim_end_matches(|c: char| c == '.' || c == ')' || c == '、');
    if let Ok(n) = trimmed.parse::<usize>() {
        if (1..=question.options.len()).contains(&n) {
            return question.options[n - 1].label.clone();
        }
    }
    if let Some(option) = question.option_for(trimmed) {
        return option.label.clone();
    }
    token.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ask_user::parse_args;
    use serde_json::json;

    fn sample(multi: bool) -> AskUserArgs {
        parse_args(json!({
            "question": "Pick",
            "multi_select": multi,
            "options": [{ "label": "Allow" }, { "label": "Deny" }]
        }))
        .unwrap()
    }

    fn multi_sample() -> AskUserArgs {
        parse_args(json!({
            "title": "差旅报销",
            "questions": [
                { "id": "M1", "title": "经费项目", "kind": "enum",
                  "options": [
                      { "label": "科研启动", "value": "BZ001" },
                      { "label": "论文版面", "value": "BZ002" }
                  ] },
                { "id": "M3", "title": "补贴申请", "kind": "enum",
                  "options": [{ "label": "申请" }, { "label": "不申请" }] },
                { "id": "M4", "title": "每日标准", "kind": "number", "unit": "元/天" }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn parses_index_and_label() {
        let args = sample(false);
        assert_eq!(parse_im_ask_user_reply(&args, "1").unwrap(), vec!["Q1=Allow"]);
        assert_eq!(parse_im_ask_user_reply(&args, "2.").unwrap(), vec!["Q1=Deny"]);
        assert_eq!(
            parse_im_ask_user_reply(&args, "allow").unwrap(),
            vec!["Q1=Allow"]
        );
    }

    #[test]
    fn multi_select_comma() {
        let args = sample(true);
        assert_eq!(
            parse_im_ask_user_reply(&args, "1, 2").unwrap(),
            vec!["Q1=Allow", "Q1=Deny"],
            "multi-select keeps both entries for the same question"
        );
    }

    #[test]
    fn free_text_passes_through_like_hermes() {
        let args = sample(false);
        assert_eq!(
            parse_im_ask_user_reply(&args, "我自己有别的方案").unwrap(),
            vec!["Q1=我自己有别的方案"]
        );
    }

    #[test]
    fn rejects_empty() {
        assert!(parse_im_ask_user_reply(&sample(false), "   ").is_err());
    }

    #[test]
    fn multi_question_format_numbers_questions_and_hints_kinds() {
        let text = format_im_clarify_message(&multi_sample());
        assert!(text.contains("差旅报销"), "{text}");
        assert!(text.contains("1) M1 经费项目"), "{text}");
        assert!(text.contains("1. 科研启动"), "{text}");
        assert!(text.contains("2) M3 补贴申请"), "{text}");
        assert!(text.contains("（回复数字，单位 元/天）"), "{text}");
        assert!(text.contains("（也可以直接说你的答案）"), "{text}");
        assert!(text.contains("请回复「问题=答案」"), "{text}");
    }

    fn defaulted_sample() -> AskUserArgs {
        parse_args(json!({
            "title": "发布前确认",
            "questions": [
                { "id": "Q1", "title": "目标环境", "kind": "enum",
                  "options": [
                      { "label": "预发", "value": "staging" },
                      { "label": "生产", "value": "prod" }
                  ],
                  "default": "staging",
                  "detail": "预发验证 1 小时后才能上生产。\n回滚窗口 30 分钟。" },
                { "id": "Q2", "title": "章节", "kind": "enum", "multi_select": true,
                  "options": [{ "label": "概览" }, { "label": "明细" }, { "label": "附录" }],
                  "default": [1, "附录"] },
                { "id": "Q3", "title": "每日标准", "kind": "number", "unit": "元/天",
                  "default": 350 },
                { "id": "Q4", "title": "含附件", "kind": "boolean", "default": false }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn format_marks_defaults_and_inlines_detail() {
        let text = format_im_clarify_message(&defaulted_sample());
        assert!(text.contains("1. 预发（默认）"), "{text}");
        assert!(!text.contains("2. 生产（默认）"), "{text}");
        assert!(text.contains("1. 概览（默认）"), "{text}");
        assert!(!text.contains("2. 明细（默认）"), "{text}");
        assert!(text.contains("3. 附录（默认）"), "{text}");
        assert!(text.contains("（默认：350）"), "{text}");
        assert!(text.contains("（默认：否）"), "{text}");
        assert!(text.contains("详情：预发验证 1 小时后才能上生产。"), "{text}");
        assert!(text.contains("回滚窗口 30 分钟。"), "{text}");
    }

    #[test]
    fn detail_is_capped_and_skipped_when_blank() {
        let args = parse_args(json!({
            "questions": [
                { "id": "Q1", "title": "备注", "kind": "string", "detail": "长".repeat(400) },
                { "id": "Q2", "title": "补充", "kind": "string", "detail": "   " }
            ]
        }))
        .unwrap();
        let text = format_im_clarify_message(&args);
        assert!(text.contains('…'), "{text}");
        assert!(!text.contains(&"长".repeat(301)), "{text}");
        assert_eq!(text.matches("详情：").count(), 1, "{text}");
    }

    #[test]
    fn multi_question_reply_maps_index_and_partial() {
        let args = multi_sample();
        assert_eq!(
            parse_im_ask_user_reply(&args, "1=2").unwrap(),
            vec!["M1=论文版面"],
            "question 1, option 2"
        );
        assert_eq!(
            parse_im_ask_user_reply(&args, "2=不申请，3=100").unwrap(),
            vec!["M3=不申请", "M4=100"],
            "partial answers are fine"
        );
        assert_eq!(
            parse_im_ask_user_reply(&args, "科研启动").unwrap(),
            vec!["M1=科研启动"],
            "bare text falls into the first unanswered question"
        );
    }

    #[test]
    fn machine_value_is_accepted_and_mapped_to_label() {
        let args = multi_sample();
        assert_eq!(
            parse_im_ask_user_reply(&args, "1=BZ002").unwrap(),
            vec!["M1=论文版面"],
            "replying with the option value resolves to its label"
        );
    }

    /// IM cannot upload, and a silent no-op is worse than a sentence.
    #[test]
    fn mentions_that_files_need_a_real_client() {
        let args = parse_args(json!({
            "title": "报销材料待补",
            "questions": [
                { "id": "Q1", "title": "差旅费 · 缺高铁票", "kind": "enum",
                  "options": [
                      { "label": "上传材料", "value": "upload", "opens_upload": true },
                      { "label": "已知晓", "value": "ack" }
                  ] },
                { "id": "Q2", "title": "会议费", "kind": "enum",
                  "options": [{ "label": "已知晓", "value": "ack" }, { "label": "稍后", "value": "later" }] }
            ]
        }))
        .unwrap();

        let text = format_im_clarify_message(&args);
        assert_eq!(
            text.matches("附件需要在桌面端或网页端上传").count(),
            1,
            "只有能传文件的那一题才提附件:\n{text}"
        );
    }
}
