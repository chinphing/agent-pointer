//! 外部插件来源探测（设计稿 §4.2「导入来源目录」）。
//!
//! 只读探测本机其他 Agent（Claude Code / Codex）的插件目录，供「导入」入口
//! 列出可导入项；**不直接生效**（导入走 `importer::import_claude_plugin` 转原生）。
//!
//! P1 高置信度面（风险表 §10）：Claude 插件包（`.claude-plugin/plugin.json`）；
//! Codex 插件包格式官方文档 403，等官方可达后再补。

use crate::plugins::importer::{import_claude_plugin, ImportReport};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 可导入的外部插件来源。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPluginSource {
    /// 来源 id（稳定；用于 `import_external_plugin`）。
    pub id: String,
    pub label: String,
    pub path: String,
    #[serde(rename = "pluginName")]
    pub plugin_name: String,
    #[serde(rename = "pluginVersion")]
    pub plugin_version: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalPluginsProbeResult {
    pub sources: Vec<ExternalPluginSource>,
    #[serde(rename = "total")]
    pub total: u32,
}

/// 探测 `~/.claude/plugins` 及其子目录（含 `.claude-plugin/plugin.json` 或根 `plugin.json`）。
///
/// `env` 是**该用户**的执行环境：`~` 取它自己的 home（服务器部署下不能再探服务账号的
/// home），读写也走它——容器档位看到的就是容器里的 `~/.claude`。
pub fn probe_external_plugin_sources(
    env: &Arc<dyn crate::env::Environment>,
) -> Result<ExternalPluginsProbeResult> {
    let home = env.home_root().to_path_buf();
    let is_dir = |path: &Path| env.metadata(path).map(|meta| meta.is_dir).unwrap_or(false);
    let is_file = |path: &Path| env.metadata(path).map(|meta| meta.is_file).unwrap_or(false);
    let mut sources = Vec::new();

    let mut push_source = |dir: &Path| {
        let Some(plugin_json) = find_claude_manifest_in(env.as_ref(), dir) else {
            return;
        };
        let Ok(raw) = env.read_to_string(&plugin_json) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return;
        };
        let plugin_name = value
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if plugin_name.is_empty() {
            return;
        }
        let id = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("claude-plugin")
            .to_string();
        let version = value
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("0")
            .to_string();
        let description = value
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        sources.push(ExternalPluginSource {
            id: format!("claude:{id}"),
            label: format!("Claude Code 插件：{plugin_name}"),
            path: dir.to_string_lossy().to_string(),
            plugin_name,
            plugin_version: version,
            description,
        });
    };

    // ~/.claude/plugins 根（本身含 plugin.json）
    let claude_plugins = home.join(".claude").join("plugins");
    if is_dir(&claude_plugins) {
        push_source(&claude_plugins);
        // 子目录：每个子插件
        for entry in env.list_dir(&claude_plugins).unwrap_or_default() {
            if entry.is_dir {
                push_source(&entry.path);
            }
        }
    }
    // ~/.claude 根（单插件形式 .claude-plugin/plugin.json）
    let claude_root = home.join(".claude");
    if is_dir(&claude_root) && is_file(&claude_root.join(".claude-plugin/plugin.json")) {
        push_source(&claude_root);
    }

    // Codex 插件目录（官方格式未定；先探测含 plugin.json 的目录，P1 宽容处理）
    let codex_home = codex_home_dir(&home);
    let codex_plugins = codex_home.join("plugins");
    if is_dir(&codex_plugins) {
        for entry in env.list_dir(&codex_plugins).unwrap_or_default() {
            if entry.is_dir
                && (is_file(&entry.path.join("plugin.json"))
                    || is_file(&entry.path.join("plugin.toml")))
            {
                push_source(&entry.path);
            }
        }
    }

    sources.sort_by(|a, b| a.id.cmp(&b.id));
    let total = sources.len() as u32;
    Ok(ExternalPluginsProbeResult { sources, total })
}

/// 按来源 id 导入一个外部插件（转原生格式并装配）。
pub fn import_external_plugin(
    source_id: &str,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<ImportReport> {
    let probe = probe_external_plugin_sources(env)?;
    let source = probe
        .sources
        .iter()
        .find(|s| s.id == source_id)
        .ok_or_else(|| anyhow!("未找到可导入来源: {source_id}"))?;
    let dir = PathBuf::from(&source.path);
    if !env.metadata(&dir).map(|meta| meta.is_dir).unwrap_or(false) {
        return Err(anyhow!("来源目录不存在: {}", dir.display()));
    }
    let target_root = crate::plugins::user_plugins_dir(env.as_ref())?;
    import_claude_plugin(env.as_ref(), &dir, &target_root)
}

fn codex_home_dir(home: &Path) -> PathBuf {
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        let trimmed = codex_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    home.join(".codex")
}

/// 在目录内定位 Claude plugin.json（`.claude-plugin/plugin.json` 或根 `plugin.json`）。
fn find_claude_manifest_in(env: &dyn crate::env::Environment, dir: &Path) -> Option<PathBuf> {
    let candidates = [
        dir.join(".claude-plugin").join("plugin.json"),
        dir.join("plugin.json"),
    ];
    candidates
        .into_iter()
        .find(|p| env.metadata(p).map(|meta| meta.is_file).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    fn write_claude_plugin(root: &Path, name: &str, label: &str) {
        let dir = root.join(name);
        fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        fs::write(
            dir.join(".claude-plugin/plugin.json"),
            format!(r#"{{"name": "{label}", "version": "1.0.0", "description": "测试插件"}}"#),
        )
        .unwrap();
    }

    /// 探测现在按**传入环境**的 home 走：测试用临时目录当用户树。
    fn probe_env(root: &Path) -> Arc<dyn crate::env::Environment> {
        let scope = crate::env::SessionScope::id_for("external-probe-test", "").expect("scope");
        crate::env::SessionEnv::open_roots(&scope, root, root, root)
            .expect("session env")
            .environment()
    }

    #[test]
    fn probes_claude_plugins_directory() {
        // 用临时 HOME 结构验证：`~` 取的是传入环境的 home，不再读进程家目录。
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        write_claude_plugin(&home, "demo", "Demo Plugin");
        let env = probe_env(&home);
        let found = find_claude_manifest_in(env.as_ref(), &home.join("demo"));
        assert!(found.is_some());

        let manifest = found.unwrap();
        let raw = fs::read_to_string(manifest).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["name"], "Demo Plugin");
    }

    /// 端到端：`~/.claude/plugins/<id>` 能被探测出来（home 来自环境，不是 `dirs::home_dir`）。
    #[test]
    fn probe_uses_the_given_environment_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let plugins = home.join(".claude").join("plugins");
        fs::create_dir_all(&plugins).unwrap();
        write_claude_plugin(&plugins, "demo", "Demo Plugin");
        let env = probe_env(&home);
        let probe = probe_external_plugin_sources(&env).expect("probe");
        assert_eq!(probe.total, 1, "sources={:?}", probe.sources);
        assert_eq!(probe.sources[0].id, "claude:demo");
        assert_eq!(probe.sources[0].plugin_name, "Demo Plugin");
    }

    #[test]
    fn finds_root_plugin_json_too() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        fs::write(
            home.join("plugin.json"),
            r#"{"name": "Root", "version": "0.1.0"}"#,
        )
        .unwrap();
        let env = probe_env(&home);
        assert!(find_claude_manifest_in(env.as_ref(), &home).is_some());
    }

    #[test]
    fn import_external_plugin_missing_source_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let env = probe_env(&home);
        let err = import_external_plugin("claude:not-exists", &env)
            .unwrap_err()
            .to_string();
        assert!(err.contains("未找到可导入来源"));
    }
}
