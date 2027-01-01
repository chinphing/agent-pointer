//! 服务端管理员级设置（部署级开关）。
//!
//! 持久化到 `{app_data}/server_admin_settings.json`。启动期的 TOML / 环境变量
//! 提供默认值；管理员在客户端修改后写盘，之后以持久化值为准，并立即作用于
//! 共享工具注册表。

use crate::tools::{trigger_plugin_hooks, ToolRegistry};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

const SETTINGS_FILE: &str = "server_admin_settings.json";

static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

fn settings_lock() -> MutexGuard<'static, ()> {
    SETTINGS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerAdminSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_plugin_hooks_enabled: Option<bool>,
}

pub fn server_admin_settings_path() -> Result<PathBuf> {
    Ok(crate::storage::app_data_dir()?.join(SETTINGS_FILE))
}

fn load_from(path: &Path) -> Result<ServerAdminSettings> {
    let io = crate::env::process_io();
    if !io.exists(path) {
        return Ok(ServerAdminSettings::default());
    }
    let raw = io
        .read_to_string(path)
        .with_context(|| format!("读取服务端管理员设置失败：{}", path.display()))?;
    match serde_json::from_str(&raw) {
        Ok(settings) => Ok(settings),
        Err(err) => {
            log::warn!(
                "服务端管理员设置解析失败，回退默认值（{}）：{err}",
                path.display()
            );
            Ok(ServerAdminSettings::default())
        }
    }
}

fn save_to(path: &Path, settings: &ServerAdminSettings) -> Result<()> {
    let io = crate::env::process_io();
    if let Some(parent) = path.parent() {
        io.create_dir_all(parent)
            .with_context(|| format!("创建服务端管理员设置目录失败：{}", parent.display()))?;
    }
    let raw = serde_json::to_string_pretty(settings)?;
    io.write_file(path, raw.as_bytes())
        .with_context(|| format!("写入服务端管理员设置失败：{}", path.display()))
}

pub fn load_server_admin_settings() -> Result<ServerAdminSettings> {
    let path = server_admin_settings_path()?;
    load_from(&path)
}

pub fn save_server_admin_settings(settings: &ServerAdminSettings) -> Result<()> {
    let path = server_admin_settings_path()?;
    save_to(&path, settings)
}

/// 当前生效的 `trigger_plugin_hooks` 开关：持久化值优先，否则回退启动期配置。
pub fn effective_trigger_plugin_hooks_enabled() -> bool {
    match load_server_admin_settings() {
        Ok(settings) => settings
            .trigger_plugin_hooks_enabled
            .unwrap_or_else(crate::server_config::trigger_plugin_hooks_enabled),
        Err(err) => {
            log::warn!("读取服务端管理员设置失败，回退启动期配置：{err:#}");
            crate::server_config::trigger_plugin_hooks_enabled()
        }
    }
}

fn apply_trigger_plugin_hooks_tool(reg: &ToolRegistry, enabled: bool) {
    if enabled {
        trigger_plugin_hooks::register_all(reg);
    } else {
        reg.unregister("trigger_plugin_hooks");
    }
}

/// 保存开关并立即作用于共享工具注册表（下一轮对话即可看到变化）。
pub fn set_trigger_plugin_hooks_enabled(reg: &ToolRegistry, enabled: bool) -> Result<bool> {
    let _guard = settings_lock();
    let mut settings = load_server_admin_settings()?;
    settings.trigger_plugin_hooks_enabled = Some(enabled);
    save_server_admin_settings(&settings)?;
    apply_trigger_plugin_hooks_tool(reg, enabled);
    Ok(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    const ENV_KEY: &str = "POINTER_SERVER_TRIGGER_PLUGIN_HOOKS_ENABLED";

    struct EnvRestore(Option<OsString>);

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var(ENV_KEY, value),
                None => std::env::remove_var(ENV_KEY),
            }
        }
    }

    fn allow_trigger() -> Vec<String> {
        vec!["trigger_plugin_hooks".to_string()]
    }

    #[test]
    fn persisted_value_overrides_startup_default_and_updates_registry() {
        let _env_lock = crate::server_config::env_test_lock();
        let _restore = EnvRestore(std::env::var_os(ENV_KEY));
        let _data = crate::test_support::isolate_app_data_dir();

        std::env::set_var(ENV_KEY, "false");
        assert!(!effective_trigger_plugin_hooks_enabled());
        std::env::set_var(ENV_KEY, "true");
        assert!(effective_trigger_plugin_hooks_enabled());

        let reg = ToolRegistry::new();
        std::env::set_var(ENV_KEY, "false");
        assert!(set_trigger_plugin_hooks_enabled(&reg, true).unwrap());
        assert!(reg.get_def("trigger_plugin_hooks").is_some());
        assert_eq!(reg.openai_tools(&allow_trigger()).len(), 1);
        let appendix = crate::tools_system_appendix::generate_tools_system_appendix(
            &reg,
            &allow_trigger(),
        );
        assert!(appendix.contains("### `trigger_plugin_hooks`"));
        assert!(effective_trigger_plugin_hooks_enabled());

        std::env::set_var(ENV_KEY, "true");
        assert!(!set_trigger_plugin_hooks_enabled(&reg, false).unwrap());
        assert!(reg.get_def("trigger_plugin_hooks").is_none());
        assert!(reg.openai_tools(&allow_trigger()).is_empty());
        let appendix = crate::tools_system_appendix::generate_tools_system_appendix(
            &reg,
            &allow_trigger(),
        );
        assert!(appendix.is_empty(), "unexpected appendix: {appendix}");
        assert!(!effective_trigger_plugin_hooks_enabled());

        let raw = std::fs::read_to_string(server_admin_settings_path().unwrap()).unwrap();
        assert!(raw.contains("\"triggerPluginHooksEnabled\": false"));
    }

    #[test]
    fn corrupt_settings_file_falls_back_to_defaults() {
        let _env_lock = crate::server_config::env_test_lock();
        let _restore = EnvRestore(std::env::var_os(ENV_KEY));
        let _data = crate::test_support::isolate_app_data_dir();

        std::fs::write(server_admin_settings_path().unwrap(), "{not json").unwrap();
        std::env::set_var(ENV_KEY, "true");
        assert!(effective_trigger_plugin_hooks_enabled());
        assert_eq!(
            load_server_admin_settings().unwrap(),
            ServerAdminSettings::default()
        );
    }
}
