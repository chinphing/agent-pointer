//! 推荐位配置（技能 / 专家）。
//!
//! 管理端为每类推荐维护一份**有序** slug 清单；企业目录下发时按这份顺序过滤出
//! 当前可见且启用的资源。未配置 = 空列表（客户端推荐区整段隐藏）。
//!
//! `kind` 与资源 `kind` 同名：`skill`（技能）/ `plugin`（专家）。

use anyhow::Result;
use sqlx::{Any, Row};

use crate::db::{now_ts, AdminStore};

pub const KIND_SKILL: &str = "skill";
pub const KIND_PLUGIN: &str = "plugin";

pub const KNOWN_KINDS: &[&str] = &[KIND_SKILL, KIND_PLUGIN];

pub fn is_known_kind(kind: &str) -> bool {
    KNOWN_KINDS.contains(&kind)
}

/// 两类推荐合并视图：`skills` 对应技能，`experts` 对应插件（专家）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recommendations {
    pub skills: Vec<String>,
    pub experts: Vec<String>,
}

/// 规范化：去首尾空白、去空串、去重（保留首次出现的顺序）。
pub fn normalize(slugs: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in slugs {
        let text = raw.trim();
        if !text.is_empty() && !out.iter().any(|existing| existing == text) {
            out.push(text.to_string());
        }
    }
    out
}

pub async fn get(store: &AdminStore, tenant_id: &str, kind: &str) -> Result<Vec<String>> {
    let sql = store.sql("SELECT slugs_json FROM recommendations WHERE tenant_id = ? AND kind = ?");
    let row = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(tenant_id)
        .bind(kind)
        .fetch_optional(store.pool())
        .await?;
    let Some(row) = row else {
        return Ok(Vec::new());
    };
    let raw: String = row.try_get(0)?;
    Ok(serde_json::from_str::<Vec<String>>(&raw)
        .map(|list| normalize(&list))
        .unwrap_or_default())
}

/// 整体替换某一类的推荐清单，返回规范化后的结果。
pub async fn set(
    store: &AdminStore,
    tenant_id: &str,
    kind: &str,
    slugs: &[String],
) -> Result<Vec<String>> {
    let normalized = normalize(slugs);
    let body = serde_json::to_string(&normalized)?;
    let sql = store.sql(
        "UPDATE recommendations SET slugs_json = ?, updated_at = ? WHERE tenant_id = ? AND kind = ?",
    );
    let updated = sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(&body)
        .bind(now_ts())
        .bind(tenant_id)
        .bind(kind)
        .execute(store.pool())
        .await?
        .rows_affected();
    if updated == 0 {
        let sql = store.sql(
            "INSERT INTO recommendations (tenant_id, kind, slugs_json, updated_at) VALUES (?, ?, ?, ?)",
        );
        sqlx::query::<Any>(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(tenant_id)
            .bind(kind)
            .bind(&body)
            .bind(now_ts())
            .execute(store.pool())
            .await?;
    }
    Ok(normalized)
}

/// 一次取两类推荐（管理端页面用）。
pub async fn get_all(store: &AdminStore, tenant_id: &str) -> Result<Recommendations> {
    Ok(Recommendations {
        skills: get(store, tenant_id, KIND_SKILL).await?,
        experts: get(store, tenant_id, KIND_PLUGIN).await?,
    })
}

/// 一次保存两类推荐（管理端页面用），返回规范化后的结果。
pub async fn set_all(
    store: &AdminStore,
    tenant_id: &str,
    skills: &[String],
    experts: &[String],
) -> Result<Recommendations> {
    Ok(Recommendations {
        skills: set(store, tenant_id, KIND_SKILL, skills).await?,
        experts: set(store, tenant_id, KIND_PLUGIN, experts).await?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::AdminStore;
    use crate::schema::DEFAULT_TENANT;

    #[test]
    fn normalize_trims_drops_empty_and_dedupes_keeping_order() {
        let got = normalize(&[
            " b ".to_string(),
            "a".to_string(),
            "".to_string(),
            "   ".to_string(),
            "b".to_string(),
            "c".to_string(),
        ]);
        assert_eq!(got, vec!["b".to_string(), "a".to_string(), "c".to_string()]);
    }

    #[tokio::test]
    async fn set_then_get_roundtrips_and_replaces() {
        let store = AdminStore::connect_in_memory().await.expect("store");
        assert!(get(&store, DEFAULT_TENANT, KIND_SKILL)
            .await
            .expect("get empty")
            .is_empty());

        let saved = set(
            &store,
            DEFAULT_TENANT,
            KIND_SKILL,
            &[" docx ".to_string(), "deep-research".to_string(), "docx".to_string()],
        )
        .await
        .expect("set");
        assert_eq!(saved, vec!["docx".to_string(), "deep-research".to_string()]);
        assert_eq!(
            get(&store, DEFAULT_TENANT, KIND_SKILL).await.expect("get"),
            vec!["docx".to_string(), "deep-research".to_string()]
        );

        // 整体替换：顺序以最后一次为准，清空也生效。
        set(&store, DEFAULT_TENANT, KIND_SKILL, &["a".to_string()])
            .await
            .expect("replace");
        assert_eq!(
            get(&store, DEFAULT_TENANT, KIND_SKILL).await.expect("get"),
            vec!["a".to_string()]
        );
        set(&store, DEFAULT_TENANT, KIND_SKILL, &[])
            .await
            .expect("clear");
        assert!(get(&store, DEFAULT_TENANT, KIND_SKILL)
            .await
            .expect("get cleared")
            .is_empty());
    }

    #[tokio::test]
    async fn kinds_are_stored_independently() {
        let store = AdminStore::connect_in_memory().await.expect("store");
        let saved = set_all(
            &store,
            DEFAULT_TENANT,
            &["docx".to_string()],
            &["workbuddy.ui-designer".to_string()],
        )
        .await
        .expect("set all");
        assert_eq!(saved.skills, vec!["docx".to_string()]);
        assert_eq!(saved.experts, vec!["workbuddy.ui-designer".to_string()]);
        let loaded = get_all(&store, DEFAULT_TENANT).await.expect("get all");
        assert_eq!(loaded, saved);
        assert!(get(&store, DEFAULT_TENANT, KIND_PLUGIN)
            .await
            .expect("plugin")
            .contains(&"workbuddy.ui-designer".to_string()));
        assert!(!get(&store, DEFAULT_TENANT, KIND_PLUGIN)
            .await
            .expect("plugin")
            .contains(&"docx".to_string()));
    }
}
