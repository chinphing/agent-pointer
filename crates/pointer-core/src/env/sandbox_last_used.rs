//! 用户容器的「上次使用」时间戳（落盘）。
//!
//! 内存里的 `last_used` 是 `Instant`，进程一重启就没了；空闲清扫要能判断
//! 「重启前就在跑、之后没人碰过」的容器，必须把时间戳落到
//! `<app data>/sandbox-last-used.json`：
//!
//! ```json
//! { "pointer-sbx-u-xxx": 1765000000 }
//! ```
//!
//! 约定：
//!
//! - 命中缓存（[`touch`]）时写，同一容器 1 分钟内只写一次——取环境的调用很密，
//!   不节流就是每秒几十次写盘；
//! - 容器销毁时删条目（[`forget`]）；
//! - 文件不存在 / 损坏一律当空表：宁可多留一个容器，也不能因为一行坏 JSON
//!   让清扫或取环境报错。
//!
//! 写盘失败只告警（best effort）：这份表只影响「能不能及时收掉空闲容器」，
//! 不该把正常请求拖失败。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 同一容器两次落盘之间的最小间隔。
const WRITE_THROTTLE: Duration = Duration::from_secs(60);

/// 时间戳表。`path = None` 表示落盘不可用（应用数据目录解析不出来），
/// 此时所有写操作退化成空操作。
pub(crate) struct LastUsedStore {
    path: Option<PathBuf>,
    /// 落盘节流：容器名 → 上次写盘时刻。
    touched: Mutex<HashMap<String, Instant>>,
}

impl LastUsedStore {
    /// 指到具体文件的表（测试用临时目录，避免碰真实应用数据）。
    pub(crate) fn at_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            touched: Mutex::new(HashMap::new()),
        }
    }

    /// 不落盘的表：应用数据目录解析不出来时用，读永远空、写永远跳过。
    pub(crate) fn disabled() -> Self {
        Self {
            path: None,
            touched: Mutex::new(HashMap::new()),
        }
    }

    fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    /// 整张表。文件不存在 / 损坏 → 空表。
    pub(crate) fn load(&self) -> HashMap<String, u64> {
        let Some(path) = self.path() else {
            return HashMap::new();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return HashMap::new();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// 某个容器的上次使用时刻（unix 秒）。
    pub(crate) fn last_used(&self, container: &str) -> Option<u64> {
        self.load().remove(container)
    }

    /// 记一次使用；同一容器 1 分钟内只写一次。
    pub(crate) fn touch(&self, container: &str) {
        if self.path().is_none() {
            return;
        }
        let now = Instant::now();
        if let Ok(mut touched) = self.touched.lock() {
            if let Some(last) = touched.get(container) {
                if now.saturating_duration_since(*last) < WRITE_THROTTLE {
                    return;
                }
            }
            touched.insert(container.to_string(), now);
        }
        self.touch_at(container, now_unix());
    }

    /// 直接写一个指定时间戳（`touch` 的实现，测试也用它铺「很久以前」的记录）。
    pub(crate) fn touch_at(&self, container: &str, unix_secs: u64) {
        if self.path().is_none() {
            return;
        }
        let mut map = self.load();
        if map.get(container).copied() == Some(unix_secs) {
            return;
        }
        map.insert(container.to_string(), unix_secs);
        self.store(&map);
    }

    /// 容器销毁后删掉记录（不删的话，同名容器重建会被当成「很久没用过」）。
    pub(crate) fn forget(&self, container: &str) {
        if let Ok(mut touched) = self.touched.lock() {
            touched.remove(container);
        }
        let mut map = self.load();
        if map.remove(container).is_some() {
            self.store(&map);
        }
    }

    fn store(&self, map: &HashMap<String, u64>) {
        let Some(path) = self.path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(text) = serde_json::to_string_pretty(map) else {
            return;
        };
        // 先写临时文件再改名：进程在写一半时被杀，不会留下半截 JSON。
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

/// 生产用的那张表：`<app data>/sandbox-last-used.json`。
pub(crate) fn production() -> &'static LastUsedStore {
    static STORE: OnceLock<LastUsedStore> = OnceLock::new();
    STORE.get_or_init(|| {
        crate::storage::app_data_dir()
            .map(|dir| LastUsedStore::at_path(dir.join("sandbox-last-used.json")))
            .unwrap_or_else(|error| {
                log::warn!("sandbox last-used: 应用数据目录不可用，跳过落盘: {error:#}");
                LastUsedStore::disabled()
            })
    })
}

/// 当前 unix 秒。
pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_and_forget_roundtrip_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = LastUsedStore::at_path(dir.path().join("sandbox-last-used.json"));

        store.touch_at("pointer-sbx-u-a", 1_700_000_000);
        assert_eq!(store.last_used("pointer-sbx-u-a"), Some(1_700_000_000));
        // 读的是磁盘：换一个实例（模拟进程重启）也要读得到。
        let reopened = LastUsedStore::at_path(dir.path().join("sandbox-last-used.json"));
        assert_eq!(reopened.last_used("pointer-sbx-u-a"), Some(1_700_000_000));

        reopened.forget("pointer-sbx-u-a");
        assert_eq!(store.last_used("pointer-sbx-u-a"), None);
    }

    #[test]
    fn corrupted_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sandbox-last-used.json");
        std::fs::write(&path, "{ not json").unwrap();
        let store = LastUsedStore::at_path(&path);
        assert!(store.load().is_empty());
        // 坏文件不该挡住后续写入。
        store.touch_at("pointer-sbx-u-b", 42);
        assert_eq!(store.last_used("pointer-sbx-u-b"), Some(42));
    }

    #[test]
    fn touch_is_throttled_within_a_minute() {
        let dir = tempfile::tempdir().unwrap();
        let store = LastUsedStore::at_path(dir.path().join("sandbox-last-used.json"));
        let container = "pointer-sbx-u-c";
        // 第一次 touch：真正写盘（并登记节流窗口）。
        store.touch(container);
        // 铺一个哨兵值（`touch_at` 不走节流），再用 touch 刷新：节流窗内不该写盘。
        store.touch_at(container, 200);
        store.touch(container);
        assert_eq!(
            store.last_used(container),
            Some(200),
            "同一容器 1 分钟内的第二次 touch 不该再写盘"
        );
    }

    #[test]
    fn disabled_store_never_panics() {
        let store = LastUsedStore::disabled();
        store.touch("pointer-sbx-u-d");
        store.forget("pointer-sbx-u-d");
        assert_eq!(store.last_used("pointer-sbx-u-d"), None);
    }
}
