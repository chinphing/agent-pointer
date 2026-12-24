//! 市场一键发布：上传包 + 建资源/版本 + 发布 + 授权，一个请求完成。
//!
//! 主要给脚本 / CI 用 API 令牌调用（`Authorization: Bearer ptr_admin_…`），
//! 控制台页面仍可走原有的分步接口。

use axum::extract::{Multipart, State};
use axum::Extension;
use axum::Json;
use serde_json::{json, Value};

use crate::audit::{self, AuditInput};
use crate::grants::{self, Principal};
use crate::http::auth::AdminAuth;
use crate::http::error::{ApiError, ApiResult};
use crate::resources::{self, Resource};
use crate::state::Shared;
use crate::versions;

/// 发布请求里除包体外的字段。
#[derive(Debug, Clone, Default)]
pub struct PublishInput {
    pub kind: String,
    pub slug: String,
    pub version: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub activation: Option<String>,
    /// 资源 scope：技能与连接器都接受（技能默认 user，连接器默认 org）。
    pub scope: Option<String>,
    /// 技能的兼容别名（等同 `scope`）；连接器/插件仍拒绝。
    pub library: Option<String>,
    pub visibility: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    All,
    None,
    Keep,
}

impl Visibility {
    fn parse(raw: Option<&str>) -> ApiResult<Self> {
        match raw.map(str::trim).unwrap_or("") {
            "" | "keep" => Ok(Self::Keep),
            "all" => Ok(Self::All),
            "none" => Ok(Self::None),
            other => Err(ApiError::BadRequest(format!(
                "visibility 只能是 all / none / keep，收到 {other}"
            ))),
        }
    }

    /// 实际生效的可见性（新建资源缺省是 all，已有资源缺省是 keep）。
    fn applied(self, created: bool) -> &'static str {
        match self {
            Self::All => "all",
            Self::None => "none",
            Self::Keep => {
                if created {
                    "all"
                } else {
                    "keep"
                }
            }
        }
    }
}

/// 一键发布核心逻辑（不依赖 multipart，便于单测）。
pub async fn publish_core(
    state: &Shared,
    auth: &AdminAuth,
    input: PublishInput,
    bytes: &[u8],
) -> ApiResult<Value> {
    let kind = input.kind.trim();
    if kind != resources::KIND_SKILL
        && kind != resources::KIND_PLUGIN
        && kind != resources::KIND_CONNECTOR
    {
        return Err(ApiError::BadRequest(format!(
            "kind 只能是 {}、{} 或 {}",
            resources::KIND_SKILL,
            resources::KIND_PLUGIN,
            resources::KIND_CONNECTOR
        )));
    }
    let slug = input.slug.trim();
    if slug.is_empty() {
        return Err(ApiError::BadRequest("slug 不能为空".to_string()));
    }
    // 不传版本号时在确定资源后自动取下一个 patch 版本（见下方）。
    let requested_version = input.version.trim().to_string();

    // 权限：既要有写权限，也要有发布权限。
    auth.require(&format!("{kind}:write"))?;
    auth.require(&format!("{kind}:publish"))?;

    let activation_norm = match input
        .activation
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(
            resources::normalize_activation(raw)
                .map_err(|e| ApiError::BadRequest(e.to_string()))?,
        ),
        None => None,
    };
    let scope_norm = resources::resolve_scope_input(
        kind,
        input.scope.as_deref(),
        input.library.as_deref(),
    )
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let visibility = Visibility::parse(input.visibility.as_deref())?;

    let tenant_id = state.config.tenant_id.as_str();
    let existing = resources::find_by_slug(&state.store, tenant_id, kind, slug).await?;
    let created = existing.is_none();
    let name_input = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let description_input = input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let resource: Resource = match existing {
        None => {
            let name = name_input.unwrap_or(slug);
            let description = description_input.unwrap_or("");
            let resource = resources::create(
                &state.store,
                tenant_id,
                kind,
                slug,
                name,
                description,
                None,
                "{}",
                None,
            )
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;

            let activation = activation_norm
                .as_deref()
                .unwrap_or(resources::ACTIVATION_OPTIONAL);
            resources::set_activation(&state.store, &resource.id, activation)
                .await
                .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            if resources::scope_supported(kind) {
                let scope = scope_norm
                    .as_deref()
                    .unwrap_or(resources::default_scope(kind));
                resources::set_scope(&state.store, &resource.id, scope)
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            }
            // 新建资源默认全员可见；显式 none 才清空。
            match visibility {
                Visibility::None => {
                    grants::clear_grants(&state.store, &resource.id).await?;
                }
                Visibility::All | Visibility::Keep => {
                    grants::replace_grants(&state.store, &resource.id, &[Principal::All]).await?;
                }
            }
            resource
        }
        Some(existing) => {
            // 只有传了非空 name / description 才更新，且保留原 payload。
            if name_input.is_some() || description_input.is_some() {
                let name = name_input.unwrap_or(existing.name.as_str());
                let description = description_input.unwrap_or(existing.description.as_str());
                resources::update_meta(
                    &state.store,
                    &existing.id,
                    name,
                    description,
                    &existing.payload_json,
                )
                .await?;
            }
            if let Some(activation) = activation_norm.as_deref() {
                resources::set_activation(&state.store, &existing.id, activation)
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            }
            if let Some(scope) = scope_norm.as_deref() {
                resources::set_scope(&state.store, &existing.id, scope)
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            }
            match visibility {
                Visibility::All => {
                    grants::replace_grants(&state.store, &existing.id, &[Principal::All]).await?;
                }
                Visibility::None => {
                    grants::clear_grants(&state.store, &existing.id).await?;
                }
                Visibility::Keep => {}
            }
            existing
        }
    };

    let version = if requested_version.is_empty() {
        let existing_versions = versions::list_versions(&state.store, &resource.id).await?;
        let names: Vec<String> = existing_versions.into_iter().map(|v| v.version).collect();
        versions::next_patch_version(&names)
    } else {
        requested_version
    };

    let version = versions::add_version(
        &state.store,
        &state.config.data_dir,
        &resource.id,
        &version,
        bytes,
        Some(&auth.user.id),
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    versions::publish(&state.store, &resource.id, &version.id)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let updated = resources::get(&state.store, &resource.id)
        .await?
        .ok_or_else(|| ApiError::Internal("发布后资源消失".to_string()))?;

    let after = json!({
        "slug": updated.slug,
        "version": version.version,
        "versionId": version.id,
        "created": created,
        "visibility": visibility.applied(created),
    });
    audit::record(
        &state.store,
        tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: &format!("{kind}.publish"),
            target_type: kind,
            target_id: &updated.id,
            before_json: None,
            after_json: Some(&after.to_string()),
        },
    )
    .await?;

    Ok(json!({
        "ok": true,
        "created": created,
        "resource": {
            "id": updated.id,
            "kind": updated.kind,
            "slug": updated.slug,
            "name": updated.name,
            "description": updated.description,
            "enabled": updated.enabled,
            "activation": updated.activation,
            // 通用 scope；`library` 保留给旧调用方（技能语义）。
            "scope": updated.scope,
            "library": updated.scope,
        },
        "version": {
            "id": version.id,
            "version": version.version,
            "hash": version.dir_hash,
            "sizeBytes": version.size_bytes,
        },
    }))
}

/// `POST /api/admin/market/publish`（multipart）。
pub async fn publish(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    mut multipart: Multipart,
) -> ApiResult<Json<Value>> {
    let mut input = PublishInput::default();
    let mut bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart.next_field().await.map_err(|e| {
        ApiError::BadRequest(format!(
            "上传失败：{}（包体上限 {} MiB）",
            e,
            versions::MAX_ZIP_BYTES / 1024 / 1024
        ))
    })? {
        let field_name = field.name().unwrap_or_default().to_string();
        match field_name.as_str() {
            "kind" => input.kind = field.text().await.map_err(ApiError::internal)?,
            "slug" => input.slug = field.text().await.map_err(ApiError::internal)?,
            "version" => input.version = field.text().await.map_err(ApiError::internal)?,
            "name" => input.name = Some(field.text().await.map_err(ApiError::internal)?),
            "description" => {
                input.description = Some(field.text().await.map_err(ApiError::internal)?)
            }
            "activation" => {
                input.activation = Some(field.text().await.map_err(ApiError::internal)?)
            }
            "scope" => input.scope = Some(field.text().await.map_err(ApiError::internal)?),
            "library" => input.library = Some(field.text().await.map_err(ApiError::internal)?),
            "visibility" => {
                input.visibility = Some(field.text().await.map_err(ApiError::internal)?)
            }
            "package" | "file" => {
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError::BadRequest(format!("读取包体失败：{e}")))?;
                if data.len() > versions::MAX_ZIP_BYTES {
                    return Err(ApiError::BadRequest(format!(
                        "包体超过 {} MiB 上限",
                        versions::MAX_ZIP_BYTES / 1024 / 1024
                    )));
                }
                bytes = Some(data.to_vec());
            }
            _ => {}
        }
    }

    let bytes = bytes
        .ok_or_else(|| ApiError::BadRequest("缺少包体文件（package 或 file 字段）".to_string()))?;
    let value = publish_core(&state, &auth, input, &bytes).await?;
    Ok(Json(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AdminConfig;
    use crate::db::AdminStore;
    use crate::grants::Principal;
    use crate::resources::{KIND_PLUGIN, KIND_SKILL};
    use crate::schema::DEFAULT_TENANT;
    use crate::state::{AppState, Shared};
    use crate::users;
    use std::collections::HashSet;

    async fn state() -> Shared {
        let store = AdminStore::connect_in_memory().await.expect("store");
        let mut config = AdminConfig::default();
        config.data_dir = versions::temp_data_dir("market");
        AppState::new(store, config)
    }

    async fn auth(state: &Shared, perms: &[&str]) -> AdminAuth {
        let username = format!("publisher_{}", crate::db::random_id());
        let user = users::create(
            &state.store,
            DEFAULT_TENANT,
            &username,
            "发布者",
            "pw-123456",
        )
        .await
        .expect("user");
        AdminAuth {
            user,
            permissions: perms
                .iter()
                .map(|p| (*p).to_string())
                .collect::<HashSet<_>>(),
            roles: vec![],
            via_token: None,
        }
    }

    fn skill_input(slug: &str, version: &str) -> PublishInput {
        PublishInput {
            kind: KIND_SKILL.to_string(),
            slug: slug.to_string(),
            version: version.to_string(),
            name: Some("差旅助手".to_string()),
            description: Some("订机票酒店".to_string()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn new_skill_publish_enables_and_grants_all() {
        let state = state().await;
        let actor = auth(&state, &["skill:write", "skill:publish"]).await;
        let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

        let out = publish_core(&state, &actor, skill_input("travel", "1.0.0"), &zip)
            .await
            .expect("publish");
        assert_eq!(out["ok"], true);
        assert_eq!(out["created"], true);
        assert_eq!(out["resource"]["kind"], KIND_SKILL);
        assert_eq!(out["resource"]["slug"], "travel");
        assert_eq!(out["resource"]["name"], "差旅助手");
        assert_eq!(out["resource"]["enabled"], true);
        assert_eq!(out["resource"]["activation"], "optional");
        assert_eq!(out["resource"]["library"], "user");
        assert_eq!(out["version"]["version"], "1.0.0");

        let resource = resources::find_by_slug(&state.store, DEFAULT_TENANT, KIND_SKILL, "travel")
            .await
            .expect("find")
            .expect("resource");
        assert!(resource.enabled);
        assert_eq!(
            resource.current_version_id.as_deref(),
            out["version"]["id"].as_str()
        );
        assert_eq!(
            grants::grants(&state.store, &resource.id)
                .await
                .expect("grants"),
            vec![Principal::All]
        );
    }

    #[tokio::test]
    async fn same_slug_new_version_keeps_resource_and_grants() {
        let state = state().await;
        let actor = auth(&state, &["skill:write", "skill:publish"]).await;
        let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

        let first = publish_core(&state, &actor, skill_input("travel", "1.0.0"), &zip)
            .await
            .expect("first");
        let first_id = first["resource"]["id"].as_str().expect("id").to_string();

        // 第二次不传 name / description / visibility：保持原元数据与授权。
        let second_input = PublishInput {
            kind: KIND_SKILL.to_string(),
            slug: "travel".to_string(),
            version: "1.1.0".to_string(),
            ..Default::default()
        };
        let second = publish_core(&state, &actor, second_input, &zip)
            .await
            .expect("second");
        assert_eq!(second["created"], false);
        assert_eq!(second["resource"]["id"], first_id);
        assert_eq!(second["resource"]["name"], "差旅助手", "未传 name 不应清空");
        assert_eq!(second["version"]["version"], "1.1.0");

        let resource = resources::get(&state.store, &first_id)
            .await
            .expect("get")
            .expect("resource");
        assert_eq!(
            resource.current_version_id.as_deref(),
            second["version"]["id"].as_str()
        );
        assert_eq!(
            grants::grants(&state.store, &first_id)
                .await
                .expect("grants"),
            vec![Principal::All],
            "keep 缺省不动原授权"
        );
        let versions_list = versions::list_versions(&state.store, &first_id)
            .await
            .expect("versions");
        assert_eq!(versions_list.len(), 2);

        // 同一版本号再发一次 → 400
        let err = publish_core(&state, &actor, skill_input("travel", "1.1.0"), &zip)
            .await
            .expect_err("重复版本应拒绝");
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "重复版本应映射 400，实际：{err:?}"
        );
    }

    #[tokio::test]
    async fn omitted_version_auto_bumps_patch() {
        let state = state().await;
        let actor = auth(&state, &["skill:write", "skill:publish"]).await;
        let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

        // 新资源不传版本号 → 1.0.0
        let first = publish_core(&state, &actor, skill_input("travel", ""), &zip)
            .await
            .expect("first auto");
        assert_eq!(first["version"]["version"], "1.0.0");

        // 已有 1.0.0 再发不传 → 1.0.1
        let second = publish_core(&state, &actor, skill_input("travel", ""), &zip)
            .await
            .expect("second auto");
        assert_eq!(second["version"]["version"], "1.0.1");

        // 显式重复版本仍 400
        let err = publish_core(&state, &actor, skill_input("travel", "1.0.1"), &zip)
            .await
            .expect_err("重复版本应拒绝");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn plugin_publish_requires_plugin_permissions() {
        let state = state().await;
        let plugin_zip = versions::build_zip_with_entries(&[(
            "pointer-plugin.toml",
            "[plugin]\nid = \"com.example.demo\"\nname = \"示例\"\nversion = \"1.0.0\"\n",
        )]);
        let plugin_input = PublishInput {
            kind: KIND_PLUGIN.to_string(),
            slug: "demo".to_string(),
            version: "1.0.0".to_string(),
            ..Default::default()
        };

        // 只有技能权限 → 403
        let skill_only = auth(&state, &["skill:write", "skill:publish"]).await;
        let err = publish_core(&state, &skill_only, plugin_input.clone(), &plugin_zip)
            .await
            .expect_err("插件发布需要 plugin 权限");
        assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");

        // 有 plugin:write 但没有 plugin:publish → 403
        let no_publish = auth(&state, &["plugin:write"]).await;
        let err = publish_core(&state, &no_publish, plugin_input.clone(), &plugin_zip)
            .await
            .expect_err("缺少 plugin:publish 应 403");
        assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");

        // 两者都有 → 成功
        let ok_actor = auth(&state, &["plugin:write", "plugin:publish"]).await;
        let out = publish_core(&state, &ok_actor, plugin_input, &plugin_zip)
            .await
            .expect("publish plugin");
        assert_eq!(out["created"], true);
        assert_eq!(out["resource"]["kind"], KIND_PLUGIN);
        assert_eq!(out["resource"]["enabled"], true);
    }

    #[tokio::test]
    async fn connector_publish_requires_connector_permissions() {
        let state = state().await;
        let connector_zip =
            versions::build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        let connector_input = PublishInput {
            kind: resources::KIND_CONNECTOR.to_string(),
            slug: "feishu".to_string(),
            version: "1.0.0".to_string(),
            name: Some("飞书".to_string()),
            ..Default::default()
        };

        // 只有技能权限 → 403
        let skill_only = auth(&state, &["skill:write", "skill:publish"]).await;
        let err = publish_core(&state, &skill_only, connector_input.clone(), &connector_zip)
            .await
            .expect_err("连接器发布需要 connector 权限");
        assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");

        // 有 connector:write 但没有 connector:publish → 403
        let no_publish = auth(&state, &["connector:write"]).await;
        let err = publish_core(&state, &no_publish, connector_input.clone(), &connector_zip)
            .await
            .expect_err("缺少 connector:publish 应 403");
        assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");

        // 连接器不支持 library
        let with_library = auth(&state, &["connector:write", "connector:publish"]).await;
        let bad_input = PublishInput {
            library: Some("user".to_string()),
            ..connector_input.clone()
        };
        let err = publish_core(&state, &with_library, bad_input, &connector_zip)
            .await
            .expect_err("连接器不支持 library");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");

        // 两者都有 → 成功；连接器默认 scope=org
        let out = publish_core(&state, &with_library, connector_input, &connector_zip)
            .await
            .expect("publish connector");
        assert_eq!(out["created"], true);
        assert_eq!(out["resource"]["kind"], resources::KIND_CONNECTOR);
        assert_eq!(out["resource"]["enabled"], true);
        assert_eq!(out["resource"]["activation"], "optional");
        assert_eq!(out["resource"]["scope"], "org");
        assert_eq!(out["version"]["version"], "1.0.0");
    }

    /// 连接器走 `scope`：显式 user 落个人桶；非法值拒绝。
    #[tokio::test]
    async fn connector_publish_applies_scope() {
        let state = state().await;
        let actor = auth(&state, &["connector:write", "connector:publish"]).await;
        let zip = versions::build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);

        let mut input = PublishInput {
            kind: resources::KIND_CONNECTOR.to_string(),
            slug: "feishu".to_string(),
            version: "1.0.0".to_string(),
            scope: Some("user".to_string()),
            ..Default::default()
        };
        let out = publish_core(&state, &actor, input.clone(), &zip)
            .await
            .expect("publish personal connector");
        assert_eq!(out["resource"]["scope"], "user");
        assert_eq!(out["resource"]["library"], "user");

        // 再次发布不传 scope：保持原值，不回退成 org
        input.version = "1.0.1".to_string();
        input.scope = None;
        let out = publish_core(&state, &actor, input.clone(), &zip)
            .await
            .expect("republish connector");
        assert_eq!(out["created"], false);
        assert_eq!(out["resource"]["scope"], "user", "未传 scope 不应改回 org");

        // 非法值 → 400
        input.scope = Some("shared".to_string());
        let err = publish_core(&state, &actor, input, &zip)
            .await
            .expect_err("非法 scope");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn missing_scope_is_forbidden() {
        let state = state().await;
        let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

        let write_only = auth(&state, &["skill:write"]).await;
        let err = publish_core(&state, &write_only, skill_input("travel", "1.0.0"), &zip)
            .await
            .expect_err("缺少 skill:publish 应 403");
        assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");

        let publish_only = auth(&state, &["skill:publish"]).await;
        let err = publish_core(&state, &publish_only, skill_input("travel", "1.0.0"), &zip)
            .await
            .expect_err("缺少 skill:write 应 403");
        assert!(matches!(err, ApiError::Forbidden(_)), "{err:?}");
    }

    #[tokio::test]
    async fn visibility_controls_grants() {
        let state = state().await;
        let actor = auth(&state, &["skill:write", "skill:publish"]).await;
        let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

        // none：新建后没有任何授权
        let mut input = skill_input("private", "1.0.0");
        input.visibility = Some("none".to_string());
        let out = publish_core(&state, &actor, input, &zip)
            .await
            .expect("publish none");
        let id = out["resource"]["id"].as_str().expect("id").to_string();
        assert!(grants::grants(&state.store, &id)
            .await
            .expect("grants")
            .is_empty());

        // all：重新全员可见
        let mut input = skill_input("private", "1.1.0");
        input.visibility = Some("all".to_string());
        publish_core(&state, &actor, input, &zip)
            .await
            .expect("publish all");
        assert_eq!(
            grants::grants(&state.store, &id).await.expect("grants"),
            vec![Principal::All]
        );

        // 非法值 → 400
        let mut input = skill_input("private", "1.2.0");
        input.visibility = Some("everyone".to_string());
        let err = publish_core(&state, &actor, input, &zip)
            .await
            .expect_err("非法 visibility");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn activation_and_library_are_applied() {
        let state = state().await;
        let actor = auth(&state, &["skill:write", "skill:publish"]).await;
        let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

        let mut input = skill_input("auto", "1.0.0");
        input.activation = Some("default_on".to_string());
        input.library = Some("org".to_string());
        let out = publish_core(&state, &actor, input, &zip)
            .await
            .expect("publish");
        assert_eq!(out["resource"]["activation"], "default_on");
        assert_eq!(out["resource"]["library"], "org");
        assert_eq!(out["resource"]["scope"], "org");

        // 技能也可以用通用字段 scope；与 library 冲突时拒绝
        let mut input = skill_input("auto2", "1.0.0");
        input.scope = Some("user".to_string());
        let out = publish_core(&state, &actor, input, &zip)
            .await
            .expect("publish with scope");
        assert_eq!(out["resource"]["scope"], "user");

        let mut input = skill_input("auto3", "1.0.0");
        input.scope = Some("user".to_string());
        input.library = Some("org".to_string());
        let err = publish_core(&state, &actor, input, &zip)
            .await
            .expect_err("scope 与 library 冲突");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }
}
