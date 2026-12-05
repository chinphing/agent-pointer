//! 进程入口形态：同一套库既跑在桌面壳里，也跑在服务端壳里，判定口径不同。
//!
//! 桌面壳（Tauri 应用）固定宿主直跑，服务端的部署档位开关与它无关。
//! 服务端壳（pointer-server / pointer-cli / pointer-channels）沿用部署配置语义。
//! 默认值取服务端：没有显式声明入口的进程保持既有行为。

use std::sync::atomic::{AtomicU8, Ordering};

/// 进程入口形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessEntry {
    /// 服务端壳：执行档位由部署配置决定。
    Server,
    /// 桌面壳：执行档位固定宿主直跑（`local` + `host`）。
    Desktop,
}

impl ProcessEntry {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Desktop => "desktop",
        }
    }
}

/// 入口标记只在启动时写一次，之后全进程只读。
static ENTRY: AtomicU8 = AtomicU8::new(ProcessEntry::Server as u8);

/// 声明本进程的入口形态；由各入口在构建 `AppState` 之前调用。
pub fn set(entry: ProcessEntry) {
    ENTRY.store(entry as u8, Ordering::SeqCst);
}

/// 当前进程的入口形态。
pub fn current() -> ProcessEntry {
    match ENTRY.load(Ordering::SeqCst) {
        value if value == ProcessEntry::Desktop as u8 => ProcessEntry::Desktop,
        _ => ProcessEntry::Server,
    }
}

/// 是否桌面壳。
pub fn is_desktop_shell() -> bool {
    current() == ProcessEntry::Desktop
}
