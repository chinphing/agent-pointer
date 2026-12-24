//! 鉴权结果的进程内缓存。
//!
//! 管理后台每个请求都要过一遍 `current_auth`：查会话 → 查用户 → 查角色 → 查权限。
//! 远程库上这是 4~5 个往返，而结果在 30 秒内几乎不会变（角色、权限、状态都是
//! 管理员手动改的）。所以按 token 缓存一小段时间，命中即 0 次查询。
//!
//! 三条硬约束：
//!
//! 1. **key 带租户**：多租户部署下同一个 token 不该跨租户命中。
//! 2. **key 存哈希**：内存里不留明文 token（与 `sessions` 表只存 sha256 一致）。
//! 3. **改权限/改角色/停用/登出必须主动失效**，不能只靠 TTL——
//!    否则「刚停用的账号还能用 30 秒」是安全事故，不是性能问题。
//!
//! TTL 由 `POINTER_ADMIN_AUTH_CACHE_SECS` 控制，`0` 表示关闭（每次回库）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::db::sha256_hex;
use crate::http::auth::AdminAuth;

struct Entry {
    auth: AdminAuth,
    expires_at: Instant,
}

pub struct AuthCache {
    ttl: Duration,
    /// `tenant:sha256(token)` → 鉴权结果。
    entries: Mutex<HashMap<String, Entry>>,
}

impl AuthCache {
    /// `ttl_secs = 0` 表示关闭缓存。
    pub fn new(ttl_secs: u64) -> Self {
        Self {
            ttl: Duration::from_secs(ttl_secs),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn from_config(config: &crate::config::AdminConfig) -> Self {
        Self::new(config.auth_cache_secs)
    }

    pub fn enabled(&self) -> bool {
        !self.ttl.is_zero()
    }

    fn key(tenant_id: &str, token: &str) -> String {
        format!("{tenant_id}:{}", sha256_hex(token.as_bytes()))
    }

    fn with_entries<R>(&self, f: impl FnOnce(&mut HashMap<String, Entry>) -> R) -> R {
        // 中毒也继续：缓存不该因为别处 panic 而让整个后台不可用。
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// 命中且未过期才返回。
    pub fn get(&self, tenant_id: &str, token: &str) -> Option<AdminAuth> {
        if !self.enabled() {
            return None;
        }
        let key = Self::key(tenant_id, token);
        let now = Instant::now();
        self.with_entries(|entries| {
            let entry = entries.get(&key)?;
            if entry.expires_at <= now {
                entries.remove(&key);
                return None;
            }
            Some(entry.auth.clone())
        })
    }

    pub fn put(&self, tenant_id: &str, token: &str, auth: &AdminAuth) {
        if !self.enabled() {
            return;
        }
        let key = Self::key(tenant_id, token);
        let now = Instant::now();
        let expires_at = now + self.ttl;
        self.with_entries(|entries| {
            // 顺带清理过期项：管理端并发很低，不需要后台任务。
            if entries.len() >= 64 {
                entries.retain(|_, e| e.expires_at > now);
            }
            entries.insert(
                key,
                Entry {
                    auth: auth.clone(),
                    expires_at,
                },
            );
        });
    }

    /// 登出：只作废这一个 token。
    pub fn invalidate_token(&self, tenant_id: &str, token: &str) {
        let key = Self::key(tenant_id, token);
        self.with_entries(|entries| {
            entries.remove(&key);
        });
    }

    /// 改密 / 停用 / 改角色：这个人的所有会话结果一起作废。
    pub fn invalidate_user(&self, user_id: &str) {
        self.with_entries(|entries| {
            entries.retain(|_, e| e.auth.user.id != user_id);
        });
    }

    /// 改角色权限：影响范围是整个角色，直接清空最省事也最不会漏。
    pub fn clear(&self) {
        self.with_entries(|entries| entries.clear());
    }

    /// 仅用于诊断/测试：当前条目数。
    pub fn len(&self) -> usize {
        self.with_entries(|entries| entries.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn auth(user_id: &str) -> AdminAuth {
        AdminAuth {
            user: crate::users::User {
                id: user_id.to_string(),
                tenant_id: "default".to_string(),
                username: user_id.to_string(),
                display_name: user_id.to_string(),
                status: crate::users::STATUS_ACTIVE.to_string(),
                created_at: 0,
                last_login_at: None,
                phone: None,
            },
            permissions: HashSet::from(["user:read".to_string()]),
            roles: vec!["admin".to_string()],
            via_token: None,
        }
    }

    #[test]
    fn hit_after_put() {
        let cache = AuthCache::new(30);
        assert!(cache.get("default", "tok").is_none());
        cache.put("default", "tok", &auth("u1"));
        let hit = cache.get("default", "tok").expect("命中");
        assert_eq!(hit.user.id, "u1");
        assert!(hit.has("user:read"));
    }

    /// 多租户下同一个 token 不能串号。
    #[test]
    fn cache_is_tenant_scoped() {
        let cache = AuthCache::new(30);
        cache.put("tenant-a", "tok", &auth("u1"));
        assert!(cache.get("tenant-a", "tok").is_some());
        assert!(
            cache.get("tenant-b", "tok").is_none(),
            "换租户不能命中同一份鉴权结果"
        );
    }

    /// TTL = 0 等于关闭：连 put 都不该留下条目。
    #[test]
    fn zero_ttl_disables_cache() {
        let cache = AuthCache::new(0);
        assert!(!cache.enabled());
        cache.put("default", "tok", &auth("u1"));
        assert!(cache.get("default", "tok").is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn logout_invalidates_only_that_token() {
        let cache = AuthCache::new(30);
        cache.put("default", "tok-a", &auth("u1"));
        cache.put("default", "tok-b", &auth("u1"));
        cache.invalidate_token("default", "tok-a");
        assert!(cache.get("default", "tok-a").is_none());
        assert!(cache.get("default", "tok-b").is_some(), "别的会话不该被牵连");
    }

    /// 停用 / 改密 / 改角色：这个人的所有 token 一起失效。
    #[test]
    fn user_invalidation_clears_every_session() {
        let cache = AuthCache::new(30);
        cache.put("default", "tok-a", &auth("u1"));
        cache.put("default", "tok-b", &auth("u1"));
        cache.put("default", "tok-c", &auth("u2"));
        cache.invalidate_user("u1");
        assert!(cache.get("default", "tok-a").is_none());
        assert!(cache.get("default", "tok-b").is_none());
        assert!(cache.get("default", "tok-c").is_some(), "别人不受影响");
    }

    #[test]
    fn clear_drops_everything() {
        let cache = AuthCache::new(30);
        cache.put("default", "tok", &auth("u1"));
        cache.clear();
        assert!(cache.is_empty());
    }

    /// 过期项在读取时被清掉，不会越堆越多。
    #[test]
    fn expired_entries_are_dropped_on_read() {
        let cache = AuthCache::new(30);
        cache.put("default", "tok", &auth("u1"));
        // 直接把过期时间拨到过去，避免测试里 sleep
        cache.with_entries(|entries| {
            for entry in entries.values_mut() {
                entry.expires_at = Instant::now() - Duration::from_secs(1);
            }
        });
        assert!(cache.get("default", "tok").is_none());
        assert!(cache.is_empty(), "过期项应顺手删掉");
    }

    /// 内存里不留明文 token。
    #[test]
    fn keys_are_hashed_not_plaintext() {
        let cache = AuthCache::new(30);
        cache.put("default", "super-secret-token", &auth("u1"));
        let keys: Vec<String> = cache.with_entries(|entries| entries.keys().cloned().collect());
        assert_eq!(keys.len(), 1);
        assert!(!keys[0].contains("super-secret-token"), "{}", keys[0]);
        assert!(keys[0].starts_with("default:"));
        assert_eq!(keys[0].len(), "default:".len() + 64);
    }
}
