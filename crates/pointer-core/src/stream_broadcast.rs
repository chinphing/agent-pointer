//! Global subscribers for chat stream events (desktop UI + IM channel mirror).

use parking_lot::Mutex;
use std::sync::{Arc, OnceLock};

use crate::models::{ChatStreamSender, StreamEvent};

/// One broadcast frame: event plus routing ids (deltas may omit `conversationId`).
#[derive(Clone, Debug)]
pub struct StreamBroadcastItem {
    pub conversation_id: Option<String>,
    pub session_user_id: Option<String>,
    pub event: StreamEvent,
}

type StreamSubscriber = Arc<dyn Fn(StreamBroadcastItem) + Send + Sync>;

static SUBSCRIBERS: OnceLock<Mutex<Vec<StreamSubscriber>>> = OnceLock::new();

fn subscribers() -> &'static Mutex<Vec<StreamSubscriber>> {
    SUBSCRIBERS.get_or_init(|| Mutex::new(Vec::new()))
}

fn nonempty(id: &str) -> Option<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn resolve_conversation_id(sender: Option<&ChatStreamSender>, ev: &StreamEvent) -> Option<String> {
    ev.conversation_id_for_sse()
        .map(str::to_string)
        .or_else(|| sender.and_then(|s| nonempty(s.conversation_id())))
}

fn resolve_session_user_id(
    sender: Option<&ChatStreamSender>,
    conversation_id: Option<&str>,
) -> Option<String> {
    if let Some(uid) = sender.and_then(|s| nonempty(s.session_user_id())) {
        return Some(uid);
    }
    let cid = conversation_id?;
    // 广播是 fire-and-forget（没有返回值可以传播）：身份查不出来时显式记日志并返回
    // `None`。`None` 只让非管理员的 SSE 订阅匹配失败（该帧不投递），不会把别人的
    // 会话帧投给这个用户。
    match crate::user_storage::session_user_id_for_conversation(cid) {
        Ok(uid) => nonempty(&uid),
        Err(error) => {
            log::warn!(
                "stream broadcast: session user unavailable conversation_id={cid}: {error:#}"
            );
            None
        }
    }
}

fn dispatch_item(item: StreamBroadcastItem) {
    for sub in subscribers().lock().iter() {
        sub(item.clone());
    }
}

pub fn subscribe_stream(handler: StreamSubscriber) {
    subscribers().lock().push(handler);
}

/// Deliver a stream event to UI subscribers. Prefer [`publish_stream`] during a chat run.
pub fn broadcast_stream(ev: &StreamEvent) {
    let conversation_id = resolve_conversation_id(None, ev);
    let session_user_id = resolve_session_user_id(None, conversation_id.as_deref());
    dispatch_item(StreamBroadcastItem {
        conversation_id,
        session_user_id,
        event: ev.clone(),
    });
}

/// Deliver a non-chat event (such as a persistent console PTY update) to every
/// host subscriber. Unlike [`publish_stream`], this does not require an active
/// chat run or its per-run mpsc sender.
pub fn publish_global_stream(ev: StreamEvent) {
    broadcast_stream(&ev);
}

/// Deliver a stream event to UI subscribers and the per-run mpsc sink (web SSE forward).
pub fn publish_stream(tx: &ChatStreamSender, ev: StreamEvent) {
    let conversation_id = resolve_conversation_id(Some(tx), &ev);
    let session_user_id = resolve_session_user_id(Some(tx), conversation_id.as_deref());
    dispatch_item(StreamBroadcastItem {
        conversation_id,
        session_user_id,
        event: ev.clone(),
    });
    if tx.send(ev).is_err() {
        log::warn!("stream event not delivered (stream receiver dropped)");
    }
}

/// SSE fan-out: `global` is process-global events plus the viewer's own chats;
/// a concrete conversation id only receives that conversation.
///
/// `viewer_is_admin` 打开「代看」：管理员在 Web 上能打开任意会话
/// （见 `require_conversation_access`），所以 `global` 订阅也要收到这些会话的
/// 实时帧，否则界面没有「思考中」、也没有流式回复，只能刷新才看到消息。
/// 非管理员仍然必须 owner 匹配——不能因为这条分支把别人的会话流出去。
pub fn sse_subscription_matches(
    subscription: &str,
    viewer_session_user_id: &str,
    viewer_is_admin: bool,
    envelope_conversation_id: Option<&str>,
    envelope_session_user_id: Option<&str>,
    event: &StreamEvent,
) -> bool {
    let conv = nonempty(envelope_conversation_id.unwrap_or(""))
        .or_else(|| event.conversation_id_for_sse().map(str::to_string));
    let owner = nonempty(envelope_session_user_id.unwrap_or(""));
    let sub = subscription.trim();
    // Pairing prompts belong to the channel owner only; an administrator must
    // not see another user's pending pairing.
    if let StreamEvent::ChannelPairingPending { owner_id, .. } = event {
        if sub != "global" {
            return false;
        }
        let owner = owner_id.trim();
        return !owner.is_empty() && viewer_session_user_id.trim() == owner;
    }
    if sub == "global" {
        return match conv {
            None => true,
            Some(_) => {
                if viewer_is_admin {
                    return true;
                }
                let viewer = viewer_session_user_id.trim();
                !viewer.is_empty() && owner.as_deref() == Some(viewer)
            }
        };
    }
    conv.as_deref() == Some(sub)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toast(conversation_id: &str) -> StreamEvent {
        StreamEvent::UiToast {
            conversation_id: conversation_id.into(),
            message: "x".into(),
            level: "info".into(),
        }
    }

    fn delta() -> StreamEvent {
        StreamEvent::Delta {
            message_id: "m1".into(),
            text: "hi".into(),
        }
    }

    #[test]
    fn per_conversation_subscription_denies_other_ids() {
        let ev = toast("conv-a");
        assert!(sse_subscription_matches(
            "conv-a",
            "user-a",
            false,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
        assert!(!sse_subscription_matches(
            "conv-b",
            "user-a",
            false,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
        assert!(!sse_subscription_matches(
            "conv-b",
            "user-b",
            false,
            Some("conv-a"),
            Some("user-a"),
            &delta()
        ));
    }

    #[test]
    fn global_keeps_process_wide_events() {
        let pairing = StreamEvent::ChannelPairingPending {
            owner_id: "user-a".into(),
            channel: "wecom".into(),
            account_id: "acc".into(),
            code: "1".into(),
            sender_id: "s".into(),
            issued_at: 0,
        };
        assert!(sse_subscription_matches(
            "global", "user-a", false, None, None, &pairing
        ));
        assert!(!sse_subscription_matches(
            "global", "user-b", false, None, None, &pairing
        ));
        assert!(!sse_subscription_matches(
            "global", "", false, None, None, &pairing
        ));
        assert!(!sse_subscription_matches(
            "conv-a", "user-a", false, None, None, &pairing
        ));
    }

    #[test]
    fn global_only_delivers_viewer_owned_chat_events() {
        let ev = delta();
        assert!(sse_subscription_matches(
            "global",
            "user-a",
            false,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
        assert!(!sse_subscription_matches(
            "global",
            "user-b",
            false,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
        assert!(!sse_subscription_matches(
            "global",
            "",
            false,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
    }

    /// 管理员代看他人会话时，`global` 订阅必须能收到该会话的实时帧
    /// （HTTP 侧 `require_conversation_access` 已放行，SSE 不能自己再拦一道）。
    #[test]
    fn global_admin_receives_other_users_chat_events() {
        let ev = delta();
        assert!(sse_subscription_matches(
            "global",
            "admin",
            true,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
        // 具体会话订阅的语义不因管理员而改变：仍然只发这个会话。
        assert!(!sse_subscription_matches(
            "conv-b",
            "admin",
            true,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
    }

    /// 同一个 `global` 订阅，非管理员仍然被 owner 校验挡住。
    #[test]
    fn global_non_admin_still_requires_owner_match() {
        let ev = delta();
        assert!(!sse_subscription_matches(
            "global",
            "user-b",
            false,
            Some("conv-a"),
            Some("user-a"),
            &ev
        ));
        // 归属为空的会话帧不算「无主广播」，普通用户不能凭空 owner 收到。
        assert!(!sse_subscription_matches(
            "global",
            "user-b",
            false,
            Some("conv-a"),
            None,
            &ev
        ));
    }

    #[test]
    fn empty_toast_conversation_is_process_global() {
        let ev = toast("");
        assert!(sse_subscription_matches(
            "global", "user-a", false, None, None, &ev
        ));
        assert!(!sse_subscription_matches(
            "conv-a", "user-a", false, None, None, &ev
        ));
    }
}
