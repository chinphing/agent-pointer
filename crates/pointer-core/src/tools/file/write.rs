use super::path::{path_display_abs, path_display_rel, resolve_writable_path};
use super::tool_env;
use crate::text_diff::compute_diff_lines;
use anyhow::{anyhow, Result};
use log::info;
use std::path::Path;

fn resolve_file_write_content(value: Option<&serde_json::Value>) -> Result<String> {
    let v = value.ok_or_else(|| anyhow!("缺少 content"))?;
    match v {
        serde_json::Value::Null => Err(anyhow!("缺少 content")),
        serde_json::Value::String(s) => Ok(s.clone()),
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
            let mut s = serde_json::to_string_pretty(v)
                .map_err(|e| anyhow!("content JSON 序列化失败: {e}"))?;
            s.push('\n');
            Ok(s)
        }
        serde_json::Value::Number(n) => Ok(n.to_string()),
        serde_json::Value::Bool(b) => Ok(b.to_string()),
    }
}

pub(crate) fn execute_file_write_payload(
    ctx: &crate::session_ctx::SessionCtx,
    args: &serde_json::Value,
    root: &Path,
) -> Result<String> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("缺少 path"))?;
    let content = resolve_file_write_content(args.get("content"))?;

    let full = resolve_writable_path(ctx, root, path)?;
    let env = tool_env(ctx, root)?;
    let old_content = if env.exists(&full) {
        env.read_to_string(&full)
            .map_err(|e| anyhow!("读取待覆盖文件失败 {}: {e}", full.display()))?
    } else {
        info!(
            "file_write: creating new file path={}",
            path_display_abs(ctx, &full)
        );
        String::new()
    };
    if let Err(error) =
        crate::turn_file_baseline::ensure_baseline(env.as_ref(), &full, &old_content)
    {
        log::warn!(
            "file_write: turn baseline save failed path={}: {error:#}",
            path_display_abs(ctx, &full)
        );
    }
    if let Some(parent) = full.parent() {
        env.create_dir_all(parent)
            .map_err(|e| anyhow!("创建目录失败: {e}"))?;
    }
    env.write_file(&full, content.as_bytes())
        .map_err(|e| anyhow!("写入失败: {e}"))?;
    let (_diff_lines, stats) = compute_diff_lines(&old_content, &content);
    let display = path_display_abs(ctx, &full);
    let created = old_content.is_empty();
    info!(
        "file_write: path={}, bytes={}, created={}",
        display,
        content.len(),
        created
    );
    Ok(serde_json::json!({
        "path": display,
        // UI 展示用相对路径：前端不做路径运算，见 `path_display_rel`。
        "relPath": path_display_rel(ctx, &full),
        "bytesWritten": content.as_bytes().len(),
        "success": true,
        "created": created,
        "stats": stats,
    })
    .to_string())
}
