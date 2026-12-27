use super::super::super::app_state::AppState;
use super::super::super::emit::emit;
use super::super::super::StreamTx;
use super::super::types::ToolExecResult;
use crate::dispatcher::TriggerSource;
use crate::im_ask_user::{format_im_clarify_message, DEFAULT_ASK_USER_TIMEOUT};
use crate::models::{StreamEvent, ToolCall};
use crate::tools::ask_user::{
    parse_args, AskUserArgs, AskUserKind, AskUserQuestion, AskUserSubmission,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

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
    ask_user_deferred: &AtomicBool,
) -> ToolExecResult {
    // `file` 的读取必须走本会话绑定的执行环境（沙箱档位下 workspace 是 guest 路径），
    // 不能用进程级宿主环境直读。
    let args_value = if args_value
        .get("file")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|text| !text.is_empty())
    {
        let session = crate::env::require_session()?;
        crate::tools::ask_user::expand_file_args(
            &args_value,
            session.environment().as_ref(),
            workspace_root,
        )?
        .unwrap_or(args_value)
    } else {
        args_value
    };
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
    crate::chat_service::app_state::insert_scoped_waiter(
        &mut state.ask_user_pending.lock(),
        conversation_id,
        &tc.id,
        tx,
    );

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

    let submission = match tokio::time::timeout(limit, wait).await {
        Ok(Ok(submission)) => submission,
        Ok(Err(e)) => {
            crate::chat_service::app_state::take_scoped_waiter(
                &mut state.ask_user_pending.lock(),
                conversation_id,
                &tc.id,
            );
            state.im_ask_user.clear_for_desktop(conversation_id);
            return Err(e);
        }
        Err(_) => {
            crate::chat_service::app_state::take_scoped_waiter(
                &mut state.ask_user_pending.lock(),
                conversation_id,
                &tc.id,
            );
            state.im_ask_user.clear_for_desktop(conversation_id);
            log::warn!(
                "ask_user: timed out after {}s conversation_id={conversation_id}",
                limit.as_secs()
            );
            // End the run here. The model gets no chance to guess an answer or
            // to keep going past an unanswered question — that is the whole
            // point of timing out. The result is persisted first (see
            // `record_tool_exec_outcome`), so the card can show its expired
            // state, and the note below is what the model reads next turn.
            ask_user_deferred.store(true, Ordering::Relaxed);
            let result = json!({
                "selected": null,
                "timed_out": true,
                "note": format!(
                    "用户未在 {} 秒内回复选项，本轮已结束。用户答复会作为新消息到达；不要假设答案，也不要重问。",
                    limit.as_secs()
                )
            });
            return Ok((result.to_string(), true, None));
        }
    };

    state.im_ask_user.clear_for_desktop(conversation_id);
    let AskUserSubmission { selected, files } = submission;
    // Files alone are a valid submit: the paperclip path lets the user attach
    // without picking an option. Otherwise an empty submit is a mistake, not a
    // decision, and stays an error.
    let mut slots = if selected.is_empty() && !files.is_empty() {
        std::collections::BTreeMap::new()
    } else {
        assemble_answer_slots(&args, selected)?
    };
    // Files ride inside the answer they belong to: one object per question, so
    // the model reads a question's picks and its attachments in one place
    // instead of joining `answers` against a second map.
    for file in files {
        let question_id = file.question_id.trim();
        if question_id.is_empty() || !args.questions.iter().any(|q| q.id == question_id) {
            continue;
        }
        slots
            .entry(question_id.to_string())
            .or_default()
            .files
            .push(file_entry(conversation_id, file));
    }
    let answered: std::collections::BTreeSet<String> = slots.keys().cloned().collect();
    let unanswered: Vec<String> = args
        .items()
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| !answered.contains(id))
        .collect();
    let mut by_question: serde_json::Map<String, Value> = serde_json::Map::new();
    for (id, slot) in slots {
        by_question.insert(id, slot.into_value());
    }
    let payload = json!({ "answers": by_question, "unanswered": unanswered });
    Ok((payload.to_string(), true, None))
}

/// Assemble submitted `id=value` entries into per-question slots, including a
/// picked option's attached `fields` (`Q1.days=5`). Missing fields fall back to
/// their own default so a picked option's attributes always come back complete.
fn assemble_answer_slots(
    args: &AskUserArgs,
    selected: Vec<String>,
) -> anyhow::Result<std::collections::BTreeMap<String, AnswerSlot>> {
    let answers = validate_answers(args, selected)?;
    // `Q1.days=5` entries carry a picked option's attached field; keep them
    // apart from the question picks (`Q1=apply_subsidy`).
    let (field_entries, answers) = answers
        .into_iter()
        .partition::<Vec<_>, _>(|(id, _)| id.contains('.'));
    let mut slots: std::collections::BTreeMap<String, AnswerSlot> =
        std::collections::BTreeMap::new();
    for (id, submitted) in answers {
        let question = args.questions.iter().find(|q| q.id == id);
        let (label, value) = match question.and_then(|q| q.option_for(&submitted)) {
            Some(option) => (option.label.clone(), option.answer_value().to_string()),
            None => (submitted.clone(), submitted.clone()),
        };
        let multi = question.map(|q| q.multi_select).unwrap_or(false);
        let slot = slots.entry(id).or_insert_with(|| AnswerSlot::new(multi));
        if !slot.values.iter().any(|seen| seen == &value) {
            slot.labels.push(label);
            slot.values.push(value);
        }
    }
    for (dotted, submitted) in field_entries {
        let (qid, fid) = dotted
            .split_once('.')
            .map(|(q, f)| (q.trim(), f.trim()))
            .filter(|(q, f)| !q.is_empty() && !f.is_empty())
            .ok_or_else(|| anyhow::anyhow!("ask_user 属性键无效: {dotted}"))?;
        let question = args
            .questions
            .iter()
            .find(|q| q.id == qid)
            .ok_or_else(|| anyhow::anyhow!("ask_user 属性没有对应题目: {dotted}"))?;
        let slot = slots
            .get_mut(qid)
            .ok_or_else(|| anyhow::anyhow!("ask_user 属性缺少所选选项: {dotted}"))?;
        let picked = match slot.values.as_slice() {
            [only] => only.clone(),
            _ => anyhow::bail!("ask_user 属性只能挂在单选选项上: {dotted}"),
        };
        let option = question
            .option_for(&picked)
            .ok_or_else(|| anyhow::anyhow!("ask_user 属性缺少所选选项: {dotted}"))?;
        let field = option
            .fields
            .iter()
            .find(|field| field.id == fid)
            .ok_or_else(|| anyhow::anyhow!("ask_user 回答包含未知属性: {dotted}"))?;
        slot.fields
            .insert(field.id.clone(), field_answer_entry(field, &submitted));
    }
    for question in &args.questions {
        let Some(slot) = slots.get_mut(&question.id) else {
            continue;
        };
        let [picked] = slot.values.as_slice() else {
            continue;
        };
        let Some(option) = question.option_for(picked) else {
            continue;
        };
        for field in &option.fields {
            if slot.fields.contains_key(&field.id) {
                continue;
            }
            if let Some(default) = field.default_answer() {
                slot.fields
                    .insert(field.id.clone(), field_answer_entry(field, &default));
            }
        }
    }
    Ok(slots)
}

/// One question being assembled: its picks (one, or many for multi-select),
/// the attached fields of the picked option, and the files that came with it.
#[derive(Default)]
struct AnswerSlot {
    multi: bool,
    labels: Vec<String>,
    values: Vec<String>,
    files: Vec<Value>,
    /// `fields` of the picked option, keyed by field id.
    fields: std::collections::BTreeMap<String, Value>,
}

impl AnswerSlot {
    fn new(multi: bool) -> Self {
        Self {
            multi,
            ..Default::default()
        }
    }

    /// `{label, value}` for a single pick, arrays for multi-select, `{files}`
    /// alone when the user attached without picking an option. A picked option
    /// that declares `fields` carries their answers in a `fields` map.
    fn into_value(self) -> Value {
        let mut entry = if self.values.is_empty() {
            json!({})
        } else if self.multi || self.values.len() > 1 {
            json!({ "label": self.labels, "value": self.values })
        } else {
            json!({
                "label": self.labels.into_iter().next().unwrap_or_default(),
                "value": self.values.into_iter().next().unwrap_or_default(),
            })
        };
        if !self.fields.is_empty() {
            entry["fields"] = json!(self.fields);
        }
        if !self.files.is_empty() {
            entry["files"] = json!(self.files);
        }
        entry
    }
}

/// One attached-field answer: `{label, value}` like a question answer; number
/// fields also carry their unit and fold it into the label (`5 天`).
fn field_answer_entry(field: &AskUserQuestion, submitted: &str) -> Value {
    let (label, value) = field.answer_pair(submitted);
    let mut entry = json!({ "label": label, "value": value });
    if field.kind == AskUserKind::Number {
        if let Some(unit) = field.unit.as_deref() {
            entry["label"] = json!(format!("{label} {unit}"));
            entry["unit"] = json!(unit);
        }
    }
    entry
}

/// One attached file, shaped like the composer's attachment entry: `ref` for
/// `media_understand`, `attachment_id` matching the stored file's short id, and
/// `path` for the model's own file tools (and for `MEDIA:` replies).
/// One answered-file entry: the same shape `session_search` and the composer
/// manifest give the model. The card already carries the metadata the composer
/// carries (`kind` / `mimeType` / `storageRelPath`); only a card that predates
/// those fields falls back to reading the stored file.
fn file_entry(conversation_id: &str, file: crate::tools::ask_user::AskUserFile) -> Value {
    let rel = file
        .storage_rel_path
        .as_deref()
        .map(str::trim)
        .filter(|rel| !rel.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            file.ref_uri
                .trim()
                .strip_prefix("pointer-media://")
                .unwrap_or_else(|| file.ref_uri.trim())
                .trim_start_matches('/')
                .to_string()
        });
    let id = file
        .attachment_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(|| crate::media::store::short_attachment_id_from_sandbox_rel(&rel));
    if file.kind.is_none() && file.mime_type.is_none() {
        if let Some(id) = id.as_deref() {
            if let Ok(Some(att)) = crate::media::manager::AttachmentManager::new()
                .and_then(|manager| manager.find_by_id(conversation_id, id))
            {
                return crate::media::manifest::attachment_summary_json(&att);
            }
        }
    }
    let att = crate::models::MediaAttachment {
        id: id.unwrap_or_default(),
        kind: file.kind.unwrap_or_default(),
        mime_type: file.mime_type.unwrap_or_default(),
        file_name: file.name,
        size_bytes: file.size_bytes,
        storage_rel_path: Some(rel),
        content_base64: None,
        derived_text: None,
        local_abs_path: None,
        remote_url: None,
        oss_object_key: None,
    };
    crate::media::manifest::attachment_summary_json(&att)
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

    fn ask_call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            name: "ask_user".into(),
            arguments: String::new(),
            status: "running".into(),
            result: None,
            error: None,
            duration_ms: None,
            risk_level: None,
            display_label: None,
            resolved_arguments: None,
            display_summary: None,
        }
    }

    fn one_question(timeout: serde_json::Value) -> serde_json::Value {
        json!({
            "questions": [{ "id": "Q1", "title": "经费项目", "kind": "string" }],
            "timeout_secs": timeout
        })
    }

    #[tokio::test]
    async fn timeout_defers_the_run_instead_of_letting_the_model_guess() {
        // The regression: the timeout result used to be an ordinary successful
        // tool result, so whether the run stopped depended on the model obeying
        // the prompt. Now the timeout itself ends the run.
        let _data = crate::test_support::isolate_app_data_dir();
        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-timeout", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-timeout");

        let exec = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            one_question(json!(1)),
            &cancel,
            &None,
            "conv-ask-timeout",
            "msg-1",
            "/tmp",
            &deferred,
        )
        .await
        .unwrap();

        assert!(
            deferred.load(Ordering::Relaxed),
            "超时后本轮必须结束，而不是把「停不停」交给模型自觉"
        );
        let value: Value = serde_json::from_str(&exec.0).unwrap();
        assert_eq!(value["timed_out"], true, "卡片靠这个字段显示超时态");
        assert!(exec.1, "超时仍是成功返回，卡片要能正常渲染");
        assert!(
            state.ask_user_pending.lock().is_empty(),
            "超时后要摘掉 waiter，否则答案回来会投进一个没人等的槽位"
        );
    }

    #[tokio::test]
    async fn non_blocking_ask_still_leaves_the_run_alone() {        // `timeout_secs: 0` is a deliberate "ask and go" — it must keep running
        // the turn, otherwise the model could never do anything after asking.
        let _data = crate::test_support::isolate_app_data_dir();
        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-async", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-async");

        let exec = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            one_question(json!(0)),
            &cancel,
            &None,
            "conv-ask-async",
            "msg-1",
            "/tmp",
            &deferred,
        )
        .await
        .unwrap();

        assert!(
            !deferred.load(Ordering::Relaxed),
            "timeout_secs: 0 是主动放弃等待，不该顺带结束本轮"
        );
        let value: Value = serde_json::from_str(&exec.0).unwrap();
        assert_eq!(value["status"], "asked");
    }

    /// `file` 必须按当前会话环境读取：guest workspace 路径在宿主上不存在。
    #[tokio::test]
    async fn file_payload_reads_through_the_bound_session_env() {
        let _data = crate::test_support::isolate_app_data_dir();
        let host = tempfile::tempdir().unwrap();
        let env = crate::test_support::GuestMappedEnv::new(host.path());
        let workspace = env.workspace_guest().to_string_lossy().into_owned();
        let host_ws = host.path().join(".pointer/workspaces/demo");
        std::fs::create_dir_all(&host_ws).unwrap();
        std::fs::write(
            host_ws.join("ask.json"),
            r#"{"questions":[{"id":"M1","title":"会话内卡片","kind":"string"}]}"#,
        )
        .unwrap();
        let _env = crate::env::EnvironmentGuard::enter(
            env.into_session("user-1", "conv-ask-file"),
        );
        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-file", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-file");

        let exec = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            json!({ "file": "ask.json", "timeout_secs": 0 }),
            &cancel,
            &None,
            "conv-ask-file",
            "msg-1",
            &workspace,
            &deferred,
        )
        .await
        .unwrap();

        let value: Value = serde_json::from_str(&exec.0).unwrap();
        assert_eq!(value["status"], "asked", "{value}");
        assert_eq!(value["pending"][0]["title"], "会话内卡片");
    }

    /// A card whose option *is* the upload action ("上传材料").
    fn upload_questions() -> serde_json::Value {
        json!({
            "questions": [
                { "id": "Q1", "title": "差旅费 · 缺高铁票", "kind": "enum",
                  "options": [
                      { "label": "上传材料", "value": "upload", "opens_upload": true },
                      { "label": "已知晓", "value": "ack" }
                  ] },
                { "id": "Q2", "title": "会议费 · 缺会议通知", "kind": "enum",
                  "options": [
                      { "label": "上传材料", "value": "upload", "opens_upload": true },
                      { "label": "已知晓", "value": "ack" }
                  ] }
            ]
        })
    }

    fn attached(name: &str) -> crate::tools::ask_user::AskUserFile {
        crate::tools::ask_user::AskUserFile {
            question_id: "Q1".into(),
            name: name.into(),
            size_bytes: 980,
            ref_uri: "pointer-media://data:attachments/conv-ask-files/65616119307b_a.pdf".into(),
            attachment_id: None,
            // The card infers these at upload time, exactly like the composer.
            kind: Some("document".into()),
            mime_type: Some("application/pdf".into()),
            storage_rel_path: Some("data:attachments/conv-ask-files/65616119307b_a.pdf".into()),
        }
    }

    /// Answer while the ask is blocked, then hand the two halves to `join!`.
    async fn answer(
        state: &AppState,
        conversation_id: &str,
        tool_call_id: &str,
        submission: crate::tools::ask_user::AskUserSubmission,
    ) {
        for _ in 0..500 {
            let registered = state
                .ask_user_pending
                .lock()
                .get(&crate::chat_service::app_state::wait_scope(conversation_id))
                .map(|bucket| bucket.contains_key(tool_call_id))
                .unwrap_or(false);
            if registered {
                state.submit_ask_user(conversation_id, tool_call_id, submission);
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("ask_user 没有登记 waiter");
    }

    #[tokio::test]
    async fn attached_files_come_back_keyed_by_their_question() {
        let _data = crate::test_support::isolate_app_data_dir();
        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-files", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-files");

        let run = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            upload_questions(),
            &cancel,
            &None,
            "conv-ask-files",
            "msg-1",
            "/tmp",
            &deferred,
        );
        let reply = answer(
            &state,
            "conv-ask-files",
            "call-files",
            crate::tools::ask_user::AskUserSubmission {
                selected: vec!["Q1=upload".into()],
                files: vec![attached("车票-0513.pdf")],
            },
        );
        let (exec, ()) = tokio::join!(run, reply);
        let value: Value = serde_json::from_str(&exec.unwrap().0).unwrap();

        assert_eq!(value["answers"]["Q1"]["value"], "upload");
        assert_eq!(
            value["answers"]["Q1"]["files"][0]["fileName"], "车票-0513.pdf",
            "文件要跟它那一题的答案放在一起，模型不用跨两个键拼"
        );
        assert_eq!(value["answers"]["Q1"]["files"][0]["sizeBytes"], 980);
        assert_eq!(
            value["answers"]["Q1"]["files"][0]["attachmentId"], "65616119307b",
            "attachmentId 与落盘文件名的短 id 一致，和对话框附件同一个句柄"
        );
        assert_eq!(
            value["answers"]["Q1"]["files"][0]["ref"],
            "pointer-media://data:attachments/conv-ask-files/65616119307b_a.pdf"
        );
        // `localPath` 需要真实执行环境才能解析；能解析时必须指向同一个文件。
        if let Some(path) = value["answers"]["Q1"]["files"][0]["localPath"].as_str() {
            assert!(path.ends_with("65616119307b_a.pdf"), "localPath 指向附件本身: {path}");
        }
        assert!(
            value["answers"]["Q2"].get("files").is_none(),
            "没传文件的题不该出现空的 files 条目"
        );
        assert!(
            value.get("files").is_none(),
            "顶层不再有 files：附件都进了各自那一题"
        );
        assert!(
            value["unanswered"].as_array().unwrap().contains(&json!("Q2")),
            "只答了一题，另一题仍算未答"
        );
    }

    /// 多选：选项收集成数组，文件仍然挂在这一题下面，形状和单选同一个对象。
    #[tokio::test]
    async fn multi_select_keeps_picks_as_arrays_beside_files() {
        let _data = crate::test_support::isolate_app_data_dir();
        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-multi", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-multi-files");
        let args = json!({
            "questions": [{
                "id": "Q1",
                "title": "要补哪些材料",
                "kind": "enum",
                "multi_select": true,
                "options": [
                    { "label": "发票", "value": "inv" },
                    { "label": "行程单", "value": "trip" }
                ]
            }]
        });

        let run = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            args,
            &cancel,
            &None,
            "conv-ask-multi",
            "msg-1",
            "/tmp",
            &deferred,
        );
        let reply = answer(
            &state,
            "conv-ask-multi",
            "call-multi-files",
            crate::tools::ask_user::AskUserSubmission {
                selected: vec!["Q1=inv".into(), "Q1=trip".into()],
                files: vec![attached("车票-0513.pdf")],
            },
        );
        let (exec, ()) = tokio::join!(run, reply);
        let value: Value = serde_json::from_str(&exec.unwrap().0).unwrap();

        assert_eq!(value["answers"]["Q1"]["value"], json!(["inv", "trip"]));
        assert_eq!(value["answers"]["Q1"]["label"], json!(["发票", "行程单"]));
        assert_eq!(value["answers"]["Q1"]["files"][0]["fileName"], "车票-0513.pdf");
    }

    #[tokio::test]
    async fn a_file_alone_is_a_valid_answer() {
        // The paperclip path lets the user attach without picking an option.
        // Rejecting that submit would strand the files they just uploaded.
        let _data = crate::test_support::isolate_app_data_dir();
        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-only-files", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-only-files");

        let run = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            upload_questions(),
            &cancel,
            &None,
            "conv-ask-only-files",
            "msg-1",
            "/tmp",
            &deferred,
        );
        let reply = answer(
            &state,
            "conv-ask-only-files",
            "call-only-files",
            crate::tools::ask_user::AskUserSubmission {
                selected: Vec::new(),
                files: vec![attached("车票-0513.pdf")],
            },
        );
        let (exec, ()) = tokio::join!(run, reply);
        let value: Value = serde_json::from_str(&exec.unwrap().0).unwrap();

        assert_eq!(value["answers"]["Q1"]["files"][0]["fileName"], "车票-0513.pdf");
        assert!(
            value["answers"]["Q1"].get("value").is_none(),
            "没有选项就没有 label/value，只留 files"
        );
        assert!(
            !value["unanswered"].as_array().unwrap().contains(&json!("Q1")),
            "只传了文件的题不算未答"
        );
    }

    #[tokio::test]
    async fn an_answered_file_carries_the_same_fields_as_a_composer_attachment() {
        // The card infers kind/mime at upload time, exactly like the composer;
        // the answer echoes them without reading the attachment directory.
        let _data = crate::test_support::isolate_app_data_dir();

        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-summary", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-summary");
        let run = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            upload_questions(),
            &cancel,
            &None,
            "conv-ask-summary",
            "msg-1",
            "/tmp",
            &deferred,
        );
        let reply = answer(
            &state,
            "conv-ask-summary",
            "call-summary",
            crate::tools::ask_user::AskUserSubmission {
                selected: vec!["Q1=upload".into()],
                files: vec![attached("车票-0513.pdf")],
            },
        );
        let (exec, ()) = tokio::join!(run, reply);
        let value: Value = serde_json::from_str(&exec.unwrap().0).unwrap();
        let file = &value["answers"]["Q1"]["files"][0];

        assert_eq!(file["attachmentId"], "65616119307b");
        assert_eq!(file["fileName"], "车票-0513.pdf");
        assert_eq!(file["kind"], "document");
        assert_eq!(file["mimeType"], "application/pdf");
        assert_eq!(file["sizeBytes"], 980);
        assert!(
            file["ref"].as_str().unwrap_or("").starts_with("pointer-media://"),
            "ref 与对话框附件同一形态"
        );
        assert!(file.get("sandboxPath").is_none(), "sandboxPath 已移除");
    }

    #[tokio::test]
    async fn a_card_without_metadata_still_reads_the_stored_file() {
        // A card that predates kind/mimeType only sends name/size/ref; rebuild
        // the rest from the stored file instead of echoing empty fields.
        let _data = crate::test_support::isolate_app_data_dir();
        let src_dir = std::env::temp_dir().join(format!("ask-legacy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("车票-0513.pdf");
        std::fs::write(&src, b"pdf-bytes").unwrap();
        let rel =
            crate::media::store::save_attachment_from_path("conv-ask-legacy", &src, "车票-0513.pdf")
                .expect("附件落盘");

        let state = AppState::new();
        let stream = crate::models::ChatStreamSender::unbound("conv-ask-legacy", "user-1");
        let cancel = CancellationToken::new();
        let deferred = AtomicBool::new(false);
        let tc = ask_call("call-legacy");
        let run = dispatch_ask_user(
            &stream,
            &state,
            &tc,
            upload_questions(),
            &cancel,
            &None,
            "conv-ask-legacy",
            "msg-1",
            "/tmp",
            &deferred,
        );
        let reply = answer(
            &state,
            "conv-ask-legacy",
            "call-legacy",
            crate::tools::ask_user::AskUserSubmission {
                selected: vec!["Q1=upload".into()],
                files: vec![crate::tools::ask_user::AskUserFile {
                    question_id: "Q1".into(),
                    name: "车票-0513.pdf".into(),
                    size_bytes: 9,
                    ref_uri: format!("pointer-media://{rel}"),
                    attachment_id: None,
                    kind: None,
                    mime_type: None,
                    storage_rel_path: None,
                }],
            },
        );
        let (exec, ()) = tokio::join!(run, reply);
        let value: Value = serde_json::from_str(&exec.unwrap().0).unwrap();
        let file = &value["answers"]["Q1"]["files"][0];

        assert_eq!(file["kind"], "document", "从落盘文件重建类型");
        assert_eq!(file["mimeType"], "application/pdf");
        assert_eq!(file["sizeBytes"], 9);
        assert_eq!(
            file["attachmentId"].as_str().unwrap_or("").len(),
            12,
            "短 id 仍从落盘文件名推出"
        );

        let _ = std::fs::remove_dir_all(&src_dir);
    }

    fn subsidy_args() -> AskUserArgs {
        parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "差旅补贴与用车", "kind": "enum",
                "options": [
                    {
                        "label": "申请补贴", "value": "apply_subsidy",
                        "fields": [
                            { "id": "days", "title": "申请天数", "kind": "number", "unit": "天", "default": 5 },
                            { "id": "dispatch", "title": "是否派车", "kind": "boolean", "default": false },
                            { "id": "note", "title": "备注", "kind": "string" }
                        ]
                    },
                    { "label": "不申请", "value": "none" }
                ]
            }]
        }))
        .unwrap()
    }

    fn answers_json(args: &AskUserArgs, selected: Vec<&str>) -> Value {
        let slots =
            assemble_answer_slots(args, selected.into_iter().map(str::to_string).collect())
                .unwrap();
        let by_question: serde_json::Map<String, Value> = slots
            .into_iter()
            .map(|(id, slot)| (id, slot.into_value()))
            .collect();
        json!({ "answers": by_question })
    }

    #[test]
    fn option_fields_assemble_under_their_question() {
        let value = answers_json(
            &subsidy_args(),
            vec!["Q1=apply_subsidy", "Q1.days=3", "Q1.dispatch=是", "Q1.note=带同事"],
        );
        let answer = &value["answers"]["Q1"];
        assert_eq!(answer["label"], "申请补贴");
        assert_eq!(answer["value"], "apply_subsidy");
        assert_eq!(answer["fields"]["days"]["label"], "3 天");
        assert_eq!(answer["fields"]["days"]["value"], "3");
        assert_eq!(answer["fields"]["days"]["unit"], "天");
        assert_eq!(answer["fields"]["dispatch"]["label"], "是");
        assert_eq!(answer["fields"]["dispatch"]["value"], "是");
        assert_eq!(answer["fields"]["note"]["value"], "带同事");
    }

    #[test]
    fn omitted_fields_fall_back_to_their_defaults() {
        let value = answers_json(&subsidy_args(), vec!["Q1=apply_subsidy"]);
        let fields = &value["answers"]["Q1"]["fields"];
        assert_eq!(fields["days"]["label"], "5 天");
        assert_eq!(fields["days"]["value"], "5");
        assert_eq!(fields["dispatch"]["value"], "否");
        assert!(
            fields.get("note").is_none(),
            "no default means the field stays unanswered"
        );
    }

    #[test]
    fn options_without_fields_carry_no_fields_map() {
        let value = answers_json(&subsidy_args(), vec!["Q1=none"]);
        assert!(value["answers"]["Q1"].get("fields").is_none());
    }

    #[test]
    fn field_entries_need_the_option_that_declares_them() {
        let args = subsidy_args();
        assert!(
            assemble_answer_slots(&args, vec!["Q1=none".into(), "Q1.days=3".into()]).is_err(),
            "a field not declared by the picked option is rejected"
        );
        assert!(
            assemble_answer_slots(&args, vec!["Q1.days=3".into()]).is_err(),
            "a field without its question answer is rejected"
        );
        assert!(
            assemble_answer_slots(&args, vec!["Q1=apply_subsidy".into(), "Q1.nope=1".into()])
                .is_err(),
            "an unknown field id is rejected"
        );
    }
}

