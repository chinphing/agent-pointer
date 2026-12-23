//! API 令牌：给脚本 / CI 用 Bearer 调用管理端接口。
//!
//! 明文形如 `ptr_admin_<64 位 hex>`，库里只存 `sha256(明文)` 与可辨认的前缀
//! （`ptr_admin_` + 前 6 位 hex）。明文只在创建时返回一次，之后无法从库里还原。

use anyhow::{anyhow, Result};
use sqlx::any::AnyRow;
use sqlx::{Any, Row};

use crate::db::{now_ts, random_id, sha256_hex, AdminStore};

/// 明文前缀：一眼能认出是管理端 API 令牌。
pub const TOKEN_PREFIX: &str = "ptr_admin_";
/// 随机部分的字节数（hex 后 64 位）。
const TOKEN_BYTES: usize = 32;
/// 前缀里保留的随机 hex 位数。
const PREFIX_HEX_LEN: usize = 6;

/// 令牌可申请的 scope 白名单。
pub const ALLOWED_SCOPES: &[&str] = &[
    "skill:read",
    "skill:write",
    "skill:publish",
    "skill:delete",
    "plugin:read",
    "plugin:write",
    "plugin:publish",
    "plugin:delete",
    "connector:read",
    "connector:write",
    "connector:publish",
    "connector:delete",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub name: String,
    pub token_prefix: String,
    pub scopes: Vec<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
}

const COLS: &str = "id, tenant_id, user_id, name, token_prefix, scopes, created_at, \
                    expires_at, last_used_at";

fn map_token(row: &AnyRow) -> Result<Token> {
    let raw_scopes: String = row.try_get(5)?;
    let scopes: Vec<String> = serde_json::from_str(&raw_scopes).unwrap_or_default();
    Ok(Token {
        id: row.try_get(0)?,
        tenant_id: row.try_get(1)?,
        user_id: row.try_get(2)?,
        name: row.try_get(3)?,
        token_prefix: row.try_get(4)?,
        scopes,
        created_at: row.try_get(6)?,
        expires_at: row.try_get(7)?,
        last_used_at: row.try_get(8)?,
    })
}

fn normalize_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(anyhow!("令牌名称不能为空"));
    }
    if name.chars().count() > 128 {
        return Err(anyhow!("令牌名称过长（最多 128 字符）"));
    }
    Ok(name.to_string())
}

fn normalize_scopes(scopes: &[String]) -> Result<Vec<String>> {
    if scopes.is_empty() {
        return Err(anyhow!("至少选择一个 scope"));
    }
    let mut out: Vec<String> = Vec::with_capacity(scopes.len());
    for raw in scopes {
        let scope = raw.trim();
        if !ALLOWED_SCOPES.contains(&scope) {
            return Err(anyhow!("未知 scope：{scope}"));
        }
        if !out.iter().any(|s| s == scope) {
            out.push(scope.to_string());
        }
    }
    Ok(out)
}

fn random_hex() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; TOKEN_BYTES];
    rand::thread_rng().fill_bytes(&mut bytes);
    crate::db::hex_encode(&bytes)
}

/// 创建令牌，返回 `(令牌记录, 明文)`。明文只此一次。
pub async fn create(
    store: &AdminStore,
    tenant_id: &str,
    user_id: &str,
    name: &str,
    scopes: &[String],
    expires_at: Option<i64>,
) -> Result<(Token, String)> {
    let name = normalize_name(name)?;
    let scopes = normalize_scopes(scopes)?;

    let random = random_hex();
    let plaintext = format!("{TOKEN_PREFIX}{random}");
    let token_prefix = format!("{TOKEN_PREFIX}{}", &random[..PREFIX_HEX_LEN]);
    let token_hash = sha256_hex(plaintext.as_bytes());
    let scopes_json = serde_json::to_string(&scopes)?;

    let id = random_id();
    let now = now_ts();
    let sql = store.sql(
        "INSERT INTO api_tokens
         (id, tenant_id, user_id, name, token_prefix, token_hash, scopes, created_at,
          expires_at, last_used_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)",
    );
    sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(&id)
        .bind(tenant_id)
        .bind(user_id)
        .bind(&name)
        .bind(&token_prefix)
        .bind(&token_hash)
        .bind(&scopes_json)
        .bind(now)
        .bind(expires_at)
        .execute(store.pool())
        .await?;

    Ok((
        Token {
            id,
            tenant_id: tenant_id.to_string(),
            user_id: user_id.to_string(),
            name,
            token_prefix,
            scopes,
            created_at: now,
            expires_at,
            last_used_at: None,
        },
        plaintext,
    ))
}

/// 列出某个用户自己的令牌（新的在前）。
pub async fn list_for_user(
    store: &AdminStore,
    tenant_id: &str,
    user_id: &str,
) -> Result<Vec<Token>> {
    let sql = store.sql(&format!(
        "SELECT {COLS} FROM api_tokens
         WHERE tenant_id = ? AND user_id = ?
         ORDER BY created_at DESC, id"
    ));
    let rows = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(tenant_id)
        .bind(user_id)
        .fetch_all(store.pool())
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        out.push(map_token(row)?);
    }
    Ok(out)
}

/// 按明文查令牌。不存在、不属于该租户或已过期都返回 `None`。
pub async fn lookup(store: &AdminStore, tenant_id: &str, plaintext: &str) -> Result<Option<Token>> {
    let token_hash = sha256_hex(plaintext.as_bytes());
    let sql = store.sql(&format!(
        "SELECT {COLS} FROM api_tokens WHERE tenant_id = ? AND token_hash = ?"
    ));
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(tenant_id)
        .bind(&token_hash)
        .fetch_optional(store.pool())
        .await?;
    let Some(row) = row else { return Ok(None) };
    let token = map_token(&row)?;
    if let Some(expires_at) = token.expires_at {
        if expires_at <= now_ts() {
            return Ok(None);
        }
    }
    Ok(Some(token))
}

/// 吊销：只能删自己的令牌。返回是否真的删掉了一行。
pub async fn revoke(
    store: &AdminStore,
    tenant_id: &str,
    user_id: &str,
    token_id: &str,
) -> Result<bool> {
    let sql = store.sql("DELETE FROM api_tokens WHERE id = ? AND tenant_id = ? AND user_id = ?");
    let changed = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(token_id)
        .bind(tenant_id)
        .bind(user_id)
        .execute(store.pool())
        .await?
        .rows_affected();
    Ok(changed > 0)
}

/// 记一次使用时间（鉴权成功后调用）。
pub async fn touch_last_used(store: &AdminStore, id: &str) -> Result<()> {
    let sql = store.sql("UPDATE api_tokens SET last_used_at = ? WHERE id = ?");
    sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(now_ts())
        .bind(id)
        .execute(store.pool())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::DEFAULT_TENANT;
    use crate::users;

    async fn store_with_user() -> (AdminStore, String) {
        let store = AdminStore::connect_in_memory().await.expect("store");
        let user = users::create(
            &store,
            DEFAULT_TENANT,
            "token-user",
            "令牌用户",
            "pw-123456",
        )
        .await
        .expect("user");
        (store, user.id)
    }

    fn scopes(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[tokio::test]
    async fn create_stores_hash_and_returns_plaintext_once() {
        let (store, user_id) = store_with_user().await;
        let (token, plaintext) = create(
            &store,
            DEFAULT_TENANT,
            &user_id,
            "CI 发布",
            &scopes(&["skill:write", "skill:publish"]),
            None,
        )
        .await
        .expect("create");

        assert!(plaintext.starts_with(TOKEN_PREFIX));
        assert_eq!(plaintext.len(), TOKEN_PREFIX.len() + 64);
        assert_eq!(token.token_prefix, &plaintext[..TOKEN_PREFIX.len() + 6]);
        assert_eq!(token.scopes, vec!["skill:write", "skill:publish"]);
        assert!(token.expires_at.is_none());
        assert!(token.last_used_at.is_none());

        // 库里存的是 sha256，不是明文。
        let sql = store.sql("SELECT token_hash FROM api_tokens WHERE id = ?");
        let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(&token.id)
            .fetch_one(store.pool())
            .await
            .expect("row");
        let stored: String = row.try_get(0).expect("hash");
        assert_eq!(stored, sha256_hex(plaintext.as_bytes()));
        assert_ne!(stored, plaintext);

        // 用明文能查回来。
        let found = lookup(&store, DEFAULT_TENANT, &plaintext)
            .await
            .expect("lookup")
            .expect("token");
        assert_eq!(found.id, token.id);
    }

    #[tokio::test]
    async fn list_only_returns_own_tokens() {
        let (store, user_id) = store_with_user().await;
        let other = users::create(&store, DEFAULT_TENANT, "other", "别人", "pw-123456")
            .await
            .expect("other user");

        create(
            &store,
            DEFAULT_TENANT,
            &user_id,
            "mine",
            &scopes(&["skill:read"]),
            None,
        )
        .await
        .expect("mine");
        create(
            &store,
            DEFAULT_TENANT,
            &other.id,
            "theirs",
            &scopes(&["plugin:read"]),
            None,
        )
        .await
        .expect("theirs");

        let mine = list_for_user(&store, DEFAULT_TENANT, &user_id)
            .await
            .expect("list");
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].name, "mine");
        assert_eq!(mine[0].scopes, vec!["skill:read"]);
    }

    #[tokio::test]
    async fn revoke_only_works_for_owner() {
        let (store, user_id) = store_with_user().await;
        let other = users::create(&store, DEFAULT_TENANT, "other", "别人", "pw-123456")
            .await
            .expect("other user");
        let (token, plaintext) = create(
            &store,
            DEFAULT_TENANT,
            &user_id,
            "t",
            &scopes(&["skill:read"]),
            None,
        )
        .await
        .expect("create");

        assert!(!revoke(&store, DEFAULT_TENANT, &other.id, &token.id)
            .await
            .expect("wrong owner"));
        assert!(lookup(&store, DEFAULT_TENANT, &plaintext)
            .await
            .expect("lookup")
            .is_some());

        assert!(revoke(&store, DEFAULT_TENANT, &user_id, &token.id)
            .await
            .expect("revoke"));
        assert!(lookup(&store, DEFAULT_TENANT, &plaintext)
            .await
            .expect("lookup")
            .is_none());
        assert!(list_for_user(&store, DEFAULT_TENANT, &user_id)
            .await
            .expect("list")
            .is_empty());
    }

    #[tokio::test]
    async fn expired_token_is_not_found() {
        let (store, user_id) = store_with_user().await;
        let (token, plaintext) = create(
            &store,
            DEFAULT_TENANT,
            &user_id,
            "expired",
            &scopes(&["skill:read"]),
            Some(now_ts() - 1),
        )
        .await
        .expect("create");

        assert!(lookup(&store, DEFAULT_TENANT, &plaintext)
            .await
            .expect("lookup")
            .is_none());
        // 过期记录仍在列表里，方便用户看到并吊销。
        let list = list_for_user(&store, DEFAULT_TENANT, &user_id)
            .await
            .expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, token.id);
    }

    #[tokio::test]
    async fn rejects_unknown_or_empty_scopes_and_bad_name() {
        let (store, user_id) = store_with_user().await;

        let err = create(
            &store,
            DEFAULT_TENANT,
            &user_id,
            "x",
            &scopes(&["user:read"]),
            None,
        )
        .await
        .expect_err("未知 scope 必须拒绝");
        assert!(err.to_string().contains("未知 scope"));

        let err = create(&store, DEFAULT_TENANT, &user_id, "x", &[], None)
            .await
            .expect_err("空 scope 必须拒绝");
        assert!(err.to_string().contains("至少"));

        let err = create(
            &store,
            DEFAULT_TENANT,
            &user_id,
            "   ",
            &scopes(&["skill:read"]),
            None,
        )
        .await
        .expect_err("空名称必须拒绝");
        assert!(err.to_string().contains("名称"));
    }

    #[tokio::test]
    async fn touch_last_used_updates_timestamp() {
        let (store, user_id) = store_with_user().await;
        let (token, _) = create(
            &store,
            DEFAULT_TENANT,
            &user_id,
            "t",
            &scopes(&["skill:read"]),
            None,
        )
        .await
        .expect("create");
        touch_last_used(&store, &token.id).await.expect("touch");
        let sql = store.sql("SELECT last_used_at FROM api_tokens WHERE id = ?");
        let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(&token.id)
            .fetch_one(store.pool())
            .await
            .expect("row");
        let used: Option<i64> = row.try_get(0).expect("last_used_at");
        assert!(used.is_some());
    }
}
