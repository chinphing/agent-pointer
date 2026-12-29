#[cfg(test)]
// 文件模块本身就叫 `tests`（`mod tests;`），内部再包一层同名模块只为分组；
// 重命名会牵动 4000+ 行缩进，故保留并显式放行。
#[allow(clippy::module_inception)]
mod tests {
    use crate::conversation_store::persist::{msg, sample_conv};
    use crate::conversation_store::{
        ConversationStore, ListScope, LoadMessagesPageOpts, TurnElapsedBackfillEntry,
    };
    use crate::message_context::mark_excluded;
    use crate::models::{ExcludedReason, MessageUiBindings, Role, ToolCall};
    use rusqlite::{params, Connection, OptionalExtension};
    use serde_json::{json, Value};
    use tempfile::TempDir;

    #[test]
    fn create_project_reuses_normalized_workspace_root() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();

        let created = store
            .create_project("Original", "/workspace/example/", "")
            .unwrap();
        let reused = store
            .create_project("Duplicate name", "  /workspace/example  ", "")
            .unwrap();

        assert!(!created.reused_existing);
        assert!(reused.reused_existing);
        assert_eq!(reused.project.id, created.project.id);
        assert_eq!(reused.project.name, "Original");
        assert_eq!(reused.project.workspace_root, "/workspace/example");
        let matching: Vec<_> = store
            .load_sidebar_projects(&ListScope::User("".into()))
            .unwrap()
            .into_iter()
            .filter(|project| project.workspace_root == "/workspace/example")
            .collect();
        assert_eq!(matching.len(), 1);
    }

    #[test]
    fn create_project_requires_non_empty_workspace_root() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let error = store.create_project("Invalid", "  /  ", "").unwrap_err();
        assert!(error.to_string().contains("workspace root is required"));
    }

    #[test]
    fn create_project_does_not_reuse_across_users() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let a = store
            .create_project("Shared path A", "/workspace/shared", "user-a")
            .unwrap();
        let b = store
            .create_project("Shared path B", "/workspace/shared", "user-b")
            .unwrap();
        assert!(!a.reused_existing);
        assert!(!b.reused_existing);
        assert_ne!(a.project.id, b.project.id);
        assert_eq!(a.project.session_user_id, "user-a");
        assert_eq!(b.project.session_user_id, "user-b");
        assert_eq!(
            store
                .load_sidebar_projects(&ListScope::User("user-a".into()))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .load_sidebar_projects(&ListScope::User("user-b".into()))
                .unwrap()
                .len(),
            1
        );
        assert!(store
            .load_project(&a.project.id, &ListScope::User("user-b".into()))
            .unwrap()
            .is_none());
        // Platform admin list scope sees every user's projects.
        let admin_sidebar = store.load_sidebar_projects(&ListScope::All).unwrap();
        assert!(admin_sidebar.iter().any(|p| p.id == a.project.id));
        assert!(admin_sidebar.iter().any(|p| p.id == b.project.id));
        assert!(store
            .load_project(&a.project.id, &ListScope::All)
            .unwrap()
            .is_some());
    }

    #[test]
    fn list_scope_admin_sees_all_conversations_user_only_own() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut a = sample_conv("conv-a", "User A", "hello from a");
        a.session_user_id = "user-a".into();
        a.updated_at = 200;
        let mut b = sample_conv("conv-b", "User B", "hello from b");
        b.session_user_id = "user-b".into();
        b.updated_at = 100;
        store.sync_conversations(&[a, b]).unwrap();

        let admin = store.load_metas(&ListScope::All, None, 50).unwrap();
        assert_eq!(admin.len(), 2);

        let only_a = store
            .load_metas(&ListScope::User("user-a".into()), None, 50)
            .unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].id, "conv-a");

        let hits_all = store
            .search_conversations(&ListScope::All, "hello", 10)
            .unwrap();
        assert_eq!(hits_all.len(), 2);
        let hits_a = store
            .search_conversations(&ListScope::User("user-a".into()), "hello", 10)
            .unwrap();
        assert_eq!(hits_a.len(), 1);
        assert_eq!(hits_a[0].id, "conv-a");
    }

    #[test]
    fn sidebar_projects_are_capped_at_five_total_including_pinned() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let projects = (0..8)
            .map(|index| {
                store
                    .create_project(
                        &format!("Project {index}"),
                        &format!("/workspace/project-{index}"),
                        "user-a",
                    )
                    .unwrap()
                    .project
            })
            .collect::<Vec<_>>();
        for project in projects.iter().take(6) {
            store
                .update_project(&project.id, "user-a", None, None, Some(true), None)
                .unwrap();
        }

        let sidebar = store
            .load_sidebar_projects(&ListScope::User("user-a".into()))
            .unwrap();
        let cursor = sidebar.last().map(|project| crate::models::ProjectCursor {
            last_activity_at: project.last_activity_at,
            id: project.id.clone(),
        });
        let next_page = store
            .load_projects(&ListScope::User("user-a".into()), cursor, 5)
            .unwrap();

        assert_eq!(sidebar.len(), 5);
        assert!(sidebar.iter().all(|project| project.is_pinned));
        assert_eq!(next_page.items.len(), 3);
        assert!(next_page.items[0].is_pinned);
        assert!(next_page.items[1..]
            .iter()
            .all(|project| !project.is_pinned));
    }

    #[test]
    fn projects_sort_by_pin_then_latest_conversation_activity() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let older = store
            .create_project("Older", "/workspace/older", "")
            .unwrap()
            .project;
        let newer = store
            .create_project("Newer", "/workspace/newer", "")
            .unwrap()
            .project;
        let mut older_conversation = sample_conv("older-conv", "Older", "older");
        older_conversation.project_id = Some(older.id.clone());
        older_conversation.workspace_root = older.workspace_root.clone();
        older_conversation.updated_at = 100;
        let mut newer_conversation = sample_conv("newer-conv", "Newer", "newer");
        newer_conversation.project_id = Some(newer.id.clone());
        newer_conversation.workspace_root = newer.workspace_root.clone();
        newer_conversation.updated_at = 200;
        store
            .sync_conversations(&[older_conversation, newer_conversation])
            .unwrap();

        let projects = store
            .load_projects(&ListScope::User("".into()), None, 20)
            .unwrap()
            .items;
        let older_index = projects.iter().position(|p| p.id == older.id).unwrap();
        let newer_index = projects.iter().position(|p| p.id == newer.id).unwrap();
        assert!(newer_index < older_index);
        assert_eq!(
            store
                .load_project(&newer.id, &ListScope::User("".into()))
                .unwrap()
                .unwrap()
                .last_activity_at,
            200
        );

        store
            .update_project(&older.id, "", None, None, Some(true), None)
            .unwrap();
        let projects = store
            .load_projects(&ListScope::User("".into()), None, 20)
            .unwrap()
            .items;
        let older_index = projects.iter().position(|p| p.id == older.id).unwrap();
        let newer_index = projects.iter().position(|p| p.id == newer.id).unwrap();
        assert!(older_index < newer_index);
    }

    #[test]
    fn reconcile_default_project_is_per_session_user() {
        let _lock = crate::storage::test_app_data_dir_lock();
        // 默认项目按用户建是**容器档位**的口径（local 档位多账号共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let dir = TempDir::new().unwrap();
        // 显式目录：`open_in_dir` 已接收根目录，无需改写 POINTER_APP_DATA_DIR。
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();

        let mut a = sample_conv("conv-a", "A", "a");
        a.session_user_id = "user-a".into();
        a.updated_at = 100;
        let mut b = sample_conv("conv-b", "B", "b");
        b.session_user_id = "user-b".into();
        b.updated_at = 200;
        store
            .save_meta_all_with_platform_user(&[(&a).into()], Some("user-a"))
            .unwrap();
        store
            .save_meta_all_with_platform_user(&[(&b).into()], Some("user-b"))
            .unwrap();

        let projects_a = store
            .load_projects(&ListScope::User("user-a".into()), None, 20)
            .unwrap()
            .items;
        let projects_b = store
            .load_projects(&ListScope::User("user-b".into()), None, 20)
            .unwrap()
            .items;
        assert_eq!(projects_a.len(), 1);
        assert_eq!(projects_b.len(), 1);
        assert!(projects_a[0].is_default);
        assert!(projects_b[0].is_default);
        assert_ne!(projects_a[0].id, projects_b[0].id);
        // 存储契约：两个用户看到的是**同一个**字符串 `~/.pointer/workspaces/default`，
        // 宿主背面各自落在自己的用户树下（容器里 `~` 各指各的 home）。
        for project in [&projects_a[0], &projects_b[0]] {
            assert_eq!(project.workspace_root, "~/.pointer/workspaces/default");
        }
        let host_a = crate::user_data_paths::default_workspace_host_path("user-a", "")
            .unwrap()
            .display()
            .to_string();
        let host_b = crate::user_data_paths::default_workspace_host_path("user-b", "")
            .unwrap()
            .display()
            .to_string();
        assert_ne!(host_a, host_b);
        assert!(host_a.replace('\\', "/").contains("user-a"));
        assert!(host_b.replace('\\', "/").contains("user-b"));
        assert!(store
            .load_project(&projects_a[0].id, &ListScope::User("user-b".into()))
            .unwrap()
            .is_none());
    }

    /// 会话行上保存的默认工作区写法：存储契约形态 `~/.pointer/workspaces/default`
    /// （宿主与容器共用同一个字符串），历史行仍可能是宿主绝对路径或 guest 绝对路径。
    fn assert_is_user_default_workspace(workspace_root: &str, uid: &str) {
        let host = crate::user_data_paths::default_workspace_host_path(uid, "")
            .unwrap()
            .display()
            .to_string();
        assert!(
            workspace_root == host
                || workspace_root == crate::env::mounts::GUEST_DEFAULT_WORKSPACE
                || workspace_root == "~/.pointer/workspaces/default",
            "conversation workspace {workspace_root:?} is neither the host default ({host}) \
             nor the guest default nor the home contract for {uid}"
        );
    }

    /// 接口创建的会话（无工作区）在创建时就要挂上该用户自己的默认项目。
    #[test]
    fn adopt_default_project_fills_conversation_created_without_workspace() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let uid = "portal:fanwei1";

        store.ensure_session_user_id("conv-api", uid).unwrap();
        assert_eq!(store.workspace_root("conv-api").unwrap(), "");

        assert!(store
            .adopt_default_project_if_unset("conv-api", uid)
            .unwrap());

        let meta = store.load_meta("conv-api").unwrap().expect("conversation");
        assert!(!meta.workspace_root.trim().is_empty());
        assert_is_user_default_workspace(&meta.workspace_root, uid);
        let project_id = meta.project_id.expect("project id");
        let project = store
            .load_project(&project_id, &ListScope::User(uid.into()))
            .unwrap()
            .expect("default project");
        assert!(project.is_default);
        assert_eq!(project.session_user_id, uid);

        // 幂等：已有工作区的会话不再改写。
        assert!(!store
            .adopt_default_project_if_unset("conv-api", uid)
            .unwrap());
    }

    /// 默认项目归一：`~/.pointer/workspaces/default` 与真实路径不能变成两行。
    #[test]
    fn default_project_converges_to_home_contract_without_duplicate_rows() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let uid = "user-contract";
        let host_default = crate::user_data_paths::default_workspace_host_path(uid, "")
            .unwrap()
            .display()
            .to_string();
        assert!(
            host_default
                .replace('\\', "/")
                .ends_with("/.pointer/workspaces/default"),
            "前置：宿主默认路径形状不对：{host_default}"
        );

        // 历史行：项目表与会话表都存宿主绝对路径。
        store
            .create_project("默认项目", &host_default, uid)
            .unwrap();
        let mut conv = sample_conv("conv-contract", "C", "c");
        conv.session_user_id = uid.into();
        conv.workspace_root = host_default.clone();
        store
            .save_meta_all_with_platform_user(&[(&conv).into()], Some(uid))
            .unwrap();

        store.reconcile_default_projects().unwrap();

        let projects = store
            .load_projects(&ListScope::User(uid.into()), None, 20)
            .unwrap()
            .items;
        let roots: Vec<&str> = projects.iter().map(|p| p.workspace_root.as_str()).collect();
        let defaults: Vec<_> = projects.iter().filter(|p| p.is_default).collect();
        assert_eq!(defaults.len(), 1, "默认项目只能有一行：{roots:?}");
        assert_eq!(defaults[0].workspace_root, "~/.pointer/workspaces/default");
        assert!(
            !projects.iter().any(|p| p.workspace_root == host_default),
            "宿主绝对路径必须归一到契约形态：{roots:?}"
        );
        assert_eq!(
            store.workspace_root("conv-contract").unwrap(),
            "~/.pointer/workspaces/default"
        );
    }

    /// 回填归属只认会话行自己的 `session_user_id`，不认调用方。
    #[test]
    fn adopt_default_project_never_crosses_users() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();

        store
            .ensure_session_user_id("conv-other", "portal:fanwei1")
            .unwrap();
        // 当前登录者是 admin，但这条会话属于 fanwei1。
        assert!(!store
            .adopt_default_project_if_unset("conv-other", "portal:admin")
            .unwrap());
        assert_eq!(store.workspace_root("conv-other").unwrap(), "");
        assert!(store
            .load_meta("conv-other")
            .unwrap()
            .expect("conversation")
            .project_id
            .is_none());
    }

    /// 启动 reconcile 把历史空工作区会话回填到各自用户的默认项目。
    #[test]
    fn startup_reconcile_backfills_empty_workspace_per_session_user() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let admin = "portal:admin";
        let fanwei1 = "portal:fanwei1";

        store.ensure_session_user_id("conv-dt-a", admin).unwrap();
        store.ensure_session_user_id("conv-dt-f", fanwei1).unwrap();
        assert_eq!(store.workspace_root("conv-dt-a").unwrap(), "");
        assert_eq!(store.workspace_root("conv-dt-f").unwrap(), "");

        store.reconcile_default_projects().unwrap();

        let a = store.load_meta("conv-dt-a").unwrap().expect("admin conv");
        let f = store.load_meta("conv-dt-f").unwrap().expect("fanwei1 conv");
        assert!(!a.workspace_root.trim().is_empty());
        assert!(!f.workspace_root.trim().is_empty());
        assert_is_user_default_workspace(&a.workspace_root, admin);
        assert_is_user_default_workspace(&f.workspace_root, fanwei1);

        let project_a = a.project_id.expect("admin project");
        let project_f = f.project_id.expect("fanwei1 project");
        assert_ne!(
            project_a, project_f,
            "each user gets its own default project"
        );
        let loaded_a = store
            .load_project(&project_a, &ListScope::User(admin.into()))
            .unwrap()
            .expect("admin default project");
        let loaded_f = store
            .load_project(&project_f, &ListScope::User(fanwei1.into()))
            .unwrap()
            .expect("fanwei1 default project");
        assert!(loaded_a.is_default);
        assert!(loaded_f.is_default);
        assert_eq!(loaded_a.session_user_id, admin);
        assert_eq!(loaded_f.session_user_id, fanwei1);
        // 归属没有串到别的用户。
        assert!(store
            .load_project(&project_a, &ListScope::User(fanwei1.into()))
            .unwrap()
            .is_none());

        // 幂等：第二次启动不再改写。
        store.reconcile_default_projects().unwrap();
        assert_eq!(
            store
                .load_meta("conv-dt-a")
                .unwrap()
                .expect("admin conv")
                .workspace_root,
            a.workspace_root
        );
    }

    #[test]
    fn legacy_default_project_moves_to_default_workspace_once() {
        let _guard = crate::storage::test_app_data_dir_lock();
        // 迁移目标是该用户的 per-user 默认工作区（容器档位口径）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let uid = "portal:fanwei1";

        let mut conv = sample_conv("conv-dw", "DW", "hi");
        conv.session_user_id = uid.into();
        conv.updated_at = 100;
        store
            .save_meta_all_with_platform_user(&[(&conv).into()], Some(uid))
            .unwrap();

        let projects = store
            .load_projects(&ListScope::User(uid.into()), None, 20)
            .unwrap()
            .items;
        assert_eq!(projects.len(), 1);
        let default_id = projects[0].id.clone();
        let expected_root = projects[0].workspace_root.clone();
        assert!(!default_id.is_empty());
        // 默认项目存的是存储契约形态，宿主与容器同一个字符串。
        assert_eq!(expected_root, "~/.pointer/workspaces/default");

        // A folder the user picked themselves must never be rewritten.
        let custom = store
            .create_project("自己的项目", "/tmp/custom-project", uid)
            .unwrap()
            .project;

        // Simulate a row written by the previous build (legacy sandbox root).
        let legacy_root = crate::session_sandbox::SessionSandbox::default_path("", uid)
            .unwrap()
            .display()
            .to_string();
        store
            .update_project(&default_id, uid, None, Some(&legacy_root), None, None)
            .unwrap();

        // Reconcile runs on every meta save; twice proves it is idempotent.
        for round in 0..2 {
            store
                .save_meta_all_with_platform_user(&[(&conv).into()], Some(uid))
                .unwrap();
            let projects = store
                .load_projects(&ListScope::User(uid.into()), None, 20)
                .unwrap()
                .items;
            let default = projects
                .iter()
                .find(|p| p.is_default)
                .expect("default project kept");
            assert_eq!(
                default.workspace_root, expected_root,
                "round {round}: default project must move to the default workspace"
            );
            let custom_after = projects
                .iter()
                .find(|p| p.id == custom.id)
                .expect("custom project kept");
            assert_eq!(
                custom_after.workspace_root, "/tmp/custom-project",
                "round {round}: user-picked project must not be rewritten"
            );
        }
    }

    #[test]
    fn sync_discover_and_scroll() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let convs = vec![
            sample_conv("c1", "Auth work", "We need to refactor auth middleware"),
            sample_conv("c2", "Other", "Unrelated topic about cooking"),
        ];
        store.sync_conversations(&convs).unwrap();

        let discover = store
            .dispatch_tool_for_test(&json!({ "query": "auth refactor", "limit": 3 }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["mode"], "discovery");
        assert_eq!(parsed["results"].as_array().unwrap().len(), 1);

        let scroll = store
            .dispatch_read_tool_for_test(&json!({
                "conversation_id": "c1",
                "around_message_id": "msg_u1",
                "limit": 5,
                "_conversation_id": "c2"
            }))
            .unwrap();
        let scroll_p: Value = serde_json::from_str(&scroll).unwrap();
        assert_eq!(scroll_p["success"], true);
        assert_eq!(scroll_p["mode"], "read");
    }

    #[test]
    fn discover_skips_prior_session_search_tool_dump() {
        use crate::conversation_store::persist::msg;
        use crate::models::Role;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let dump = json!({
            "success": true,
            "mode": "discovery",
            "query": "发票附件 unique_ss_token",
            "results": [{"conversation_id": "other", "messages": [
                {"content": format!("{}{}", "PAD", "x".repeat(80_000))}
            ]}],
            "count": 1
        })
        .to_string();
        let mut conv = sample_conv("c_ss", "Invoice work", "follow-up note");
        let mut dump_msg = msg("msg_dump", Role::Tool, &dump, 1_700_000_000_000);
        dump_msg.tool_name = Some("session_search".into());
        conv.messages = vec![
            dump_msg,
            msg(
                "msg_real",
                Role::User,
                "请核对 unique_ss_token 发票附件是否已归档",
                1_700_000_001_000,
            ),
            msg("msg_a", Role::Assistant, "Acknowledged.", 1_700_000_002_000),
        ];
        store.sync_conversations(&[conv]).unwrap();

        let discover = store
            .dispatch_tool_for_test(&json!({
                "query": "unique_ss_token",
                "limit": 3
            }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["results"][0]["match_message_id"], "msg_real");
        let ids: Vec<_> = parsed["results"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        assert!(ids.contains(&"msg_real".to_string()));
        assert!(!ids.contains(&"msg_dump".to_string()));
        assert!(parsed["results"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["content"].as_str().unwrap().len() < 20_000));
    }

    #[test]
    fn discover_skips_unnamed_legacy_session_search_envelope() {
        use crate::conversation_store::persist::msg;
        use crate::models::Role;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let dump = json!({
            "success": true,
            "mode": "discovery",
            "query": "发票附件 unique_ss_legacy",
            "results": [{"conversation_id": "other", "messages": [
                {"content": format!("{}{}", "PAD", "x".repeat(80_000))}
            ]}],
            "count": 1
        })
        .to_string();
        let mut conv = sample_conv("c_ss_legacy", "Invoice work", "follow-up note");
        conv.messages = vec![
            msg("msg_dump", Role::Tool, &dump, 1_700_000_000_000),
            msg(
                "msg_real",
                Role::User,
                "请核对 unique_ss_legacy 发票附件是否已归档",
                1_700_000_001_000,
            ),
            msg("msg_a", Role::Assistant, "Acknowledged.", 1_700_000_002_000),
        ];
        store.sync_conversations(&[conv]).unwrap();

        let discover = store
            .dispatch_tool_for_test(&json!({
                "query": "unique_ss_legacy",
                "limit": 3
            }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["results"][0]["match_message_id"], "msg_real");

        let ui = store
            .search_conversations(&ListScope::All, "unique_ss_legacy", 10)
            .unwrap();
        assert_eq!(ui.len(), 1);
        assert_eq!(ui[0].message_id, "msg_real");
        assert!(
            !ui[0].snippet.contains("PAD"),
            "sidebar must not snippet the legacy dump, got {:?}",
            ui[0].snippet
        );
    }

    #[test]
    fn discover_skips_named_session_search_without_envelope() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let token = "unique_ss_col_token";
        let mut named = msg(
            "msg_named_ss",
            Role::Tool,
            &format!("{token} leftover note, not a search envelope"),
            1_700_000_000_000,
        );
        named.tool_name = Some("plugin.session_search".into());
        let mut conv = sample_conv("c_ss_col", "Column filter", "follow-up");
        conv.messages = vec![
            named,
            msg(
                "msg_real",
                Role::User,
                &format!("请核对 {token} 是否已归档"),
                1_700_000_001_000,
            ),
            msg("msg_a", Role::Assistant, "Acknowledged.", 1_700_000_002_000),
        ];
        store.sync_conversations(&[conv]).unwrap();

        let conn = Connection::open(dir.path().join("conversations.db")).unwrap();
        let (col, indexed): (Option<String>, String) = conn
            .query_row(
                "SELECT tool_name, content FROM messages WHERE message_id = ?1",
                params!["msg_named_ss"],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(col.as_deref(), Some("session_search"));
        assert_eq!(
            indexed,
            crate::conversation_store::persist::SESSION_SEARCH_INDEX_STUB
        );

        let discover = store
            .dispatch_tool_for_test(&json!({
                "query": token,
                "limit": 3
            }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["results"][0]["match_message_id"], "msg_real");
        let ids: Vec<_> = parsed["results"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        assert!(ids.contains(&"msg_real".to_string()));
        assert!(!ids.contains(&"msg_named_ss".to_string()));
    }

    #[test]
    fn discover_lists_multiple_matches_in_one_conversation() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let token = "unique_mm_hit_token";
        let mut conv = sample_conv("c_mm", "Multi hit", "follow-up");
        conv.messages = vec![
            msg(
                "msg_a",
                Role::User,
                &format!("first {token} note"),
                1_700_000_000_000,
            ),
            msg("msg_b", Role::Assistant, "ack", 1_700_000_001_000),
            msg(
                "msg_c",
                Role::User,
                &format!("second {token} note"),
                1_700_000_002_000,
            ),
            msg("msg_d", Role::Assistant, "ack2", 1_700_000_003_000),
        ];
        store.sync_conversations(&[conv]).unwrap();

        let discover = store
            .dispatch_tool_for_test(&json!({ "query": token, "limit": 3 }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["count"], 1);
        let matches = parsed["results"][0]["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 2);
        let ids: Vec<_> = matches.iter().filter_map(|m| m["id"].as_str()).collect();
        assert!(ids.contains(&"msg_a"));
        assert!(ids.contains(&"msg_c"));
        assert_eq!(parsed["results"][0]["match_count"], 2);
        let mid = parsed["results"][0]["match_message_id"].as_str().unwrap();
        assert!(ids.contains(&mid));
        let window_ids: Vec<_> = parsed["results"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert!(window_ids.contains(&mid));
    }

    #[test]
    fn discover_clips_content_around_query_hit() {
        use crate::conversation_store::persist::msg;
        use crate::models::Role;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let long = format!("{} HITWORD {}", "aaa ".repeat(2_000), "bbb ".repeat(2_000));
        let mut conv = sample_conv("c_clip", "Long body", "short");
        conv.messages = vec![
            msg("msg_long", Role::User, &long, 1_700_000_000_000),
            msg("msg_a", Role::Assistant, "Acknowledged.", 1_700_000_001_000),
        ];
        store.sync_conversations(&[conv]).unwrap();

        let discover = store
            .dispatch_tool_for_test(&json!({
                "query": "HITWORD",
                "limit": 3
            }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        let msgs = parsed["results"][0]["messages"].as_array().unwrap();
        let long_msg = msgs
            .iter()
            .find(|m| m["id"] == "msg_long")
            .expect("long user row");
        let body = long_msg["content"].as_str().unwrap();
        assert!(body.contains("HITWORD"), "body={body}");
        assert!(
            body.starts_with('…') || body.contains("HITWORD"),
            "expected hit-centered excerpt, body_head={:?}",
            body.chars().take(24).collect::<String>()
        );
        assert!(
            !body.starts_with("aaa aaa aaa"),
            "must not return the document head"
        );
        assert_eq!(long_msg["truncated"], true);
        assert!(long_msg["contentLimit"].as_u64().unwrap() <= 4_000);
        assert!(body.chars().count() <= 4_200);
    }

    #[test]
    fn session_search_filters_by_session_user_id() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut user_a = sample_conv("c_a", "User A topic", "shared keyword alpha");
        user_a.session_user_id = "user-a".into();
        let mut user_b = sample_conv("c_b", "User B topic", "shared keyword beta");
        user_b.session_user_id = "user-b".into();
        store.sync_conversations(&[user_a, user_b]).unwrap();

        let for_a = store
            .dispatch_tool_for_test(&json!({
                "query": "keyword",
                "limit": 5,
                "_session_user_id": "user-a"
            }))
            .unwrap();
        let parsed_a: Value = serde_json::from_str(&for_a).unwrap();
        assert_eq!(parsed_a["success"], true);
        let ids_a: Vec<_> = parsed_a["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["conversation_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids_a, vec!["c_a"]);

        let cross_read = store
            .dispatch_read_tool_for_test(&json!({
                "conversation_id": "c_b",
                "_session_user_id": "user-a"
            }))
            .unwrap();
        let cross_p: Value = serde_json::from_str(&cross_read).unwrap();
        assert_eq!(cross_p["success"], false);
    }

    #[test]
    fn history_reads_bucketed_attachment_by_ref_without_resolving_a_path() {
        use crate::media::{manager::AttachmentManager, scope::MediaScope};
        use std::{sync::Arc, time::Duration};

        let data = crate::test_support::isolate_app_data_dir();
        let store = Arc::new(ConversationStore::open_in_dir(data.dir()).unwrap());
        let conv_id = "history-bucketed";
        let scope = MediaScope::for_owner("", conv_id).unwrap();
        let manager = AttachmentManager::with_store(store.clone());
        let record = manager
            .create_bytes(
                &scope,
                scope.host_env().unwrap().as_ref(),
                b"stored contents",
                "report.txt",
                "upload",
            )
            .unwrap();
        let mut conv = sample_conv(conv_id, "History with a file", "needleword");
        conv.messages[0].attachments = Some(vec![manager.to_media_attachment(&record)]);
        store.sync_conversations(&[conv]).unwrap();

        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let read = store.dispatch_read_tool_for_test(&json!({"conversation_id": conv_id}));
            let search = store.dispatch_tool_for_test(&json!({"query": "needleword"}));
            let cross_read = store.dispatch_read_tool_for_test(
                &json!({"conversation_id": conv_id, "_session_user_id": "someone-else"}),
            );
            let cross_search = store.dispatch_tool_for_test(
                &json!({"query": "needleword", "_session_user_id": "someone-else"}),
            );
            send.send([read, search, cross_read, cross_search]).unwrap();
        });
        let result = receive
            .recv_timeout(Duration::from_secs(10))
            .expect("history tools did not return");
        worker.join().unwrap();
        let [read, search, cross_read, cross_search] =
            result.map(|response| serde_json::from_str::<Value>(&response.unwrap()).unwrap());
        assert_eq!(cross_read["success"], false);
        assert_eq!(cross_search["count"], 0);
        for messages in [&read["messages"], &search["results"][0]["messages"]] {
            let attachment = &messages[0]["attachments"][0];
            assert_eq!(attachment["attachmentId"], record.id);
            assert_eq!(attachment["fileName"], "report.txt");
            assert!(attachment.get("localPath").is_none());
            let reference = attachment["ref"].as_str().expect("stable media ref");
            assert_eq!(
                reference,
                format!("pointer-media://{}", record.storage_rel_path)
            );
            assert!(manager
                .find_by_media_ref("different-conversation", reference)
                .unwrap()
                .is_none());
            let found = manager
                .find_by_media_ref(conv_id, reference)
                .unwrap()
                .unwrap();
            let path = manager.resolve_path(&found.id).unwrap().unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"stored contents");
        }
    }

    #[test]
    fn reentrant_conversation_connection_fails_before_waiting_and_rolls_back() {
        use std::time::Duration;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let key = "test_reentrant_connection";
            let read_error = store
                .db
                .with_conn(|_| store.attachments_get("0123456789ab"))
                .unwrap_err();
            let write_error = store
                .db
                .with_conn(|_| store.attachments_delete("0123456789ab"))
                .unwrap_err();
            let transaction_error = store
                .db
                .execute_write(|conn| {
                    conn.execute(
                        "INSERT INTO store_meta (key, value) VALUES (?1, 'pending')",
                        [key],
                    )?;
                    store.attachments_get("0123456789ab")
                })
                .unwrap_err();
            let rolled_back = store
                .db
                .with_conn(|conn| {
                    Ok(conn
                        .query_row("SELECT value FROM store_meta WHERE key = ?1", [key], |r| {
                            r.get::<_, String>(0)
                        })
                        .optional()?
                        .is_none())
                })
                .unwrap();
            assert!(store.attachments_get("0123456789ab").unwrap().is_none());
            assert!(!store.attachments_delete("0123456789ab").unwrap());
            send.send(([read_error, write_error, transaction_error], rolled_back))
                .unwrap();
        });
        let (errors, rolled_back) = receive
            .recv_timeout(Duration::from_secs(5))
            .expect("reentry blocked the connection");
        worker.join().unwrap();
        assert!(rolled_back);
        for error in errors {
            assert!(error.to_string().contains("reentrant access"), "{error:#}");
        }
    }

    #[test]
    fn session_search_requires_query() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let out = store.dispatch_tool_for_test(&json!({})).unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["success"], false);
        assert!(parsed["error"].as_str().unwrap().contains("query"));
    }

    #[test]
    fn session_read_rejects_current_conversation_without_instance() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .sync_conversations(&[sample_conv("c1", "T", "hello world")])
            .unwrap();
        let out = store
            .dispatch_read_tool_for_test(&json!({
                "conversation_id": "c1",
                "_conversation_id": "c1"
            }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["success"], false);
        assert!(parsed["error"]
            .as_str()
            .unwrap()
            .contains("agentInstanceId"));
    }

    #[test]
    fn lead_instance_reused_and_stamped_on_new_messages() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let first = store.ensure_lead_agent_instance("c_lead").unwrap();
        let second = store.ensure_lead_agent_instance("c_lead").unwrap();
        assert_eq!(first, second);
        store
            .sync_conversations(&[sample_conv("c_lead", "Lead", "hello stamped")])
            .unwrap();
        let loaded = store.load_messages("c_lead").unwrap();
        let stamped = loaded
            .iter()
            .filter_map(|m| m.agent_instance_id.as_deref())
            .collect::<Vec<_>>();
        assert!(!stamped.is_empty());
        assert!(stamped.iter().all(|id| *id == first.as_str()));
        let col = store
            .message_agent_instance_id_col("c_lead", "msg_u1")
            .unwrap();
        assert_eq!(col.as_deref(), Some(first.as_str()));
    }

    #[test]
    fn session_search_can_scope_current_conversation_by_instance() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("c_cur", "Current", "unique_scope_token auth");
        store.sync_conversations(&[conv]).unwrap();
        let instance = store
            .load_messages("c_cur")
            .unwrap()
            .into_iter()
            .find_map(|m| m.agent_instance_id)
            .expect("stamped instance");
        let included = store
            .dispatch_tool_for_test(&json!({
                "query": "unique_scope_token",
                "_conversation_id": "c_cur"
            }))
            .unwrap();
        let included_p: Value = serde_json::from_str(&included).unwrap();
        assert_eq!(included_p["count"], 1);
        assert_eq!(included_p["results"][0]["conversation_id"], "c_cur");
        let scoped = store
            .dispatch_tool_for_test(&json!({
                "query": "unique_scope_token",
                "agentInstanceId": instance,
                "_conversation_id": "c_cur"
            }))
            .unwrap();
        let scoped_p: Value = serde_json::from_str(&scoped).unwrap();
        assert_eq!(scoped_p["count"], 1);
    }

    #[test]
    fn session_search_default_includes_current_lead_and_skips_children() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let child = "child-bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let mut conv = sample_conv("c_cur", "Current", "lead_conclusion_token");
        let mut child_hit = msg(
            "m_child",
            Role::Assistant,
            "child_only_deep_token",
            1_700_000_002_000,
        );
        child_hit.agent_instance_id = Some(child.into());
        child_hit.anchor_message_id = Some("msg_u1".into());
        conv.messages.push(child_hit);
        store.sync_conversations(&[conv]).unwrap();

        let lead = store
            .dispatch_tool_for_test(&json!({
                "query": "lead_conclusion_token",
                "_conversation_id": "c_cur"
            }))
            .unwrap();
        let lead_p: Value = serde_json::from_str(&lead).unwrap();
        assert_eq!(lead_p["success"], true);
        assert_eq!(lead_p["count"], 1);

        let child_default = store
            .dispatch_tool_for_test(&json!({
                "query": "child_only_deep_token",
                "_conversation_id": "c_cur"
            }))
            .unwrap();
        let child_default_p: Value = serde_json::from_str(&child_default).unwrap();
        assert_eq!(child_default_p["count"], 0);

        let child_scoped = store
            .dispatch_tool_for_test(&json!({
                "query": "child_only_deep_token",
                "agentInstanceId": child,
                "_conversation_id": "c_cur"
            }))
            .unwrap();
        let child_scoped_p: Value = serde_json::from_str(&child_scoped).unwrap();
        assert_eq!(child_scoped_p["count"], 1);
    }

    #[test]
    fn save_meta_keeps_lead_instance_when_lead_agent_changes() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .sync_conversations(&[sample_conv("c_meta", "T", "hello")])
            .unwrap();
        let before = store.ensure_lead_agent_instance("c_meta").unwrap();
        let mut metas = store.load_metas(&ListScope::All, None, 10).unwrap();
        assert_eq!(metas.len(), 1);
        store.save_meta_all(&metas).unwrap();
        assert_eq!(store.ensure_lead_agent_instance("c_meta").unwrap(), before);
        metas[0].lead_agent_id = "coder".into();
        metas[0].updated_at += 1;
        store.save_meta_all(&metas).unwrap();
        let after = store.ensure_lead_agent_instance("c_meta").unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn backfill_thread_identity_clears_fake_stamps_and_rewrites_lead_ids() {
        use crate::models::MessageContextState;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("bf-id", "BF", "lead text");
        let mut fake = msg("fake-scoped", Role::Assistant, "worker history", 3);
        fake.anchor_message_id = Some("msg_u1".into());
        fake.agent_instance_id = Some("worker-1".into());
        fake.context_state = Some(MessageContextState {
            included: false,
            excluded_reason: None,
        });
        let mut real = msg("real-excl", Role::Assistant, "dropped", 4);
        real.anchor_message_id = Some("msg_u1".into());
        real.agent_instance_id = Some("worker-1".into());
        real.context_state = Some(MessageContextState {
            included: false,
            excluded_reason: Some(ExcludedReason::ContextCompression),
        });
        conv.messages.push(fake);
        conv.messages.push(real);
        store.save_all(&[conv]).unwrap();
        let lead = store.ensure_lead_agent_instance("bf-id").unwrap();
        drop(store);

        let db_path = dir.path().join("conversations.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE messages
                 SET agent_instance_id = 'stale-lead',
                     payload = json_set(payload, '$.agentInstanceId', 'stale-lead')
                 WHERE message_id = 'msg_u1'",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE messages SET context_included = 0 WHERE message_id = 'fake-scoped'",
                [],
            )
            .unwrap();
            conn.execute(
                "DELETE FROM store_meta WHERE key = 'thread_context_identity_v1'",
                [],
            )
            .unwrap();
        }

        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let loaded = store.load_messages("bf-id").unwrap();
        let lead_row = loaded.iter().find(|m| m.id == "msg_u1").unwrap();
        assert_eq!(lead_row.agent_instance_id.as_deref(), Some(lead.as_str()));
        let fake_row = loaded.iter().find(|m| m.id == "fake-scoped").unwrap();
        assert!(fake_row.context_state.is_none());
        assert_eq!(fake_row.agent_instance_id.as_deref(), Some("worker-1"));
        let real_row = loaded.iter().find(|m| m.id == "real-excl").unwrap();
        assert!(!crate::message_context::is_context_included(real_row));

        let conn = Connection::open(&db_path).unwrap();
        let fake_flag: i64 = conn
            .query_row(
                "SELECT context_included FROM messages WHERE message_id = 'fake-scoped'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fake_flag, 1);
        let real_flag: i64 = conn
            .query_row(
                "SELECT context_included FROM messages WHERE message_id = 'real-excl'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(real_flag, 0);
        let lead_col: String = conn
            .query_row(
                "SELECT agent_instance_id FROM messages WHERE message_id = 'msg_u1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(lead_col, lead);
    }

    #[test]
    fn lead_working_set_keeps_empty_instance_and_drops_scoped() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("c-lead", "T", "hello");
        let mut scoped = msg("sub-row", Role::Assistant, "child", 3);
        scoped.anchor_message_id = Some("msg_u1".into());
        scoped.agent_instance_id = Some("worker-1".into());
        conv.messages.push(scoped);
        store.save_all(&[conv]).unwrap();

        let conn = Connection::open(dir.path().join("conversations.db")).unwrap();
        conn.execute(
            "UPDATE messages
             SET agent_instance_id = NULL,
                 payload = json_remove(payload, '$.agentInstanceId'),
                 context_included = 1
             WHERE message_id = 'msg_a1'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET context_included = 1 WHERE message_id = 'sub-row'",
            [],
        )
        .unwrap();
        drop(conn);

        let (working, db_count) = store.load_lead_working_messages("c-lead").unwrap();
        assert_eq!(db_count, 3);
        let ids: Vec<&str> = working.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"msg_u1"));
        assert!(ids.contains(&"msg_a1"));
        assert!(!ids.contains(&"sub-row"));
    }

    #[test]
    fn persist_sub_agent_compression_stays_scoped_and_keeps_lead_preview() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("c-sub", "T", "lead hello");
        let mut sub = msg("sub-1", Role::Assistant, "worker step", 3);
        sub.anchor_message_id = Some("msg_u1".into());
        sub.agent_instance_id = Some("worker-1".into());
        let mut follow = msg("sub-2", Role::User, "continue worker", 4);
        follow.anchor_message_id = Some("msg_u1".into());
        follow.agent_instance_id = Some("worker-1".into());
        conv.messages.push(sub);
        conv.messages.push(follow);
        store.save_all(&[conv]).unwrap();
        let preview_before: String = {
            let conn = Connection::open(dir.path().join("conversations.db")).unwrap();
            conn.query_row(
                "SELECT preview FROM conversations WHERE id = 'c-sub'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };

        let excluded = store
            .load_messages("c-sub")
            .unwrap()
            .into_iter()
            .find(|m| m.id == "sub-1")
            .unwrap();
        let summary = msg(
            "sub-sum",
            Role::User,
            "[Conversation summary (auto-compression)] worker",
            5,
        );
        store
            .persist_sub_agent_compression(
                "c-sub",
                &[excluded],
                &summary,
                "sub-2",
                "msg_u1",
                "worker-1",
            )
            .unwrap();

        let loaded = store.load_messages("c-sub").unwrap();
        let dropped = loaded.iter().find(|m| m.id == "sub-1").unwrap();
        assert_eq!(dropped.anchor_message_id.as_deref(), Some("msg_u1"));
        assert_eq!(dropped.agent_instance_id.as_deref(), Some("worker-1"));
        assert!(!crate::message_context::is_context_included(dropped));
        let sum = loaded.iter().find(|m| m.id == "sub-sum").unwrap();
        assert_eq!(sum.anchor_message_id.as_deref(), Some("msg_u1"));
        assert_eq!(sum.agent_instance_id.as_deref(), Some("worker-1"));
        assert!(crate::models::is_scoped_sub_message(sum));

        let conn = Connection::open(dir.path().join("conversations.db")).unwrap();
        let (included, scoped): (i64, i64) = conn
            .query_row(
                "SELECT context_included, is_scoped FROM messages WHERE message_id = 'sub-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(included, 0);
        assert_eq!(scoped, 1);
        let sum_scoped: i64 = conn
            .query_row(
                "SELECT is_scoped FROM messages WHERE message_id = 'sub-sum'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sum_scoped, 1);
        drop(conn);

        let (working, _) = store.load_lead_working_messages("c-sub").unwrap();
        assert!(working.iter().all(|m| m.id != "sub-1" && m.id != "sub-sum"));
        let preview_after: String = {
            let conn = Connection::open(dir.path().join("conversations.db")).unwrap();
            conn.query_row(
                "SELECT preview FROM conversations WHERE id = 'c-sub'",
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(preview_after, preview_before);

        let resumed = store
            .load_scoped_sub_messages_for_trace("c-sub", "", "", Some("worker-1"))
            .unwrap();
        assert!(
            resumed.iter().any(|m| m.id == "sub-1"),
            "session_read still returns the compressed row"
        );
        let admitted: Vec<&str> = resumed
            .iter()
            .filter(|m| crate::message_context::is_context_included(m))
            .map(|m| m.id.as_str())
            .collect();
        assert!(admitted.contains(&"sub-sum"));
        assert!(admitted.contains(&"sub-2"));
        assert!(
            !admitted.contains(&"sub-1"),
            "follow-up admission must omit the compressed row"
        );
    }

    #[test]
    fn opens_backfills_agent_instance_id_column_from_payload() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("c_bf", "BF", "payload stamp token");
        conv.messages[0].agent_instance_id = Some("inst-from-payload".into());
        conv.messages[1].agent_instance_id = Some("inst-from-payload".into());
        store.sync_conversations(&[conv]).unwrap();
        drop(store);

        let db_path = dir.path().join("conversations.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute("UPDATE messages SET agent_instance_id = NULL", [])
                .unwrap();
            conn.execute(
                "DELETE FROM store_meta WHERE key = 'agent_instance_id_col_v25'",
                [],
            )
            .unwrap();
        }
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(
            store
                .message_agent_instance_id_col("c_bf", "msg_u1")
                .unwrap()
                .as_deref(),
            Some("inst-from-payload")
        );
    }

    #[test]
    fn session_search_instance_window_excludes_other_threads() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let lead = "lead-aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let child = "child-bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
        let mut conv = sample_conv("c_win", "Mixed", "placeholder");
        let mut lead_before = msg("m_lead_before", Role::User, "lead_noise_aaa", 1);
        lead_before.agent_instance_id = Some(lead.into());
        let mut child_hit = msg("m_child_hit", Role::Assistant, "child_hit_unique_bbb", 2);
        child_hit.agent_instance_id = Some(child.into());
        let mut lead_after = msg("m_lead_after", Role::User, "lead_noise_ccc", 3);
        lead_after.agent_instance_id = Some(lead.into());
        conv.messages = vec![lead_before, child_hit, lead_after];
        store.sync_conversations(&[conv]).unwrap();
        let out = store
            .dispatch_tool_for_test(&json!({
                "query": "child_hit_unique_bbb",
                "agentInstanceId": child,
                "window": 20
            }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["count"], 1);
        let window = parsed["results"][0]["messages"].as_array().unwrap();
        let texts: Vec<&str> = window
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(texts.iter().any(|t| t.contains("child_hit_unique_bbb")));
        assert!(texts.iter().all(|t| !t.contains("lead_noise")));
    }

    #[test]
    fn session_search_primary_instance_follows_assistant_promote() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let lead = "lead-cccccccc-cccc-cccc-cccc-cccccccccccc";
        let child = "child-dddddddd-dddd-dddd-dddd-dddddddddddd";
        let mut conv = sample_conv("c_prom", "Promote", "placeholder");
        let mut tool_hit = msg("m_tool", Role::Tool, "shared_promote_zzz child tool", 1);
        tool_hit.agent_instance_id = Some(child.into());
        tool_hit.tool_name = Some("terminal".into());
        let mut assistant_hit = msg("m_asst", Role::Assistant, "shared_promote_zzz assistant", 2);
        assistant_hit.agent_instance_id = Some(lead.into());
        conv.messages = vec![tool_hit, assistant_hit];
        store.sync_conversations(&[conv]).unwrap();
        let out = store
            .dispatch_tool_for_test(&json!({
                "query": "shared_promote_zzz",
                "conversation_id": "c_prom",
                "limit": 3
            }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["results"][0]["match_message_id"], "m_asst");
        assert_eq!(parsed["results"][0]["agentInstanceId"], lead);
    }

    #[test]
    fn ui_search_uses_fts_and_title() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let convs = vec![
            sample_conv("c1", "Auth work", "We need to refactor auth middleware"),
            sample_conv("c2", "Cooking notes", "Unrelated topic about cooking"),
        ];
        store.sync_conversations(&convs).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, "auth refactor", 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "c1");
        assert!(!hits[0].snippet.is_empty());
        assert_eq!(
            hits[0].message_id, "msg_u1",
            "body hit should return the matched message id"
        );

        let title_hits = store
            .search_conversations(&ListScope::All, "Cooking", 10)
            .unwrap();
        assert!(title_hits.iter().any(|h| h.id == "c2"));
    }

    #[test]
    fn ui_search_lists_multiple_matches_in_one_conversation() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let token = "unique_ui_mm_token";
        let mut conv = sample_conv("c_ui_mm", "UI multi", "follow-up");
        conv.messages = (0..16)
            .map(|i| {
                let ts = 1_700_000_000_000 + i * 1_000;
                if i % 2 == 0 {
                    msg(
                        &format!("u_{i}"),
                        Role::User,
                        &format!("hit {i} {token} here"),
                        ts,
                    )
                } else {
                    msg(&format!("u_{i}"), Role::Assistant, "ack", ts)
                }
            })
            .collect();
        store.sync_conversations(&[conv]).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, token, 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "c_ui_mm");
        // Keystroke path only hydrates the primary snippet; full list is on expand.
        assert_eq!(hits[0].match_count, 8);
        assert_eq!(hits[0].matches.len(), 1);
        let listed = store
            .list_conversation_search_matches(&ListScope::All, "c_ui_mm", token)
            .unwrap();
        assert_eq!(listed.len(), 8);
        let ids: Vec<_> = listed.iter().map(|m| m.message_id.as_str()).collect();
        assert_eq!(
            ids,
            ["u_0", "u_2", "u_4", "u_6", "u_8", "u_10", "u_12", "u_14"]
        );
        assert_eq!(hits[0].match_count as usize, listed.len());
    }

    #[test]
    fn ui_search_match_count_ignores_fts_hits_beyond_content_prefix() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let token = "unique_ui_prefix_tail_token";
        let padding = "z".repeat(20_000);
        let mut conv = sample_conv("c_ui_prefix", "Prefix clip", "follow-up");
        conv.messages = vec![
            msg(
                "u_near",
                Role::User,
                &format!("near hit {token}"),
                1_700_000_000_000,
            ),
            msg(
                "u_tail",
                Role::User,
                &format!("{padding}{token}"),
                1_700_000_001_000,
            ),
        ];
        store.sync_conversations(&[conv]).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, token, 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].match_count, 1);
        let listed = store
            .list_conversation_search_matches(&ListScope::All, "c_ui_prefix", token)
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].message_id, "u_near");
        assert_eq!(hits[0].match_count as usize, listed.len());
    }

    #[test]
    fn ui_search_orders_assistant_before_tool() {
        use crate::conversation_store::persist::msg;
        use crate::models::Role;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let token = "unique_role_ord_token";
        let mut conv = sample_conv("c_role_ord", "Role order", "follow-up");
        conv.messages = vec![
            msg(
                "t1",
                Role::Tool,
                &format!("tool saw {token} first"),
                1_700_000_000_000,
            ),
            msg(
                "u1",
                Role::User,
                &format!("user mentioned {token}"),
                1_700_000_001_000,
            ),
            msg(
                "a1",
                Role::Assistant,
                &format!("assistant explained {token}"),
                1_700_000_002_000,
            ),
        ];
        store.sync_conversations(&[conv]).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, token, 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "a1");
        assert_eq!(hits[0].match_count, 2);
        assert_eq!(hits[0].matches.len(), 1);
        assert_eq!(hits[0].matches[0].message_id, "a1");
        let listed = store
            .list_conversation_search_matches(&ListScope::All, "c_role_ord", token)
            .unwrap();
        let roles: Vec<_> = listed.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["assistant", "user"]);
        let ids: Vec<_> = listed.iter().map(|m| m.message_id.as_str()).collect();
        assert_eq!(ids, ["a1", "u1"]);
        assert_eq!(hits[0].match_count as usize, listed.len());

        let discover = store
            .dispatch_tool_for_test(&json!({ "query": token, "limit": 3 }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(parsed["results"][0]["match_message_id"], "a1");
        let disc_roles: Vec<_> = parsed["results"][0]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["role"].as_str())
            .collect();
        assert_eq!(disc_roles, ["assistant", "user", "tool"]);
    }

    #[test]
    fn ui_search_skips_all_tool_rows() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let token = "unique_tool_only_token";
        let mut conv = sample_conv("c_tool_only", "No keyword in title", "plain user line");
        let mut tool = msg(
            "t_grep",
            Role::Tool,
            &format!("file_grep saw {token}"),
            1_700_000_002_000,
        );
        tool.tool_name = Some("file_grep".into());
        conv.messages.push(tool);
        store.sync_conversations(&[conv]).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, token, 10)
            .unwrap();
        assert!(
            hits.is_empty(),
            "sidebar search must ignore tool bodies, got {hits:?}"
        );
        let listed = store
            .list_conversation_search_matches(&ListScope::All, "c_tool_only", token)
            .unwrap();
        assert!(listed.is_empty());
    }

    #[test]
    fn ui_search_finds_ascii_acronym_in_hyphenated_token() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("c_demo", "报销技能", "帮我找一下报销 skill");
        conv.messages.push(msg(
            "a_demo",
            Role::Assistant,
            "找到了 **`demo-reimburse-review`** 和 DEMO_TOKEN",
            1_700_000_002_000,
        ));
        store.sync_conversations(&[conv]).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, "DEMO", 10)
            .unwrap();
        assert_eq!(hits.len(), 1, "expected DEMO body hit, got {hits:?}");
        assert!(
            hits[0].snippet.to_lowercase().contains("demo"),
            "snippet={:?}",
            hits[0].snippet
        );
    }

    #[test]
    fn ui_search_does_not_match_role_column() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .sync_conversations(&[sample_conv(
                "c_role_tok",
                "Weather notes",
                "plain user line",
            )])
            .unwrap();
        let hits = store
            .search_conversations(&ListScope::All, "assistant", 10)
            .unwrap();
        assert!(
            hits.is_empty(),
            "indexing role must not make every assistant row match query assistant, got {hits:?}"
        );
    }

    #[test]
    fn ui_search_snippet_centers_on_cjk_hit() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let body = format!(
            "{}工作城市「北京」已填写完成",
            "=== 第1页 === - 1 - ".repeat(40)
        );
        store
            .sync_conversations(&[sample_conv("c1", "案件ID: 778508", &body)])
            .unwrap();

        let hits = store
            .search_conversations(&ListScope::All, "北京", 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].snippet.contains("北京"),
            "snippet should include query, got {:?}",
            hits[0].snippet
        );
        assert!(
            !hits[0].snippet.starts_with("=== 第1页"),
            "snippet should not be document head, got {:?}",
            hits[0].snippet
        );
        let body = hits[0].snippet.trim_start_matches('…');
        let byte_pos = body.find("北京").expect("hit in snippet");
        let char_pos = body[..byte_pos].chars().count();
        assert!(
            char_pos <= 8,
            "hit should stay near start for CSS truncate, char_pos={char_pos} snippet={:?}",
            hits[0].snippet
        );
    }

    #[test]
    fn ui_search_prefers_message_that_contains_query() {
        use crate::conversation_store::persist::msg;
        use crate::models::{Conversation, Role};

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        // Long OCR-like message without the contiguous query, plus a later hit.
        // FTS may rank either; snippet must still show「北京」.
        let ocr = format!(
            "{}日期 **2026-06-29** 附件路径",
            "=== 第1页 === ".repeat(20)
        );
        let hit_msg = "候选人期望工作城市是北京朝阳区";
        let conv = Conversation {
            id: "c1".into(),
            title: "案件ID: 841648".into(),
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_100_000,
            is_pinned: false,
            messages: vec![
                msg("m1", Role::Assistant, &ocr, 1_700_000_000_000),
                msg("m2", Role::User, hit_msg, 1_700_000_001_000),
            ],
            skill_ids: vec![],
            tool_rounds_used: 0,
            computer_monitor_id: None,
            project_id: None,
            workspace_root: String::new(),
            workspace_user_set: false,
            workspace_inherit_disabled: false,
            lead_agent_id: crate::agents::DEFAULT_LEAD_AGENT_ID.to_string(),
            performance_mode: None,
            session_user_id: String::new(),
        };
        store.sync_conversations(&[conv]).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, "北京", 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].snippet.contains("北京"),
            "should locate contiguous hit message, got {:?}",
            hits[0].snippet
        );
        assert!(
            !hits[0].snippet.contains("2026-06-29"),
            "should not show OCR head, got {:?}",
            hits[0].snippet
        );
        assert_eq!(
            hits[0].message_id, "m2",
            "should point at the contiguous hit message"
        );
    }

    #[test]
    fn ui_search_uses_canonical_message_id_when_fts_metadata_drifts() {
        use crate::conversation_store::persist::msg;
        use crate::models::{Conversation, Role};
        use rusqlite::params;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = Conversation {
            id: "c1".into(),
            title: "推送记录".into(),
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_100_000,
            is_pinned: false,
            messages: vec![
                msg(
                    "assistant-before",
                    Role::Assistant,
                    "已完成提交。",
                    1_700_000_000_000,
                ),
                msg("user-hit", Role::User, "推送吧", 1_700_000_001_000),
            ],
            skill_ids: vec![],
            tool_rounds_used: 0,
            computer_monitor_id: None,
            project_id: None,
            workspace_root: String::new(),
            workspace_user_set: false,
            workspace_inherit_disabled: false,
            lead_agent_id: crate::agents::DEFAULT_LEAD_AGENT_ID.to_string(),
            performance_mode: None,
            session_user_id: String::new(),
        };
        store.sync_conversations(&[conv]).unwrap();

        // Simulate stale FTS UNINDEXED metadata: the indexed row still belongs to
        // user-hit, but its redundant message_id points at the preceding assistant.
        {
            store.db.with_conn(|conn| {
            let (rowid, content, conversation_id, message_id, role): (
                i64,
                String,
                String,
                String,
                String,
            ) = conn
                .query_row(
                    "SELECT id, content, conversation_id, message_id, role
                     FROM messages WHERE conversation_id = 'c1' AND message_id = 'user-hit'",
                    [],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .unwrap();
            conn.execute(
                "INSERT INTO messages_fts(messages_fts, rowid, content, conversation_id, message_id, role)
                 VALUES ('delete', ?1, ?2, ?3, ?4, ?5)",
                params![rowid, content, conversation_id, message_id, role],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages_fts(rowid, content, conversation_id, message_id, role)
                 VALUES (?1, ?2, ?3, 'assistant-before', ?4)",
                params![rowid, content, conversation_id, role],
            )
            .unwrap();
            Ok(())
            }).unwrap();
        }

        let hits = store
            .search_conversations(&ListScope::All, "推送吧", 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "user-hit");
        assert!(hits[0].snippet.contains("推送吧"));
    }

    #[test]
    fn ui_search_title_match_gets_snippet() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .sync_conversations(&[sample_conv(
                "c1",
                "北京出差计划",
                "completely unrelated body text",
            )])
            .unwrap();

        let hits = store
            .search_conversations(&ListScope::All, "北京", 10)
            .unwrap();
        assert!(hits.iter().any(|h| h.id == "c1"));
        let hit = hits.iter().find(|h| h.id == "c1").unwrap();
        assert!(
            hit.snippet.contains("北京"),
            "title-only hit needs a snippet, got {:?}",
            hit.snippet
        );
        assert!(
            hit.message_id.is_empty(),
            "title-only hit should not claim a message id, got {:?}",
            hit.message_id
        );
    }

    #[test]
    fn ui_search_finds_messages_regardless_of_session_user_id() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("c1", "Private chat", "secret keyword in body");
        conv.session_user_id = "user-a".into();
        store.sync_conversations(&[conv]).unwrap();

        let hits = store
            .search_conversations(&ListScope::All, "secret keyword", 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "c1");
    }

    #[test]
    fn discover_cjk_bigram() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .sync_conversations(&[sample_conv("c1", "认证", "我们需要重构认证中间件")])
            .unwrap();

        let discover = store
            .dispatch_tool_for_test(&json!({ "query": "认证", "limit": 3 }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["results"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn load_save_roundtrip() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let convs = vec![sample_conv("c1", "T", "hello world")];
        store.save_all(&convs).unwrap();
        let loaded = store.load_all().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "c1");
        assert_eq!(loaded[0].messages.len(), 2);
    }

    #[test]
    fn skip_unchanged_upsert() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let convs = vec![sample_conv("c1", "T", "hello")];
        store.save_all(&convs).unwrap();
        store.save_all(&convs).unwrap();
        let loaded = store.load_all().unwrap();
        assert_eq!(loaded[0].messages[0].content, "hello");
    }

    #[test]
    fn read_session_includes_attachment_summary() {
        use crate::conversation_store::persist::msg;
        use crate::models::{MediaAttachment, Role};

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut user = msg("msg_img", Role::User, "", 1_700_000_000_000);
        user.attachments = Some(vec![MediaAttachment {
            id: "att-1".into(),
            kind: "image".into(),
            mime_type: "image/jpeg".into(),
            file_name: "id-card.jpg".into(),
            size_bytes: 1234,
            storage_rel_path: Some("c1/att-1_id-card.jpg".into()),
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        }]);
        let conv = crate::models::Conversation {
            id: "c_img".into(),
            title: "微信 私信".into(),
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_100_000,
            is_pinned: false,
            messages: vec![
                user,
                msg("msg_a1", Role::Assistant, "收到图片了", 1_700_000_001_000),
            ],
            skill_ids: vec![],
            tool_rounds_used: 0,
            computer_monitor_id: None,
            project_id: None,
            workspace_root: String::new(),
            workspace_user_set: false,
            workspace_inherit_disabled: false,
            lead_agent_id: crate::agents::DEFAULT_LEAD_AGENT_ID.to_string(),
            performance_mode: None,
            session_user_id: String::new(),
        };
        store.sync_conversations(&[conv]).unwrap();

        let read = store
            .dispatch_read_tool_for_test(&json!({ "conversation_id": "c_img" }))
            .unwrap();
        let parsed: Value = serde_json::from_str(&read).unwrap();
        assert_eq!(parsed["mode"], "read");
        let first = &parsed["messages"][0];
        assert_eq!(first["content"], "");
        let atts = first["attachments"].as_array().unwrap();
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0]["fileName"], "id-card.jpg");
        assert_eq!(atts[0]["kind"], "image");
        assert!(atts[0]["ref"]
            .as_str()
            .unwrap()
            .starts_with("pointer-media://"));

        let discover = store
            .dispatch_tool_for_test(&json!({ "query": "id-card", "limit": 3 }))
            .unwrap();
        let disc_p: Value = serde_json::from_str(&discover).unwrap();
        assert_eq!(disc_p["results"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn im_session_round_trip_on_base_row() {
        use crate::conversation_store::im_session::ImSessionState;
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let base = "feishu:acct:group:g1:user1";
        let state = ImSessionState {
            session_epoch: 2,
            active_conversation_id: Some(format!("{base}@s2")),
            last_interaction_at_ms: 0,
            lead_agent_id: "coder".into(),
        };
        store.save_im_session(base, &state).unwrap();
        let loaded = store.load_im_session(base).unwrap();
        assert_eq!(loaded.session_epoch, 2);
        assert_eq!(
            loaded.active_conversation_id.as_deref(),
            Some(format!("{base}@s2").as_str())
        );
        assert_eq!(loaded.lead_agent_id, "coder");
    }

    fn conv_with(
        id: &str,
        title: &str,
        updated_at: i64,
        workspace_root: &str,
    ) -> crate::models::Conversation {
        let mut c = sample_conv(id, title, "hello world");
        c.updated_at = updated_at;
        c.workspace_root = workspace_root.to_string();
        c
    }

    #[test]
    fn load_metas_cursor_pagination_and_order() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        // Insert 3 conversations with distinct (updated_at, id). Sort order is
        // (is_pinned DESC, updated_at DESC, id DESC), so expected order is: c3, c2, c1.
        store
            .save_all(&[
                conv_with("c1", "T1", 1_000, ""),
                conv_with("c2", "T2", 2_000, ""),
                conv_with("c3", "T3", 3_000, ""),
            ])
            .unwrap();

        // First page (limit 2): c3, c2.
        let page1 = store.load_metas(&ListScope::All, None, 2).unwrap();
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].id, "c3");
        assert_eq!(page1[1].id, "c2");

        // Second page using cursor = last row of page1 (c2).
        let cursor = (page1[1].updated_at, page1[1].id.clone());
        let page2 = store.load_metas(&ListScope::All, Some(cursor), 2).unwrap();
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].id, "c1");
    }

    #[test]
    fn load_metas_pins_before_recent_activity() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut older_pinned = conv_with("pinned-old", "Pinned", 1_000, "");
        older_pinned.is_pinned = true;
        store
            .save_all(&[
                older_pinned,
                conv_with("fresh", "Fresh", 9_000, ""),
                conv_with("mid", "Mid", 5_000, ""),
            ])
            .unwrap();

        let page1 = store.load_metas(&ListScope::All, None, 2).unwrap();
        assert_eq!(page1[0].id, "pinned-old");
        assert!(page1[0].is_pinned);
        assert_eq!(page1[1].id, "fresh");
        assert!(!page1[1].is_pinned);

        let cursor = (page1[1].updated_at, page1[1].id.clone());
        let page2 = store.load_metas(&ListScope::All, Some(cursor), 2).unwrap();
        assert_eq!(page2.len(), 1);
        assert_eq!(page2[0].id, "mid");
    }

    #[test]
    fn load_metas_populates_db_message_count_and_preview() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store.save_all(&[conv_with("c1", "T1", 1_000, "")]).unwrap();

        let metas = store.load_metas(&ListScope::All, None, 50).unwrap();
        assert_eq!(metas.len(), 1);
        // sample_conv writes a user "hello world" + assistant "Acknowledged.".
        assert_eq!(metas[0].message_count, 2);
        assert_eq!(metas[0].preview, "hello world");
    }

    #[test]
    fn latest_other_workspace_root_skips_self_and_empty() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        // c1: empty workspace; c2: workspace /ws2 (older); c3: workspace /ws3 (newer).
        store
            .save_all(&[
                conv_with("c1", "T1", 1_000, ""),
                conv_with("c2", "T2", 2_000, "/ws2"),
                conv_with("c3", "T3", 3_000, "/ws3"),
            ])
            .unwrap();

        // Excluding c3 → most recent other with non-empty workspace is c2 (/ws2).
        let ws = store.latest_other_workspace_root("c3").unwrap();
        assert_eq!(ws.as_deref(), Some("/ws2"));

        // Excluding c1 → c3 is most recent → /ws3.
        let ws = store.latest_other_workspace_root("c1").unwrap();
        assert_eq!(ws.as_deref(), Some("/ws3"));

        // Excluding the only conversation with a workspace → None.
        let ws = store.latest_other_workspace_root("c2").unwrap();
        // c3 has /ws3, so excluding c2 still leaves c3.
        assert_eq!(ws.as_deref(), Some("/ws3"));

        // All workspaces empty for the other candidates.
        let dir2 = TempDir::new().unwrap();
        let store2 = ConversationStore::open_in_dir(dir2.path()).unwrap();
        store2
            .save_all(&[
                conv_with("c1", "T1", 1_000, ""),
                conv_with("c2", "T2", 2_000, ""),
            ])
            .unwrap();
        assert_eq!(store2.latest_other_workspace_root("c1").unwrap(), None);
    }

    #[test]
    fn list_all_ids_is_lightweight() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[
                conv_with("c1", "T1", 1_000, ""),
                conv_with("c2", "T2", 2_000, ""),
            ])
            .unwrap();
        let mut ids = store.list_all_ids().unwrap();
        ids.sort();
        assert_eq!(ids, vec!["c1".to_string(), "c2".to_string()]);
    }

    #[test]
    fn save_meta_all_does_not_delete_unloaded_conversations() {
        // Regression: with cursor-paginated lazy loading, the frontend only
        // holds a subset of conversations. save_meta_all must be a pure upsert
        // and must NOT delete rows whose ids are absent from the passed list.
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[
                conv_with("c1", "T1", 1_000, ""),
                conv_with("c2", "T2", 2_000, ""),
                conv_with("c3", "T3", 3_000, ""),
            ])
            .unwrap();
        // Simulate a paginated boot that only loaded the first two metas.
        let metas = store.load_metas(&ListScope::All, None, 2).unwrap();
        assert_eq!(metas.len(), 2);
        store.save_meta_all(&metas).unwrap();
        // All three conversations must still exist.
        let mut ids = store.list_all_ids().unwrap();
        ids.sort();
        assert_eq!(
            ids,
            vec!["c1".to_string(), "c2".to_string(), "c3".to_string()]
        );
    }

    #[test]
    fn save_meta_all_with_platform_user_binds_empty_session_user_id() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let meta = crate::models::ConversationMeta {
            id: "new-session".into(),
            title: "新会话".into(),
            created_at: 1_000,
            updated_at: 1_000,
            is_pinned: false,
            skill_ids: vec![],
            tool_rounds_used: 0,
            computer_monitor_id: None,
            project_id: None,
            workspace_root: String::new(),
            workspace_user_set: false,
            workspace_inherit_disabled: false,
            lead_agent_id: crate::agents::DEFAULT_LEAD_AGENT_ID.to_string(),
            performance_mode: None,
            message_count: 0,
            preview: String::new(),
            session_user_id: String::new(),
        };
        store
            .save_meta_all_with_platform_user(&[meta], Some("platform-user-1"))
            .unwrap();
        assert_eq!(
            store.session_user_id("new-session").unwrap(),
            "platform-user-1"
        );
    }

    #[test]
    fn delete_conversation_removes_row_and_messages() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[
                conv_with("c1", "T1", 1_000, ""),
                conv_with("c2", "T2", 2_000, ""),
            ])
            .unwrap();
        store.delete_conversation("c1").unwrap();
        let ids = store.list_all_ids().unwrap();
        assert_eq!(ids, vec!["c2".to_string()]);
        // Messages for the deleted conversation are gone too (FK cascade).
        let msgs = store.load_messages("c1").unwrap();
        assert!(msgs.is_empty());
    }

    #[test]
    fn delete_conversation_removes_its_managed_worktree() {
        // Managed worktrees live under app data; point it at a temp dir.
        let _app_data_guard = crate::storage::test_app_data_dir_lock();
        let app_data = TempDir::new().unwrap();
        crate::storage::set_test_app_data_dir(app_data.path().to_path_buf());

        let (repo_temp, repo) = crate::worktree::test_support::init_repo();
        let manager = crate::worktree::WorktreeManager::for_app().unwrap();
        let created = crate::worktree::test_support::with_host_git(|| {
            crate::worktree::session::create_with_manager(
                &manager,
                "c1",
                repo.to_str().unwrap(),
                None,
                |_| false,
            )
        })
        .unwrap();

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[conv_with("c1", "T1", 1_000, created.cwd.to_str().unwrap())])
            .unwrap();

        store.delete_conversation("c1").unwrap();
        assert!(
            !created.root.exists(),
            "managed worktree must be deleted together with its conversation"
        );
        drop(repo_temp);
    }

    #[test]
    fn delete_conversation_keeps_a_worktree_with_uncommitted_changes() {
        let _app_data_guard = crate::storage::test_app_data_dir_lock();
        let app_data = TempDir::new().unwrap();
        crate::storage::set_test_app_data_dir(app_data.path().to_path_buf());

        let (repo_temp, repo) = crate::worktree::test_support::init_repo();
        let manager = crate::worktree::WorktreeManager::for_app().unwrap();
        let created = crate::worktree::test_support::with_host_git(|| {
            crate::worktree::session::create_with_manager(
                &manager,
                "c1",
                repo.to_str().unwrap(),
                None,
                |_| false,
            )
        })
        .unwrap();
        std::fs::write(created.root.join("README.md"), "dirty").unwrap();

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[conv_with("c1", "T1", 1_000, created.cwd.to_str().unwrap())])
            .unwrap();

        // Deleting the conversation must succeed even though the tree stays.
        store.delete_conversation("c1").unwrap();
        assert!(
            created.root.exists(),
            "a dirty checkout must never be deleted implicitly"
        );
        drop(repo_temp);
    }

    #[test]
    fn load_meta_returns_single_row_without_messages() {
        // Regression: the chat-send persist hooks (patch_tool_rounds /
        // patch_ephemeral_workspace) use load_meta(id) instead of load_all() so
        // they stay O(log n) at scale and never deserialize messages.
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[
                conv_with("c1", "T1", 1_000, "/ws1"),
                conv_with("c2", "T2", 2_000, ""),
            ])
            .unwrap();
        let m = store.load_meta("c2").unwrap().unwrap();
        assert_eq!(m.id, "c2");
        assert_eq!(m.title, "T2");
        assert_eq!(m.workspace_root, "");
        // Missing id -> None (no error).
        assert!(store.load_meta("nope").unwrap().is_none());
    }

    /// Regression: v12 DBs have im_* columns but lack session_user_id. init_schema
    /// must not CREATE INDEX on session_user_id before migrate_schema_columns runs.
    #[test]
    fn opens_and_migrates_legacy_v12_schema_without_session_user_id() {
        use rusqlite::Connection;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("conversations.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version(version) VALUES (12);
                 CREATE TABLE store_meta (
                   key TEXT PRIMARY KEY,
                   value TEXT NOT NULL
                 );
                 CREATE TABLE conversations (
                   id TEXT PRIMARY KEY,
                   title TEXT NOT NULL,
                   created_at_ms INTEGER NOT NULL,
                   updated_at_ms INTEGER NOT NULL,
                   message_count INTEGER NOT NULL DEFAULT 0,
                   preview TEXT NOT NULL DEFAULT '',
                   skill_ids_json TEXT NOT NULL DEFAULT '[]',
                   tool_rounds_used INTEGER NOT NULL DEFAULT 0,
                   tool_rounds_used_supervisor INTEGER NOT NULL DEFAULT 0,
                   computer_monitor_id TEXT,
                   workspace_root TEXT NOT NULL DEFAULT '',
                   workspace_user_set INTEGER NOT NULL DEFAULT 0,
                   workspace_inherit_disabled INTEGER NOT NULL DEFAULT 0,
                   lead_agent_id TEXT NOT NULL DEFAULT 'general',
                   agent_mode TEXT NOT NULL DEFAULT 'single',
                   im_session_epoch INTEGER NOT NULL DEFAULT 0,
                   im_active_conversation_id TEXT,
                   im_last_interaction_at_ms INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE messages (
                   id INTEGER PRIMARY KEY,
                   conversation_id TEXT NOT NULL,
                   message_id TEXT NOT NULL,
                   role TEXT NOT NULL,
                   content TEXT NOT NULL,
                   payload TEXT NOT NULL,
                   created_at_ms INTEGER NOT NULL,
                   position INTEGER NOT NULL,
                   UNIQUE(conversation_id, message_id)
                 );
                 INSERT INTO conversations (id, title, created_at_ms, updated_at_ms)
                 VALUES ('legacy-1', 'Legacy chat', 1, 2);",
            )
            .unwrap();
        }

        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let metas = store.load_metas(&ListScope::All, None, 50).unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, "legacy-1");

        let conn = Connection::open(&db_path).unwrap();
        let version: i32 = conn
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, 28);
        let has_session_user_id: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('conversations') WHERE name = 'session_user_id'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_session_user_id, 1);
        let index_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_conversations_user_updated'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 1);
    }

    /// v18 DBs already at SCHEMA_VERSION gate must still pick up later cron
    /// columns when SCHEMA_VERSION is bumped (schedule_kind / schedule_raw).
    #[test]
    fn migrates_v18_cron_jobs_adds_schedule_kind() {
        use rusqlite::Connection;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("conversations.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version(version) VALUES (18);
                 CREATE TABLE store_meta (
                   key TEXT PRIMARY KEY,
                   value TEXT NOT NULL
                 );
                 CREATE TABLE conversations (
                   id TEXT PRIMARY KEY,
                   title TEXT NOT NULL,
                   created_at_ms INTEGER NOT NULL,
                   updated_at_ms INTEGER NOT NULL,
                   message_count INTEGER NOT NULL DEFAULT 0,
                   preview TEXT NOT NULL DEFAULT '',
                   skill_ids_json TEXT NOT NULL DEFAULT '[]',
                   tool_rounds_used INTEGER NOT NULL DEFAULT 0,
                   tool_rounds_used_supervisor INTEGER NOT NULL DEFAULT 0,
                   computer_monitor_id TEXT,
                   workspace_root TEXT NOT NULL DEFAULT '',
                   workspace_user_set INTEGER NOT NULL DEFAULT 0,
                   workspace_inherit_disabled INTEGER NOT NULL DEFAULT 0,
                   lead_agent_id TEXT NOT NULL DEFAULT 'general',
                   agent_mode TEXT NOT NULL DEFAULT 'single',
                   im_session_epoch INTEGER NOT NULL DEFAULT 0,
                   im_active_conversation_id TEXT,
                   im_last_interaction_at_ms INTEGER NOT NULL DEFAULT 0,
                   session_user_id TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE messages (
                   id INTEGER PRIMARY KEY,
                   conversation_id TEXT NOT NULL,
                   message_id TEXT NOT NULL,
                   role TEXT NOT NULL,
                   content TEXT NOT NULL,
                   payload TEXT NOT NULL,
                   created_at_ms INTEGER NOT NULL,
                   position INTEGER NOT NULL,
                   UNIQUE(conversation_id, message_id)
                 );
                 CREATE TABLE cron_jobs (
                   id TEXT PRIMARY KEY,
                   label TEXT NOT NULL,
                   cron_expr TEXT NOT NULL,
                   conversation_id TEXT NOT NULL,
                   current_session_id TEXT,
                   prompt_text TEXT NOT NULL,
                   agent_mode TEXT,
                   lead_agent_id TEXT,
                   enabled INTEGER NOT NULL DEFAULT 1,
                   last_run_at_ms INTEGER,
                   next_run_at_ms INTEGER,
                   created_at_ms INTEGER NOT NULL,
                   deliver TEXT,
                   last_delivery_error TEXT
                 );",
            )
            .unwrap();
        }

        let _store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        let version: i32 = conn
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, 28);
        let has_kind: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('cron_jobs') WHERE name = 'schedule_kind'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let has_raw: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('cron_jobs') WHERE name = 'schedule_raw'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_kind, 1);
        assert_eq!(has_raw, 1);
    }

    #[test]
    fn anchor_probe_filters_system_generated_and_scoped_rows_end_to_end() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("page-anchor", "Anchor", "real one");
        // sample_conv has: u1 (real user), a1 (assistant). Append a synthetic
        // user row, a second real user turn, and a scoped sub-message.
        let mut synthetic = msg("u-syn", Role::User, "[CUR_SCREEN] shot", 2);
        synthetic.id = "u-syn".into();
        let u2 = msg("u2", Role::User, "real two", 3);
        let a2 = msg("a2", Role::Assistant, "ok", 4);
        let mut scoped = msg("u-scoped", Role::User, "sub", 5);
        scoped.anchor_message_id = Some("u2".into());
        conv.messages.push(synthetic);
        conv.messages.push(u2);
        conv.messages.push(a2);
        conv.messages.push(scoped);
        store.sync_conversations(&[conv]).unwrap();

        // Tail of 1 turn: only real user rows are anchors, so the window starts
        // at u2 (u-syn / u-scoped must NOT count as separate turns).
        let page = store
            .load_messages_page(
                "page-anchor",
                &LoadMessagesPageOpts {
                    limit_turns: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        let ids: Vec<&str> = page.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["u2", "a2"],
            "tail window omits scoped rows unless include_scoped_sub_messages"
        );
        assert_eq!(page.oldest_position, Some(3), "oldest = u2 position");
        assert_eq!(
            page.newest_position,
            Some(4),
            "newest = last lead row position"
        );
        assert!(page.has_more_older);
        assert!(!page.has_more_newer);
        // message_count counts ALL rows (frontend hydration uses it), not just anchors.
        assert_eq!(page.message_count, 6);

        let with_scoped = store
            .load_messages_page(
                "page-anchor",
                &LoadMessagesPageOpts {
                    limit_turns: Some(1),
                    include_scoped_sub_messages: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let with_ids: Vec<&str> = with_scoped.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            with_ids,
            vec!["u2", "a2"],
            "include_scoped splits scoped rows out of messages"
        );
        let scoped_flat: Vec<&str> = with_scoped
            .scoped
            .values()
            .flatten()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(scoped_flat, vec!["u-scoped"]);

        // Before u2: end bound = first row at/after u2's position, window = [0, 3).
        let before = store
            .load_messages_page(
                "page-anchor",
                &LoadMessagesPageOpts {
                    limit_turns: Some(1),
                    before_position: Some(3),
                    ..Default::default()
                },
            )
            .unwrap();
        let before_ids: Vec<&str> = before.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            before_ids,
            vec!["msg_u1", "msg_a1", "u-syn"],
            "before window ends before u2"
        );
        assert_eq!(before.oldest_position, Some(0));
        assert_eq!(before.newest_position, Some(2));
        assert!(!before.has_more_older);
        assert!(before.has_more_newer);
        assert_eq!(before.message_count, 6);
    }

    #[test]
    fn default_page_keeps_soft_excluded_lead_rows() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("page-excluded", "Excluded", "before compression");
        mark_excluded(&mut conv.messages[0], ExcludedReason::ContextCompression);
        let u2 = msg("u2", Role::User, "after summary", 3);
        let a2 = msg("a2", Role::Assistant, "ok", 4);
        let mut scoped = msg("u-scoped", Role::User, "sub", 5);
        scoped.anchor_message_id = Some("u2".into());
        conv.messages.push(u2);
        conv.messages.push(a2);
        conv.messages.push(scoped);
        store.sync_conversations(&[conv]).unwrap();

        let conn = Connection::open(dir.path().join("conversations.db")).unwrap();
        let scoped_flag: i64 = conn
            .query_row(
                "SELECT is_scoped FROM messages WHERE conversation_id = ?1 AND message_id = ?2",
                params!["page-excluded", "u-scoped"],
                |r| r.get(0),
            )
            .unwrap();
        let lead_flag: i64 = conn
            .query_row(
                "SELECT is_scoped FROM messages WHERE conversation_id = ?1 AND message_id = ?2",
                params!["page-excluded", "msg_u1"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(scoped_flag, 1);
        assert_eq!(lead_flag, 0);

        let page = store
            .load_messages_page(
                "page-excluded",
                &LoadMessagesPageOpts {
                    limit_turns: Some(8),
                    ..Default::default()
                },
            )
            .unwrap();
        let ids: Vec<&str> = page.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["msg_u1", "msg_a1", "u2", "a2"],
            "compressed lead rows stay on the UI page; scoped rows stay out"
        );

        let around = store
            .load_messages_page(
                "page-excluded",
                &LoadMessagesPageOpts {
                    limit_turns: Some(8),
                    around_message_id: Some("msg_u1".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            around.messages.iter().any(|m| m.id == "msg_u1"),
            "nav jump to a compressed user turn must still hydrate it"
        );
    }

    #[test]
    fn load_scoped_prefers_agent_instance_id() {
        let _data = crate::test_support::isolate_app_data_dir();
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("scoped-inst", "Scoped", "hi");
        let mut a = msg("sc-a", Role::Assistant, "one", 2);
        a.anchor_message_id = Some("msg_a1".into());
        a.trace_id = Some("task:coder".into());
        a.agent_instance_id = Some("inst-a".into());
        let mut b = msg("sc-b", Role::Assistant, "two", 3);
        b.anchor_message_id = Some("msg_a1".into());
        b.trace_id = Some("task:coder".into());
        b.agent_instance_id = Some("inst-b".into());
        conv.messages.push(a);
        conv.messages.push(b);
        store.sync_conversations(&[conv]).unwrap();

        let by_instance = store
            .load_scoped_sub_messages_for_trace("scoped-inst", "", "", Some("inst-b"))
            .unwrap();
        assert_eq!(
            by_instance
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["sc-b"]
        );

        let by_instance_and_anchor = store
            .load_scoped_sub_messages_for_trace("scoped-inst", "msg_a1", "", Some("inst-a"))
            .unwrap();
        assert_eq!(
            by_instance_and_anchor
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            vec!["sc-a"]
        );

        let by_legacy = store
            .load_scoped_sub_messages_for_trace("scoped-inst", "msg_a1", "task:coder", None)
            .unwrap();
        assert_eq!(
            by_legacy.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["sc-a", "sc-b"]
        );

        let empty = store
            .load_scoped_sub_messages_for_trace("scoped-inst", "", "", None)
            .unwrap();
        assert!(empty.is_empty());
    }

    /// Ops helper: `POINTER_MIGRATE_OPEN=1 POINTER_APP_DATA_DIR=… cargo test -p pointer-core open_app_data_dir_once -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn open_app_data_dir_once() {
        if std::env::var_os("POINTER_MIGRATE_OPEN").as_deref() != Some(std::ffi::OsStr::new("1")) {
            eprintln!("skip: set POINTER_MIGRATE_OPEN=1 to open POINTER_APP_DATA_DIR");
            return;
        }
        let store = ConversationStore::open_default().expect("open_default");
        let n = store
            .load_metas(&ListScope::All, None, 1)
            .expect("load_metas")
            .len();
        eprintln!("open_app_data_dir_once: ok metas_sample={n}");
    }

    #[test]
    fn backfill_system_generated_only_flags_synthetic_users() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .sync_conversations(&[sample_conv("bf-legacy", "BF", "real one")])
            .unwrap();
        let mut conv = sample_conv("bf-legacy", "BF", "real one");
        let mut synthetic = msg("u-syn", Role::User, "[CUR_SCREEN] shot", 2);
        synthetic.id = "u-syn".into();
        conv.messages.push(synthetic);
        conv.messages.push(msg(
            "u-env",
            Role::User,
            "【环境反馈】本回合模型输出异常（error）。",
            3,
        ));
        store.replace_messages("bf-legacy", &conv.messages).unwrap();

        let db_path = dir.path().join("conversations.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            // Simulate a pre-backfill DB: clear flags and meta so open re-runs it.
            conn.execute_batch(
                "UPDATE messages SET is_system_generated = 0;
                 DELETE FROM store_meta WHERE key = 'is_system_generated_backfilled';
                 DELETE FROM store_meta WHERE key = 'is_system_generated_backfilled_v2';
                 UPDATE schema_version SET version = 20;",
            )
            .unwrap();
        }

        // Re-open triggers v21 migrate + optimized backfill.
        let _store2 = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        let flags: Vec<(String, i64)> = conn
            .prepare(
                "SELECT message_id, is_system_generated FROM messages WHERE conversation_id = ?1 ORDER BY position ASC",
            )
            .unwrap()
            .query_map(params!["bf-legacy"], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            flags,
            vec![
                ("msg_u1".to_string(), 0),
                ("msg_a1".to_string(), 0),
                ("u-syn".to_string(), 1),
                ("u-env".to_string(), 1)
            ]
        );
        let meta: String = conn
            .query_row(
                "SELECT value FROM store_meta WHERE key = 'is_system_generated_backfilled_v2'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(meta, "1");
        let version: i32 = conn
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(version >= 21);
    }

    #[test]
    fn backfill_context_included_flags_soft_excluded_and_scoped() {
        use crate::models::{ExcludedReason, MessageContextState};

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("bf-ctx", "BF", "real one");
        conv.messages[0].context_state = Some(MessageContextState {
            included: false,
            excluded_reason: Some(ExcludedReason::ContextCompression),
        });
        let mut scoped = msg("u-scoped", Role::User, "child", 3);
        scoped.anchor_message_id = Some("msg_a1".into());
        conv.messages.push(scoped);
        store.save_all(&[conv]).unwrap();

        let db_path = dir.path().join("conversations.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "UPDATE messages SET context_included = 1;
                 DELETE FROM store_meta WHERE key = 'context_included_backfilled';
                 UPDATE schema_version SET version = 21;",
            )
            .unwrap();
        }

        let _store2 = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        let flags: Vec<(String, i64)> = conn
            .prepare(
                "SELECT message_id, context_included FROM messages
                 WHERE conversation_id = ?1 ORDER BY position ASC",
            )
            .unwrap()
            .query_map(params!["bf-ctx"], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            flags,
            vec![
                ("msg_u1".to_string(), 0),
                ("msg_a1".to_string(), 1),
                ("u-scoped".to_string(), 0),
            ]
        );
        let meta: String = conn
            .query_row(
                "SELECT value FROM store_meta WHERE key = 'context_included_backfilled'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(meta, "1");
        let version: i32 = conn
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(version >= 22);
    }

    #[test]
    fn backfill_context_included_skips_malformed_payload_rows() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("bf-corrupt", "BF", "real one");
        store.save_all(&[conv]).unwrap();

        let db_path = dir.path().join("conversations.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "INSERT INTO messages(conversation_id, message_id, role, content, payload, created_at_ms, position, is_system_generated, context_included)
                 VALUES ('bf-corrupt', 'corrupt-1', 'assistant', 'x', '{\"not valid json', 1782538761000, 100, 0, 1);
                 UPDATE messages SET context_included = 1;
                 DELETE FROM store_meta WHERE key = 'context_included_backfilled';
                 UPDATE schema_version SET version = 21;",
            )
            .unwrap();
        }

        // Reopen must succeed even though one row's payload is malformed JSON.
        let _store2 = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        // Malformed rows are skipped by the backfill (stay at the default 1).
        let corrupt_flag: i64 = conn
            .query_row(
                "SELECT context_included FROM messages WHERE message_id = 'corrupt-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(corrupt_flag, 1);
        let meta: String = conn
            .query_row(
                "SELECT value FROM store_meta WHERE key = 'context_included_backfilled'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(meta, "1");
        let version: i32 = conn
            .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(version >= 22);
    }

    #[test]
    fn replace_messages_writes_system_generated_flag() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        // replace_messages does not create the conversation row (FK); seed it first.
        store
            .sync_conversations(&[sample_conv("flag-write", "Flag", "real one")])
            .unwrap();
        let mut conv = sample_conv("flag-write", "Flag", "real one");
        let mut synthetic = msg("u-syn", Role::User, "[CUR_SCREEN] shot", 2);
        synthetic.id = "u-syn".into();
        conv.messages.push(synthetic);
        store
            .replace_messages("flag-write", &conv.messages)
            .unwrap();

        let conn = Connection::open(dir.path().join("conversations.db")).unwrap();
        let flags: Vec<(String, i64)> = conn
            .prepare(
                "SELECT message_id, is_system_generated FROM messages WHERE conversation_id = ?1 ORDER BY position ASC",
            )
            .unwrap()
            .query_map(params!["flag-write"], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            flags,
            vec![
                ("msg_u1".to_string(), 0),
                ("msg_a1".to_string(), 0),
                ("u-syn".to_string(), 1)
            ]
        );
    }

    #[test]
    fn conversation_outline_lists_real_user_turns() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("nav-1", "Nav", "first turn");
        conv.messages.push(msg(
            "msg_u2",
            Role::User,
            "second\n\nline with extra words for truncation padding 一二三四五六七八九十",
            1_700_000_002_000,
        ));
        conv.messages
            .push(msg("msg_a2", Role::Assistant, "ok", 1_700_000_003_000));
        conv.messages.push(msg(
            "u-syn",
            Role::User,
            "[CUR_SCREEN] shot",
            1_700_000_004_000,
        ));
        conv.messages.push(msg(
            "u-env",
            Role::User,
            "【环境反馈】本回合模型输出异常（error）。",
            1_700_000_004_500,
        ));
        let mut scoped = msg("u-scoped", Role::User, "subagent prompt", 1_700_000_005_000);
        scoped.anchor_message_id = Some("msg_u1".into());
        conv.messages.push(scoped);
        conv.messages
            .push(msg("msg_u3", Role::User, "   ", 1_700_000_006_000));
        store.sync_conversations(&[conv]).unwrap();

        let items = store
            .list_conversation_outline(&ListScope::All, "nav-1")
            .unwrap();
        assert_eq!(
            items
                .iter()
                .map(|i| i.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["msg_u1", "msg_u2", "msg_u3"]
        );
        assert_eq!(items[0].preview, "first turn");
        assert!(items[1].preview.starts_with("second line"));
        assert!(items[1].preview.chars().count() <= 36);
        assert!(items[1].preview.ends_with('…'));
        assert_eq!(items[2].preview, "（无文字）");

        let err = store
            .list_conversation_outline(&ListScope::User("other".into()), "nav-1")
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
        assert!(store
            .list_conversation_outline(&ListScope::All, "")
            .unwrap()
            .is_empty());
        assert!(!items.iter().any(|item| item.milestone));
    }

    #[test]
    fn idle_push_row_leaves_the_nav_but_keeps_its_bubble_text() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("nav-bubble", "Nav", "real user");
        let mut pushed = msg(
            "u-push",
            Role::User,
            "后台任务已完成。\n\nThese finished background results are in this turn.\n",
            1_700_000_002_000,
        );
        pushed.ui_bindings = Some(crate::models::MessageUiBindings::idle_job_push_bubble(
            "后台任务已完成：逐项详细解读B组漏报",
        ));
        conv.messages.push(pushed);
        store.sync_conversations(&[conv]).unwrap();

        // v27: an idle background-job push is host-generated, so it is not a
        // user turn anchor and no longer shows up in the nav fish-eye.
        let items = store
            .list_conversation_outline(&ListScope::All, "nav-bubble")
            .unwrap();
        assert!(
            items.iter().all(|item| item.message_id != "u-push"),
            "idle push must not be a nav entry: {items:?}"
        );
        assert!(items.iter().any(|item| item.message_id == "msg_u1"));

        // The short bubble text is still stored, so the chat bubble keeps
        // showing「后台任务已完成：…」instead of the full body.
        let db = dir.path().join("conversations.db");
        let conn = Connection::open(&db).unwrap();
        let payload: String = conn
            .query_row(
                "SELECT payload FROM messages
                 WHERE conversation_id = 'nav-bubble' AND message_id = 'u-push'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let value: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            value["uiBindings"]["bubbleText"].as_str(),
            Some("后台任务已完成：逐项详细解读B组漏报")
        );
        assert_eq!(
            value["uiBindings"]["hostKind"].as_str(),
            Some("idle_job_push")
        );
    }

    #[test]
    fn messages_origin_records_provenance_without_touching_anchor_flag() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("origin-1", "Origin", "real user");

        // Human input stamped by the dispatcher.
        let mut human = msg("u-human", Role::User, "帮我报销", 1_700_000_002_000);
        human.ui_bindings = Some(MessageUiBindings {
            host_kind: Some("user_input".into()),
            ..Default::default()
        });
        conv.messages.push(human);

        // Idle background-job push: host-generated AND a turn anchor.
        let mut push = msg(
            "u-push",
            Role::User,
            "后台任务已完成：搜索登录\n\nThese finished background results are in this turn.\n",
            1_700_000_003_000,
        );
        push.ui_bindings = Some(MessageUiBindings::idle_job_push_bubble(
            "后台任务已完成：搜索登录",
        ));
        conv.messages.push(push);

        // Synthetic screen inject.
        conv.messages.push(msg(
            "u-syn",
            Role::User,
            "[CUR_SCREEN] shot",
            1_700_000_004_000,
        ));
        // Legacy / unstamped row: unknown provenance stays NULL.
        conv.messages.push(msg(
            "u-legacy",
            Role::User,
            "没有标记的老消息",
            1_700_000_005_000,
        ));

        store.sync_conversations(&[conv]).unwrap();

        let db = dir.path().join("conversations.db");
        let conn = Connection::open(&db).unwrap();
        let row = |id: &str| -> (Option<String>, i64) {
            conn.query_row(
                "SELECT origin, is_system_generated FROM messages
                 WHERE conversation_id = 'origin-1' AND message_id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };

        assert_eq!(row("u-human").0.as_deref(), Some("human"));
        // The whole point of v27: a background-job push is no longer a user
        // turn — same row, now flagged 1 and recorded as host-generated.
        assert_eq!(row("u-push"), (Some("host_job_push".to_string()), 1));
        assert_eq!(row("u-syn"), (Some("synthetic".to_string()), 1));
        // Unclassified legacy row keeps the old behaviour: anchor (flag 0).
        assert_eq!(row("u-legacy"), (None, 0));
        assert_eq!(row("msg_u1").0, None);
        assert_eq!(row("msg_u1").1, 0);

        // Nav / paging no longer treat the push row as a turn anchor.
        let mut stmt = conn
            .prepare(
                "SELECT message_id FROM messages
                 WHERE conversation_id = 'origin-1' AND role = 'user' AND is_system_generated = 0
                 ORDER BY position ASC",
            )
            .unwrap();
        let anchors: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(!anchors.iter().any(|id| id == "u-push"));
        assert!(anchors.iter().any(|id| id == "u-human"));
    }

    #[test]
    fn message_milestone_survives_transcript_replace() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("nav-ms", "Nav", "first turn");
        conv.messages.push(msg(
            "u-syn",
            Role::User,
            "[CUR_SCREEN] shot",
            1_700_000_004_000,
        ));
        store.sync_conversations(&[conv.clone()]).unwrap();

        store
            .set_message_milestone(&ListScope::All, "nav-ms", "msg_u1", true)
            .unwrap();
        let marked = store
            .list_conversation_outline(&ListScope::All, "nav-ms")
            .unwrap();
        assert!(marked
            .iter()
            .any(|item| item.message_id == "msg_u1" && item.milestone));
        assert!(marked
            .iter()
            .all(|item| item.message_id == "msg_u1" || !item.milestone));

        let err = store
            .set_message_milestone(&ListScope::All, "nav-ms", "u-syn", true)
            .unwrap_err();
        assert!(err.to_string().contains("not a user turn"));

        conv.updated_at += 1;
        store.sync_conversations(&[conv]).unwrap();
        let kept = store
            .list_conversation_outline(&ListScope::All, "nav-ms")
            .unwrap();
        assert!(kept
            .iter()
            .any(|item| item.message_id == "msg_u1" && item.milestone));

        store
            .set_message_milestone(&ListScope::All, "nav-ms", "msg_u1", false)
            .unwrap();
        let cleared = store
            .list_conversation_outline(&ListScope::All, "nav-ms")
            .unwrap();
        assert!(cleared.iter().all(|item| !item.milestone));
    }

    #[test]
    fn subsequent_lead_turn_ids_skip_scoped_and_synthetic() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("sub-lead", "Sub lead", "first");
        // sample_conv already has msg_u1 / msg_a1; append more turns.
        let u2 = msg("u2", Role::User, "second", 2);
        let a2 = msg("a2", Role::Assistant, "ok", 3);
        let mut scoped = msg("u-scoped", Role::User, "sub task", 4);
        scoped.anchor_message_id = Some("u2".into());
        let synthetic = msg(
            "u-syn",
            Role::User,
            "[Conversation summary (auto-compression)]\nkeep going",
            5,
        );
        let u3 = msg("u3", Role::User, "third", 6);
        conv.messages.push(u2);
        conv.messages.push(a2);
        conv.messages.push(scoped);
        conv.messages.push(synthetic);
        conv.messages.push(u3);
        store.sync_conversations(&[conv]).unwrap();

        let after_u1 = store
            .load_subsequent_lead_turn_ids("sub-lead", "msg_u1")
            .unwrap();
        assert_eq!(after_u1, vec!["u2".to_string(), "u3".to_string()]);
        let after_u2 = store
            .load_subsequent_lead_turn_ids("sub-lead", "u2")
            .unwrap();
        assert_eq!(after_u2, vec!["u3".to_string()]);
        let after_u3 = store
            .load_subsequent_lead_turn_ids("sub-lead", "u3")
            .unwrap();
        assert!(after_u3.is_empty());
        let missing = store
            .load_subsequent_lead_turn_ids("sub-lead", "missing")
            .unwrap();
        assert!(missing.is_empty());
    }

    #[test]
    fn point_lookups_do_not_need_the_full_transcript() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("c-point", "T", "hello");
        let mut host = msg("host1", Role::Assistant, "", 4);
        host.tool_calls = Some(vec![ToolCall {
            id: "call_1".into(),
            name: "run_subagent".into(),
            arguments: r#"{"goal":"find login"}"#.into(),
            status: "running".into(),
            result: None,
            error: None,
            duration_ms: None,
            risk_level: None,
            display_label: None,
            resolved_arguments: None,
            display_summary: None,
        }]);
        let mut tool = msg("tool1", Role::Tool, "agentInstanceId: inst-9", 5);
        tool.tool_call_id = Some("call_1".into());
        tool.tool_name = Some("run_subagent".into());
        conv.messages.push(host);
        conv.messages.push(tool);
        store.save_all(&[conv]).unwrap();

        let loaded = store.load_message("c-point", "host1").unwrap().unwrap();
        assert_eq!(loaded.tool_calls.as_ref().unwrap()[0].id, "call_1");
        assert!(store.load_message("c-point", "missing").unwrap().is_none());
        assert!(store.load_message("c-point", "  ").unwrap().is_none());

        let tool_row = store
            .load_tool_message_by_call_id("c-point", "call_1")
            .unwrap()
            .unwrap();
        assert_eq!(tool_row.id, "tool1");
        assert!(store
            .load_tool_message_by_call_id("c-point", "missing")
            .unwrap()
            .is_none());

        let by_content = store
            .load_first_tool_message_containing("c-point", "inst-9")
            .unwrap()
            .unwrap();
        assert_eq!(by_content.tool_call_id.as_deref(), Some("call_1"));

        let with_call = store
            .load_assistant_message_with_tool_call("c-point", "call_1", "run_subagent")
            .unwrap()
            .unwrap();
        assert_eq!(with_call.id, "host1");
        assert!(store
            .load_assistant_message_with_tool_call("c-point", "call_1", "other_tool")
            .unwrap()
            .is_none());
    }

    #[test]
    fn tail_lookups_do_not_need_the_full_transcript() {
        use crate::models::MediaAttachment;

        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("c-tail", "T", "older");
        let mut old_att = msg("u-old", Role::User, "old file", 2);
        old_att.attachments = Some(vec![MediaAttachment {
            id: "att-old".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: "old.txt".into(),
            size_bytes: 4,
            storage_rel_path: Some("c-tail/att-old_old.txt".into()),
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        }]);
        let mut new_att = msg("u-new", Role::User, "new file", 3);
        new_att.attachments = Some(vec![MediaAttachment {
            id: "att-new".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: "new.txt".into(),
            size_bytes: 4,
            storage_rel_path: Some("c-tail/att-new_new.txt".into()),
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        }]);
        let mention = msg("u-mention", Role::User, "see att-old please", 4);
        let mut raw = msg("a-raw", Role::Assistant, "", 5);
        raw.raw_content = Some("raw reply".into());
        conv.messages.push(old_att);
        conv.messages.push(new_att);
        conv.messages.push(mention);
        conv.messages.push(raw);
        for i in 0..33 {
            conv.messages.push(msg(
                &format!("a-empty-{i}"),
                Role::Assistant,
                "   ",
                100 + i,
            ));
            conv.messages.push(msg(
                &format!("syn-{i}"),
                Role::User,
                "[Conversation summary (auto-compression)]\nkeep",
                200 + i,
            ));
        }
        let mut scoped = msg("u-scoped", Role::User, "sub task", 300);
        scoped.anchor_message_id = Some("u-mention".into());
        conv.messages.push(scoped);
        store.sync_conversations(&[conv]).unwrap();

        assert_eq!(
            store
                .load_latest_real_lead_user_message_id("c-tail")
                .unwrap()
                .as_deref(),
            Some("u-mention")
        );
        assert_eq!(
            store
                .load_last_assistant_content("c-tail")
                .unwrap()
                .as_deref(),
            Some("Acknowledged.")
        );
        assert_eq!(
            store
                .load_last_assistant_outbound_text("c-tail")
                .unwrap()
                .as_deref(),
            Some("raw reply")
        );
        let found = store
            .find_user_attachment("c-tail", "att-old", "", |att| att.id == "att-old")
            .unwrap()
            .unwrap();
        assert_eq!(found.file_name, "old.txt");
        assert!(store
            .find_user_attachment("c-tail", "missing-att", "", |att| att.id == "missing-att")
            .unwrap()
            .is_none());
        let recent = store.load_recent_user_attachments("c-tail", 3).unwrap();
        assert_eq!(
            recent.iter().map(|att| att.id.as_str()).collect::<Vec<_>>(),
            vec!["att-new", "att-old"]
        );
    }

    #[test]
    #[ignore]
    fn profile_ui_search_real_db() {
        let _ = env_logger::builder()
            .is_test(false)
            .filter_level(log::LevelFilter::Info)
            .try_init();
        crate::conversation_store::cjk_fts::ensure_registered().unwrap();
        let path = std::env::var("POINTER_PROFILE_DB").expect("set POINTER_PROFILE_DB");
        let conn = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap_or_else(|err| panic!("open {path}: {err}"));
        let db = crate::conversation_store::db::DbHandle::wrap_connection(conn);
        for q in ["搜索", "hello", "北京", "agent", "文件", "DEMO", "demo"] {
            let started = std::time::Instant::now();
            let hits = crate::conversation_store::search::search_conversations_for_ui(
                &db,
                &ListScope::All,
                q,
                50,
            )
            .unwrap();
            let match_rows: usize = hits.iter().map(|h| h.matches.len()).sum();
            eprintln!(
                "profile ui search q={q:?} hits={} match_rows={} elapsed_ms={}",
                hits.len(),
                match_rows,
                started.elapsed().as_millis()
            );
        }
    }

    // ---- `conversations.message_count`: trigger-maintained column ----------

    fn stored_count(store: &ConversationStore, conversation_id: &str) -> i64 {
        store
            .db
            .with_conn(|conn| {
                Ok({
                    conn.query_row(
                        "SELECT message_count FROM conversations WHERE id = ?1",
                        params![conversation_id],
                        |row| row.get(0),
                    )
                    .unwrap()
                })
            })
            .unwrap()
    }

    fn real_count(store: &ConversationStore, conversation_id: &str) -> i64 {
        store
            .db
            .with_conn(|conn| {
                Ok({
                    conn.query_row(
                        "SELECT COUNT(*) FROM messages WHERE conversation_id = ?1",
                        params![conversation_id],
                        |row| row.get(0),
                    )
                    .unwrap()
                })
            })
            .unwrap()
    }

    /// The whole point of the change: the column and `COUNT(*)` never disagree.
    fn assert_count_invariant(store: &ConversationStore, conversation_id: &str, expected: i64) {
        assert_eq!(
            real_count(store, conversation_id),
            expected,
            "COUNT(*) for {conversation_id}"
        );
        assert_eq!(
            stored_count(store, conversation_id),
            expected,
            "message_count column for {conversation_id}"
        );
    }

    fn delete_message(store: &ConversationStore, conversation_id: &str, message_id: &str) {
        store
            .db
            .with_conn(|conn| {
                conn.execute(
                    "DELETE FROM messages WHERE conversation_id = ?1 AND message_id = ?2",
                    params![conversation_id, message_id],
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn message_count_column_tracks_insert_upsert_and_delete() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("c-count", "T", "hello");
        store.save_all(&[conv]).unwrap();
        assert_count_invariant(&store, "c-count", 2);

        // ① a genuinely new row counts once.
        let extra = msg("m3", Role::User, "third", 4);
        store
            .append_missing_messages("c-count", std::slice::from_ref(&extra))
            .unwrap();
        assert_count_invariant(&store, "c-count", 3);

        // ② upserting an existing id (ON CONFLICT DO UPDATE) must not count again.
        let mut edited = extra.clone();
        edited.content = "third (edited)".into();
        store.upsert_message_no_refresh("c-count", &edited).unwrap();
        assert_count_invariant(&store, "c-count", 3);
        store.append_missing_messages("c-count", &[edited]).unwrap();
        assert_count_invariant(&store, "c-count", 3);

        // In-place updates (position / flags) never move the row count.
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute(
                        "UPDATE messages SET position = position + 10, context_included = 0
                  WHERE conversation_id = ?1",
                        params!["c-count"],
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        assert_count_invariant(&store, "c-count", 3);

        // ③ deleting one row decrements exactly once.
        delete_message(&store, "c-count", "m3");
        assert_count_invariant(&store, "c-count", 2);

        // ④ deleting the whole transcript lands back on zero, never negative.
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute(
                        "DELETE FROM messages WHERE conversation_id = ?1",
                        params!["c-count"],
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        assert_count_invariant(&store, "c-count", 0);
    }

    /// A failed turn's error card is transient: once a later run succeeds the
    /// row must leave disk so it cannot reappear on reload.
    #[test]
    fn delete_messages_drops_error_rows_and_keeps_count_in_sync() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("c-del", "T", "hello");
        store.save_all(&[conv]).unwrap();
        let extra = msg("e1", Role::Assistant, "", 5);
        store.append_missing_messages("c-del", &[extra]).unwrap();
        assert_count_invariant(&store, "c-del", 3);

        let deleted = store.delete_messages("c-del", &["e1".to_string()]).unwrap();
        assert_eq!(deleted, 1);
        assert_count_invariant(&store, "c-del", 2);

        // Idempotent: deleting a row that is already gone reports zero.
        assert_eq!(
            store.delete_messages("c-del", &["e1".to_string()]).unwrap(),
            0
        );
        assert_count_invariant(&store, "c-del", 2);
    }

    /// Empty id list must not touch the transcript (no write, no meta flush).
    #[test]
    fn delete_messages_with_no_ids_is_a_noop() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("c-del-empty", "T", "hello");
        store.save_all(&[conv]).unwrap();
        assert_eq!(store.delete_messages("c-del-empty", &[]).unwrap(), 0);
        assert_count_invariant(&store, "c-del-empty", 2);
    }

    #[test]
    fn message_count_column_counts_scoped_sub_agent_rows() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("c-scope", "T", "hello");
        store.save_all(&[conv]).unwrap();
        assert_count_invariant(&store, "c-scope", 2);

        // Scoped sub-agent rows are part of the transcript, so they must be in
        // the count (the old COUNT(*) counted them too).
        let scoped = msg("scoped-1", Role::Assistant, "sub agent work", 5);
        let payload = scoped.to_store_payload_json().unwrap();
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute(
                        "INSERT INTO messages (
                   conversation_id, message_id, role, content, payload, created_at_ms, position,
                   is_system_generated, context_included, is_scoped
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, 1)",
                        params![
                            "c-scope",
                            "scoped-1",
                            "assistant",
                            "sub agent work",
                            payload,
                            5i64,
                            99i64
                        ],
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        assert_count_invariant(&store, "c-scope", 3);
        assert_eq!(store.verify_message_count("c-scope").unwrap(), 3);
    }

    #[test]
    fn message_count_column_survives_full_replace() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("c-repl", "T", "hello");
        store.save_all(std::slice::from_ref(&conv)).unwrap();
        assert_count_invariant(&store, "c-repl", 2);

        // P2 full replace: DELETE all rows + INSERT the shorter list. The manual
        // `message_count` write that used to sit in `upsert_conversation` is gone,
        // so the triggers have to land on the new length.
        let mut shrunk = conv.clone();
        shrunk.messages.truncate(1);
        shrunk.updated_at += 1;
        store.save_all(&[shrunk]).unwrap();
        assert_count_invariant(&store, "c-repl", 1);

        // And back up again.
        let mut grown = conv.clone();
        grown.updated_at += 2;
        store.save_all(&[grown]).unwrap();
        assert_count_invariant(&store, "c-repl", 2);
    }

    #[test]
    fn message_count_backfill_repairs_drift_and_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let a = sample_conv("c-bf", "T", "hello");
        let b = sample_conv("c-bf2", "T2", "hi");
        store.save_all(&[a, b]).unwrap();
        assert_count_invariant(&store, "c-bf", 2);

        // Simulate a database upgraded from the old build: column stale.
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute("UPDATE conversations SET message_count = 0", [])
                        .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(stored_count(&store, "c-bf"), 0);
        assert_eq!(real_count(&store, "c-bf"), 2);

        assert_eq!(store.backfill_message_counts_once().unwrap(), 2);
        assert_count_invariant(&store, "c-bf", 2);
        assert_count_invariant(&store, "c-bf2", 2);

        // Idempotent: flagged, so the second run writes nothing.
        assert_eq!(store.backfill_message_counts_once().unwrap(), 0);
        assert_count_invariant(&store, "c-bf", 2);

        // The single-conversation repair channel still works after the flag.
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute(
                        "UPDATE conversations SET message_count = 99 WHERE id = 'c-bf'",
                        [],
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(store.repair_message_count("c-bf").unwrap(), 2);
        assert_count_invariant(&store, "c-bf", 2);
    }

    #[test]
    fn message_count_drift_without_triggers_is_detected_and_recovered() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("conversations.db");
        let store = ConversationStore::open(path.clone()).unwrap();
        let conv = sample_conv("c-noT", "T", "hello");
        store.save_all(&[conv]).unwrap();
        assert_count_invariant(&store, "c-noT", 2);

        // Out-of-band surgery: the triggers disappear, so a new row drifts.
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute_batch(
                        "DROP TRIGGER messages_count_ai; DROP TRIGGER messages_count_ad;",
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        store
            .append_missing_messages("c-noT", &[msg("m3", Role::User, "third", 4)])
            .unwrap();
        assert_eq!(real_count(&store, "c-noT"), 3);
        assert_eq!(stored_count(&store, "c-noT"), 2);

        // Not silently wrong: the COUNT(*) channel still reports the truth, and
        // the repair path converges the column back.
        assert_eq!(store.verify_message_count("c-noT").unwrap(), 3);
        assert_eq!(store.repair_message_count("c-noT").unwrap(), 3);
        assert_count_invariant(&store, "c-noT", 3);

        // Reopening reinstalls the missing triggers, so the drift cannot persist
        // across a restart.
        drop(store);
        let reopened = ConversationStore::open(path).unwrap();
        let triggers: i64 = {
            reopened
                .db
                .with_conn(|conn| {
                    Ok({
                        conn.query_row(
                            "SELECT COUNT(*) FROM sqlite_master
                  WHERE type = 'trigger'
                    AND name IN ('messages_count_ai', 'messages_count_ad')",
                            [],
                            |row| row.get(0),
                        )
                        .unwrap()
                    })
                })
                .unwrap()
        };
        assert_eq!(triggers, 2, "reopen must reinstall the count triggers");
        reopened
            .append_missing_messages("c-noT", &[msg("m4", Role::User, "fourth", 5)])
            .unwrap();
        assert_count_invariant(&reopened, "c-noT", 4);
    }

    // ---- FTS `messages_au`: only FTS columns may retrigger the index ---------

    fn messages_au_sql(conn: &Connection) -> String {
        conn.query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'messages_au'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn squeeze_ws(sql: &str) -> String {
        sql.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Byte-level fingerprint of the FTS5 segment tables, read in a fixed order.
    ///
    /// A `'delete'` + re-insert of identical content still appends a segment, so
    /// "digest unchanged" is a deterministic proof the index was not rewritten —
    /// unlike `messages_fts_docsize`, whose value lands back on the same number.
    fn fts_index_digest(conn: &Connection) -> String {
        let data: String = conn
            .query_row(
                "SELECT COALESCE(group_concat(hex(block), ''), '')
                 FROM (SELECT block FROM messages_fts_data ORDER BY id)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let segments: String = conn
            .query_row(
                "SELECT COALESCE(group_concat(segid || ':' || hex(term) || ':' || pgno, '|'), '')
                 FROM (SELECT segid, term, pgno FROM messages_fts_idx ORDER BY segid, term)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let docsize: String = conn
            .query_row(
                "SELECT COALESCE(group_concat(id || ':' || sz, '|'), '')
                 FROM (SELECT id, sz FROM messages_fts_docsize ORDER BY id)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        format!("{data}|{segments}|{docsize}")
    }

    fn fts_hits(conn: &Connection, term: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
            params![term],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn indexed_rowids(conn: &Connection, message_id: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM messages_fts
              WHERE rowid = (SELECT id FROM messages WHERE message_id = ?1)",
            params![message_id],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// Evidence 1: the installed trigger filters on the FTS-backed columns and
    /// keeps the delete + insert body intact.
    #[test]
    fn messages_au_is_narrowed_to_fts_columns() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .db
            .with_conn(|conn| {
                let sql = squeeze_ws(&messages_au_sql(conn));
                assert!(
                    sql.contains(
                        "AFTER UPDATE OF content, conversation_id, message_id, role ON messages"
                    ),
                    "messages_au must stay narrowed to FTS columns: {sql}"
                );
                assert!(
            sql.contains(
                "'delete', old.id, old.content, old.conversation_id, old.message_id, old.role"
            ),
            "old index row must still be deleted: {sql}"
        );
                assert!(
            sql.contains(
                "VALUES (new.id, new.content, new.conversation_id, new.message_id, new.role)"
            ),
            "new index row must still be inserted: {sql}"
        );

                let rev: String = conn
                    .query_row(
                        "SELECT value FROM store_meta WHERE key = ?1",
                        params![crate::conversation_store::MESSAGES_AU_TRIGGER_META],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(rev, crate::conversation_store::MESSAGES_AU_TRIGGER_REV);
                Ok(())
            })
            .unwrap();
    }

    /// Evidence 2: writes the app performs constantly (`is_milestone`,
    /// `context_included`, `origin`) leave the index bytes untouched.
    #[test]
    fn messages_au_does_not_rewrite_the_index_for_non_fts_columns() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[sample_conv("c-au", "T", "alpha legacygamma")])
            .unwrap();

        store
            .db
            .with_conn(|conn| {
                let digest = fts_index_digest(conn);
                let changes = conn.total_changes();
                conn.execute(
                    "UPDATE messages SET is_milestone = 1 WHERE message_id = 'msg_u1'",
                    [],
                )
                .unwrap();
                conn.execute(
                    "UPDATE messages SET context_included = 0 WHERE message_id = 'msg_a1'",
                    [],
                )
                .unwrap();
                conn.execute(
                    "UPDATE messages SET origin = 'system' WHERE message_id = 'msg_a1'",
                    [],
                )
                .unwrap();

                assert_eq!(
                    fts_index_digest(conn),
                    digest,
                    "non-FTS column writes must not rewrite the FTS index"
                );
                assert_eq!(
                    conn.total_changes() - changes,
                    3,
                    "only the three messages rows may change; the triggers must not fire"
                );
                assert_eq!(fts_hits(conn, "legacygamma"), 1);
                Ok(())
            })
            .unwrap();
    }

    /// Evidence 3: a `content` write still re-indexes — new text found, stale
    /// text gone, other rows untouched.
    #[test]
    fn messages_au_reindexes_when_content_changes() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[sample_conv("c-au2", "T", "alpha legacygamma")])
            .unwrap();

        store
            .db
            .with_conn(|conn| {
                let digest = fts_index_digest(conn);
                conn.execute(
                    "UPDATE messages SET content = 'zebra replacement' WHERE message_id = 'msg_u1'",
                    [],
                )
                .unwrap();

                assert_ne!(
                    fts_index_digest(conn),
                    digest,
                    "a content write must re-index"
                );
                assert_eq!(fts_hits(conn, "zebra"), 1);
                assert_eq!(
                    fts_hits(conn, "legacygamma"),
                    0,
                    "stale content must be gone from the index"
                );
                assert_eq!(indexed_rowids(conn, "msg_a1"), 1);
                Ok(())
            })
            .unwrap();
    }

    /// Locked-in expectation: `UPDATE OF` keys off the `SET` column list, not on
    /// whether the value changed, so rewriting `content` with itself re-indexes.
    /// Nothing here may be "optimized" into skipping that write.
    #[test]
    fn messages_au_still_fires_when_content_is_rewritten_with_the_same_value() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[sample_conv("c-au3", "T", "alpha legacygamma")])
            .unwrap();

        store
            .db
            .with_conn(|conn| {
                let digest = fts_index_digest(conn);
                conn.execute(
                    "UPDATE messages SET content = content WHERE message_id = 'msg_u1'",
                    [],
                )
                .unwrap();

                assert_ne!(
                    fts_index_digest(conn),
                    digest,
                    "same-value content write must still re-index"
                );
                assert_eq!(
                    fts_hits(conn, "legacygamma"),
                    1,
                    "delete + insert must leave exactly one index row"
                );
                Ok(())
            })
            .unwrap();
    }

    /// Evidence 4: a database created before the narrowing — wide trigger, and a
    /// `store_meta` key that already claims the current revision — is upgraded on
    /// the next open, without rebuilding the index.
    #[test]
    fn messages_au_legacy_wide_trigger_is_upgraded_on_open() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("conversations.db");
        let store = ConversationStore::open(path.clone()).unwrap();
        store
            .save_all(&[sample_conv("c-up", "T", "alpha legacygamma")])
            .unwrap();

        let digest_before = store.db.with_conn(|conn| {
            conn.execute_batch(
                "DROP TRIGGER messages_au;
                 CREATE TRIGGER messages_au AFTER UPDATE ON messages BEGIN
                   INSERT INTO messages_fts(messages_fts, rowid, content, conversation_id, message_id, role)
                   VALUES ('delete', old.id, old.content, old.conversation_id, old.message_id, old.role);
                   INSERT INTO messages_fts(rowid, content, conversation_id, message_id, role)
                   VALUES (new.id, new.content, new.conversation_id, new.message_id, new.role);
                 END;",
            )
            .unwrap();
            // Name present, revision key current, body stale: only the stored SQL
            // can tell the difference.
            conn.execute(
                "INSERT INTO store_meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![crate::conversation_store::MESSAGES_AU_TRIGGER_META, crate::conversation_store::MESSAGES_AU_TRIGGER_REV],
            )
            .unwrap();
            Ok(fts_index_digest(conn))
        }).unwrap();
        drop(store);

        let reopened = ConversationStore::open(path).unwrap();
        reopened
            .db
            .with_conn(|conn| {
                let sql = squeeze_ws(&messages_au_sql(conn));
                assert!(
                    sql.contains(
                        "AFTER UPDATE OF content, conversation_id, message_id, role ON messages"
                    ),
                    "reopen must replace the wide trigger: {sql}"
                );
                assert_eq!(
                    fts_index_digest(conn),
                    digest_before,
                    "upgrading the trigger definition must not rebuild the index"
                );

                // The upgraded trigger is live: non-FTS writes skip the index, content
                // writes still re-index.
                let digest = fts_index_digest(conn);
                conn.execute(
                    "UPDATE messages SET is_milestone = 1 WHERE message_id = 'msg_u1'",
                    [],
                )
                .unwrap();
                assert_eq!(fts_index_digest(conn), digest);
                conn.execute(
            "UPDATE messages SET content = 'zebra after upgrade' WHERE message_id = 'msg_u1'",
            [],
        )
        .unwrap();
                assert_eq!(fts_hits(conn, "zebra"), 1);
                assert_eq!(fts_hits(conn, "legacygamma"), 0);
                Ok(())
            })
            .unwrap();
    }

    // ---- hot per-conversation read paths: 导航大纲 / lead working set --------

    /// The preview width the expression was originally written with. Kept as a
    /// literal on purpose: the fixture fails loudly if the shared expression
    /// changes without the covering index being rebuilt to match.
    const LEGACY_OUTLINE_PREFIX_CHARS: usize = 240;

    fn legacy_outline_sql() -> String {
        format!(
            "SELECT message_id,
                    COALESCE(
                      NULLIF(TRIM(json_extract(payload, '$.uiBindings.bubbleText')), ''),
                      substr(content, 1, {LEGACY_OUTLINE_PREFIX_CHARS})
                    ),
                    is_milestone
             FROM messages
             WHERE conversation_id = ?1 AND role = 'user' AND is_system_generated = 0
               AND is_scoped = 0
             ORDER BY position ASC"
        )
    }

    /// Unchanged pre-index SQL of `load_lead_working_messages`.
    fn legacy_working_set_sql() -> &'static str {
        "SELECT message_id, position, payload FROM messages
         WHERE conversation_id = ?1
           AND is_scoped = 0
           AND context_included = 1
           AND (
             agent_instance_id IS NULL
             OR trim(agent_instance_id) = ''
             OR agent_instance_id = (
               SELECT lead_agent_instance_id FROM conversations WHERE id = ?1
             )
           )
         ORDER BY position ASC"
    }

    fn explain(conn: &Connection, sql: &str, conversation_id: &str) -> String {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let rows = stmt
            .query_map(params![conversation_id], |row| row.get::<_, String>(3))
            .unwrap();
        rows.map(|row| row.unwrap()).collect::<Vec<_>>().join(" | ")
    }

    /// Production-shaped fixture: `total` rows in one conversation with the same
    /// role / `is_system_generated` / `is_scoped` mix the real 153k-message
    /// transcript has, plus the preview edge cases (bubble text, blank bubble
    /// text, blank content, content at and past the prefix width).
    fn seed_big_transcript(store: &ConversationStore, conversation_id: &str, total: usize) {
        store
            .db
            .with_conn(|conn| {
                // FTS sync triggers would index every fixture row; not under test.
                conn.execute_batch(
                    "DROP TRIGGER IF EXISTS messages_ai;
             DROP TRIGGER IF EXISTS messages_ad;
             DROP TRIGGER IF EXISTS messages_au;",
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO conversations (id, title, created_at_ms, updated_at_ms)
             VALUES (?1, 'big', 1, 1)",
                    params![conversation_id],
                )
                .unwrap();
                conn.execute_batch("BEGIN IMMEDIATE").unwrap();
                {
                    let mut insert = conn
                        .prepare(
                            "INSERT INTO messages (
                       conversation_id, message_id, role, content, payload, created_at_ms,
                       position, is_system_generated, context_included, agent_instance_id,
                       is_scoped, is_milestone
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                        )
                        .unwrap();
                    for i in 0..total {
                        let slot = i % 50;
                        let (role, role_str, sysgen, scoped, ctx, instance, milestone) = match slot
                        {
                            0 => (Role::User, "user", 0, 0, 1, None, i64::from(i % 7 == 0)),
                            1 => (Role::User, "user", 0, 1, 1, Some("sub"), 0),
                            2 => (Role::User, "user", 1, 0, 1, None, 0),
                            3 => (Role::Assistant, "assistant", 0, 0, 1, None, 0),
                            _ => (Role::Assistant, "assistant", 0, 1, 0, Some("sub"), 0),
                        };
                        let content = if slot == 0 {
                            match i % 5 {
                                0 => format!("第{i}条：正文带空白\n\n第二段 {}", "填充".repeat(80)),
                                1 => "   ".to_string(),
                                2 => "x".repeat(LEGACY_OUTLINE_PREFIX_CHARS),
                                3 => format!("气泡消息 {i}"),
                                _ => format!("普通内容 {i}"),
                            }
                        } else {
                            format!("正文 {i}")
                        };
                        let mut message = msg(&format!("m{i}"), role, &content, i as i64);
                        message.ui_bindings = if slot == 0 {
                            match i % 5 {
                                3 => Some(MessageUiBindings {
                                    bubble_text: Some(format!("气泡 {i}")),
                                    ..Default::default()
                                }),
                                4 => Some(MessageUiBindings {
                                    bubble_text: Some("   ".into()),
                                    ..Default::default()
                                }),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let payload = message.to_store_payload_json().unwrap();
                        insert
                            .execute(params![
                                conversation_id,
                                format!("m{i}"),
                                role_str,
                                content,
                                payload,
                                i as i64,
                                i as i64,
                                sysgen,
                                ctx,
                                instance,
                                scoped,
                                milestone,
                            ])
                            .unwrap();
                    }
                }
                conn.execute_batch("COMMIT").unwrap();
                Ok(())
            })
            .unwrap();
    }

    /// Regression for the conversation-switch freeze: at 150k messages the
    /// outline and the lead working set must be served from their own indexes
    /// instead of walking every row of the conversation, and the outline must
    /// still return exactly what the pre-index SQL returned.
    #[test]
    fn big_transcript_read_paths_are_index_backed_and_unchanged() {
        use crate::conversation_store::persist;

        const TOTAL: usize = 150_000;
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        seed_big_transcript(&store, "big", TOTAL);

        // ---- 导航大纲: byte-identical to the legacy expression -----------------
        let expected: Vec<(String, String, bool)> = {
            store
                .db
                .with_conn(|conn| {
                    Ok({
                        let mut stmt = conn.prepare(&legacy_outline_sql()).unwrap();
                        let rows = stmt
                            .query_map(params!["big"], |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, i64>(2)?,
                                ))
                            })
                            .unwrap();
                        rows.map(|row| {
                            let (message_id, raw, milestone) = row.unwrap();
                            (
                                message_id,
                                persist::conversation_nav_preview(&raw),
                                milestone != 0,
                            )
                        })
                        .collect()
                    })
                })
                .unwrap()
        };
        assert!(
            expected.len() > 2_500,
            "fixture must produce thousands of nav rows, got {}",
            expected.len()
        );

        let actual = store
            .list_conversation_outline(&ListScope::All, "big")
            .unwrap();
        assert_eq!(actual.len(), expected.len());
        for (item, (message_id, preview, milestone)) in actual.iter().zip(expected.iter()) {
            assert_eq!(&item.message_id, message_id);
            assert_eq!(&item.preview, preview);
            assert_eq!(item.milestone, *milestone);
        }

        // ---- lead working set: same rows, same order --------------------------
        let expected_working: Vec<String> = {
            store
                .db
                .with_conn(|conn| {
                    Ok({
                        let mut stmt = conn.prepare(legacy_working_set_sql()).unwrap();
                        let rows = stmt
                            .query_map(params!["big"], |row| row.get::<_, String>(0))
                            .unwrap();
                        rows.map(|row| row.unwrap()).collect()
                    })
                })
                .unwrap()
        };
        let (working, db_count) = store.load_lead_working_messages("big").unwrap();
        assert_eq!(
            working.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
            expected_working
        );
        assert_eq!(db_count as usize, TOTAL, "count comes from the column");

        // ---- plans: bounded index ranges, never a table scan ------------------
        store
            .db
            .with_conn(|conn| {
                let outline_plan = explain(conn, &persist::outline_query_sql(), "big");
                assert!(
                    outline_plan.contains("idx_messages_conv_outline"),
                    "outline must use its covering index: {outline_plan}"
                );
                assert!(
                    !outline_plan.contains("SCAN messages"),
                    "outline must not scan the transcript: {outline_plan}"
                );
                let working_plan = explain(conn, legacy_working_set_sql(), "big");
                assert!(
                    working_plan.contains("idx_messages_conv_working_pos"),
                    "working set must use its index: {working_plan}"
                );
                assert!(
                    !working_plan.contains("SCAN messages"),
                    "working set must not scan the transcript: {working_plan}"
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn read_path_indexes_are_installed_on_open_and_reinstalled() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let index_count = |store: &ConversationStore| -> i64 {
            store
                .db
                .with_conn(|conn| {
                    Ok({
                        conn.query_row(
                            "SELECT COUNT(*) FROM sqlite_master
                  WHERE type = 'index'
                    AND name IN ('idx_messages_conv_outline', 'idx_messages_conv_working_pos')",
                            [],
                            |row| row.get(0),
                        )
                        .unwrap()
                    })
                })
                .unwrap()
        };
        assert_eq!(index_count(&store), 2);

        // A store written by an older build lacks both indexes.
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute_batch(
                        "DROP INDEX idx_messages_conv_outline;
                 DROP INDEX idx_messages_conv_working_pos;",
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(index_count(&store), 0);
        drop(store);

        let reopened = ConversationStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(
            index_count(&reopened),
            2,
            "opening the store must install the read-path indexes"
        );
    }

    // ---- turn_elapsed_ms: DB-backed turn duration -------------------------

    fn turn_elapsed_column_count(store: &ConversationStore) -> i64 {
        store
            .db
            .with_conn(|conn| {
                Ok({
                    conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('messages') WHERE name = 'turn_elapsed_ms'",
            [],
            |row| row.get(0),
        )
        .unwrap()
                })
            })
            .unwrap()
    }

    #[test]
    fn turn_elapsed_column_exists_and_is_not_added_twice() {
        let dir = TempDir::new().unwrap();
        {
            let store = ConversationStore::open_in_dir(dir.path()).unwrap();
            assert_eq!(turn_elapsed_column_count(&store), 1);
        }
        // Re-open: the always-run guard must see the column and skip ALTER.
        let reopened = ConversationStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(turn_elapsed_column_count(&reopened), 1);
        reopened
            .db
            .with_conn(|conn| {
                let version: i64 = conn
                    .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(version, 28, "turn_elapsed_ms ships with schema v28");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn turn_elapsed_column_is_added_to_a_pre_v28_database() {
        let dir = TempDir::new().unwrap();
        {
            let store = ConversationStore::open_in_dir(dir.path()).unwrap();
            store
                .db
                .with_conn(|conn| {
                    // Simulate a database written by the previous build: no column,
                    // schema_version pinned one below. Both migration paths must fix it.
                    conn.execute_batch(
                        "ALTER TABLE messages DROP COLUMN turn_elapsed_ms;
                 UPDATE schema_version SET version = 27;",
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }
        let reopened = ConversationStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(turn_elapsed_column_count(&reopened), 1);
        reopened
            .db
            .with_conn(|conn| {
                let version: i64 = conn
                    .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(version, 28);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn turn_elapsed_lands_on_the_run_start_anchor_only() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let mut conv = sample_conv("conv-elapsed", "Elapsed", "first question");
        store.save_all(&[conv.clone()]).unwrap();

        // Resolved at run start — the last real lead user message of the
        // history the run was handed.
        let anchor = crate::task_board::latest_real_user_message_id(&conv.messages)
            .expect("sample conversation has a real user turn");
        assert_eq!(anchor, "msg_u1");

        // Force-send: the next turn's user message is already in the history
        // by the time this run finishes. The end-of-run write must still use
        // the anchor captured above, never "the last user message now".
        let u2 = msg("msg_u2", Role::User, "second question", 1_700_000_200_000);
        conv.messages.push(u2);
        conv.updated_at += 1_000;
        store.save_all(&[conv.clone()]).unwrap();
        assert_eq!(
            crate::task_board::latest_real_user_message_id(&conv.messages).as_deref(),
            Some("msg_u2"),
            "the live history tail moved on to the next turn"
        );

        assert!(store
            .set_turn_elapsed_ms("conv-elapsed", &anchor, 42_500)
            .unwrap());

        // Idempotent: a second settlement must not replace a measured value.
        assert!(!store
            .set_turn_elapsed_ms("conv-elapsed", &anchor, 1)
            .unwrap());

        let page = store
            .load_messages_page("conv-elapsed", &LoadMessagesPageOpts::default())
            .unwrap();
        let elapsed_for = |id: &str| {
            page.messages
                .iter()
                .find(|m| m.id == id)
                .and_then(|m| m.turn_elapsed_ms)
        };
        assert_eq!(elapsed_for("msg_u1"), Some(42_500));
        assert_eq!(elapsed_for("msg_u2"), None, "next turn must not inherit");
        assert_eq!(elapsed_for("msg_a1"), None, "assistant rows carry none");
    }

    #[test]
    fn turn_elapsed_survives_transcript_sync_and_never_enters_payload() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("conv-payload", "Payload", "question");
        store.save_all(std::slice::from_ref(&conv)).unwrap();
        assert!(store
            .set_turn_elapsed_ms("conv-payload", "msg_u1", 12_345)
            .unwrap());

        // A normal incremental sync re-sends the same rows. It must neither
        // clear the column nor move the value into the payload.
        store
            .append_missing_messages("conv-payload", &conv.messages)
            .unwrap();

        store
            .db
            .with_conn(|conn| {
                let (elapsed, payload): (Option<i64>, String) = conn
                    .query_row(
                        "SELECT turn_elapsed_ms, payload FROM messages
                 WHERE conversation_id = 'conv-payload' AND message_id = 'msg_u1'",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(elapsed, Some(12_345));
                assert!(
                    !payload.contains("turnElapsedMs"),
                    "the span is column-only: {payload}"
                );

                // Even a row that already carries the field must serialize without it.
                let mut carried = crate::conversation_store::persist::msg(
                    "msg-carried",
                    Role::User,
                    "with span",
                    1,
                );
                carried.turn_elapsed_ms = Some(9_000);
                let json = carried.to_store_payload_json().unwrap();
                assert!(!json.contains("turnElapsedMs"), "{json}");
                assert!(json.contains("msg-carried"));
                Ok(())
            })
            .unwrap();
    }

    // ---- turn_elapsed_ms: one-shot legacy blob backfill -------------------

    fn legacy_entry(
        conversation_id: &str,
        message_id: &str,
        elapsed_ms: i64,
    ) -> TurnElapsedBackfillEntry {
        TurnElapsedBackfillEntry {
            conversation_id: conversation_id.to_string(),
            message_id: message_id.to_string(),
            elapsed_ms,
        }
    }

    fn stored_span(
        store: &ConversationStore,
        conversation_id: &str,
        message_id: &str,
    ) -> Option<i64> {
        store
            .load_messages(conversation_id)
            .unwrap()
            .into_iter()
            .find(|message| message.id == message_id)
            .and_then(|message| message.turn_elapsed_ms)
    }

    fn backfill_flag(store: &ConversationStore) -> Option<String> {
        store
            .db
            .with_conn(|conn| {
                Ok({
                    conn.query_row(
                        "SELECT value FROM store_meta WHERE key = 'turn_elapsed_backfill_v1'",
                        [],
                        |row| row.get(0),
                    )
                    .optional()
                    .unwrap()
                })
            })
            .unwrap()
    }

    #[test]
    fn turn_elapsed_backfill_writes_legacy_spans_once() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[
                sample_conv("conv-legacy-a", "A", "first question"),
                sample_conv("conv-legacy-b", "B", "second question"),
                sample_conv("conv-legacy-c", "C", "third question"),
            ])
            .unwrap();

        let report = store
            .backfill_turn_elapsed_ms(vec![
                legacy_entry("conv-legacy-a", "msg_u1", 12_000),
                legacy_entry("conv-legacy-b", "msg_u1", 7_500),
                // Missing row: counted as skipped, never an error.
                legacy_entry("conv-legacy-a", "msg_missing", 1_000),
                // Empty ids are dropped before the batch.
                legacy_entry("   ", "msg_u1", 1_000),
                legacy_entry("conv-legacy-a", "   ", 1_000),
                // Duplicate pair: first occurrence wins.
                legacy_entry("conv-legacy-a", "msg_u1", 99_999),
                // Negative span clamps to 0 instead of failing the batch.
                legacy_entry("conv-legacy-c", "msg_u1", -5),
            ])
            .unwrap();

        assert_eq!(report.received, 4, "duplicates and empty ids are dropped");
        assert_eq!(report.updated, 3);
        assert_eq!(report.skipped, 1, "the missing message id is skipped");
        assert!(!report.already_done);
        assert_eq!(
            backfill_flag(&store).as_deref(),
            Some("1"),
            "a completed batch must leave the one-shot flag behind"
        );

        assert_eq!(stored_span(&store, "conv-legacy-a", "msg_u1"), Some(12_000));
        assert_eq!(stored_span(&store, "conv-legacy-b", "msg_u1"), Some(7_500));
        assert_eq!(stored_span(&store, "conv-legacy-c", "msg_u1"), Some(0));
        assert_eq!(
            stored_span(&store, "conv-legacy-a", "msg_a1"),
            None,
            "rows absent from the blob stay untouched"
        );
    }

    #[test]
    fn turn_elapsed_backfill_replay_never_rewrites() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[sample_conv("conv-replay", "Replay", "question")])
            .unwrap();

        let first = store
            .backfill_turn_elapsed_ms(vec![legacy_entry("conv-replay", "msg_u1", 30_000)])
            .unwrap();
        assert_eq!(first.updated, 1);

        // Same pair, different span, plus a pair the first batch never saw:
        // the flag makes the whole replay a no-op.
        let second = store
            .backfill_turn_elapsed_ms(vec![
                legacy_entry("conv-replay", "msg_u1", 1),
                legacy_entry("conv-replay", "msg_a1", 2),
            ])
            .unwrap();
        assert!(second.already_done);
        assert_eq!(second.updated, 0);
        assert_eq!(second.received, 2);

        assert_eq!(stored_span(&store, "conv-replay", "msg_u1"), Some(30_000));
        assert_eq!(stored_span(&store, "conv-replay", "msg_a1"), None);
    }

    #[test]
    fn turn_elapsed_backfill_never_overwrites_a_measured_span() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[sample_conv("conv-measured", "Measured", "question")])
            .unwrap();
        assert!(store
            .set_turn_elapsed_ms("conv-measured", "msg_u1", 42_500)
            .unwrap());

        let report = store
            .backfill_turn_elapsed_ms(vec![
                legacy_entry("conv-measured", "msg_u1", 1),
                // The same batch still writes rows that have no span yet.
                legacy_entry("conv-measured", "msg_a1", 9_000),
            ])
            .unwrap();

        assert!(!report.already_done, "the batch itself still runs once");
        assert_eq!(report.updated, 1);
        assert_eq!(report.skipped, 1);
        assert_eq!(
            stored_span(&store, "conv-measured", "msg_u1"),
            Some(42_500),
            "a measured span wins over the legacy blob"
        );
        assert_eq!(stored_span(&store, "conv-measured", "msg_a1"), Some(9_000));
    }

    #[test]
    fn turn_elapsed_backfill_skips_when_the_flag_is_already_set() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[sample_conv("conv-flagged", "Flagged", "question")])
            .unwrap();
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute(
                "INSERT INTO store_meta(key, value) VALUES ('turn_elapsed_backfill_v1', '1')",
                [],
            )
            .unwrap();
                    Ok(())
                })
                .unwrap();
        }

        let report = store
            .backfill_turn_elapsed_ms(vec![legacy_entry("conv-flagged", "msg_u1", 5_000)])
            .unwrap();

        assert!(report.already_done);
        assert_eq!(report.updated, 0);
        assert_eq!(report.skipped, 1);
        assert_eq!(
            stored_span(&store, "conv-flagged", "msg_u1"),
            None,
            "a flagged database must not accept a replay"
        );
    }

    fn stale_streaming_conv(id: &str) -> crate::models::Conversation {
        let mut conv = sample_conv(id, "Stale", "hi");
        let mut asst = msg("msg_a1", Role::Assistant, "working", 1_700_000_001_000);
        asst.status = "streaming".into();
        asst.tool_calls = Some(vec![ToolCall {
            id: "tc1".into(),
            name: "ask_user".into(),
            arguments: "{}".into(),
            status: "pending".into(),
            result: None,
            error: None,
            duration_ms: None,
            risk_level: None,
            display_label: None,
            display_summary: None,
            resolved_arguments: None,
        }]);
        conv.messages = vec![msg("msg_u1", Role::User, "hi", 1_700_000_000_000), asst];
        conv
    }

    #[test]
    fn reconcile_interrupted_finalizes_stale_streaming_messages() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store.save_all(&[stale_streaming_conv("c-stale")]).unwrap();
        store
            .runs_insert_queued(
                "run-1",
                "c-stale",
                crate::dispatcher::TriggerSource::Ipc,
                "{}",
                None,
            )
            .unwrap();

        assert_eq!(store.runs_reconcile_interrupted().unwrap(), 1);

        let loaded = store.load_messages("c-stale").unwrap();
        let asst = loaded.iter().find(|m| m.id == "msg_a1").unwrap();
        assert_eq!(asst.status, "done");
        let tc = asst.tool_calls.as_ref().unwrap().first().unwrap();
        assert_eq!(tc.status, "failed");
        assert_eq!(tc.error.as_deref(), Some("interrupted"));
    }

    #[test]
    fn reconcile_interrupted_skips_historically_interrupted_conversations() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[stale_streaming_conv("c-historical")])
            .unwrap();
        store
            .runs_insert_queued(
                "run-old",
                "c-historical",
                crate::dispatcher::TriggerSource::Ipc,
                "{}",
                None,
            )
            .unwrap();
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute(
                        "UPDATE runs
                 SET status = 'cancelled',
                     error = 'interrupted by server restart'
                 WHERE run_id = 'run-old'",
                        [],
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }

        assert_eq!(store.runs_reconcile_interrupted().unwrap(), 0);

        let loaded = store.load_messages("c-historical").unwrap();
        let asst = loaded.iter().find(|m| m.id == "msg_a1").unwrap();
        assert_eq!(
            asst.status, "streaming",
            "startup reconcile must not rescan conversations whose interrupt stamp is only historical"
        );
    }

    #[test]
    fn historical_interrupted_message_repair_finalizes_leftover_streaming_rows() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store
            .save_all(&[stale_streaming_conv("c-leftover")])
            .unwrap();
        store
            .runs_insert_queued(
                "run-leftover",
                "c-leftover",
                crate::dispatcher::TriggerSource::Ipc,
                "{}",
                None,
            )
            .unwrap();
        {
            store
                .db
                .with_conn(|conn| {
                    conn.execute(
                        "UPDATE runs
                 SET status = 'cancelled',
                     error = 'interrupted by server restart'
                 WHERE run_id = 'run-leftover'",
                        [],
                    )
                    .unwrap();
                    Ok(())
                })
                .unwrap();
        }

        assert_eq!(
            store.repair_historical_interrupted_messages_once().unwrap(),
            1
        );
        let loaded = store.load_messages("c-leftover").unwrap();
        let asst = loaded.iter().find(|m| m.id == "msg_a1").unwrap();
        assert_eq!(asst.status, "done");
        assert_eq!(
            store.repair_historical_interrupted_messages_once().unwrap(),
            0,
            "the store_meta flag must short-circuit a replay"
        );
    }

    #[test]
    fn finalize_interrupted_messages_skips_conversation_with_live_run() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store.save_all(&[stale_streaming_conv("c-live")]).unwrap();
        store
            .runs_insert_queued(
                "run-live",
                "c-live",
                crate::dispatcher::TriggerSource::Ipc,
                "{}",
                None,
            )
            .unwrap();

        assert_eq!(
            store
                .finalize_interrupted_messages_for_conversation("c-live")
                .unwrap(),
            0
        );
        let loaded = store.load_messages("c-live").unwrap();
        let asst = loaded.iter().find(|m| m.id == "msg_a1").unwrap();
        assert_eq!(asst.status, "streaming");
        assert_eq!(
            asst.tool_calls.as_ref().unwrap()[0].status,
            "pending",
            "a live run's DB snapshot is legitimately streaming"
        );
    }

    #[test]
    fn finalize_interrupted_messages_for_conversation_repairs_after_cancel() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        store.save_all(&[stale_streaming_conv("c-cancel")]).unwrap();

        assert_eq!(
            store
                .finalize_interrupted_messages_for_conversation("c-cancel")
                .unwrap(),
            1
        );
        let loaded = store.load_messages("c-cancel").unwrap();
        let asst = loaded.iter().find(|m| m.id == "msg_a1").unwrap();
        assert_eq!(asst.status, "done");
        assert_eq!(asst.tool_calls.as_ref().unwrap()[0].status, "failed");
    }

    #[test]
    fn conversation_preview_prefers_bubble_text_and_strips_skill_blocks() {
        let mut with_bubble = msg(
            "u1",
            Role::User,
            "原文\n\n<skill>\n<name>x</name>\n<path>p</path>\nbody\n</skill>",
            1,
        );
        with_bubble.ui_bindings = Some(MessageUiBindings {
            bubble_text: Some("气泡原文".into()),
            ..Default::default()
        });
        assert_eq!(
            crate::conversation_store::conversation_preview(&[with_bubble]),
            "气泡原文"
        );

        let with_block = msg(
            "u2",
            Role::User,
            "只取原文\n\n<skill>\n<name>x</name>\n<path>p</path>\nbody\n</skill>",
            2,
        );
        assert_eq!(
            crate::conversation_store::conversation_preview(&[with_block]),
            "只取原文"
        );
    }

    #[test]
    fn session_summons_expert_id_roundtrips_and_survives_reopen() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let conv = sample_conv("conv-summon", "Summon", "hello");
        store.sync_conversations(&[conv]).unwrap();

        // 默认无专家。
        assert_eq!(
            store.session_summons_expert_id("conv-summon").unwrap(),
            None
        );

        store
            .patch_session_summons_expert_id("conv-summon", Some("com.example.expert"))
            .unwrap();
        assert_eq!(
            store.session_summons_expert_id("conv-summon").unwrap(),
            Some("com.example.expert".to_string())
        );

        // 重开库（模拟重启）后仍能读回。
        let reopened = ConversationStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(
            reopened.session_summons_expert_id("conv-summon").unwrap(),
            Some("com.example.expert".to_string())
        );

        // 空白 / 空串归一为 None。
        reopened
            .patch_session_summons_expert_id("conv-summon", Some("   "))
            .unwrap();
        assert_eq!(
            reopened.session_summons_expert_id("conv-summon").unwrap(),
            None
        );

        // 清除后重开仍为 None。
        reopened
            .patch_session_summons_expert_id("conv-summon", Some("com.example.expert"))
            .unwrap();
        reopened
            .patch_session_summons_expert_id("conv-summon", None)
            .unwrap();
        let reopened_again = ConversationStore::open_in_dir(dir.path()).unwrap();
        assert_eq!(
            reopened_again
                .session_summons_expert_id("conv-summon")
                .unwrap(),
            None
        );
    }

    /// `cronjob-{job_id}` 是定时任务的附件归属会话，必须像 `cron:` 一样从
    /// 会话列表 / 全量加载 / 搜索里隐藏；按 id 仍可直接读回（附件访问需要）。
    #[test]
    fn cronjob_attachment_conversations_are_hidden_from_list_and_search() {
        let dir = TempDir::new().unwrap();
        let store = ConversationStore::open_in_dir(dir.path()).unwrap();
        let convs = vec![
            sample_conv("conv-visible", "Visible chat", "hello"),
            sample_conv("cronjob-job-1", "Cron attachments", "cronjob_token"),
            sample_conv("cron:job-1:20261227", "Cron session", "cronjob_token"),
        ];
        store.sync_conversations(&convs).unwrap();

        let metas = store.load_metas(&ListScope::All, None, 50).unwrap();
        let ids: Vec<_> = metas.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["conv-visible"]);

        let all: Vec<_> = store
            .load_all()
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(all, vec!["conv-visible"]);

        let hits = store
            .search_conversations(&ListScope::All, "cronjob_token", 10)
            .unwrap();
        assert!(
            hits.is_empty(),
            "cronjob conversations must stay hidden from search"
        );

        assert!(
            store.load_meta("cronjob-job-1").unwrap().is_some(),
            "direct id lookup must still work for attachments"
        );
    }
}
