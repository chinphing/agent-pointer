//! Deployment mode: `platform` (bound to a control plane) vs `standalone` (no control plane).
//!
//! Standalone is the default when nothing binds a control plane, so a local dev run
//! or a personal build behaves like a self-hosted install: local accounts and local
//! model keys, no login wall. `POINTER_DEPLOYMENT_MODE` overrides explicitly.
//!
//! # 档位只在配置就绪后定型
//!
//! 判定的两个输入 —— `POINTER_DEPLOYMENT_MODE` 与 `POINTER_API_BASE`（或构建期注入的
//! `POINTER_BUILTIN_API_BASE`）—— 都可能由部署配置在启动时才补齐
//! （`server_config::load_server_config` 把 `.env` / `pointer-server.toml` 写进进程环境）。
//! 在那之前读档位，读到的是「信息不全」的环境：把 platform 部署猜成 standalone 会
//! 静默关掉登录墙、license 校验与 balance gate。
//!
//! 所以这里不做「首次读取定型」：
//!
//! - [`init_from_env`] 在配置就绪后解析并定型（可重复调用，后一次覆盖前一次，
//!   因此补配置后再定型一定生效）；
//! - 定型前的读取**不猜**：[`try_deployment_mode`] 返回 `None`，[`deployment_mode`]
//!   在正式构建里直接报错（测试构建没有启动引导，按当前环境解析，见该函数文档）。

use std::sync::atomic::{AtomicU8, Ordering};

const ENV_DEPLOYMENT_MODE: &str = "POINTER_DEPLOYMENT_MODE";

/// Effective deployment mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentMode {
    /// No control plane: local accounts, local model keys, no login wall.
    Standalone,
    /// Bound to a control plane.
    Platform,
}

impl DeploymentMode {
    /// Wire/log string (`"standalone"` / `"platform"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standalone => "standalone",
            Self::Platform => "platform",
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::Standalone => STANDALONE,
            Self::Platform => PLATFORM,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            STANDALONE => Some(Self::Standalone),
            PLATFORM => Some(Self::Platform),
            _ => None,
        }
    }
}

/// 档位尚未定型：配置没就绪，或入口还没调用 [`init_from_env`]。
const UNRESOLVED: u8 = 0;
const STANDALONE: u8 = 1;
const PLATFORM: u8 = 2;

/// 只有 [`init_from_env`] 会写这个值；`UNRESOLVED` 表示「还没定型」。
static MODE: AtomicU8 = AtomicU8::new(UNRESOLVED);

/// `POINTER_DEPLOYMENT_MODE` wins when set; otherwise an unbound process is standalone.
fn derive_mode(explicit: &str, control_plane_bound: bool) -> DeploymentMode {
    match explicit {
        "standalone" => DeploymentMode::Standalone,
        "platform" => DeploymentMode::Platform,
        _ if control_plane_bound => DeploymentMode::Platform,
        _ => DeploymentMode::Standalone,
    }
}

/// Resolve the mode from the current process environment (no caching).
fn derive_from_env() -> DeploymentMode {
    let explicit = std::env::var(ENV_DEPLOYMENT_MODE)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    derive_mode(&explicit, crate::platform_endpoints::control_plane_bound())
}

/// 档位是否已定型：`init_from_env` 之后返回 `Some`，之前返回 `None`。
///
/// 需要「档位可能还没确定」的调用方用它；其余调用方用 [`deployment_mode`]。
pub fn try_deployment_mode() -> Option<DeploymentMode> {
    DeploymentMode::from_code(MODE.load(Ordering::SeqCst))
}

/// 解析当前进程环境并**定型**档位。
///
/// 必须在部署配置落地之后调用：服务端在 `server_config::load_server_config`
/// 末尾、桌面壳在 `run()` 启动处、`pointer-cli` 在设置完部署环境变量之后。
/// 可重复调用（后一次覆盖前一次），所以补配置后再定型一定生效。
pub fn init_from_env() {
    let mode = derive_from_env();
    MODE.store(mode.code(), Ordering::SeqCst);
    log::info!(
        "deployment_mode: {} (control_plane_bound={})",
        mode.as_str(),
        crate::platform_endpoints::control_plane_bound()
    );
}

/// Effective deployment mode string (`"platform"` or `"standalone"`).
///
/// # Panics
///
/// 定型前读取（[`try_deployment_mode`] 返回 `None`）—— 这里不猜默认档位：
/// 猜错会把 platform 部署静默降级成 standalone。
pub fn deployment_mode() -> &'static str {
    resolved_mode().as_str()
}

fn resolved_mode() -> DeploymentMode {
    #[cfg(test)]
    if let Some(mode) = TEST_MODE.with(|cell| cell.get()) {
        return mode;
    }
    match try_deployment_mode() {
        Some(mode) => mode,
        None => unresolved_mode(),
    }
}

#[cfg(test)]
thread_local! {
    static TEST_MODE: std::cell::Cell<Option<DeploymentMode>> =
        const { std::cell::Cell::new(None) };
}

/// 测试用：在当前线程临时覆盖档位，`Drop` 时恢复。
///
/// 单测进程里的 `MODE` 是全局的（部分用例会 `init_from_env()`），并行跑时
/// 全局改档位会串味；需要指定档位的用例用这个 guard 做线程级覆盖。
#[cfg(test)]
pub struct TestModeGuard {
    prev: Option<DeploymentMode>,
}

#[cfg(test)]
impl TestModeGuard {
    pub fn enter(mode: DeploymentMode) -> Self {
        let prev = TEST_MODE.with(|cell| cell.replace(Some(mode)));
        Self { prev }
    }
}

#[cfg(test)]
impl Drop for TestModeGuard {
    fn drop(&mut self) {
        TEST_MODE.with(|cell| cell.set(self.prev));
    }
}

/// 正式构建：定型前读取是**错误**，不是默认值。
#[cfg(not(test))]
fn unresolved_mode() -> DeploymentMode {
    log::error!(
        "deployment_mode: read before init_from_env — refusing to guess (guessing standalone \
         silently drops the login wall, the license check, and the balance gate)"
    );
    panic!(
        "deployment_mode 在 init_from_env 之前被读取：档位未定型，拒绝猜成 standalone \
         （入口应在部署配置就绪后调用 deployment_mode::init_from_env()）"
    );
}

/// 测试构建：单元测试没有启动引导（不读 server config），按当前进程环境解析。
///
/// 不写回 `MODE` —— `init_from_env` 仍是唯一的定型点，测试里显式调用它
/// （如 `env::mounts` 的用例）依旧能覆盖。
#[cfg(test)]
fn unresolved_mode() -> DeploymentMode {
    derive_from_env()
}

/// Whether the process runs standalone: no control plane to sign in to.
pub fn is_standalone() -> bool {
    resolved_mode() == DeploymentMode::Standalone
}

/// Whether the process runs bound to a control plane.
pub fn is_platform() -> bool {
    resolved_mode() == DeploymentMode::Platform
}

/// Whether the pre-chat platform session refresh can be skipped.
///
/// Without a control plane there is nothing to refresh, and a stale session left
/// over from a previous binding must not fail the turn. A standalone local session
/// never talks to a control plane either.
pub fn should_skip_platform_refresh(
    control_plane_bound: bool,
    standalone: bool,
    local_session: bool,
) -> bool {
    !control_plane_bound || (standalone && local_session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_mode_wins() {
        assert_eq!(
            derive_mode("standalone", true),
            DeploymentMode::Standalone
        );
        assert_eq!(derive_mode("platform", false), DeploymentMode::Platform);
    }

    #[test]
    fn unbound_defaults_to_standalone() {
        assert_eq!(derive_mode("", false), DeploymentMode::Standalone);
        assert_eq!(derive_mode("", true), DeploymentMode::Platform);
    }

    #[test]
    fn mode_strings_are_wire_stable() {
        assert_eq!(DeploymentMode::Standalone.as_str(), "standalone");
        assert_eq!(DeploymentMode::Platform.as_str(), "platform");
    }

    #[test]
    fn unresolved_state_is_not_a_mode() {
        // `UNRESOLVED` 绝不能解析成某个具体档位 —— 那是「还没定型」。
        assert_eq!(DeploymentMode::from_code(UNRESOLVED), None);
        assert_eq!(
            DeploymentMode::from_code(DeploymentMode::Standalone.code()),
            Some(DeploymentMode::Standalone)
        );
        assert_eq!(
            DeploymentMode::from_code(DeploymentMode::Platform.code()),
            Some(DeploymentMode::Platform)
        );
    }

    #[test]
    fn unbound_skips_platform_refresh() {
        // A stale session must not fail the turn when there is no control plane.
        assert!(should_skip_platform_refresh(false, true, false));
        assert!(should_skip_platform_refresh(false, false, false));
    }

    #[test]
    fn bound_refreshes_except_standalone_local_session() {
        assert!(!should_skip_platform_refresh(true, false, false));
        assert!(!should_skip_platform_refresh(true, true, false));
        assert!(should_skip_platform_refresh(true, true, true));
    }

    /// 入口必须在**任何**档位读取之前定型。
    ///
    /// 定型挪到入口第一句之后，"未定型"在正式构建里不可达——但前提是没人把读取
    /// 插到它前面。这条测试钉住顺序：两个入口文件里，第一次 `init_from_env()` 的
    /// 行号必须早于第一次 `is_standalone()` / `is_platform()`。
    #[test]
    fn entry_points_initialize_deployment_mode_before_any_read() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace root")
            .to_path_buf();
        let files = [
            root.join("src-tauri/src/lib.rs"),
            root.join("server/src/main.rs"),
        ];
        for path in files {
            let Ok(src) = std::fs::read_to_string(&path) else {
                // 只跑 pointer-core 单测的裁剪检出可能没有兄弟 crate；跳过而不是假绿。
                eprintln!("skip: {} not found", path.display());
                continue;
            };
            let first_init = src
                .find("deployment_mode::init_from_env()")
                .unwrap_or_else(|| panic!("{} 必须在入口调用 init_from_env()", path.display()));
            for read in ["deployment_mode::is_standalone()", "deployment_mode::is_platform()"] {
                if let Some(pos) = src.find(read) {
                    assert!(
                        first_init < pos,
                        "{}：{} 出现在 init_from_env() 之前，会在定型前读档位",
                        path.display(),
                        read
                    );
                }
            }
        }
    }
}
