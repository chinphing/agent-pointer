use super::super::super::app_state::AppState;
use super::super::super::emit::emit;
use super::super::super::StreamTx;
use super::super::types::ToolExecResult;
use crate::dispatcher::TriggerSource;
use crate::im_ask_user::{format_im_clarify_message, DEFAULT_ASK_USER_TIMEOUT};
use crate::models::{StreamEvent, ToolCall};
use crate::tools::ask_user::{parse_args, AskUserArgs};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// `file` carries the whole ask instead of inline fields. The spec is either a
/// path (absolute, or relative to the workspace root) or an attachment id, which
/// resolves to `<workspace>/attachments/<id>_<name>`.
fn resolve_args_value(
    value: Value,
    env: &dyn crate::env::Environment,
    workspace_root: &str,
) -> anyhow::Result<Value> {
    let Some(spec) = value
        .get("file")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        return Ok(value);
    };
    let mut loaded = resolve_ask_file(spec, env, workspace_root)?;
    // The timeout is a runtime knob, not content: the outer call wins.
    if let Some(timeout) = value.get("timeout_secs") {
        loaded["timeout_secs"] = timeout.clone();
    }
    Ok(loaded)
}

fn resolve_ask_file(
    spec: &str,
    env: &dyn crate::env::Environment,
    workspace_root: &str,
) -> anyhow::Result<Value> {
    let root = std::path::Path::new(workspace_root);
    let path = if spec.contains('/') || spec.contains('\\') || spec.ends_with(".json") {
        let candidate = std::path::Path::new(spec);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        }
    } else {
        let prefix = format!("{spec}_");
        let attachments = root.join("attachments");
        let entries = env
            .list_dir(&attachments)
            .map_err(|e| anyhow::anyhow!("ask_user: 附件目录不可读 {spec}: {e}"))?;
        entries
            .into_iter()
            .find(|entry| entry.name.starts_with(&prefix))
            .map(|entry| entry.path)
            .ok_or_else(|| anyhow::anyhow!("ask_user: 附件未找到 {spec}"))?
    };
    let text = env
        .read_to_string(&path)
        .map_err(|e| anyhow::anyhow!("ask_user: 内容文件读取失败 {}: {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("ask_user: 内容文件解析失败 {}: {e}", path.display()))
}

/// How long this ask waits for a reply.
///
/// `None` (field omitted) means the default, **never** "forever": a run blocked
/// on an unanswered ask would sit in「生成中」with nothing to release it, and the
/// user would have to stop it by hand. `timeout_secs: 0` never reaches here — it
/// is the non-blocking mode handled before the waiter is registered.
fn ask_wait_limit(timeout_secs: Option<u64>) -> std::time::Duration {
    timeout_secs
        .map(std::time::Duration::from_secs)
        .unwrap_or(DEFAULT_ASK_USER_TIMEOUT)
}

fn validate_answers(args: &AskUserArgs, selected: Vec<String>) -> anyhow::Result<Vec<(String, String)>> {
    let cleaned: Vec<String> = selected
        .iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    if cleaned.is_empty() {
        anyhow::bail!("ask_user 至少需要一个回答");
    }
    // Entries are `id=value`; a bare value falls into the first question that
    // has no answer yet. Partial answers are the norm, so any non-empty subset
    // is valid.
    let mut answers: Vec<(String, String)> = Vec::new();
    for entry in cleaned {
        let (id, value) = match entry.split_once('=') {
            Some((id, value)) => (id.trim().to_string(), value.trim().to_string()),
            None => (String::new(), entry),
        };
        if value.is_empty() {
            continue;
        }
        if id.is_empty() {
            let taken: Vec<&str> = answers.iter().map(|(k, _)| k.as_str()).collect();
            let next = args
                .items()
                .into_iter()
                .map(|(key, _)| key)
                .find(|key| !taken.contains(&key.as_str()));
            let Some(key) = next else { continue };
            answers.push((key, value));
        } else {
            answers.push((id, value));
        }
    }
    if answers.is_empty() {
        anyhow::bail!("ask_user 至少需要一个回答");
    }
    Ok(answers)
}

pub(super) async fn dispatch_ask_user(
    stream: &StreamTx,
    state: &AppState,
    tc: &ToolCall,
    args_value: serde_json::Value,
    cancel: &CancellationToken,
    trigger_source: &Option<TriggerSource>,
    conversation_id: &str,
    message_id: &str,
    workspace_root: &str,
) -> ToolExecResult {
    let env: std::sync::Arc<dyn crate::env::Environment> = crate::host::process_ctx()
        .map(|ctx| ctx.env())
        .unwrap_or_else(|_| {
            std::sync::Arc::new(crate::env::LocalEnv::new(workspace_root))
        });
    let args_value = resolve_args_value(args_value, env.as_ref(), workspace_root)?;
    let args = parse_args(args_value)?;
    let is_im = matches!(trigger_source, Some(TriggerSource::Im));

    // Non-blocking mode: ask, then end the turn. The user may answer minutes or
    // hours later; that reply arrives as an ordinary user message on a new turn,
    // so nothing is held open here and no pending slot is registered.
    if args.timeout_secs == Some(0) {
        if is_im {
            let clarify = format_im_clarify_message(&args);
            emit(
                stream,
                StreamEvent::MessageEnd {
                    message_id: format!("im-ask-user-{}", tc.id),
                    content: Some(clarify.clone()),
                    raw_content: Some(clarify),
                    tool_raw_output: None,
                    thoughts: None,
                    headline: None,
                    trace_id: None,
                    scoped_message_id: None,
                    attachments: None,
                },
            );
        }
        let pending: Vec<serde_json::Value> = args
            .items()
            .into_iter()
            .map(|(id, title)| json!({ "id": id, "title": title }))
            .collect();
        let result = json!({
            "status": "asked",
            "note": "问题已发出，本轮结束。用户回复会作为新消息到达；不要重问、不要假设答案、不要继续后续步骤。",
            "pending": pending,
        });
        return Ok((result.to_string(), true, None));
    }

    let (tx, rx) = oneshot::channel();
    state.ask_user_pending.lock().insert(tc.id.clone(), tx);

    if is_im {
        state
            .im_ask_user
            .register(conversation_id, &tc.id, args.clone());
        // Hermes send_clarify: always push question + numbered options to IM
        // before blocking (do not rely on the model having written them in prose).
        let clarify = format_im_clarify_message(&args);
        emit(
            stream,
            StreamEvent::MessageEnd {
                message_id: format!("im-ask-user-{}", tc.id),
                content: Some(clarify.clone()),
                raw_content: Some(clarify),
                tool_raw_output: None,
                thoughts: None,
                headline: None,
                trace_id: None,
                scoped_message_id: None,
                attachments: None,
            },
        );
        // Let the IM collect task flush MessageEnd before we block on the reply.
        tokio::task::yield_now().await;
        log::info!(
            "ask_user: IM clarify sent conversation_id={conversation_id} tool={} parent_message_id={message_id}",
            tc.id
        );
    }

    let wait = async {
        tokio::select! {
            response = rx => response.map_err(|_| anyhow::anyhow!("ask_user 已取消")),
            _ = cancel.cancelled() => {
                Err(anyhow::anyhow!("ask_user 已取消"))
            }
        }
    };

    // `timeout_secs: 0` already returned above, so every path from here has a
    // finite wait. Omitting the field means the default, not "forever": a run
    // blocked on an unanswered ask would otherwise sit in「生成中」with nothing
    // to release it. The card stays usable after the wait expires and the
    // answer arrives as a new message, so timing out is recoverable.
    let limit = ask_wait_limit(args.timeout_secs);

    let selected = match tokio::time::timeout(limit, wait).await {
        Ok(Ok(selected)) => selected,
        Ok(Err(e)) => {
            state.ask_user_pending.lock().remove(&tc.id);
            state.im_ask_user.clear_for_desktop(conversation_id);
            return Err(e);
        }
        Err(_) => {
            state.ask_user_pending.lock().remove(&tc.id);
            state.im_ask_user.clear_for_desktop(conversation_id);
            log::warn!(
                "ask_user: timed out after {}s conversation_id={conversation_id}",
                limit.as_secs()
            );
            let result = json!({
                "selected": null,
                "timed_out": true,
                "note": format!(
                    "用户未在 {} 秒内回复选项。不要假设答案、也不要跳过这一项继续后续步骤；说明你在等这个答案，本轮到此为止。用户答复会作为新消息到达。",
                    limit.as_secs()
                )
            });
            return Ok((result.to_string(), true, None));
        }
    };

    state.im_ask_user.clear_for_desktop(conversation_id);
    let answers = validate_answers(&args, selected)?;
    let mut by_question: serde_json::Map<String, Value> = serde_json::Map::new();
    for (id, submitted) in answers {
        let question = args.questions.iter().find(|q| q.id == id);
        let entry = match question.and_then(|q| q.option_for(&submitted)) {
            Some(option) => json!({ "label": option.label, "value": option.answer_value() }),
            None => json!({ "label": submitted, "value": submitted }),
        };
        let multi = question.map(|q| q.multi_select).unwrap_or(false);
        if multi {
            let slot = by_question
                .entry(id.clone())
                .or_insert_with(|| json!([]));
            if let Some(list) = slot.as_array_mut() {
                if !list.contains(&entry) {
                    list.push(entry);
                }
            }
        } else {
            by_question.insert(id.clone(), entry);
        }
    }
    let unanswered: Vec<String> = args
        .items()
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| !by_question.contains_key(id))
        .collect();
    Ok((
        json!({ "answers": by_question, "unanswered": unanswered }).to_string(),
        true,
        None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ask_user::parse_args;

    /// Legacy callers: `question` + `options` fold into a single question.
    fn legacy() -> AskUserArgs {
        parse_args(json!({
            "question": "Choose",
            "options": [{ "label": "A" }, { "label": "B" }]
        }))
        .unwrap()
    }

    fn multi() -> AskUserArgs {
        parse_args(json!({
            "questions": [
                { "id": "M1", "title": "经费项目", "kind": "string" },
                { "id": "M3", "title": "补贴申请", "kind": "boolean" }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn legacy_single_question_folds_into_the_one_shape() {
        let args = legacy();
        assert_eq!(args.questions.len(), 1);
        assert_eq!(args.questions[0].id, "Q1");
        assert_eq!(args.questions[0].options.len(), 2);
        assert_eq!(args.heading().as_deref(), Some("Choose"));
        assert_eq!(args.items(), vec![("Q1".to_string(), "Choose".to_string())]);
    }

    #[test]
    fn answers_are_keyed_and_may_be_partial() {
        let args = multi();
        assert_eq!(
            validate_answers(&args, vec!["M1=科研启动".into()]).unwrap(),
            vec![("M1".to_string(), "科研启动".to_string())],
            "answering only one question is allowed"
        );
        assert_eq!(
            validate_answers(&args, vec!["科研启动".into(), "否".into()]).unwrap(),
            vec![
                ("M1".to_string(), "科研启动".to_string()),
                ("M3".to_string(), "否".to_string())
            ],
            "bare values fill the first unanswered question in order"
        );
    }

    #[test]
    fn option_value_resolves_back_to_its_label() {
        let args = parse_args(json!({
            "questions": [{
                "id": "M1", "title": "经费项目", "kind": "enum",
                "options": [
                    { "label": "科研启动", "value": "BZ001" },
                    { "label": "论文版面", "value": "BZ002" }
                ]
            }]
        }))
        .unwrap();
        let question = &args.questions[0];
        assert_eq!(
            question.option_for("BZ001").map(|o| o.label.as_str()),
            Some("科研启动")
        );
        assert_eq!(
            question.option_for("论文版面").map(|o| o.answer_value()),
            Some("BZ002"),
            "a label also resolves, and yields the machine value"
        );
    }

    #[test]
    fn rejects_empty_after_trim() {
        assert!(validate_answers(&legacy(), vec!["  ".into()]).is_err());
    }

    #[test]
    fn rejects_duplicate_option_values() {
        let duplicate = parse_args(json!({
            "questions": [{
                "id": "M1", "title": "t", "kind": "enum",
                "options": [
                    { "label": "A", "value": "X" },
                    { "label": "B", "value": "X" }
                ]
            }]
        }));
        assert!(duplicate.is_err(), "duplicate machine values are ambiguous");
    }

    #[test]
    fn allow_other_defaults_to_true_and_off_for_non_enum() {
        let args = parse_args(json!({
            "questions": [
                { "id": "M1", "title": "a", "kind": "enum",
                  "options": [{ "label": "x" }, { "label": "y" }] },
                { "id": "M2", "title": "b", "kind": "string" }
            ]
        }))
        .unwrap();
        assert!(args.questions[0].allow_other, "enum keeps the free-text path");
        assert!(!args.questions[1].allow_other, "non-enum has no other");
    }

    #[test]
    fn omitting_timeout_still_gets_a_bounded_wait() {
        // The regression: `None` used to mean "desktop waits until answered",
        // so an unanswered ask left the run generating forever.
        assert_eq!(ask_wait_limit(None), DEFAULT_ASK_USER_TIMEOUT);
        assert_eq!(ask_wait_limit(Some(30)), std::time::Duration::from_secs(30));
    }
}

#[cfg(test)]
mod file_tests {
    use super::*;
    use crate::env::LocalEnv;

    fn temp_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("pointer-ask-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn loads_the_whole_ask_from_a_relative_file() {
        let root = temp_root("relative");
        std::fs::write(
            root.join("ask.json"),
            r#"{"title":"卡","questions":[{"id":"M1","title":"t","kind":"string"}]}"#,
        )
        .unwrap();
        let env = LocalEnv::new(&root);
        let value = resolve_args_value(
            json!({ "file": "ask.json", "timeout_secs": 0 }),
            &env,
            root.to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(value["title"], json!("卡"));
        assert_eq!(value["timeout_secs"], json!(0), "outer timeout wins");
        assert!(parse_args(value).is_ok());
    }

    #[test]
    fn resolves_an_attachment_id() {
        let root = temp_root("attachment");
        let dir = root.join("attachments");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("att_9f31_ask.json"),
            r#"{"questions":[{"id":"M1","title":"t","kind":"boolean"}]}"#,
        )
        .unwrap();
        let env = LocalEnv::new(&root);
        let value =
            resolve_args_value(json!({ "file": "att_9f31" }), &env, root.to_str().unwrap())
                .unwrap();
        assert!(parse_args(value).is_ok());
    }

    #[test]
    fn missing_file_is_a_clear_error() {
        let root = temp_root("missing");
        let env = LocalEnv::new(&root);
        let err = resolve_args_value(json!({ "file": "nope.json" }), &env, root.to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("内容文件读取失败"), "{err}");
    }
}
