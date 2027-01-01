//! `trigger_plugin_hooks` tool: 主动触发服务端插件里 `ondemand: true` 的
//! `PostUserLogin` hook。

use crate::login_hooks::PluginHookOutcome;
use crate::session_ctx::SessionCtx;
use crate::tools::{ToolEntry, ToolHandler, ToolRegistry};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::sync::Arc;

const DOC: &str = include_str!("prompts/trigger_plugin_hooks.md");
const DOC_SOURCE: &str = "tools/prompts/trigger_plugin_hooks.md";
const MAX_OUTPUT_CHARS: usize = 4000;

pub fn register_all(reg: &ToolRegistry) {
    let handler: ToolHandler = Arc::new(run);
    reg.register(
        ToolEntry::new(
            "trigger_plugin_hooks",
            DOC_SOURCE,
            "high",
            false,
            DOC.trim(),
            handler,
        )
        .with_description("Trigger an on-demand hook of a server-scope plugin")
        .with_invocation_forces_approval(|args| {
            args.get("plugin")
                .and_then(Value::as_str)
                .is_some_and(crate::login_hooks::plugin_ondemand_requires_approval)
        })
        .with_subagent_inheritance(false),
    );
}

fn run(ctx: &SessionCtx, args: Value) -> Result<String> {
    let plugin = args
        .get("plugin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("缺少或空的 `plugin` 参数"))?
        .to_string();
    let login_user = ctx.user_id().trim().to_string();
    if login_user.is_empty() {
        return Err(anyhow!("当前会话没有用户身份，无法触发服务端插件 hook"));
    }

    let outcomes: Vec<PluginHookOutcome> = crate::env::run_blocking(|| -> Result<_> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(crate::login_hooks::trigger_plugin_hooks(
            &plugin,
            &login_user,
        ))
    })?;

    let plugin_id = outcomes
        .first()
        .map(|outcome| outcome.plugin_id.clone())
        .unwrap_or(plugin);
    let hooks: Vec<Value> = outcomes
        .iter()
        .map(|outcome| {
            json!({
                "command": outcome.command,
                "ok": outcome.error.is_none() && !outcome.timed_out && outcome.exit_code == Some(0),
                "exit_code": outcome.exit_code,
                "timed_out": outcome.timed_out,
                "duration_ms": u64::try_from(outcome.duration_ms).unwrap_or(u64::MAX),
                "stdout": truncate_output(&outcome.stdout, MAX_OUTPUT_CHARS),
                "stderr": truncate_output(&outcome.stderr, MAX_OUTPUT_CHARS),
                "error": outcome.error,
            })
        })
        .collect();
    Ok(serde_json::to_string_pretty(
        &json!({ "plugin": plugin_id, "hooks": hooks }),
    )?)
}

fn truncate_output(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars).collect();
    out.push_str("…[truncated]");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolRegistry;
    use std::fs;
    use std::sync::MutexGuard;

    #[test]
    fn registers_tool_with_schema_without_approval() {
        let reg = ToolRegistry::new();
        register_all(&reg);
        assert!(reg.get_def("trigger_plugin_hooks").is_some());
        assert_eq!(
            reg.tool_risk_level("trigger_plugin_hooks").as_deref(),
            Some("high")
        );
        assert!(!reg.tool_requires_approval("trigger_plugin_hooks"));
        assert!(!reg.tool_forces_approval("trigger_plugin_hooks"));
    }

    #[test]
    fn invocation_forces_approval_follows_plugin_entry() {
        let _data_lock: MutexGuard<'static, ()> = crate::storage::test_app_data_dir_lock();
        let app_data = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app_data.path().to_path_buf());
        let home_tmp = tempfile::tempdir().unwrap();
        let _home = crate::storage::TestPointerHome::set(home_tmp.path().join(".pointer"));

        let write = |dir: &str, hooks: &str| {
            let plugin = app_data.path().join("server-plugins").join(dir);
            fs::create_dir_all(plugin.join("hooks")).unwrap();
            fs::write(
                plugin.join("pointer-plugin.toml"),
                format!(
                    "[plugin]\nid = \"{dir}\"\nname = \"{dir}\"\nversion = \"1.0.0\"\napi_version = \"v1\"\n"
                ),
            )
            .unwrap();
            fs::write(plugin.join("hooks/hooks.json"), hooks).unwrap();
        };
        write(
            "needs-approval",
            r#"{"hooks":{"PostUserLogin":[{"command":"hooks/a.sh","ondemand":true,"requires_approval":true}]}}"#,
        );
        write(
            "no-approval",
            r#"{"hooks":{"PostUserLogin":[{"command":"hooks/a.sh","ondemand":true}]}}"#,
        );

        let reg = ToolRegistry::new();
        register_all(&reg);
        assert!(!reg.tool_requires_approval("trigger_plugin_hooks"));
        assert!(!reg.tool_forces_approval("trigger_plugin_hooks"));
        assert!(reg.tool_invocation_forces_approval(
            "trigger_plugin_hooks",
            &json!({"plugin": "needs-approval"})
        ));
        assert!(!reg.tool_invocation_forces_approval(
            "trigger_plugin_hooks",
            &json!({"plugin": "no-approval"})
        ));
        assert!(!reg.tool_invocation_forces_approval(
            "trigger_plugin_hooks",
            &json!({"plugin": "missing"})
        ));
        assert!(!reg.tool_invocation_forces_approval("trigger_plugin_hooks", &json!({})));
    }

    #[test]
    fn handler_rejects_missing_plugin_arg() {
        let ctx = crate::session_ctx::SessionCtx::new(
            crate::env::process_io(),
            "user-1",
            "conv-1",
            std::env::temp_dir(),
        );
        let err = run(&ctx, json!({})).unwrap_err();
        assert!(err.to_string().contains("plugin"), "unexpected: {err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn handler_runs_ondemand_hook_through_tool_bridge() {
        let _data_lock: MutexGuard<'static, ()> = crate::storage::test_app_data_dir_lock();
        let app_data = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app_data.path().to_path_buf());
        let home_tmp = tempfile::tempdir().unwrap();
        let _home = crate::storage::TestPointerHome::set(home_tmp.path().join(".pointer"));

        let plugin = app_data.path().join("server-plugins/cwpt-login");
        fs::create_dir_all(plugin.join("hooks")).unwrap();
        fs::write(
            plugin.join("pointer-plugin.toml"),
            "[plugin]\nid = \"cwpt-login\"\nname = \"CWPT\"\nversion = \"1.0.0\"\napi_version = \"v1\"\n",
        )
        .unwrap();
        fs::write(
            plugin.join("hooks/hooks.json"),
            r#"{"hooks":{"PostUserLogin":[{"command":"hooks/run.sh","ondemand":true}]}}"#,
        )
        .unwrap();
        let script = plugin.join("hooks/run.sh");
        fs::write(
            &script,
            "#!/bin/sh\necho handler-ok > \"$POINTER_WORKSPACE/handler.txt\"\necho handler-ok\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let ctx = crate::session_ctx::SessionCtx::new(
            crate::env::process_io(),
            "user-1",
            "conv-1",
            app_data.path(),
        );
        let raw = run(&ctx, json!({"plugin": "cwpt-login"})).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["plugin"], "cwpt-login");
        assert_eq!(value["hooks"][0]["ok"], true);
        assert_eq!(value["hooks"][0]["exit_code"], 0);
        assert!(value["hooks"][0]["stdout"]
            .as_str()
            .unwrap()
            .contains("handler-ok"));

        let workspace = crate::login_hooks::default_user_workspace("user-1").unwrap();
        assert!(workspace.join("handler.txt").exists());
    }
}
