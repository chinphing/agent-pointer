//! LLM 调用失败（HTTP 400）后，run 必须落成 `failed` 并带错误，不能永久停在 `running`。
//!
//! 复现线上场景：同一会话第二轮，provider 返回 400
//! （deepseek 思考模式未回传 `reasoning_content` 的典型报错）。
//! dispatcher 必须在有限时间内收到 `RunFailed`，且 `runs` 表 status=failed / error 非空。
//!
//! 注意：本文件只放一个用例 —— `POINTER_APP_DATA_DIR`、部署模式与全局 store 都是
//! 进程级单例，同一测试二进制里跑第二个用例会读到上一个用例缓存的目录。

use std::sync::Arc;
use std::time::Duration;

use pointer_core::chat_service::AppState;
use pointer_core::conversation_store::ConversationStore;
use pointer_core::dispatcher::{
    DeliverTarget, RunOutcome, TriggerMeta, TriggerRequest, TriggerSource,
};
use pointer_core::models::{ChatMessage, ProviderConfig};
use pointer_core::webhook_config::WebhookTokenStore;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PROVIDER_400_BODY: &str = r#"{"error":{"message":"The `reasoning_content` in the thinking mode must be passed back to the API.","type":"invalid_request_error"}}"#;

fn isolate_app_data() -> std::path::PathBuf {
    // 本机构建可能是 managed edition（构建期注入控制面地址），默认按 platform 模式解析，
    // platform 模式下没有登录态就不读本地设置 → `no active provider selected`。
    // 本用例只关心 dispatcher 的终态落盘，强制 standalone 以便读到 mock provider。
    std::env::set_var("POINTER_DEPLOYMENT_MODE", "standalone");
    // 档位不在首次读取时定型：本用例没有启动引导，必须显式定型。
    pointer_core::deployment_mode::init_from_env();
    let dir = std::env::temp_dir().join(format!("pointer-llm-fail-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("POINTER_APP_DATA_DIR", dir.to_string_lossy().as_ref());
    dir
}

/// 服务商属于**平台层**（share 只管组织策略）。
///
/// 旧写法把 provider 写进 `share_settings.json`；新口径下共享层不再持有服务商，
/// 组织级下发走平台目录，所以这里直接构造一条平台 provider 注入内存。
fn mock_provider(base_url: String) -> ProviderConfig {
    ProviderConfig {
        id: "qwen".into(),
        name: "Qwen".into(),
        base_url,
        api_key: "mock-key".into(),
        models: vec!["qwen-plus".into()],
        reasoning_in_messages: None,
        temperature: None,
        top_p: None,
        max_tokens: None,
        context_budget_tokens: None,
        model_configs: Default::default(),
        enable_thinking: None,
        thinking_budget: None,
        reasoning_effort: None,
        thinking_protocol: None,
        thinking_intensity: None,
        source: Some("platform".into()),
        extra_body: None,
    }
}

fn chat_completion_sse_body(content: &str) -> String {
    let delta = serde_json::json!({
        "choices": [{
            "index": 0,
            "delta": { "content": content },
            "finish_reason": null
        }]
    });
    let finish = serde_json::json!({
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
    });
    format!(
        "data: {delta}\n\ndata: {finish}\n\ndata: [DONE]\n\n",
        delta = delta,
        finish = finish
    )
}

fn build_request(conv: &str, text: &str) -> TriggerRequest {
    TriggerRequest {
        run_id: None,
        idempotency_key: None,
        conversation_id: Some(conv.to_string()),
        trigger_source: TriggerSource::Webhook,
        trigger_meta: TriggerMeta {
            webhook_source: Some("llmfail".into()),
            ..TriggerMeta::default()
        },
        lane: None,
        messages: vec![ChatMessage::user_text(text)],
        access_host: None,
        enabled_skill_ids: vec![],
        agent_skill_overrides: std::collections::HashMap::new(),
        lead_agent_id: None,
        performance_mode: None,
        tool_rounds_used_single_start: 0,
        workspace_root: String::new(),
        workspace_inherit_disabled: None,
        deliver: DeliverTarget::None,
        web_session_auth: None,
    }
}

#[tokio::test]
async fn second_turn_llm_http_error_marks_run_failed() {
    pointer_core::deployment_mode::init_from_env();

    let dir = isolate_app_data();

    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_string_contains("first turn"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(chat_completion_sse_body("first turn reply")),
        )
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_string_contains("second turn"))
        .respond_with(ResponseTemplate::new(400).set_body_string(PROVIDER_400_BODY))
        // 第二轮请求体里仍然带着第一轮的历史（含 "first turn"），
        // 用优先级让 400 命中先于 200 的 SSE 桩。
        .with_priority(1)
        .mount(&mock)
        .await;
    // 服务商走平台层注入（share 只管组织策略，不再持有 provider）。
    let state = Arc::new(AppState::new());
    {
        // 服务商与「当前模型」都归平台层（share 只管组织策略）：无登录态的自动化
        // 触发从平台目录 + 档位默认解析模型，这正是新的单一权威路径。
        // 先清空再注入：本机可能已有缓存的平台目录，不清掉会遮住 mock provider。
        let mut platform = state.platform_config.write();
        platform.providers.clear();
        platform.model_catalog.clear();
        platform
            .providers
            .push(mock_provider(format!("{}/v1", mock.uri())));
        platform.tier_defaults = serde_json::json!({
            "agentModeLlm": {
                "general": {
                    "standard": { "providerId": "qwen", "model": "qwen-plus" }
                }
            }
        });
    }

    let store = ConversationStore::open(dir.join("conversations.db")).unwrap();
    let token_store = WebhookTokenStore::new(&store);
    assert!(token_store
        .set_source_token("llmfail", "dev-llm-fail-token", None, None)
        .unwrap());

    let dispatcher = Arc::new(state.build_dispatcher());
    let conv = state
        .session_index
        .resolve_webhook_ingress_session("llmfail", None)
        .unwrap();

    let first = dispatcher
        .dispatch(build_request(&conv, "first turn"))
        .await
        .unwrap();
    let first_outcome = tokio::time::timeout(Duration::from_secs(30), dispatcher.wait(&first.run_id))
        .await
        .expect("first run timed out")
        .expect("wait failed");
    assert!(
        matches!(first_outcome, RunOutcome::Finished { .. }),
        "first turn should finish: {first_outcome:?}"
    );

    let second = dispatcher
        .dispatch(build_request(&conv, "second turn"))
        .await
        .unwrap();
    let second_outcome =
        tokio::time::timeout(Duration::from_secs(30), dispatcher.wait(&second.run_id))
            .await
            .expect("second run stayed non-terminal after an LLM HTTP 400 (stuck in `running`)")
            .expect("wait failed");
    match second_outcome {
        RunOutcome::Failed { error, .. } => {
            assert!(!error.trim().is_empty(), "failed run must carry an error");
        }
        other => panic!("expected Failed outcome, got {other:?}"),
    }

    let rec = state
        .session_index
        .runs_get(&second.run_id)
        .unwrap()
        .expect("run record missing");
    assert_eq!(rec.status, "failed");
    assert!(
        rec.error.as_deref().is_some_and(|e| !e.trim().is_empty()),
        "runs.error must be populated, got {:?}",
        rec.error
    );

    std::env::remove_var("POINTER_APP_DATA_DIR");
    let _ = std::fs::remove_dir_all(dir);
}
