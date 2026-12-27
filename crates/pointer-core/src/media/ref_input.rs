//! `media_understand` `refs` input protocol: string refs or `{ attachmentId }`.
//!
//! Pure parsing/validation only — no attachment lookup, no disk access. The
//! resolved inputs live in [`super::attachment_ref`].

use anyhow::{anyhow, Result};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaRefInput {
    Ref(String),
    AttachmentId(String),
}

/// Parse `refs` without mode-specific count checks (needed before mode inference).
pub fn parse_ref_inputs_loose(args: &Value) -> Result<Vec<MediaRefInput>> {
    if args.get("ref").is_some() {
        return Err(anyhow!(
            "media_understand: parameter ref was removed; use refs (array)."
        ));
    }

    let refs = args
        .get("refs")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("missing or empty refs"))?;
    let mut parsed = Vec::with_capacity(refs.len());
    for entry in refs {
        if let Some(raw) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            parsed.push(MediaRefInput::Ref(raw.to_string()));
            continue;
        }
        if let Some(obj) = entry.as_object() {
            let attachment_id = obj
                .get("attachmentId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("refs object must contain a non-empty attachmentId"))?;
            parsed.push(MediaRefInput::AttachmentId(attachment_id.to_string()));
            continue;
        }
        anyhow::bail!("refs entries must be strings or objects with attachmentId");
    }
    if parsed.is_empty() {
        anyhow::bail!("missing or empty refs");
    }
    Ok(parsed)
}

pub fn validate_ref_inputs_for_mode(
    parsed: Vec<MediaRefInput>,
    mode: &str,
) -> Result<Vec<MediaRefInput>> {
    use crate::media::image_dir::MAX_IMAGES_PER_CALL;

    match mode {
        "image" if parsed.len() > MAX_IMAGES_PER_CALL => anyhow::bail!(
            "requested {} images via refs; max {MAX_IMAGES_PER_CALL} per call — split into multiple media_understand calls",
            parsed.len()
        ),
        "image" => Ok(parsed),
        "audio" | "video" | "pdf" if parsed.len() > 1 => anyhow::bail!(
            "mode={mode} accepts only one ref; pass refs with exactly one element (got {})",
            parsed.len()
        ),
        "audio" | "video" | "pdf" => Ok(parsed),
        other => Err(anyhow!("unsupported media_understand mode: {other}")),
    }
}

pub fn parse_ref_inputs(args: &Value, mode: &str) -> Result<Vec<MediaRefInput>> {
    validate_ref_inputs_for_mode(parse_ref_inputs_loose(args)?, mode)
}

pub fn parse_refs(args: &Value, mode: &str) -> Result<Vec<String>> {
    parse_ref_inputs(args, mode)?
        .into_iter()
        .map(|entry| match entry {
            MediaRefInput::Ref(raw) => Ok(raw),
            MediaRefInput::AttachmentId(_) => {
                Err(anyhow!("attachmentId refs require conversation context"))
            }
        })
        .collect()
}

pub fn parse_single_media_ref(args: &Value, mode: &str) -> Result<String> {
    parse_refs(args, mode)?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("missing refs"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_attachment_id_object() {
        let args = json!({
            "refs": [{"attachmentId": "att-123"}],
            "mode": "image",
            "goal": "Describe"
        });
        assert_eq!(
            parse_ref_inputs(&args, "image").unwrap(),
            vec![MediaRefInput::AttachmentId("att-123".into())]
        );
    }

    #[test]
    fn rejects_object_without_attachment_id() {
        let args = json!({"refs": [{"ref": "x"}], "mode": "image", "goal": "Describe"});
        assert!(parse_ref_inputs(&args, "image").is_err());
    }

    #[test]
    fn rejects_legacy_ref_field() {
        let args = json!({
            "ref": "pointer-media://c/a.png",
            "mode": "image",
            "goal": "Describe"
        });
        assert!(parse_refs(&args, "image").is_err());
    }

    #[test]
    fn single_ref_modes_reject_multiple_refs() {
        let args = json!({
            "refs": ["pointer-media://c/a.pdf", "pointer-media://c/b.pdf"],
            "mode": "pdf",
            "goal": "Summarize"
        });
        let err = parse_ref_inputs(&args, "pdf").unwrap_err().to_string();
        assert!(err.contains("accepts only one ref"), "unexpected: {err}");
    }

    #[test]
    fn attachment_id_refs_require_conversation_context_for_parse_refs() {
        let args = json!({"refs": [{"attachmentId": "abc"}], "mode": "image"});
        let err = parse_refs(&args, "image").unwrap_err().to_string();
        assert!(err.contains("conversation context"), "unexpected: {err}");
    }
}
