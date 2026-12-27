//! 用户停止（cancel）后，run 必须落成 `cancelled` 且发出结构化 `StreamEvent::Cancelled`，
//! 不能再走 `Error` / `Failed` 分支。
//!
//! 注意：本文件只放一个用例 —— `POINTER_APP_DATA_DIR`、`POINTER_HOME`、部署模式与
//! 全局 store 都是进程级单例，同一测试二进制里跑第二个用例会读到上一个用例缓存的目录。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pointer_core::chat_service::AppState;
use pointer_core::conversation_store::ConversationStore;
use pointer_core::dispatcher::{
    DeliverTarget, RunOutcome, TriggerMeta, TriggerRequest, TriggerSource,
};
use pointer_core::models::{ChatMessage, ProviderConfig, StreamEvent};
use pointer_core::webhook_config::WebhookTokenStore;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn isolate_environment() -> (std::path::PathBuf, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("pointer-llm-cancel-{}", uuid::Uuid::new_v4()));
    let app_data = root.join("app-data");
    let pointer_home = root.join(".pointer");
    std::fs::create_dir_all(&app_data).unwrap();
    std::fs::create_dir_all(&pointer_home).unwrap();

    std::env::set_var("POINTER_DEPLOYMENT_MODE", "standalone");
    std::env::set_var("POINTER_APP_DATA_DIR", &app_data);
    std::env::set_var("POINTER_HOME", &pointer_home);
    pointer_core::deployment_mode::init_from_env();
    (root, app_data)
}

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

fn build_request(conv: &str, text: &str) -> TriggerRequest {
    TriggerRequest {
        turn_summons: None,
        run_id: None,
        idempotency_key: None,
        conversation_id: Some(conv.to_string()),
        trigger_source: TriggerSource::Webhook,
        trigger_meta: TriggerMeta {
            webhook_source: Some("llmcancel".into()),
            ..TriggerMeta::default()
        },
        lane: None,
        messages: vec![ChatMessage::user_text(text)],
        access_host: None,
        agent_skill_state: std::collections::HashMap::new(),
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
async fn cancel_marks_run_cancelled_and_emits_cancelled_event() {
    let (root, dir) = isolate_environment();

    // 响应挂起 30s，保证 cancel 发生在请求进行中。
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string("data: [DONE]\n\n")
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&mock)
        .await;

    let state = Arc::new(AppState::new());
    {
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
        .set_source_token("llmcancel", "dev-llm-cancel-token", None, None)
        .unwrap());

    let events: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    pointer_core::stream_broadcast::subscribe_stream(Arc::new(move |item| {
        if let Ok(value) = serde_json::to_value(&item.event) {
            captured.lock().unwrap().push(value);
        }
    }));

    let dispatcher = Arc::new(state.build_dispatcher());
    let conv = state
        .session_index
        .resolve_webhook_ingress_session("llmcancel", None)
        .unwrap();

    let handle = dispatcher
        .dispatch(build_request(&conv, "长任务"))
        .await
        .unwrap();

    // 等到 provider 请求真正发出（run_chat 已登记取消令牌），再触发用户停止。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let requests = mock.received_requests().await.unwrap_or_default();
        if !requests.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run never reached mock provider before cancel"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    dispatcher.cancel_conversation_and_wait(&conv, true).await;

    let outcome = tokio::time::timeout(Duration::from_secs(30), dispatcher.wait(&handle.run_id))
        .await
        .expect("cancelled run timed out")
        .expect("wait failed");
    assert!(
        matches!(outcome, RunOutcome::Cancelled { .. }),
        "user stop must produce RunOutcome::Cancelled, got {outcome:?}"
    );

    let rec = state
        .session_index
        .runs_get(&handle.run_id)
        .unwrap()
        .expect("run record missing");
    assert_eq!(rec.status, "cancelled");
    assert!(
        rec.error.is_none(),
        "cancelled run must not carry an error, got {:?}",
        rec.error
    );

    let captured = events.lock().unwrap();
    let has_cancelled = captured
        .iter()
        .any(|v| v["kind"] == "cancelled" && v["conversationId"] == conv.as_str());
    assert!(
        has_cancelled,
        "expected a structured StreamEvent::Cancelled for {conv}, got {} events",
        captured.len()
    );
    let has_error = captured.iter().any(|v| v["kind"] == "error");
    assert!(
        !has_error,
        "cancelled run must not emit StreamEvent::Error, got: {captured:?}"
    );

    // 保持 StreamEvent 导入被使用（并防止未来误改事件类型）。
    let _ = StreamEvent::Cancelled {
        conversation_id: conv.clone(),
        message_id: None,
    };

    std::env::remove_var("POINTER_APP_DATA_DIR");
    std::env::remove_var("POINTER_HOME");
    let _ = std::fs::remove_dir_all(root);
}
