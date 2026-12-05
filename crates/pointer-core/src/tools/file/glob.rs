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

    // 没有任何通配符时：末段是文件名（`…/find-skills/SKILL.md` → `SKILL.md`），
    // 搜索根退到它的父目录。**不能**一律退化成 `*`——那会把「找一个确切文件」
    // 变成「列整棵子树」。末段本身是目录时保持「列出该目录下全部」的旧语义。
    let rel = if !glob_parts.is_empty() {
        glob_parts.join("/")
    } else if super::path::env_dir_state(ctx, &literal)? {
        "*".to_string()
    } else {
        match literal
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        {
            Some(name) => {
                literal.pop();
                name
            }
            // `/`、`/a/..` 这类没有末段的路径：保持「列出该目录下全部」的语义。
            None => "*".to_string(),
        }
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
    use crate::env::Environment;
    use serde_json::json;
    use std::sync::Arc;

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

    /// 无通配符的绝对**文件**路径：搜索根是父目录，模式是文件名。
    ///
    /// 旧实现一律退化成 `*`（`root` = 文件自己、`pattern` = `*`），把「找一个确切
    /// 文件」变成「列整棵子树」。
    #[test]
    fn absolute_literal_file_path_splits_into_parent_and_name() {
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let file = dir.path().join("SKILL.md");
        std::fs::write(&file, b"x").expect("write");
        let (root, rel) = split_absolute_glob_pattern(&ctx, &file.display().to_string())
            .expect("host prefix")
            .expect("absolute pattern");
        assert_eq!(root, dir.path());
        assert_eq!(rel, "SKILL.md");
    }

    /// 无通配符的绝对**目录**路径保持旧语义：列出该目录下全部。
    #[test]
    fn absolute_literal_dir_path_keeps_listing_semantics() {
        let dir = tempfile::tempdir().expect("tmp");
        let ctx = test_ctx(dir.path());
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).expect("mkdir");
        let (root, rel) = split_absolute_glob_pattern(&ctx, &sub.display().to_string())
            .expect("host prefix")
            .expect("absolute pattern");
        assert_eq!(root, sub);
        assert_eq!(rel, "*");
    }

    /// 容器档位：guest 绝对模式必须能命中，且过滤链全程在同一坐标里
    /// （`walk` 给 guest 路径、`canonicalize` 返回 guest 路径）。
    ///
    /// 用例刻意把技能树放在**隐藏目录 `.pointer`** 下——真实容器就是
    /// `/home/pointer/.pointer/skills/...`，也是 `file_glob` 恒返回 0 条的场景。
    #[test]
    fn absolute_guest_pattern_finds_files_under_hidden_ancestor() {
        let host_home = tempfile::tempdir().expect("tmp");
        let skills = host_home.path().join(".pointer/skills");
        std::fs::create_dir_all(skills.join("system/find-skills")).expect("mkdir");
        std::fs::write(skills.join("README.md"), b"x").expect("write");
        std::fs::write(skills.join("system/find-skills/SKILL.md"), b"x").expect("write");

        let env: Arc<dyn Environment> = Arc::new(GuestEnv::new(host_home.path()));
        let ctx = crate::session_ctx::SessionCtx::new(env, "u", "c", Path::new("/data/workspaces"));
        let glob = |pattern: &str| -> serde_json::Value {
            let out = execute_file_glob_payload(
                &ctx,
                &json!({ "pattern": pattern }),
                Path::new("/data/workspaces"),
            )
            .expect("glob");
            serde_json::from_str(&out).expect("json")
        };

        // 1) 确切文件：根是父目录，模式是文件名（不是 `*`）。
        let exact = glob("/home/pointer/.pointer/skills/system/find-skills/SKILL.md");
        assert_eq!(exact["count"], 1, "{exact}");
        assert_eq!(exact["pattern"], "SKILL.md", "{exact}");
        assert_eq!(
            exact["root"], "/home/pointer/.pointer/skills/system/find-skills",
            "{exact}"
        );
        assert_eq!(
            exact["matches"][0], "/home/pointer/.pointer/skills/system/find-skills/SKILL.md",
            "{exact}"
        );

        // 2) 单层通配
        let one_level = glob("/home/pointer/.pointer/skills/system/*/SKILL.md");
        assert_eq!(one_level["count"], 1, "{one_level}");

        // 3) 递归通配
        let recursive = glob("/home/pointer/.pointer/skills/**/SKILL.md");
        assert_eq!(recursive["count"], 1, "{recursive}");
        assert_eq!(
            recursive["root"], "/home/pointer/.pointer/skills",
            "{recursive}"
        );
    }

    /// Local 档位不受影响：隐藏祖先目录下的绝对 + 递归模式照旧命中。
    ///
    /// 夹具刻意不用 `.pointer/skills`——用户树里那一层是**符号链接**到共享技能桶，
    /// `canonicalize` 会把条目解析到 walk 根之外（与本缺陷无关的既有行为）。
    #[test]
    fn absolute_local_pattern_still_finds_files_under_hidden_ancestor() {
        let dir = tempfile::tempdir().expect("tmp");
        let tree = dir.path().join(".vault/skills");
        std::fs::create_dir_all(tree.join("system/find-skills")).expect("mkdir");
        std::fs::write(tree.join("system/find-skills/SKILL.md"), b"x").expect("write");
        let ctx = test_ctx(dir.path());
        let pattern = format!("{}/**/SKILL.md", tree.display());
        let out = execute_file_glob_payload(&ctx, &json!({ "pattern": pattern }), dir.path())
            .expect("glob");
        let v: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!(v["count"], 1, "{v}");
    }

    /// 容器档位形态的夹具：路径是 guest（`/home/pointer/...`），宿主上只有挂载点里那份。
    ///
    /// - `canonicalize`：真实 envd 在容器内跑 `realpath`，入参与返回都在 guest 坐标；
    ///   夹具对已规范的 guest 路径给恒等结果。
    /// - `walk`：真实 envd 在容器内跑 `find`，返回 guest 坐标；隐藏过滤**相对 walk 根**
    ///   （祖先目录叫 `.pointer` 不能把子树排掉）。
    struct GuestEnv {
        map: crate::env::PathMap,
    }

    impl GuestEnv {
        fn new(host_home: &std::path::Path) -> Self {
            Self {
                map: crate::env::PathMap::new(vec![crate::env::Mount::new(
                    host_home,
                    "/home/pointer",
                    false,
                )]),
            }
        }
    }

    impl crate::env::Environment for GuestEnv {
        fn kind(&self) -> crate::env::EnvKind {
            crate::env::EnvKind::Headless
        }
        fn workspace_root(&self) -> &Path {
            Path::new("/data/workspaces")
        }
        fn skills_root(&self) -> &Path {
            Path::new("/home/pointer/.pointer/skills")
        }
        fn home_root(&self) -> &Path {
            Path::new("/home/pointer")
        }
        fn data_root(&self) -> &Path {
            Path::new("/data")
        }
        fn capabilities(&self) -> crate::env::Capabilities {
            crate::env::Capabilities::headless()
        }
        fn path_map(&self) -> &crate::env::PathMap {
            &self.map
        }
        fn exec(
            &self,
            _argv: &[String],
            _opts: crate::env::ExecOptions,
        ) -> Result<crate::env::ExecOutput> {
            anyhow::bail!("guest env: exec not used")
        }
        fn spawn(
            &self,
            _argv: &[String],
            _opts: crate::env::SpawnOptions,
        ) -> Result<Box<dyn crate::env::ChildHandle>> {
            anyhow::bail!("guest env: spawn not used")
        }
        fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
            Ok(std::fs::read(self.map.to_host(path)?)?)
        }
        fn write_file(&self, _path: &Path, _data: &[u8]) -> Result<()> {
            anyhow::bail!("guest env: write not used")
        }
        fn create_new(&self, _path: &Path, _data: &[u8]) -> Result<()> {
            anyhow::bail!("guest env: create_new not used")
        }
        fn list_dir(&self, _path: &Path) -> Result<Vec<crate::env::DirEntry>> {
            anyhow::bail!("guest env: list_dir not used")
        }
        fn metadata(&self, path: &Path) -> Result<crate::env::FileMetadata> {
            let meta = std::fs::metadata(self.map.to_host(path)?)?;
            Ok(crate::env::FileMetadata {
                is_file: meta.is_file(),
                is_dir: meta.is_dir(),
                is_symlink: meta.file_type().is_symlink(),
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
        fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
            Ok(path.to_path_buf())
        }
        fn create_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn read_to_string(&self, path: &Path) -> Result<String> {
            Ok(String::from_utf8(self.read_file(path)?)?)
        }
        fn open_reader(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
            Ok(Box::new(std::io::Cursor::new(self.read_file(path)?)))
        }
        fn walk(
            &self,
            root: &Path,
            opts: crate::env::WalkOptions,
        ) -> Result<Vec<crate::env::WalkEntry>> {
            let mut out = Vec::new();
            let mut stack = vec![(self.map.to_host(root)?, 0usize)];
            while let Some((dir, depth)) = stack.pop() {
                if depth >= opts.max_depth {
                    continue;
                }
                for entry in std::fs::read_dir(&dir)? {
                    let entry = entry?;
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !opts.include_hidden && name.starts_with('.') {
                        continue;
                    }
                    let host = entry.path();
                    let file_type = entry.file_type()?;
                    let is_dir = file_type.is_dir();
                    out.push(crate::env::WalkEntry {
                        path: self.map.to_agent(&host)?,
                        is_dir,
                        is_symlink: file_type.is_symlink(),
                    });
                    if is_dir {
                        stack.push((host, depth + 1));
                    }
                }
            }
            Ok(out)
        }
        fn remove_file(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn remove_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn set_executable(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
    }
}
