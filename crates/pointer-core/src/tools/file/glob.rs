use super::list::list_entry_type_allowed;
use super::path::{expand_user_path_for_file, path_display_abs, resolve_existing_read_path};
use super::tool_env;
use super::{json_u64_opt_keys, DEFAULT_GLOB_RESULTS, MAX_GLOB_RESULTS, MAX_WALK_DEPTH};
use crate::env::WalkOptions;
use anyhow::{anyhow, Result};
use globset::{Glob, GlobSetBuilder};
use log::{info, warn};
use std::path::{Component, Path, PathBuf};

fn has_glob_meta(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '*' | '?' | '[' | '{'))
}

/// `**/*.ext` does not match `file.ext` at the walk root in globset; add a sibling pattern.
fn build_glob_set(pattern: &str) -> Result<globset::GlobSet> {
    let mut builder = GlobSetBuilder::new();
    builder.add(Glob::new(pattern).map_err(|e| anyhow!("glob 模式无效: {e}"))?);
    if let Some(rest) = pattern.strip_prefix("**/") {
        builder.add(Glob::new(rest).map_err(|e| anyhow!("glob 模式无效: {e}"))?);
    } else if let Some(i) = pattern.find("/**/") {
        let alt = format!("{}{}{}", &pattern[..i], "/", &pattern[i + 4..]);
        builder.add(Glob::new(&alt).map_err(|e| anyhow!("glob 模式无效: {e}"))?);
    }
    builder.build().map_err(|e| anyhow!("glob 构建失败: {e}"))
}

/// When `pattern` is absolute / `~/…`, split into (search root, relative glob).
fn split_absolute_glob_pattern(
    ctx: &crate::session_ctx::SessionCtx,
    pattern: &str,
) -> Result<Option<(PathBuf, String)>> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let expanded = expand_user_path_for_file(ctx, trimmed)?;
    let path = PathBuf::from(&expanded);
    if !path.is_absolute() {
        return Ok(None);
    }

    let mut literal = PathBuf::new();
    let mut glob_parts: Vec<String> = Vec::new();
    let mut in_glob = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                if !in_glob {
                    literal.push(p.as_os_str());
                }
            }
            Component::RootDir => {
                if !in_glob {
                    literal.push(comp.as_os_str());
                }
            }
            Component::Normal(c) => {
                let s = c.to_string_lossy();
                if !in_glob && !has_glob_meta(&s) {
                    literal.push(c);
                } else {
                    in_glob = true;
                    glob_parts.push(s.into_owned());
                }
            }
            Component::CurDir | Component::ParentDir => {
                if !in_glob {
                    literal.push(comp.as_os_str());
                } else {
                    glob_parts.push(comp.as_os_str().to_string_lossy().into_owned());
                }
            }
        }
    }

    let rel = if glob_parts.is_empty() {
        "*".to_string()
    } else {
        glob_parts.join("/")
    };

    let mut walk = literal;
    // 绝对路径前缀是 guest 路径（容器 `/data/...`）时宿主 `is_dir()` 恒 false，
    // 必须问会话环境；没有会话环境时报「没有会话环境」，不要报成「前缀不存在」。
    while !walk.as_os_str().is_empty() && !super::path::env_dir_state(ctx, &walk)? {
        if !walk.pop() {
            break;
        }
    }
    if !super::path::env_dir_state(ctx, &walk)? {
        return Err(anyhow!(
            "glob pattern 绝对路径前缀不存在或不是目录: {expanded}"
        ));
    }
    Ok(Some((walk, rel)))
}

fn parse_glob_entry_type(args: &serde_json::Value) -> Result<&'static str> {
    let s = args
        .get("entryType")
        .or_else(|| args.get("entry_type"))
        .and_then(|v| v.as_str())
        .unwrap_or("file")
        .trim();
    match s.to_ascii_lowercase().as_str() {
        "file" | "files" => Ok("file"),
        "dir" | "directory" | "directories" => Ok("dir"),
        "all" => Ok("all"),
        _ => Err(anyhow!(
            "无效的 glob entryType（允许 file | dir | all）: {s}"
        )),
    }
}

pub(crate) fn execute_file_glob_payload(
    ctx: &crate::session_ctx::SessionCtx,
    args: &serde_json::Value,
    root: &Path,
) -> Result<String> {
    let pattern_raw = args
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("缺少 pattern"))?;
    let ceiling = MAX_GLOB_RESULTS as u64;
    let requested = json_u64_opt_keys(args, &["limit"]).map(|(n, _)| n.max(1));
    if requested.is_some_and(|n| n > ceiling) {
        warn!(
            "file_glob: limit={} exceeds ceiling {}, clamping",
            requested.unwrap(),
            ceiling
        );
    }
    let max_results = requested
        .unwrap_or(DEFAULT_GLOB_RESULTS as u64)
        .min(ceiling) as usize;
    let max_depth = args
        .get("maxDepth")
        .and_then(|v| v.as_u64())
        .unwrap_or(MAX_WALK_DEPTH as u64)
        .min(MAX_WALK_DEPTH as u64) as usize;
    let entry_type = parse_glob_entry_type(args)?;
    let include_hidden = args
        .get("includeHidden")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let (walk_root, pattern) =
        if let Some((abs_root, rel)) = split_absolute_glob_pattern(ctx, pattern_raw)? {
            (abs_root, rel)
        } else {
            let walk_root = if let Some(b) = args
                .get("base")
                .or_else(|| args.get("rootPath"))
                .or_else(|| args.get("baseDir"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let p = resolve_existing_read_path(ctx, root, b, "glob")?;
                let env = tool_env(ctx, root)?;
                let meta = env
                    .metadata(&p)
                    .map_err(|e| anyhow!("glob 搜索根无效: {e}"))?;
                if !meta.is_dir {
                    return Err(anyhow!("glob 搜索根必须是目录: {}", p.display()));
                }
                p
            } else {
                root.to_path_buf()
            };
            (walk_root, pattern_raw.to_string())
        };
    let env = tool_env(ctx, root)?;
    let walk_root = env
        .canonicalize(&walk_root)
        .map_err(|e| anyhow!("glob 搜索根路径无效: {e}"))?;

    let set = build_glob_set(&pattern)?;

    let mut matches = Vec::new();
    let mut truncated = false;
    // 一次批量遍历（环境内部实现），不逐目录往返。
    let walked = env
        .walk(
            &walk_root,
            WalkOptions::new(max_depth).with_hidden(include_hidden),
        )
        .map_err(|e| anyhow!("glob 遍历失败: {e}"))?;

    for entry in walked {
        if matches.len() >= max_results {
            truncated = true;
            break;
        }
        if !list_entry_type_allowed(entry.is_dir, entry_type) {
            continue;
        }
        let Ok(canon_p) = env.canonicalize(&entry.path) else {
            continue;
        };
        if !canon_p.starts_with(&walk_root) {
            continue;
        }
        let rel_to_walk = match canon_p.strip_prefix(&walk_root) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let mut rel_to_walk_norm = rel_to_walk.to_string_lossy().replace('\\', "/");
        if rel_to_walk_norm.is_empty() {
            rel_to_walk_norm = ".".into();
        }
        if !set.is_match(Path::new(rel_to_walk_norm.as_str())) {
            continue;
        }
        matches.push(path_display_abs(ctx, canon_p.as_path()));
    }

    info!(
        "file_glob: limit={max_results} pattern={} entryType={} includeHidden={} count={}",
        pattern,
        entry_type,
        include_hidden,
        matches.len()
    );

    Ok(serde_json::json!({
        "root": walk_root.display().to_string(),
        "pattern": pattern,
        "entryType": entry_type,
        "includeHidden": include_hidden,
        "matches": matches,
        "count": matches.len(),
        "truncated": truncated
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

    /// 容器里的绝对路径前缀（`/data/...`）在宿主环境上不存在：必须报「前缀不存在」，
    /// 不能悄悄按宿主路径继续走（那会把配置问题伪装成 glob 没命中）。
    #[test]
    fn absolute_guest_prefix_is_rejected_without_a_matching_environment() {
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let err = split_absolute_glob_pattern(&ctx, "/data/workspaces/default/**/*.rs")
            .expect_err("guest prefix must not resolve on the host environment");
        let text = format!("{err:#}");
        assert!(
            text.contains("前缀不存在"),
            "expected missing-prefix message, got: {text}"
        );
    }

    /// Local 档位 / 已绑定会话时行为不变：前缀就是真实目录。
    #[test]
    fn absolute_host_prefix_still_resolves() {
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let pattern = format!("{}/**/*.rs", dir.path().display());
        let (root, rel) = split_absolute_glob_pattern(&ctx, &pattern)
            .expect("host prefix")
            .expect("absolute pattern");
        assert_eq!(root, dir.path());
        assert_eq!(rel, "**/*.rs");
    }

    /// 显式上下文：glob 的路径判定一律用分发点给出的环境。
    fn test_ctx(dir: &std::path::Path) -> crate::session_ctx::SessionCtx {
        let session = crate::env::SessionEnv::open_roots("test", dir, dir, dir).expect("session");
        crate::session_ctx::SessionCtx::new(session.environment(), "test", "", dir)
    }
}
