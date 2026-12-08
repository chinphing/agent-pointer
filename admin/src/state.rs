//! 进程内共享状态。
//!
//! 刻意**不**在这里放任何「跨请求要活下来」的业务状态：
//! 授权码已落库（`oauth_codes`），会话在库里，包在磁盘上。
//! 这样多实例部署时各进程之间没有隐式耦合。

use std::sync::Arc;

use crate::auth_cache::AuthCache;
use crate::config::AdminConfig;
use crate::db::AdminStore;

pub struct AppState {
    pub store: AdminStore,
    pub config: AdminConfig,
    /// 鉴权结果的进程内缓存（TTL 30s，改权限/停用/登出主动失效）。
    ///
    /// 只缓存「已验过的身份」，不缓存任何业务数据；多实例部署时各进程各有一份，
    /// 靠 TTL + 失效兜住一致性。
    pub auth_cache: AuthCache,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(store: AdminStore, config: AdminConfig) -> Shared {
        let auth_cache = AuthCache::from_config(&config);
        Arc::new(Self {
            store,
            config,
            auth_cache,
        })
    }
}
