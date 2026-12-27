//! 管理后台 HTTP API。

pub mod auth;
pub mod billing;
pub mod conversations;
pub mod error;
pub mod guard;
pub mod insight;
pub mod market;
pub mod recommendations;
pub mod resources;
pub mod roles;
pub mod tokens;
pub mod users;

use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, post};
use axum::Router;

use crate::http::guard::GuardRoute;
use crate::state::Shared;

/// 路由表。鉴权在路由声明上完成（`login_only` / `require`），
/// 所以需要拿到 `Shared` 才能挂中间件。
pub fn router(state: Shared) -> Router<Shared> {
    Router::new()
        // 私有仓扩展：默认是空 Router，开源版行为不变。
        .merge(crate::ext::router(&state))
        .route("/api/admin/auth/captcha", get(auth::issue_captcha))
        .route("/api/admin/auth/login", post(auth::login))
        .route("/api/admin/auth/logout", post(auth::logout))
        .route("/api/admin/me", get(auth::me).login_only(&state))
        .route(
            "/api/admin/me/password",
            post(auth::change_my_password).login_only(&state),
        )
        .route(
            "/api/admin/tokens",
            get(tokens::list_tokens)
                .post(tokens::create_token)
                .login_only(&state),
        )
        .route(
            "/api/admin/tokens/:id",
            delete(tokens::revoke_token).login_only(&state),
        )
        .route(
            "/api/admin/market/publish",
            // 技能 / 插件包上限 20 MiB，额外留 1 MiB 给 multipart 边界与表单字段。
            post(market::publish).login_only(&state).layer(DefaultBodyLimit::max(
                crate::versions::MAX_ZIP_BYTES + 1024 * 1024,
            )),
        )
        .route(
            "/api/admin/users",
            // `require` 作用于整条 MethodRouter，不是只作用于它前面那个方法：
            // 直接串 `get(..).require("user:read").post(..).require("user:write")`
            // 会让 GET 也要求 `user:write`，只读角色拿不到列表。
            // 用 `merge` 把两个方法各自包一层，layer 才只覆盖自己那个方法。
            get(users::list_users)
                .require(&state, "user:read")
                .merge(post(users::create_user).require(&state, "user:write")),
        )
        .route(
            "/api/admin/users/import",
            post(users::import_users).require(&state, "user:write"),
        )
        .route(
            "/api/admin/users/:id/status",
            post(users::set_user_status).require(&state, "user:write"),
        )
        .route(
            "/api/admin/users/:id/phone",
            post(users::set_user_phone).require(&state, "user:write"),
        )
        .route(
            "/api/admin/users/:id/password",
            post(users::reset_user_password).require(&state, "user:write"),
        )
        .route(
            "/api/admin/users/:id/roles",
            post(users::set_user_roles).require(&state, "user:write"),
        )
        .route(
            "/api/admin/users/:id/wallet",
            get(billing::get_wallet).require(&state, "usage:read"),
        )
        .route(
            "/api/admin/users/:id/wallet/grant",
            post(billing::grant_wallet).require(&state, "usage:write"),
        )
        .route(
            "/api/admin/model-prices",
            get(billing::list_prices)
                .require(&state, "usage:read")
                .merge(post(billing::set_price).require(&state, "usage:write")),
        )
        .route(
            "/api/admin/model-prices/base",
            axum::routing::put(billing::set_base_price).require(&state, "usage:write"),
        )
        .route(
            "/api/admin/model-prices/:model",
            axum::routing::delete(billing::clear_price).require(&state, "usage:write"),
        )
        .route("/api/admin/my-wallet", get(billing::my_wallet).login_only(&state))
        .route(
            "/api/admin/my-wallet/ledger",
            get(billing::my_ledger).login_only(&state),
        )
        .route("/api/admin/my-usage", get(insight::my_usage).login_only(&state))
        .route(
            "/api/admin/roles",
            get(roles::list_roles)
                .require(&state, "role:read")
                .merge(post(roles::create_role).require(&state, "role:write")),
        )
        .route(
            "/api/admin/roles/:id",
            // 两个方法权限相同，只挂一层：挂两次会让 PUT/DELETE 各鉴权两遍。
            axum::routing::put(roles::update_role)
                .delete(roles::delete_role)
                .require(&state, "role:write"),
        )
        .route(
            "/api/admin/permissions",
            get(roles::list_permissions).require(&state, "role:read"),
        )
        .route(
            "/api/admin/releases",
            get(crate::releases::admin_list)
                .require(&state, "release:read")
                .merge(post(crate::releases::admin_create).require(&state, "release:write")),
        )
        .route(
            "/api/admin/releases/:id",
            delete(crate::releases::admin_delete).require(&state, "release:write"),
        )
        .route(
            "/api/admin/releases/:id/publish",
            post(crate::releases::admin_publish).require(&state, "release:write"),
        )
        .route(
            "/api/admin/releases/:id/artifacts/reuse",
            post(crate::releases::admin_reuse_artifacts).require(&state, "release:write"),
        )
        .route(
            "/api/admin/releases/:id/artifacts",
            // 安装包动辄上百 MB，默认 2 MiB 的 body 限制会让 multipart 解析失败
            post(crate::releases::admin_upload_artifact).require(&state, "release:write")
                .layer(DefaultBodyLimit::max(crate::releases::MAX_ARTIFACT_BYTES)),
        )
        .route(
            "/api/admin/releases/:id/artifacts/:kind",
            delete(crate::releases::admin_delete_artifact).require(&state, "release:write"),
        )
        .route(
            "/api/admin/resources",
            // `login_only` 只挂一次：以前是 `get(..).login_only()` +
            // `.post(..).login_only()`，两个 layer 都包住了整条 MethodRouter，
            // 于是 GET 会鉴权两遍（日志里 queries 翻倍、auth 也翻倍）。
            get(resources::list_resources)
                .post(resources::create_resource)
                .login_only(&state),
        )
        .route(
            "/api/admin/resources/:id",
            get(resources::get_resource)
                .put(resources::update_resource)
                .delete(resources::delete_resource)
                .login_only(&state),
        )
        .route(
            "/api/admin/resources/:id/grants",
            get(resources::get_grants)
                .put(resources::replace_grants)
                .login_only(&state),
        )
        .route(
            "/api/admin/providers/test",
            post(resources::test_provider).require(&state, "provider:write"),
        )
        .route(
            "/api/admin/resources/:id/reveal",
            post(resources::reveal_secret).require(&state, "provider:reveal"),
        )
        .route(
            "/api/admin/resources/:id/versions",
            // 守卫必须挂：handler 取 `Extension<AdminAuth>`，漏挂就是 500。
            // 具体权限按资源类型在 handler 里判（`version_perms`），这里只兜登录。
            get(resources::list_versions)
                .post(resources::upload_version)
                .login_only(&state)
                // 技能包上限 20 MiB，默认 2 MiB 的 body 限制会直接 413
                .layer(DefaultBodyLimit::max(crate::versions::MAX_ZIP_BYTES)),
        )
        .route(
            "/api/admin/resources/:id/versions/:vid/publish",
            post(resources::publish_version).login_only(&state),
        )
        .route(
            "/api/admin/resources/:id/versions/:vid",
            delete(resources::delete_version).login_only(&state),
        )
        .route("/api/admin/usage", get(insight::usage).require(&state, "usage:read"))
        .route(
            "/api/admin/usage/quota/:id",
            get(insight::get_quota)
                .require(&state, "usage:read")
                .merge(axum::routing::put(insight::set_quota).require(&state, "usage:write")),
        )
        .route(
            "/api/admin/conversations",
            get(conversations::list).require(&state, "conversation:read"),
        )
        .route(
            "/api/admin/conversations/:conversation_id/tabs",
            get(conversations::tabs).require(&state, "conversation:read"),
        )
        .route(
            "/api/admin/threads/:thread_id/turns",
            get(conversations::turns).require(&state, "conversation:read"),
        )
        .route(
            "/api/admin/turns/:turn_id",
            get(conversations::turn).require(&state, "conversation:read"),
        )
        .route("/api/admin/audit", get(insight::audit_log).require(&state, "audit:read"))
        .route(
            "/api/admin/overview",
            get(insight::overview).require(&state, "system:read"),
        )
        .route(
            "/api/admin/recommendations",
            get(recommendations::get_recommendations)
                .require(&state, "system:read")
                .merge(
                    axum::routing::put(recommendations::set_recommendations)
                        .require(&state, "system:write"),
                ),
        )
}
