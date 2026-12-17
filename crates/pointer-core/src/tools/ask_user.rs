//! Interactive user-choice tool registration and argument validation.

use crate::tools::{parallel::ToolConflictClass, ToolEntry, ToolHandler, ToolRegistry};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

const DOC_SOURCE: &str = "tools/prompts/ask_user.md";
const DOC: &str = include_str!("prompts/ask_user.md");

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserOption {
    pub label: String,
    /// Machine value carried back with the answer. Defaults to `label` when
    /// omitted, so plain option lists need no extra field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Picking this option opens the file picker instead of only recording the
    /// choice: the option *is* the upload action ("上传材料"), so a separate
    /// paperclip next to it would be two entries for one thing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opens_upload: bool,
    /// Extra controls shown after picking this option ("附带属性"): number /
    /// boolean / enum / string / date. Same shape as a question, one level only
    /// (a field's options cannot carry fields of their own).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<AskUserQuestion>,
}

impl AskUserOption {
    /// What the answer carries: `value` when set, otherwise the label.
    pub fn answer_value(&self) -> &str {
        self.value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&self.label)
    }
}

/// What kind of input a question wants. Everything is a flat primitive so the
/// answer is always a string on the wire; `kind` only decides which control the
/// card renders.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AskUserKind {
    /// Pick from `options` (radio when single, checkboxes when `multi_select`).
    #[default]
    Enum,
    /// Free text.
    String,
    /// Numeric input; `unit` is shown next to the box.
    Number,
    /// Yes / no.
    Boolean,
    /// Date picker (`YYYY-MM-DD`).
    Date,
}

/// A card may carry a whole pending list; the limit only guards runaway input.
const MAX_QUESTIONS: usize = 50;

/// 选项数量的硬边界。
///
/// 下限只挡「一项都没有」：选项是界面上的按钮，不是可答集合的白名单——答案允许
/// 任意文本（见 `validate_answers`），`allow_other` 的题本来就有输入框这条路。
/// 所以「一个选项 + 输入框」是完整的一题，不该为了凑够两个按钮补一句「稍后处理」。
const MIN_OPTIONS: usize = 1;
const MAX_OPTIONS: usize = 6;

/// 选项附带属性（fields）的数量上限。
const MAX_OPTION_FIELDS: usize = 6;

/// One question inside a multi-question ask.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserQuestion {
    /// Stable id, echoed back as the answer key (`M1`, `M3`, …).
    #[serde(default)]
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: AskUserKind,
    #[serde(default)]
    pub options: Vec<AskUserOption>,
    #[serde(default)]
    pub multi_select: bool,
    /// Enum questions accept free text unless this is explicitly `false`.
    #[serde(default = "default_true")]
    pub allow_other: bool,
    /// Shown as a pre-filled value; the user may change or clear it.
    ///
    /// Deliberately untyped so every control can carry one: a string for text /
    /// date / an option's value or label, a 1-based number for an option index,
    /// a boolean for `kind: boolean`, or an array for `multi_select`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Suffix for `kind: number` (`元/天`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Grey hint inside this question's free-form box: `kind: string` / `number`
    /// and an `enum`'s "other" input. `boolean` has no box; a native date input
    /// drops placeholders, so `kind: date` ignores it. Blank is treated as unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Long-form explanation kept behind a toggle. The title (and `intro`) are
    /// supposed to be enough; this is the escape hatch for the rare question
    /// that cannot be made clear in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Allow attaching files to this question. The card shows a paperclip only
    /// when no option already declares `opens_upload` — one entry per question.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_upload: bool,
}

impl AskUserQuestion {
    /// Whether this question can take files at all.
    pub fn accepts_files(&self) -> bool {
        self.allow_upload || self.options.iter().any(|option| option.opens_upload)
    }

    /// True when the paperclip is the only way in (no option opens the picker).
    pub fn needs_paperclip(&self) -> bool {
        self.allow_upload && !self.options.iter().any(|option| option.opens_upload)
    }

    /// Answers are optional unless the caller marks the question required:
    /// partial submits are the norm for a multi-item confirmation card.
    pub fn is_answered(&self, value: &str) -> bool {
        !value.trim().is_empty()
    }

    /// Resolve a submitted value (machine value or label) to the option it names.
    pub fn option_for(&self, submitted: &str) -> Option<&AskUserOption> {
        let needle = submitted.trim();
        self.options
            .iter()
            .find(|option| option.answer_value() == needle)
            .or_else(|| {
                self.options
                    .iter()
                    .find(|option| option.label.eq_ignore_ascii_case(needle))
            })
    }

    /// `(label, value)` for one submitted answer to this control. Enum resolves
    /// option labels, boolean folds the usual 是/否 spellings, free text comes
    /// back as-is. Used by option `fields` (附带属性).
    pub fn answer_pair(&self, submitted: &str) -> (String, String) {
        let text = submitted.trim();
        match self.kind {
            AskUserKind::Enum => match self.option_for(text) {
                Some(option) => (option.label.clone(), option.answer_value().to_string()),
                None => (text.to_string(), text.to_string()),
            },
            AskUserKind::Boolean => {
                let label = bool_label_from_text(text).unwrap_or(text);
                (label.to_string(), label.to_string())
            }
            _ => (text.to_string(), text.to_string()),
        }
    }

    /// Default answer text for an omitted field, taken from its resolved
    /// `default` (parse_args already canonicalized it).
    pub fn default_answer(&self) -> Option<String> {
        match self.default.as_ref()? {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(flag) => Some(bool_label(*flag).to_string()),
            _ => None,
        }
    }
}

/// One file the user attached to a question. The bytes already live in the
/// conversation's attachment store; this is only the reference the model gets.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AskUserFile {
    /// Which question this file answers.
    #[serde(default)]
    pub question_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub size_bytes: u64,
    /// `pointer-media://…` reference. This is the handle the model passes to
    /// `media_understand`: these files never enter a chat message, so no
    /// attachment manifest entry exists for them.
    #[serde(default)]
    pub ref_uri: String,
    /// Short id of the stored file (`<id>_<name>`), the same handle composer
    /// attachments carry as `attachmentId`. The attachment directory is the
    /// record for these files, so `media_understand` resolves the id by
    /// scanning it instead of a message row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
    /// File type the card inferred (`image` / `document` / ...), the same value
    /// a composer attachment carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// MIME type the card inferred: `File.type` on web, extension on desktop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Stored relative path (`data:attachments/<conv>/<id>_<name>`) — the value
    /// the attachment summary turns into `storageRelPath` + `ref`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_rel_path: Option<String>,
}

/// What the card sends back: the selected answers plus any attached files.
///
/// Files ride alongside `selected` rather than inside it because the answer
/// channel is `id=value` strings — a path containing `=` would be truncated by
/// that split, and the model needs "which question" separate from "which file".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AskUserSubmission {
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub files: Vec<AskUserFile>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct AskUserArgs {
    /// Card heading. Falls back to the legacy `question` or a default label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Markdown shown above / below the questions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intro: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outro: Option<String>,
    /// Whole ask lives in a file: relative path or attachment id. Resolved by
    /// the runtime before parsing; the file carries every other field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Legacy single-question shape. Kept so existing callers and stored
    /// transcripts keep working; folded into `questions` by `parse_args`.
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub options: Vec<AskUserOption>,
    #[serde(default)]
    pub multi_select: bool,
    /// How long the tool blocks waiting for an answer.
    ///
    /// - omitted → per-channel default (IM 600s, desktop waits until the user
    ///   answers or the turn is cancelled)
    /// - `0` → do not block at all: return `status: "asked"` immediately and
    ///   let the turn end. The user answers whenever they want, and that reply
    ///   arrives as a normal user message on a later turn.
    /// - `N` → block at most N seconds, then return `timed_out: true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// The only question shape. A single question is an array of one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<AskUserQuestion>,
}

impl AskUserArgs {
    /// Flattened view of what will be asked, for the tool result and the IM
    /// fallback text. Legacy single-question callers become one entry.
    pub fn items(&self) -> Vec<(String, String)> {
        self.questions
            .iter()
            .map(|q| (q.id.clone(), q.title.clone()))
            .collect()
    }

    /// Card heading: explicit `title`, else the legacy `question`, else none.
    pub fn heading(&self) -> Option<String> {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let legacy = self.question.trim();
                (!legacy.is_empty()).then(|| legacy.to_string())
            })
    }
}

/// Models sometimes stringify nested JSON (`options: "[{...}]"`). Coerce to an
/// array before typed deserialize. Trailing junk after a balanced `[...]` is ignored.
/// Expand an `ask_user` payload that carries `file` instead of inline fields.
///
/// The question card is drawn from the tool call's arguments, which are emitted
/// before the tool runs. Resolving here — while the arguments are still ours to
/// rewrite — keeps what the UI receives and what the tool executes identical.
/// Returns `None` when the payload has no `file` to expand.
pub fn expand_file_args(
    value: &Value,
    env: &dyn crate::env::Environment,
    workspace_root: &str,
) -> Result<Option<Value>> {
    let Some(spec) = value
        .get("file")
        .and_then(|item| item.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        return Ok(None);
    };
    let mut loaded = load_ask_file(spec, env, workspace_root)?;
    // The timeout is a runtime knob, not content: the outer call wins.
    if let Some(timeout) = value.get("timeout_secs") {
        loaded["timeout_secs"] = timeout.clone();
    }
    Ok(Some(loaded))
}

/// The spec is either a path (absolute, or relative to the workspace root) or an
/// attachment id, which resolves to `<workspace>/attachments/<id>_<name>`.
fn load_ask_file(
    spec: &str,
    env: &dyn crate::env::Environment,
    workspace_root: &str,
) -> Result<Value> {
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
            .map_err(|e| anyhow!("ask_user: 附件目录不可读 {spec}: {e}"))?;
        entries
            .into_iter()
            .find(|entry| entry.name.starts_with(&prefix))
            .map(|entry| entry.path)
            .ok_or_else(|| anyhow!("ask_user: 附件未找到 {spec}"))?
    };
    let text = env
        .read_to_string(&path)
        .map_err(|e| anyhow!("ask_user: 内容文件读取失败 {}: {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| anyhow!("ask_user: 内容文件解析失败 {}: {e}", path.display()))
}

fn coerce_options_field(mut value: Value) -> Result<Value> {
    let Some(obj) = value.as_object_mut() else {
        return Ok(value);
    };
    let Some(raw) = obj.get("options").cloned() else {
        return Ok(value);
    };
    if raw.is_array() {
        return Ok(value);
    }
    let Some(s) = raw.as_str() else {
        return Err(anyhow!(
            "ask_user.options 必须是对象数组，不能是 {}",
            value_type_name(&raw)
        ));
    };
    let trimmed = s.trim();
    let parsed = if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        v
    } else if let Some(slice) = extract_balanced_json_array(trimmed) {
        serde_json::from_str::<Value>(slice)
            .map_err(|e| anyhow!("ask_user.options 字符串无法解析为 JSON 数组: {e}"))?
    } else {
        return Err(anyhow!(
            "ask_user.options 必须是对象数组；收到的是无法解析的字符串"
        ));
    };
    if !parsed.is_array() {
        return Err(anyhow!(
            "ask_user.options 必须是对象数组，字符串解析结果是 {}",
            value_type_name(&parsed)
        ));
    }
    log::info!(
        "ask_user: coerced stringified options to array (len={})",
        parsed.as_array().map(|a| a.len()).unwrap_or(0)
    );
    obj.insert("options".into(), parsed);
    Ok(value)
}

fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// First balanced JSON array slice, respecting string escapes (tolerates trailing junk).
fn extract_balanced_json_array(s: &str) -> Option<&str> {
    let start = s.find('[')?;
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape = false;
    for i in start..bytes.len() {
        let c = bytes[i] as char;
        if in_string {
            if escape {
                escape = false;
                continue;
            }
            if c == '\\' {
                escape = true;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

pub fn parse_args(value: Value) -> Result<AskUserArgs> {
    let value = coerce_options_field(value)?;
    let mut args: AskUserArgs =
        serde_json::from_value(value).map_err(|e| anyhow!("ask_user 参数无效: {e}"))?;

    args.title = normalize_text(args.title);
    args.intro = normalize_text(args.intro);
    args.outro = normalize_text(args.outro);
    args.file = normalize_text(args.file);
    args.question = args.question.trim().to_string();

    // Legacy single-question callers fold into the one shape: a question is
    // always an entry in `questions`, even when there is only one.
    if args.questions.is_empty() && !args.question.is_empty() {
        args.questions.push(AskUserQuestion {
            id: "Q1".to_string(),
            title: args.question.clone(),
            kind: AskUserKind::Enum,
            options: std::mem::take(&mut args.options),
            multi_select: args.multi_select,
            allow_other: true,
            default: None,
            unit: None,
            placeholder: None,
            detail: None,
            allow_upload: false,
        });
    }

    if args.questions.is_empty() {
        return Err(anyhow!("ask_user 需要至少一个问题（questions）"));
    }
    if args.questions.len() > MAX_QUESTIONS {
        return Err(anyhow!(
            "ask_user.questions 最多 {MAX_QUESTIONS} 个问题"
        ));
    }

    let mut seen: Vec<String> = Vec::new();
    for (index, question) in args.questions.iter_mut().enumerate() {
        question.title = question.title.trim().to_string();
        if question.title.is_empty() {
            return Err(anyhow!("ask_user.questions[{index}].title 不能为空"));
        }
        question.id = question.id.trim().to_string();
        if question.id.is_empty() {
            question.id = format!("Q{}", index + 1);
        }
        if seen.contains(&question.id) {
            return Err(anyhow!("ask_user.questions 的 id 不能重复: {}", question.id));
        }
        seen.push(question.id.clone());
        normalize_question_body(question, &format!("questions[{index}]"), true)?;
    }
    Ok(args)
}

/// Normalize and validate one question body (title/id already handled by the
/// caller). `allow_fields` is true only at the top level: an option's `fields`
/// reuse the question shape but must not nest another level of fields.
fn normalize_question_body(
    question: &mut AskUserQuestion,
    path: &str,
    allow_fields: bool,
) -> Result<()> {
    question.detail = normalize_text(question.detail.take());
    question.unit = normalize_text(question.unit.take());
    question.placeholder = normalize_text(question.placeholder.take());

    if question.kind == AskUserKind::Enum {
        normalize_options(&mut question.options)?;
        if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&question.options.len()) {
            return Err(anyhow!(
                "ask_user.{path}.options 必须包含 {MIN_OPTIONS} 到 {MAX_OPTIONS} 个选项"
            ));
        }
        // Duplicate machine values make the answer map ambiguous.
        let mut values: Vec<String> = Vec::new();
        for option in &question.options {
            let value = option.answer_value().to_string();
            if values.contains(&value) {
                return Err(anyhow!("ask_user.{path} 的选项值重复: {value}"));
            }
            values.push(value);
        }
        for (option_index, option) in question.options.iter_mut().enumerate() {
            if option.fields.is_empty() {
                continue;
            }
            if !allow_fields {
                return Err(anyhow!(
                    "ask_user.{path}.options[{option_index}].fields 不支持再嵌套属性"
                ));
            }
            if question.multi_select {
                return Err(anyhow!(
                    "ask_user.{path} 是多选题，选项不能带 fields"
                ));
            }
            if option.opens_upload {
                return Err(anyhow!(
                    "ask_user.{path}.options[{option_index}] 是上传选项，不能带 fields"
                ));
            }
            if option.fields.len() > MAX_OPTION_FIELDS {
                return Err(anyhow!(
                    "ask_user.{path}.options[{option_index}].fields 最多 {MAX_OPTION_FIELDS} 个属性"
                ));
            }
            let mut field_ids: Vec<String> = Vec::new();
            for (field_index, field) in option.fields.iter_mut().enumerate() {
                let field_path = format!("{path}.options[{option_index}].fields[{field_index}]");
                field.title = field.title.trim().to_string();
                if field.title.is_empty() {
                    return Err(anyhow!("ask_user.{field_path}.title 不能为空"));
                }
                field.id = field.id.trim().to_string();
                if field.id.is_empty() {
                    field.id = format!("F{}", field_index + 1);
                }
                if field_ids.contains(&field.id) {
                    return Err(anyhow!(
                        "ask_user.{path}.options[{option_index}].fields 的 id 不能重复: {}",
                        field.id
                    ));
                }
                field_ids.push(field.id.clone());
                // Attributes are inputs only: no upload, no nested fields.
                field.allow_upload = false;
                normalize_question_body(field, &field_path, false)?;
                for nested in field.options.iter_mut() {
                    nested.opens_upload = false;
                }
            }
        }
    } else {
        // Non-enum kinds take no options; drop anything the model added.
        question.options.clear();
        question.multi_select = false;
        question.allow_other = false;
    }

    // Resolve last: an index only means something once the option list has
    // been trimmed, validated and de-duplicated.
    let resolved = resolve_default(question);
    question.default = resolved;
    Ok(())
}

fn normalize_text(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// Canonical form of `default`, resolved against the question's own options.
///
/// `None` means "no usable default": an out-of-range index or a label that
/// matches nothing is dropped instead of failing the card. A prefill is a
/// convenience, not a contract, and one typo should not cost the whole ask.
fn resolve_default(question: &AskUserQuestion) -> Option<Value> {
    let raw = question.default.as_ref()?;
    match question.kind {
        AskUserKind::Enum => {
            let picked: Vec<String> = match raw {
                Value::Array(items) => items.iter().filter_map(|item| enum_pick(question, item)).fold(
                    Vec::new(),
                    |mut acc, value| {
                        if !acc.contains(&value) {
                            acc.push(value);
                        }
                        acc
                    },
                ),
                single => enum_pick(question, single).into_iter().collect(),
            };
            if picked.is_empty() {
                return None;
            }
            if question.multi_select {
                Some(Value::Array(picked.into_iter().map(Value::String).collect()))
            } else {
                picked.into_iter().next().map(Value::String)
            }
        }
        AskUserKind::Boolean => match raw {
            Value::Bool(flag) => Some(Value::String(bool_label(*flag).to_string())),
            Value::String(text) => {
                bool_label_from_text(text).map(|label| Value::String(label.to_string()))
            }
            _ => None,
        },
        AskUserKind::Number => match raw {
            Value::Number(number) => Some(Value::Number(number.clone())),
            Value::String(text) => normalize_text(Some(text.clone())).map(Value::String),
            _ => None,
        },
        AskUserKind::String | AskUserKind::Date => match raw {
            Value::String(text) => normalize_text(Some(text.clone())).map(Value::String),
            Value::Number(number) => Some(Value::String(number.to_string())),
            Value::Bool(flag) => Some(Value::String(flag.to_string())),
            _ => None,
        },
    }
}

/// One element of a `default`: an option's value/label, or a 1-based index.
fn enum_pick(question: &AskUserQuestion, raw: &Value) -> Option<String> {
    let by_index = |index: i64| -> Option<String> {
        if index < 1 {
            return None;
        }
        question
            .options
            .get((index - 1) as usize)
            .map(|option| option.answer_value().to_string())
    };
    match raw {
        Value::Number(number) => by_index(number.as_i64()?),
        Value::String(text) => {
            let needle = text.trim();
            if needle.is_empty() {
                return None;
            }
            if let Some(option) = question.option_for(needle) {
                return Some(option.answer_value().to_string());
            }
            // A bare integer is an index only when no option claims that text.
            by_index(needle.parse().ok()?)
        }
        _ => None,
    }
}

/// The card draws `是` / `否`; accept the usual spellings of both.
fn bool_label(flag: bool) -> &'static str {
    if flag {
        "是"
    } else {
        "否"
    }
}

fn bool_label_from_text(text: &str) -> Option<&'static str> {
    match text.trim().to_lowercase().as_str() {
        "是" | "true" | "yes" | "y" | "1" => Some("是"),
        "否" | "false" | "no" | "n" | "0" => Some("否"),
        _ => None,
    }
}

fn normalize_options(options: &mut [AskUserOption]) -> Result<()> {
    for option in options.iter_mut() {
        option.label = option.label.trim().to_string();
        if option.label.is_empty() {
            return Err(anyhow!("ask_user 选项 label 不能为空"));
        }
    }
    Ok(())
}

pub fn register_all(reg: &ToolRegistry) {
    let handler: ToolHandler = Arc::new(|_ctx, _args| {
        Err(anyhow!(
            "ask_user is executed by the chat runtime, not synchronous invoke"
        ))
    });
    let question_schema = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string", "description": "Stable answer key, e.g. Q1." },
            "title": { "type": "string", "description": "One line: keep it within ~20 Chinese characters (≈35 Latin), anything longer is truncated on the card." },
            "kind": {
                "type": "string",
                "enum": ["enum", "string", "number", "boolean", "date"],
                "default": "enum"
            },
            "options": {
                "type": "array",
                "description": "For kind=enum only. One option is enough when the free-text box or an upload option is the other path.",
                "minItems": MIN_OPTIONS,
                "maxItems": MAX_OPTIONS,
                "items": {
                    "type": "object",
                    "properties": {
                        "label": { "type": "string", "description": "Text shown to the user." },
                        "value": { "type": "string", "description": "Machine value returned in the answer; defaults to label." },
                        "opens_upload": {
                            "type": "boolean",
                            "default": false,
                            "description": "Picking this option opens the file picker: the option IS the upload action. Use it for「上传材料」so the card needs no separate paperclip."
                        },
                        "fields": {
                            "type": "array",
                            "description": "Extra controls shown after picking this option (附带属性): e.g. limit (number, default 100) and compress (boolean, default false). Each field reuses the question shape (id / title / kind / options / unit / placeholder / default). Not allowed on opens_upload options or multi_select questions.",
                            "minItems": 1,
                            "maxItems": MAX_OPTION_FIELDS,
                            "items": { "$ref": "#/$defs/question" }
                        }
                    },
                    "required": ["label"],
                    "additionalProperties": false
                }
            },
            "multi_select": { "type": "boolean", "default": false },
            "allow_other": { "type": "boolean", "default": true, "description": "Enum only: let the user type an answer not in the list." },
            "default": {
                "description": "Prefilled value, never auto-submitted. enum: an option's value, its label, or a 1-based index (2 = the second option); multi_select: an array of those; number: a number; boolean: true/false; date: YYYY-MM-DD. Unresolvable values are ignored.",
                "oneOf": [
                    { "type": "string" },
                    { "type": "number" },
                    { "type": "boolean" },
                    { "type": "array", "maxItems": 6, "items": { "type": ["string", "number"] } }
                ]
            },
            "unit": { "type": "string", "description": "Suffix for kind=number." },
            "placeholder": {
                "type": "string",
                "description": "Grey hint inside the free-form box: kind=string / number, and the enum \"other\" input. Ignored for boolean and date (native date inputs drop placeholders). Blank = unset; a `default` wins because the box already shows a value."
            },
            "detail": { "type": "string", "description": "Long-form Markdown behind a details toggle: one question's explanation running longer than ~200 characters, or a list of more than 5 items. Shorter goes to intro; one sentence goes to title." },
            "allow_upload": {
                "type": "boolean",
                "default": false,
                "description": "Let the user attach files to this question. Shown as a paperclip only when no option sets opens_upload."
            }
        },
        "required": ["title"],
        "additionalProperties": false
    });
    let schema = json!({
        "$defs": { "question": question_schema },
        "type": "object",
        "properties": {
            "title": { "type": "string", "description": "Card heading, one short line." },
            "intro": { "type": "string", "description": "Markdown shown above the questions: explanations that fit in ~200 characters each. Anything longer belongs in that question's detail." },
            "outro": { "type": "string", "description": "Markdown shown below the questions." },
            "file": {
                "type": "string",
                "description": "Put the whole ask in a file (relative path or attachment id). Takes precedence over the inline fields."
            },
            "timeout_secs": {
                "type": "integer",
                "minimum": 0,
                "description": "Omit for the channel default; 0 asks without blocking (the run ends and the user answers later)."
            },
            "questions": {
                "type": "array",
                "description": "The questions to ask. A single question is an array of one.",
                "minItems": 1,
                "maxItems": 8,
                "items": { "$ref": "#/$defs/question" }
            }
        },
        "required": [],
        "additionalProperties": false
    });
    reg.register(
        ToolEntry::new("ask_user", DOC_SOURCE, "low", false, DOC, handler)
            .with_schema(schema)
            .with_parallel_metadata(false, ToolConflictClass::SerialOnly),
    );
}

#[cfg(test)]
mod tests {
    // 测试在宿主临时目录里造 spec 夹具（`std::env::temp_dir` + `std::fs`），
    // 不进入会话环境；用具名资源反而把被测的「读本地 spec 文件」路径换掉了。
    #![allow(clippy::disallowed_methods)]
    use super::*;

    #[test]
    fn parses_valid_options() {
        let args = parse_args(json!({
            "question": "Choose a database",
            "options": [{"label": "SQLite"}, {"label": "Postgres（共享服务器）"}]
        }))
        .unwrap();
        assert_eq!(args.questions.len(), 1, "legacy call folds into one question");
        assert_eq!(args.questions[0].options.len(), 2);
        assert!(!args.questions[0].multi_select);
    }

    #[test]
    fn rejects_empty_options() {
        // 下限只挡「一项都没有」。一项是合法的：另一条路是输入框或直接回消息。
        let new_shape = parse_args(json!({
            "questions": [{ "id": "Q1", "title": "Choose", "kind": "enum", "options": [] }]
        }))
        .unwrap_err();
        assert!(new_shape.to_string().contains("1 到 6"));

        let legacy = parse_args(json!({
            "question": "Choose",
            "options": []
        }))
        .unwrap_err();
        assert!(legacy.to_string().contains("1 到 6"));
    }

    #[test]
    fn coerces_stringified_options_array() {
        let args = parse_args(json!({
            "question": "Write back remark?",
            "options": "\n[{\"label\": \"Save only\"}, {\"label\": \"Skip\"}, {\"label\": \"Fix todos first\"}]\n"
        }))
        .unwrap();
        assert_eq!(args.questions[0].options.len(), 3);
        assert_eq!(args.questions[0].options[0].label, "Save only");
    }

    #[test]
    fn coerces_stringified_options_with_trailing_junk() {
        // Models sometimes emit an extra trailing `]` after a valid array.
        let raw = concat!(
            r#"[{"label": "仅保存签字意见，不送审"},"#,
            r#"{"label": "暂不写回"},"#,
            r#"{"label": "先处理送审前待办"}]}"#
        );
        let args = parse_args(json!({
            "question": "是否写回？",
            "options": raw
        }))
        .unwrap();
        assert_eq!(args.questions[0].options.len(), 3);
        assert_eq!(args.questions[0].options[0].label, "仅保存签字意见，不送审");
    }

    #[test]
    fn ask_user_is_inheritable_to_subagent() {
        let reg = ToolRegistry::new();
        register_all(&reg);
        assert!(
            reg.is_inheritable_to_subagent("ask_user"),
            "ask_user must survive retain_inheritable_subagent_tools for self forks"
        );
    }

    #[test]
    fn timeout_secs_is_optional_and_zero_is_kept() {
        let omitted = parse_args(json!({
            "question": "选哪个？",
            "options": [{ "label": "A" }, { "label": "B" }]
        }))
        .unwrap();
        assert_eq!(omitted.timeout_secs, None, "omitted means channel default");

        let zero = parse_args(json!({
            "question": "选哪个？",
            "options": [{ "label": "A" }, { "label": "B" }],
            "timeout_secs": 0
        }))
        .unwrap();
        assert_eq!(zero.timeout_secs, Some(0), "0 means ask then end the turn");

        let finite = parse_args(json!({
            "question": "选哪个？",
            "options": [{ "label": "A" }, { "label": "B" }],
            "timeout_secs": 30
        }))
        .unwrap();
        assert_eq!(finite.timeout_secs, Some(30));
    }

    /// The doc's JSON examples are the strongest signal the model gets about
    /// `timeout_secs` — it copies whatever the example shows. Hardcoding `0`
    /// there taught it to end every turn instead of waiting for the answer, so
    /// the examples must keep it out and leave the prose to explain it.
    #[test]
    fn doc_examples_do_not_hardcode_timeout_secs() {
        let fences: Vec<&str> = DOC.split("```json").skip(1).collect();
        assert!(!fences.is_empty(), "ask_user.md must keep its JSON examples");
        for fence in fences {
            let body = fence.split("```").next().unwrap_or("");
            assert!(
                !body.contains("timeout_secs"),
                "ask_user.md example must not set timeout_secs: {body}"
            );
            serde_json::from_str::<serde_json::Value>(body.trim())
                .expect("ask_user.md JSON example must parse");
        }
        // Prose still documents the field, so the model can find it on purpose.
        assert!(DOC.contains("**`timeout_secs`.**"));
    }

    /// Omitting `timeout_secs` must mean "the default", never "wait forever":
    /// a run blocked on an unanswered ask sits in「生成中」with nothing to
    /// release it. The doc is the model's only signal here, so it has to
    /// promise a bounded wait and tell the model to stop rather than guess.
    #[test]
    fn doc_promises_a_bounded_default_wait() {
        assert_eq!(
            crate::im_ask_user::DEFAULT_ASK_USER_TIMEOUT,
            std::time::Duration::from_secs(600)
        );
        assert!(
            DOC.contains("wait up to 600s"),
            "doc must state that the default wait is bounded"
        );
        assert!(
            !DOC.contains("desktop until answered"),
            "doc must not promise an unbounded desktop wait"
        );
        assert!(
            DOC.contains("the run is over"),
            "doc must tell the model the timeout already ended the turn"
        );
        assert!(
            !DOC.contains("say what you are waiting for and end the turn"),
            "the model no longer closes the turn out by hand"
        );
    }

    #[test]
    fn parses_multi_question_shape_and_normalizes() {
        let args = parse_args(json!({
            "timeout_secs": 0,
            "questions": [
                { "title": "经费项目", "kind": "enum",
                  "options": [{ "label": "A" }, { "label": "B" }] },
                { "id": "M3", "title": "补贴申请", "kind": "enum",
                  "options": [{ "label": "申请" }, { "label": "不申请" }],
                  "default": "申请" },
                { "id": "M4", "title": "每日标准", "kind": "number", "unit": "元/天" },
                { "id": "M5", "title": "日期", "kind": "date" }
            ]
        }))
        .unwrap();

        assert_eq!(args.questions.len(), 4);
        assert_eq!(args.questions[0].id, "Q1", "missing id is generated");
        assert_eq!(args.questions[1].id, "M3");
        assert_eq!(
            args.questions[1].default.as_ref().and_then(|value| value.as_str()),
            Some("申请")
        );
        assert_eq!(args.questions[2].unit.as_deref(), Some("元/天"));
        assert!(args.questions[2].options.is_empty(), "non-enum drops options");
        assert_eq!(args.timeout_secs, Some(0));
        assert_eq!(args.items().len(), 4);
        assert_eq!(args.items()[2].0, "M4");
    }

    #[test]
    fn default_accepts_a_one_based_option_index() {
        let args = parse_args(json!({
            "questions": [{
                "id": "M1", "title": "开票类型", "kind": "enum",
                "options": [{ "label": "专票", "value": "VAT" }, { "label": "普票" }],
                "default": 2
            }]
        }))
        .unwrap();
        assert_eq!(
            args.questions[0].default.as_ref().and_then(|value| value.as_str()),
            Some("普票")
        );
    }

    /// `"2"` is both a plausible index and a plausible label. The label wins so
    /// an option literally named `2` is never shadowed by its position.
    #[test]
    fn default_string_prefers_a_real_option_over_its_index() {
        let args = parse_args(json!({
            "questions": [{
                "title": "档位", "kind": "enum",
                "options": [{ "label": "1" }, { "label": "2" }],
                "default": "2"
            }]
        }))
        .unwrap();
        assert_eq!(
            args.questions[0].default.as_ref().and_then(|value| value.as_str()),
            Some("2")
        );
    }

    /// A prefill is a convenience: a bad index must not cost the whole card.
    #[test]
    fn default_out_of_range_is_dropped_not_fatal() {
        let args = parse_args(json!({
            "questions": [{
                "title": "档位", "kind": "enum",
                "options": [{ "label": "A" }, { "label": "B" }],
                "default": 9
            }]
        }))
        .unwrap();
        assert!(args.questions[0].default.is_none());
    }

    #[test]
    fn default_covers_every_kind() {
        let args = parse_args(json!({
            "questions": [
                { "id": "M1", "title": "随单材料", "kind": "enum", "multi_select": true,
                  "options": [{ "label": "发票" }, { "label": "行程单" }, { "label": "水单" }],
                  "default": [3, "发票"] },
                { "id": "M2", "title": "确认", "kind": "boolean", "default": true },
                { "id": "M3", "title": "金额", "kind": "number", "default": 100 },
                { "id": "M4", "title": "日期", "kind": "date", "default": "2026-01-01" },
                { "id": "M5", "title": "备注", "kind": "string", "default": "  " }
            ]
        }))
        .unwrap();
        assert_eq!(args.questions[0].default, Some(json!(["水单", "发票"])));
        assert_eq!(args.questions[1].default, Some(json!("是")));
        assert_eq!(args.questions[2].default, Some(json!(100)));
        assert_eq!(args.questions[3].default, Some(json!("2026-01-01")));
        assert!(args.questions[4].default.is_none(), "blank text is no default");
    }

    #[test]
    fn detail_is_trimmed_and_dropped_when_blank() {
        let args = parse_args(json!({
            "questions": [
                { "title": "A", "kind": "string", "detail": "  **重要**  " },
                { "title": "B", "kind": "string", "detail": "   " }
            ]
        }))
        .unwrap();
        assert_eq!(args.questions[0].detail.as_deref(), Some("**重要**"));
        assert!(args.questions[1].detail.is_none());
    }

    #[test]
    fn placeholder_is_trimmed_and_dropped_when_blank() {
        let args = parse_args(json!({
            "questions": [
                { "title": "A", "kind": "string", "placeholder": "  如：BZ2026001  " },
                { "title": "B", "kind": "number", "placeholder": "   " }
            ]
        }))
        .unwrap();
        assert_eq!(
            args.questions[0].placeholder.as_deref(),
            Some("如：BZ2026001")
        );
        assert!(args.questions[1].placeholder.is_none());
    }

    #[test]
    fn accepts_a_long_pending_list() {
        // A real reimbursement case carries 9 pending items; the ceiling is only
        // there to stop runaway input, not to cap a legitimate list.
        let questions: Vec<serde_json::Value> = (0..50)
            .map(|i| json!({ "id": format!("M{i}"), "title": "备注", "kind": "string" }))
            .collect();
        let parsed = parse_args(json!({ "questions": questions })).expect("50 questions");
        assert_eq!(parsed.items().len(), 50);

        let too_many: Vec<serde_json::Value> = (0..51)
            .map(|i| json!({ "id": format!("M{i}"), "title": "备注", "kind": "string" }))
            .collect();
        let err = parse_args(json!({ "questions": too_many })).unwrap_err();
        assert!(err.to_string().contains("最多 50 个问题"));
    }

    #[test]
    fn rejects_duplicate_question_ids() {
        let duplicate = parse_args(json!({
            "questions": [
                { "id": "M1", "title": "a", "kind": "enum",
                  "options": [{ "label": "x" }, { "label": "y" }] },
                { "id": "M1", "title": "b", "kind": "enum",
                  "options": [{ "label": "x" }, { "label": "y" }] }
            ]
        }));
        assert!(duplicate.is_err(), "duplicate ids must be rejected");
    }

    /// 一项的卡片：另一条路是输入框（`allow_other`）或文件选择器（`opens_upload`），
    /// 不需要为了「至少两个按钮」补一句「稍后处理」。
    #[test]
    fn accepts_a_single_option() {
        let parsed = parse_args(json!({
            "questions": [
                { "id": "Q1", "title": "上传审批表", "kind": "enum",
                  "options": [{ "label": "上传审批表", "opens_upload": true }] }
            ]
        }))
        .expect("one option is a complete question");
        assert_eq!(parsed.questions[0].options.len(), 1);
        assert!(parsed.questions[0].options[0].opens_upload);
        assert!(parsed.questions[0].allow_other, "输入框仍是第二条路");
    }

    #[test]
    fn legacy_shape_still_requires_question_and_options() {
        assert!(parse_args(json!({ "options": [{ "label": "A" }, { "label": "B" }] })).is_err());
        assert!(parse_args(json!({ "question": "选？", "options": [] })).is_err());
        // 老形状同样只挡空选项：一项折成一道题，输入框仍是第二条路。
        let single = parse_args(json!({ "question": "选？", "options": [{ "label": "A" }] }))
            .expect("legacy single option folds into one question");
        assert_eq!(single.questions[0].options.len(), 1);
    }

    fn temp_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("pointer-ask-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn expands_a_relative_file_and_keeps_the_outer_timeout() {
        let root = temp_root("relative");
        std::fs::write(
            root.join("ask.json"),
            r#"{"title":"卡","questions":[{"id":"M1","title":"t","kind":"string"}]}"#,
        )
        .unwrap();
        let env = crate::env::LocalEnv::new(&root);
        let expanded = expand_file_args(
            &json!({ "file": "ask.json", "timeout_secs": 0 }),
            &env,
            root.to_str().unwrap(),
        )
        .unwrap()
        .expect("file payload expands");
        assert_eq!(expanded["title"], json!("卡"));
        assert_eq!(expanded["timeout_secs"], json!(0), "outer timeout wins");
        assert!(parse_args(expanded).is_ok());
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
        let env = crate::env::LocalEnv::new(&root);
        let expanded = expand_file_args(&json!({ "file": "att_9f31" }), &env, root.to_str().unwrap())
            .unwrap()
            .expect("attachment id expands");
        assert!(parse_args(expanded).is_ok());
    }

    /// 沙箱档位下 workspace 是 guest 路径，只有会话环境的路径表能翻到宿主。
    #[test]
    fn expands_relative_path_and_attachment_through_a_path_mapped_env() {
        let host = tempfile::tempdir().unwrap();
        let env = crate::test_support::GuestMappedEnv::new(host.path());
        let workspace = env.workspace_guest().to_path_buf();
        let host_ws = host.path().join(".pointer/workspaces/demo");
        std::fs::create_dir_all(host_ws.join("attachments")).unwrap();
        std::fs::write(
            host_ws.join("ask.json"),
            r#"{"title":"沙箱卡片","questions":[{"id":"M1","title":"t","kind":"string"}]}"#,
        )
        .unwrap();
        std::fs::write(
            host_ws.join("attachments/att_9f31_ask.json"),
            r#"{"questions":[{"id":"M1","title":"t","kind":"boolean"}]}"#,
        )
        .unwrap();

        let by_path = expand_file_args(
            &json!({ "file": "ask.json" }),
            &env,
            workspace.to_str().unwrap(),
        )
        .unwrap()
        .expect("relative path expands through the path map");
        assert_eq!(by_path["title"], json!("沙箱卡片"));
        assert!(parse_args(by_path).is_ok());

        let by_id = expand_file_args(
            &json!({ "file": "att_9f31" }),
            &env,
            workspace.to_str().unwrap(),
        )
        .unwrap()
        .expect("attachment id resolves through the path map");
        assert!(parse_args(by_id).is_ok());
    }

    #[test]
    fn missing_file_is_a_clear_error() {
        let root = temp_root("missing");
        let env = crate::env::LocalEnv::new(&root);
        let err = expand_file_args(&json!({ "file": "nope.json" }), &env, root.to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("内容文件读取失败"), "{err}");
    }

    #[test]
    fn inline_payloads_need_no_expansion() {
        let root = temp_root("inline");
        let env = crate::env::LocalEnv::new(&root);
        let value = json!({ "question": "q", "options": [{ "label": "a" }, { "label": "b" }] });
        assert!(
            expand_file_args(&value, &env, root.to_str().unwrap())
                .unwrap()
                .is_none(),
            "no file key means nothing to rewrite"
        );
    }

    #[test]
    fn upload_flags_parse_and_default_to_off() {
        let args = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "差旅费 · 缺高铁票", "kind": "enum",
                "options": [
                    { "label": "上传材料", "value": "upload", "opens_upload": true },
                    { "label": "已知晓", "value": "ack" }
                ]
            }]
        }))
        .unwrap();
        let question = &args.questions[0];
        assert!(question.options[0].opens_upload, "选项自己就是上传入口");
        assert!(!question.options[1].opens_upload, "普通选项不带上传");
        assert!(question.accepts_files());
        assert!(
            !question.needs_paperclip(),
            "已经有 opens_upload 选项，再画回形针就是两个入口做同一件事"
        );
    }

    #[test]
    fn paperclip_is_only_for_questions_without_an_upload_option() {
        let args = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "发票 · 抬头与公司不符", "kind": "enum",
                "options": [{ "label": "已重开" }, { "label": "已知晓" }],
                "allow_upload": true
            }]
        }))
        .unwrap();
        assert!(args.questions[0].needs_paperclip());

        let plain = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "t", "kind": "enum",
                "options": [{ "label": "a" }, { "label": "b" }]
            }]
        }))
        .unwrap();
        assert!(!plain.questions[0].accepts_files(), "没声明就收不了文件");
    }

    #[test]
    fn option_fields_parse_with_resolved_defaults() {
        let args = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "差旅补贴与用车", "kind": "enum",
                "options": [
                    {
                        "label": "申请补贴", "value": "apply_subsidy",
                        "fields": [
                            { "id": "days", "title": "申请天数", "kind": "number", "unit": "天", "default": 5 },
                            { "id": "dispatch", "title": "是否派车", "kind": "boolean", "default": false },
                            { "title": "备注", "kind": "string" }
                        ]
                    },
                    { "label": "不申请", "value": "none" }
                ]
            }]
        }))
        .unwrap();
        let fields = &args.questions[0].options[0].fields;
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].id, "days");
        assert_eq!(fields[0].unit.as_deref(), Some("天"));
        assert_eq!(fields[0].default, Some(json!(5)));
        assert_eq!(fields[1].default, Some(json!("否")), "boolean default maps to 是/否");
        assert_eq!(fields[2].id, "F3", "missing field id gets a positional default");
        assert!(args.questions[0].options[1].fields.is_empty());
    }

    #[test]
    fn rejects_fields_on_upload_option() {
        let err = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "t", "kind": "enum",
                "options": [{
                    "label": "上传材料", "value": "upload", "opens_upload": true,
                    "fields": [{ "id": "n", "title": "份数", "kind": "number" }]
                }]
            }]
        }))
        .unwrap_err();
        assert!(err.to_string().contains("上传选项"), "{err}");
    }

    #[test]
    fn rejects_fields_on_multi_select() {
        let err = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "t", "kind": "enum", "multi_select": true,
                "options": [{
                    "label": "A",
                    "fields": [{ "id": "n", "title": "天数", "kind": "number" }]
                }]
            }]
        }))
        .unwrap_err();
        assert!(err.to_string().contains("多选题"), "{err}");
    }

    #[test]
    fn rejects_duplicate_or_nested_fields() {
        let duplicate = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "t", "kind": "enum",
                "options": [{
                    "label": "A",
                    "fields": [
                        { "id": "days", "title": "天数", "kind": "number" },
                        { "id": "days", "title": "又一天数", "kind": "number" }
                    ]
                }]
            }]
        }))
        .unwrap_err();
        assert!(duplicate.to_string().contains("id 不能重复"), "{duplicate}");

        let nested = parse_args(json!({
            "questions": [{
                "id": "Q1", "title": "t", "kind": "enum",
                "options": [{
                    "label": "A",
                    "fields": [{
                        "id": "inner", "title": "子选项", "kind": "enum",
                        "options": [{
                            "label": "X",
                            "fields": [{ "id": "deep", "title": "太深", "kind": "string" }]
                        }]
                    }]
                }]
            }]
        }))
        .unwrap_err();
        assert!(nested.to_string().contains("不支持再嵌套属性"), "{nested}");
    }
}
