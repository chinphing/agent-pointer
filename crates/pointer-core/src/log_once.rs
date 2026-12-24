//! 进程内「同一状态只打一条 INFO」的日志去重。
//!
//! 有些日志点按**请求**执行而不是按**生命周期**执行：`ProviderConfig::from_env()` 在
//! `workspace_service` 里就有多个调用点，`SessionEnv::try_new()` 每个 workspace 请求都会
//! 建一次会话环境。逐条 INFO 会按请求频率刷屏（实测十几万行/天），把真正的错误淹掉。
//!
//! 这里按「通道 + 指纹」记住上次打过的内容：
//!
//! - 首次，或指纹真的变了 → `INFO`（现场排查第一眼看的就是这条）；
//! - 与上次相同 → `DEBUG`（默认 `RUST_LOG=info` 下不出现）。
//!
//! 指纹就是那条日志正文本身：字段少拼一个也不会导致「配置变了却没打」。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// 执行环境配置（`ProviderConfig::from_env`）。
pub(crate) const CHANNEL_ENVIRONMENT: &str = "environment";
/// 会话环境（`SessionEnv::try_new`）。
pub(crate) const CHANNEL_SESSION_ENV: &str = "session env";
/// 用户目录安装源（`ensure_user_layout` 每个请求跑一次）。
///
/// 同一通道里只有一份指纹，所以调用方要按 sibling 拼出独立通道
/// （`plugins` / `agents` 交替调用会把指纹顶掉，等于每轮都重打）。
pub(crate) const CHANNEL_INSTALL_SOURCES: &str = "install sources";
/// org 技能 / 插件后台同步（未登录时只打一条 INFO）。
pub(crate) const CHANNEL_ORG_SYNC: &str = "org sync";
/// 连接器市场后台同步（未登录时只打一条 INFO）。
pub(crate) const CHANNEL_CONNECTOR_SYNC: &str = "connector sync";

/// 上次打过的指纹，按通道分开。进程内只有这一份，所以「只打一次」跨线程成立。
fn seen() -> &'static Mutex<HashMap<String, String>> {
    static SEEN: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 这个指纹是不是「首次 / 变了」。是则记住它并返回 `true`。
///
/// 锁只保护指纹比较，日志在锁外打：logger 若走到本模块也不会自锁。
///
/// `channel` 允许是运行期拼出来的（例如按 sibling 名分通道），所以用 `&str`。
fn claim(channel: &str, fingerprint: &str) -> bool {
    let mut guard = seen()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match guard.get(channel) {
        Some(previous) if previous == fingerprint => false,
        _ => {
            guard.insert(channel.to_string(), fingerprint.to_string());
            true
        }
    }
}

/// 首次 / 指纹变化时打 `INFO`，否则降到 `DEBUG`。`message` 同时充当指纹。
pub(crate) fn log_when_changed(channel: &str, message: String) {
    if claim(channel, &message) {
        log::info!("{message}");
    } else {
        log::debug!("{message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 首次是「新」，重复不再打；内容变了重新打；变回旧值也算变。
    #[test]
    fn claims_only_first_or_changed_fingerprint() {
        assert!(claim("test-log-once-repeat", "a"));
        assert!(!claim("test-log-once-repeat", "a"));
        assert!(!claim("test-log-once-repeat", "a"));
        assert!(claim("test-log-once-repeat", "b"));
        assert!(!claim("test-log-once-repeat", "b"));
        assert!(claim("test-log-once-repeat", "a"));
    }

    /// 通道之间互不影响：会话环境换了范围不该让执行环境配置重打（反之亦然）。
    #[test]
    fn channels_keep_independent_state() {
        assert!(claim("test-log-once-channel-a", "same"));
        assert!(claim("test-log-once-channel-b", "same"));
        assert!(!claim("test-log-once-channel-a", "same"));
        assert!(!claim("test-log-once-channel-b", "same"));
    }

    /// 运行期拼出来的通道（按 sibling 名分通道）同样互不影响：
    /// 这是 `install sources` 不刷屏的前提——两个 sibling 交替调用不能顶掉对方指纹。
    #[test]
    fn dynamic_channels_do_not_clobber_each_other() {
        let plugins = format!("{} plugins", CHANNEL_INSTALL_SOURCES);
        let agents = format!("{} agents", CHANNEL_INSTALL_SOURCES);
        assert_ne!(plugins, agents);

        assert!(claim(&plugins, "no install source"));
        assert!(claim(&agents, "no install source"));
        assert!(!claim(&plugins, "no install source"));
        assert!(!claim(&agents, "no install source"));
    }
}
