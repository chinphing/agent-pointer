//! 并发回合身份串号回归测试。
//!
//! 现场故障：两个用户在同一 server 进程里并发跑长回合，会话上下文（`SESSION_USER_ID` /
//! `WORKING_DIR` / `EnvironmentGuard` 三个 thread-local 单槽）被互相覆盖，日志表现为
//!
//! ```text
//! file tool: sandbox path has no session environment conversation= path=~/.pointer/workspaces/default   ×80
//! file tool: canonicalize refused ... 但当前没有会话环境                                          ×60
//! user layout: user=local                                                                        ×615
//! tool: 未找到 Skill: cwpt-reimburse-submit                                                       ×1
//! ```
//!
//! 根因（主线程已排查确认，这里只做**行为断言**）：
//!
//! 1. 回合是 `tokio::spawn` 出来的长 future，`EnvironmentGuard` / `SessionUserIdGuard`
//!    跨 `await` 持有。并发回合共用 worker 线程 → 单槽被覆盖；`Drop` 把 `previous`
//!    写回「当前线程」→ 另一个线程上留残留。
//! 2. 空身份沿回落链静默降级：`current_session_user_id() == None` → `""` →
//!    `SkillRegistryStore::for_user("")` 的 anon 空桶 →「未找到 Skill」。
//! 3. `dispatch/skill_import.rs` 直接调 `state.tools.invoke`，而 `ToolRegistry::invoke`
//!    只挂 `ToolContextGuard`（环境），**不挂** `SessionUserIdGuard` → 工具内读身份恒空。
//!
//! 交错形态说明：故障只在「两个回合落到同一线程」时出现（不同线程各有自己的单槽），
//! 所以并发用例用 `LocalSet` 把两个任务钉在同一个 worker 线程上并显式排序，而不是
//! 依赖 `tokio::spawn` 的线程分配（那会让用例时红时绿）。
//!
//! **修复后的契约（阶段 1）**：回合级身份 / 环境 / 工作区不再用「thread-local +
//! 跨 await 的 RAII guard」承载，而是挂在**自己的 task** 上
//! （`pointer_core::env::session_snapshot`）。线程槽只剩同步紧作用域
//! （`ToolContextGuard`、`spawn_blocking` 闭包）在用。
//!
//! 因此「并发回合各自读到自己的身份」「回合结束不留残留」这两条断言改用
//! `session_snapshot::run_scoped` 表达——它们断言的可观察行为与修复前完全一致
//! （两个用户并发跑回合不串号、线程复用后没有别人的身份），只是换成了修复后
//! 真正承载上下文的那套机制。原来的「guard 跨 await 仍然正确」在 thread-local
//! 语义下不可能成立，已被移除。
//!
//! 约定：每条断言都写明「期望什么 / 现在实际是什么」。
//! 并发实现可对照 `src/access_host_scope.rs`（task-local + 多线程回归测试）。

use std::path::PathBuf;
use std::sync::Arc;

use pointer_core::env::session_snapshot::{self, SessionSnapshot};
use pointer_core::env::{current_env, EnvironmentGuard, SessionEnv, SessionScope};
use pointer_core::models::SkillDef;
use pointer_core::session_user_env::{current_session_user_id, SessionUserIdGuard};
use pointer_core::skills::SkillRegistryStore;
use pointer_core::tools::context::{current_tool_context, ToolContext};
use pointer_core::tools::{ToolEntry, ToolRegistry};

/// 一个「回合」所需的全部会话资源：用户树（home / data）+ 会话工作区。
///
/// 路径一律存**规范化后**的形态：`LocalEnv::for_user` 会 canonicalize，
/// 直接比较原始路径在 macOS 上会撞上 `/var` → `/private/var` 的符号链接。
struct TurnFixture {
    /// 目录存活期 = fixture 存活期。
    _tmp: tempfile::TempDir,
    session: SessionEnv,
    home: PathBuf,
    data: PathBuf,
    workspace: PathBuf,
}

impl TurnFixture {
    /// scope id 走 `SessionScope::id_for`，与 `env_matches_session_user` 的判定口径一致。
    fn new(session_user_id: &str) -> Self {
        let tmp = tempfile::tempdir().expect("temp dir");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let workspace = data.join("workspaces").join("default");
        let scope = SessionScope::id_for(session_user_id, "").expect("scope id");
        let session =
            SessionEnv::open_roots(&scope, &home, &data, &workspace).expect("session env");
        let canonical = |path: &std::path::Path| {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        };
        Self {
            home: canonical(&home),
            data: canonical(&data),
            workspace: session.workspace_root().to_path_buf(),
            session,
            _tmp: tmp,
        }
    }
}

/// 一次「读身份」的结果快照：回合内应该读到的东西。
#[derive(Debug)]
struct TurnSeen {
    uid: Option<String>,
    workspace: Option<PathBuf>,
}

fn read_turn_identity() -> TurnSeen {
    TurnSeen {
        uid: current_session_user_id(),
        workspace: current_env().map(|env| env.workspace_root().to_path_buf()),
    }
}

fn sample_skill(id: &str, body: &str) -> SkillDef {
    SkillDef {
        id: id.into(),
        name: id.into(),
        description: "test skill".into(),
        tags: vec![],
        system_prompt: body.into(),
        tool_names: vec![],
        scenario: String::new(),
        builtin: false,
        resource_files: vec![],
        source: None,
        provenance: "org".into(),
        mutable: false,
        plugin_id: None,
        default_enabled: false,
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// 1. 并发两个回合不串身份
// ---------------------------------------------------------------------------

/// 在一个回合作用域里**让出若干次线程**，再读自己的身份。
///
/// `yield_now` 就是现场那个「跨 await」的最小化：真实回合有几百个 await。
/// 修复后回合上下文挂在 task 上（`session_snapshot`），所以跨 await 依然正确。
async fn enter_and_read_after_yields(
    conversation_id: &'static str,
    uid: &'static str,
    fixture: TurnFixture,
) -> TurnSeen {
    let snapshot = SessionSnapshot::new(
        conversation_id,
        uid,
        fixture.session.clone(),
        fixture.workspace.clone(),
    );
    session_snapshot::run_scoped(snapshot, async {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        read_turn_identity()
    })
    .await
}

/// 两个回合在同一 worker 线程上交错推进（`LocalSet` 钉线程 + `yield_now` 交错）。
///
/// 现场形态：A enter → 让出 → B enter（覆盖单槽）→ A 恢复读取，读到的是 B 的身份。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_turns_keep_their_own_session_identity() {
    pointer_core::deployment_mode::init_from_env();

    let local = tokio::task::LocalSet::new();
    let (admin_seen, portal_seen, admin_ws, portal_ws) = local
        .run_until(async {
            let admin = TurnFixture::new("local-admin");
            let portal = TurnFixture::new("portal:fanwei1");
            let admin_ws = admin.workspace.clone();
            let portal_ws = portal.workspace.clone();

            let a = tokio::task::spawn_local(enter_and_read_after_yields(
                "conv-admin",
                "local-admin",
                admin,
            ));
            let b = tokio::task::spawn_local(enter_and_read_after_yields(
                "conv-portal",
                "portal:fanwei1",
                portal,
            ));
            let a = a.await.expect("turn A");
            let b = b.await.expect("turn B");
            (a, b, admin_ws, portal_ws)
        })
        .await;

    assert_eq!(
        admin_seen.uid.as_deref(),
        Some("local-admin"),
        "期望回合 A 读到自己的 uid local-admin，实际读到 {:?}（B 的 enter 覆盖了线程单槽）",
        admin_seen.uid
    );
    assert_eq!(
        admin_seen.workspace.as_deref(),
        Some(admin_ws.as_path()),
        "期望回合 A 读到自己的工作区 {}，实际读到 {:?}（B 的 EnvironmentGuard 覆盖了单槽）",
        admin_ws.display(),
        admin_seen.workspace
    );
    assert_eq!(
        portal_seen.uid.as_deref(),
        Some("portal:fanwei1"),
        "期望回合 B 读到自己的 uid portal:fanwei1，实际读到 {:?}",
        portal_seen.uid
    );
    assert_eq!(
        portal_seen.workspace.as_deref(),
        Some(portal_ws.as_path()),
        "期望回合 B 读到自己的工作区 {}，实际读到 {:?}",
        portal_ws.display(),
        portal_seen.workspace
    );
}

/// 「A 持有期间 B enter」的确定性交错：oneshot 精确排序，B 一直持有自己的 guard
/// 直到 A 读完，排除「B 先 drop 把槽还原」这种假绿。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_identity_is_not_overwritten_while_guards_are_held() {
    pointer_core::deployment_mode::init_from_env();

    let local = tokio::task::LocalSet::new();
    let (admin_seen, portal_seen, admin_ws, portal_ws) = local
        .run_until(async {
            let admin = TurnFixture::new("local-admin");
            let portal = TurnFixture::new("portal:fanwei1");
            let admin_ws = admin.workspace.clone();
            let portal_ws = portal.workspace.clone();

            let (admin_ready_tx, admin_ready_rx) = tokio::sync::oneshot::channel::<()>();
            let (portal_entered_tx, portal_entered_rx) = tokio::sync::oneshot::channel::<()>();
            let (admin_read_tx, admin_read_rx) = tokio::sync::oneshot::channel::<()>();

            let admin_task = tokio::task::spawn_local(async move {
                let snapshot = SessionSnapshot::new(
                    "conv-admin",
                    "local-admin",
                    admin.session.clone(),
                    admin.workspace.clone(),
                );
                session_snapshot::run_scoped(snapshot, async move {
                    let _ = admin_ready_tx.send(());
                    // 等 B 进入自己的回合作用域，然后**在 B 仍在回合内时**读取。
                    let _ = portal_entered_rx.await;
                    let seen = read_turn_identity();
                    let _ = admin_read_tx.send(());
                    seen
                })
                .await
            });

            let portal_task = tokio::task::spawn_local(async move {
                let _ = admin_ready_rx.await;
                let snapshot = SessionSnapshot::new(
                    "conv-portal",
                    "portal:fanwei1",
                    portal.session.clone(),
                    portal.workspace.clone(),
                );
                session_snapshot::run_scoped(snapshot, async move {
                    let _ = portal_entered_tx.send(());
                    // 留在回合内直到 A 读完：否则 B 出作用域后 A 读到的「正确」是假绿。
                    let _ = admin_read_rx.await;
                    read_turn_identity()
                })
                .await
            });

            let admin_seen = admin_task.await.expect("admin turn");
            let portal_seen = portal_task.await.expect("portal turn");
            (admin_seen, portal_seen, admin_ws, portal_ws)
        })
        .await;

    assert_eq!(
        admin_seen.uid.as_deref(),
        Some("local-admin"),
        "A 的回合作用域一直有效，B 进入自己的回合之后 A 读到 {:?}；期望仍是 local-admin",
        admin_seen.uid
    );
    assert_eq!(
        admin_seen.workspace.as_deref(),
        Some(admin_ws.as_path()),
        "A 的环境绑定被 B 覆盖：期望 {}，实际 {:?}",
        admin_ws.display(),
        admin_seen.workspace
    );
    assert_eq!(
        portal_seen.uid.as_deref(),
        Some("portal:fanwei1"),
        "B 应读到自己的 uid，实际 {:?}",
        portal_seen.uid
    );
    assert_eq!(
        portal_seen.workspace.as_deref(),
        Some(portal_ws.as_path()),
        "B 应读到自己的工作区 {}，实际 {:?}",
        portal_ws.display(),
        portal_seen.workspace
    );
}

// ---------------------------------------------------------------------------
// 1b. 并发回合里的**工具调用**各自拿到自己的身份（现场症状的直接复刻）
// ---------------------------------------------------------------------------

/// 现场形态：两个用户并发跑回合，各自在回合里调用工具。工具实现只读
/// `current_session_user_id()` / `current_env()`（`tools/skill.rs`、`memory`、
/// `cron_job`、terminal 子进程环境都是这么写的），必须读到**自己回合**的身份。
///
/// 修复前：回合级 thread-local 被另一条回合覆盖 → 工具读到 `user=local` 或空身份，
/// 技能查找落到 anon 空桶（`tool: 未找到 Skill: …`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_turns_route_tool_invokes_to_their_own_user() {
    pointer_core::deployment_mode::init_from_env();

    let registry = Arc::new(ToolRegistry::new());
    registry.register(ToolEntry::new(
        "probe_identity",
        "tests/session_identity_probe.md",
        "low",
        false,
        "probe",
        Arc::new(|_ctx, _args: serde_json::Value| {
            Ok(serde_json::json!({
                "uid": current_session_user_id().unwrap_or_default(),
                "workspace": current_env()
                    .map(|env| env.workspace_root().display().to_string())
                    .unwrap_or_default(),
            })
            .to_string())
        }),
    ));

    async fn run_turn_with_tool(
        registry: Arc<ToolRegistry>,
        conversation_id: &'static str,
        uid: &'static str,
        fixture: TurnFixture,
    ) -> TurnSeen {
        let snapshot = SessionSnapshot::new(
            conversation_id,
            uid,
            fixture.session.clone(),
            fixture.workspace.clone(),
        );
        session_snapshot::run_scoped(snapshot, async move {
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
            let ctx = ToolContext::new(
                conversation_id,
                uid,
                fixture.session.clone(),
                fixture.workspace.clone(),
            );
            let raw = registry
                .invoke(&ctx, "probe_identity", serde_json::json!({}))
                .expect("probe tool");
            let seen: serde_json::Value = serde_json::from_str(&raw).expect("probe json");
            TurnSeen {
                uid: seen["uid"].as_str().map(str::to_string),
                workspace: seen["workspace"].as_str().map(PathBuf::from),
            }
        })
        .await
    }

    let admin = TurnFixture::new("local-admin");
    let portal = TurnFixture::new("portal:fanwei1");
    let admin_ws = admin.workspace.clone();
    let portal_ws = portal.workspace.clone();

    let a = tokio::spawn(run_turn_with_tool(
        registry.clone(),
        "conv-admin",
        "local-admin",
        admin,
    ));
    let b = tokio::spawn(run_turn_with_tool(
        registry.clone(),
        "conv-portal",
        "portal:fanwei1",
        portal,
    ));
    let admin_seen = a.await.expect("admin turn");
    let portal_seen = b.await.expect("portal turn");

    assert_eq!(
        admin_seen.uid.as_deref(),
        Some("local-admin"),
        "并发回合里 A 的工具读到了 {:?}：期望 local-admin",
        admin_seen.uid
    );
    assert_eq!(
        admin_seen.workspace.as_deref(),
        Some(admin_ws.as_path()),
        "A 的工具工作区应为 {}，实际 {:?}",
        admin_ws.display(),
        admin_seen.workspace
    );
    assert_eq!(
        portal_seen.uid.as_deref(),
        Some("portal:fanwei1"),
        "并发回合里 B 的工具读到了 {:?}：期望 portal:fanwei1",
        portal_seen.uid
    );
    assert_eq!(
        portal_seen.workspace.as_deref(),
        Some(portal_ws.as_path()),
        "B 的工具工作区应为 {}，实际 {:?}",
        portal_ws.display(),
        portal_seen.workspace
    );
}

// ---------------------------------------------------------------------------
// 2. drop 之后无残留
// ---------------------------------------------------------------------------

/// 对照（应为绿）：guard 在同一线程进、同一线程出时槽位恢复为空。
///
/// 这条绿是为了把红的那条钉死在「跨线程 Drop」上，而不是「槽根本清不掉」。
#[test]
fn same_thread_guard_lifecycle_leaves_no_residue() {
    pointer_core::deployment_mode::init_from_env();

    {
        let _user = SessionUserIdGuard::enter("local-admin".to_string());
        let fixture = TurnFixture::new("local-admin");
        let _env = EnvironmentGuard::enter(fixture.session.clone());
        assert_eq!(
            current_session_user_id().as_deref(),
            Some("local-admin"),
            "作用域内应读到刚进入的 uid"
        );
    }
    assert_eq!(
        current_session_user_id(),
        None,
        "同线程 enter/drop 之后应为空，实际 {:?}",
        current_session_user_id()
    );
    assert!(
        current_env().is_none(),
        "同线程 enter/drop 之后环境槽应为空，实际仍绑着 {:?}",
        current_env().map(|env| env.workspace_root().to_path_buf())
    );
}

/// 真实故障形态（修复后）：回合的 future 在 worker 线程池里被反复调度，回合结束后
/// **任何**复用这些线程的后续任务都读不到上一个回合的身份 / 环境。
///
/// 修复前：`EnvironmentGuard` / `SessionUserIdGuard` 在线程 A 上进入、在别的线程上
/// `Drop`，`previous` 被写回错误的线程 —— 线程 A 上的槽永远留着上一个用户。
/// 修复后回合上下文挂在 task 上，出作用域即消失，与「在哪条线程上收尾」无关。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_identity_leaves_no_residue_on_worker_threads() {
    pointer_core::deployment_mode::init_from_env();

    let fixture = TurnFixture::new("portal:fanwei1");
    let workspace = fixture.workspace.clone();
    let snapshot = SessionSnapshot::new(
        "conv-portal",
        "portal:fanwei1",
        fixture.session.clone(),
        fixture.workspace.clone(),
    );

    let inside = tokio::spawn(session_snapshot::run_scoped(snapshot, async move {
        // 跨多个 await 点：future 会被调度到不同的 worker 线程上继续。
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        read_turn_identity()
    }))
    .await
    .expect("turn task");

    assert_eq!(
        inside.uid.as_deref(),
        Some("portal:fanwei1"),
        "回合内应读到自己，实际 {:?}",
        inside.uid
    );
    assert_eq!(
        inside.workspace.as_deref(),
        Some(workspace.as_path()),
        "回合内应读到自己的工作区 {}，实际 {:?}",
        workspace.display(),
        inside.workspace
    );

    // 回合结束后再占一次 worker 线程：不应看到上一个回合的任何残留。
    let after = tokio::spawn(async {
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        read_turn_identity()
    })
    .await
    .expect("after task");

    assert_eq!(
        after.uid, None,
        "回合结束后仍读到 {:?}：期望空（无残留），实际是上一个用户",
        after.uid
    );
    assert!(
        after.workspace.is_none(),
        "回合结束后仍绑着上一个用户的环境 {}：期望空（无残留）",
        after.workspace
            .map(|path| path.display().to_string())
            .unwrap_or_default()
    );
}

// ---------------------------------------------------------------------------
// 3. guard 之外解析路径不得借用别人的环境
// ---------------------------------------------------------------------------

/// 没有工具上下文（`current_tool_context() == None`，即 `batch.rs` / `registry.rs`
/// 在 guard 之前解析路径的现场）时，工作区解析不能把线程上残留的**别人**的环境
/// 当成当前回合的工作区。
///
/// 3F-1 之后工具路径只认分发点给出的 `&SessionCtx`；这里验的是**构造点**
/// （`session_ctx::ctx_for_entry`）不会借用残留环境。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workspace_resolution_does_not_borrow_another_users_residual_env() {
    pointer_core::deployment_mode::init_from_env();

    let other = TurnFixture::new("portal:fanwei1");
    // 复刻线程复用现场：本线程上留着 other 用户的会话环境，但没有工具上下文。
    let _residue = EnvironmentGuard::enter(other.session.clone());
    assert!(
        current_tool_context().is_none(),
        "本用例前提：线程上没有工具上下文"
    );

    match pointer_core::session_ctx::ctx_for_entry(std::path::Path::new(".")) {
        // 期望方向之一：无身份 → fail-closed 明确报错。
        Err(_) => {}
        // 期望方向之二：按 conversation 重新解析（不会落到 other 的用户树）。
        Ok(ctx) => assert!(
            ctx.workspace() != other.workspace,
            "没有工具上下文时不得把线程上残留的 other 用户环境当成当前工作区：\
             期望 Err（fail-closed）或按 conversation 解析，实际返回了 other 的工作区 {}",
            ctx.workspace().display()
        ),
    }
}

/// 同一现场的路径解析面（`resolve_writable_path`）：无工具上下文时不得把待写
/// 路径映射进别人的用户树。
///
/// 当前是绿的（写权限收口走 `WriteScope::User`，没绑定时直接报错），保留作为
/// 防回退用例：任何「借用残留环境」的改动都会在这里变红。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writable_path_resolution_does_not_map_into_another_users_tree() {
    pointer_core::deployment_mode::init_from_env();

    let other = TurnFixture::new("portal:fanwei1");
    let _residue = EnvironmentGuard::enter(other.session.clone());
    assert!(
        current_tool_context().is_none(),
        "本用例前提：线程上没有工具上下文"
    );

    let Ok(ctx) = pointer_core::session_ctx::ctx_for_entry(&other.workspace) else {
        return;
    };
    match pointer_core::tools::file::resolve_writable_path(&ctx, &other.workspace, "notes.md") {
        Err(_) => {}
        Ok(path) => assert!(
            !path.starts_with(&other.home) && !path.starts_with(&other.data),
            "没有工具上下文时不得借用线程上残留的 other 用户环境：期望 Err（fail-closed）\
             或按 conversation 解析，实际把路径映射进了 other 用户树（home={} data={}）→ {}",
            other.home.display(),
            other.data.display(),
            path.display()
        ),
    }
}

// ---------------------------------------------------------------------------
// 4/5. 工具调用必须拿得到当前回合身份（skill / skill_import 分支）
// ---------------------------------------------------------------------------

/// `ToolRegistry::invoke` 只挂 `ToolContextGuard`（环境），没有把
/// `ToolContext::session_user_id` 落成 `SessionUserIdGuard`。
///
/// 所有在工具体里读 `current_session_user_id()` 的实现（`tools/skill.rs`、
/// `tools/cron_job`、`memory/tool.rs`、terminal 子进程环境）因此恒读到空身份；
/// `dispatch/skill_import.rs` 正是直接调 `state.tools.invoke`、完全不经过
/// `SessionUserIdGuard` 的分支。
#[test]
fn tool_invoke_propagates_session_identity_to_handlers() {
    pointer_core::deployment_mode::init_from_env();

    let fixture = TurnFixture::new("local-admin");
    let registry = ToolRegistry::new();
    registry.register(ToolEntry::new(
        "probe_identity",
        "tests/session_identity_probe.md",
        "low",
        false,
        "probe",
        Arc::new(|_ctx, _args: serde_json::Value| {
            Ok(serde_json::json!({
                "uid": current_session_user_id().unwrap_or_default(),
                "workspace": current_env()
                    .map(|env| env.workspace_root().display().to_string())
                    .unwrap_or_default(),
            })
            .to_string())
        }),
    ));

    let ctx = ToolContext::new(
        "conv-admin",
        "local-admin",
        fixture.session.clone(),
        fixture.workspace.clone(),
    );
    let out = registry
        .invoke(&ctx, "probe_identity", serde_json::json!({}))
        .expect("probe tool");
    let seen: serde_json::Value = serde_json::from_str(&out).expect("probe json");

    // 环境这一侧是好的（ToolContextGuard 会绑）：作为对照，说明问题只在身份。
    assert_eq!(
        seen["workspace"],
        serde_json::json!(fixture.workspace.display().to_string()),
        "invoke 期间环境应已绑定到会话工作区 {}",
        fixture.workspace.display()
    );
    assert_eq!(
        seen["uid"],
        serde_json::json!("local-admin"),
        "ToolContext 已声明 user=local-admin，但工具体读到的 uid 是 {:?}：\
         invoke 期间必须能拿到当前回合身份（skill_import 分支靠它解析技能归属）",
        seen["uid"]
    );
}

/// 无身份时技能查找不能静默落进 anon 空注册表 —— 现场就是
/// `tool: 未找到 Skill: cwpt-reimburse-submit`。
///
/// 允许两种正确修法：①按 `ToolContext` 的用户解析（能找到 admin 的技能）；
/// ②无身份时显式报「缺少会话身份」。**不允许**「查 anon 空桶 → 未找到 Skill」。
#[test]
fn skill_lookup_does_not_fall_back_to_the_anon_bucket() {
    pointer_core::deployment_mode::init_from_env();

    let fixture = TurnFixture::new("local-admin");
    let store = Arc::new(SkillRegistryStore::new());
    store
        .for_user("local-admin")
        .register(sample_skill("admin-only-skill", "admin skill body"));

    let registry = ToolRegistry::new();
    pointer_core::tools::skill::register_all(&registry, store.clone());

    let ctx = ToolContext::new(
        "conv-admin",
        "local-admin",
        fixture.session.clone(),
        fixture.workspace.clone(),
    );
    let outcome = registry.invoke(
        &ctx,
        "skill_read",
        serde_json::json!({ "skill_id": "admin-only-skill", "path": "SKILL.md" }),
    );

    match outcome {
        Ok(out) => assert!(
            out.contains("admin skill body"),
            "期望读到 admin 的技能正文，实际返回：{out}"
        ),
        Err(error) => {
            let message = format!("{error:#}");
            assert!(
                !message.contains("未找到 Skill"),
                "工具上下文已声明 user=local-admin，但技能查找落到了 anon 空注册表\
                 （现场症状 `tool: 未找到 Skill: …`）：{message}"
            );
            // 显式身份错误是可接受的 fail-closed 方向。
        }
    }
}
