//! LLM 调用失败（HTTP 400）后，run 必须落成 `failed` 并带错误，不能永久停在 `running`。
//!
//! 复现线上场景：同一会话第二轮，provider 返回 400
//! （deepseek 思考模式未回传 `reasoning_content` 的典型报错）。
//! dispatcher 必须在有限时间内收到 `RunFailed`，且 `runs` 表 status=failed / error 非空。
//!
//! 注意：本文件只放一个用例 —— `POINTER_APP_DATA_DIR`、部署模式与全局 store 都是
//! 进程级单例，同一测试二进制里跑第二个用例会读到上一个用例缓存的目录。

use std::path::Path;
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

/// 组织级共享设置是 provider / active provider 的唯一来源
/// （`share_settings::apply_share_onto_user` 会整段覆盖用户设置）。
fn write_share_settings(dir: &Path, base_url: String) {
    let provider = ProviderConfig {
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
    };
    let doc = serde_json::json!({
        "providers": [provider],
        "activeProviderId": "qwen",
        "model": "qwen-plus",
    });
    std::fs::write(dir.join("share_settings.json"), doc.to_string()).unwrap();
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
    write_share_settings(&dir, format!("{}/v1", mock.uri()));

    let store = ConversationStore::open(dir.join("conversations.db")).unwrap();
    let token_store = WebhookTokenStore::new(&store);
    assert!(token_store
        .set_source_token("llmfail", "dev-llm-fail-token", None, None)
        .unwrap());

    let state = Arc::new(AppState::new());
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
