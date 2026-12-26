//! Pointer 企业控制面（管理端）。
//!
//! 独立进程：server 与桌面客户端都是它的 OAuth 客户端，凭证由它统一下发。
//! 不依赖 `pointer-core`，只依赖 `pointer-contract`（纯类型 + 哈希）。

/// 重新导出 sqlx，供扩展 crate（如 `pointer-admin-enterprise`）使用。
///
/// 扩展 crate 若自己声明一份 `sqlx`，依赖图里会出现两个 `sqlx_core`，
/// `Pool<Any>` / `Query` 的类型来自不同实例 → 满屏 `Executor` 未实现的报错。
/// 统一从本 crate 取，版本永不分叉。
pub use sqlx;

pub mod app;
pub mod audit;
pub mod auth_cache;
pub mod billing;
pub mod boot;
pub mod captcha;
pub mod config;
pub mod conversations;
pub mod credentials;
pub mod crypto;
pub mod db;
pub mod ext;
pub mod grants;
pub mod home;
pub mod http;
pub mod legal;
pub mod oauth;
pub mod password;
pub mod rbac;
pub mod recommendations;
pub mod releases;
pub mod resources;
pub mod schema;
pub mod seed;
pub mod sessions;
pub mod state;
pub mod tokens;
pub mod trace;
pub mod usage;
pub mod users;
pub mod versions;

#[cfg(test)]
pub(crate) mod test_support;
