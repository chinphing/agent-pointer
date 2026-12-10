//! Hermes-style IM `ask_user`: block the same turn and resolve via inbound intercept.

use crate::channel_outbound::im_base_conversation_id;
use crate::tools::ask_user::{AskUserArgs, AskUserKind, AskUserQuestion};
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
                for (j, opt) in question.options.iter().enumerate() {
                    lines.push(format!("   {}. {}", j + 1, opt.label));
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
        lines.push(String::new());
    }
    if let Some(outro) = args.outro.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        lines.push(outro.to_string());
        lines.push(String::new());
    }
    lines.push("请回复「问题=答案」，如 1=2；未答的可以稍后再补。".into());
    lines.join("\n")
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
                { "id": "M1", "title": "经费项目", "kind": "enum", "allow_other": true,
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
        assert_eq!(
            text.matches("（也可以直接说你的答案）").count(),
            1,
            "only the opted-in question offers free text: {text}"
        );
        assert!(text.contains("请回复「问题=答案」"), "{text}");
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
}
