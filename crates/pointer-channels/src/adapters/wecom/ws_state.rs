use std::collections::HashMap;
use std::sync::OnceLock;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::config::{OwnerId, ScopedAccountKey};

#[derive(Debug)]
pub enum WsOutboundCmd {
    StreamReply {
        req_id: String,
        stream_id: String,
        content: String,
        finish: bool,
    },
    SendMarkdown {
        chat_id: String,
        content: String,
    },
    SendFrame(serde_json::Value),
    RespondMedia {
        req_id: String,
        msgtype: String,
        media_id: String,
    },
    SendMedia {
        chat_id: String,
        msgtype: String,
        media_id: String,
    },
}

#[derive(Clone)]
pub struct WeComWsSession {
    pub owner: OwnerId,
    pub account_id: String,
    outbound_tx: mpsc::UnboundedSender<WsOutboundCmd>,
}

impl WeComWsSession {
    pub fn new(
        owner: OwnerId,
        account_id: String,
        outbound_tx: mpsc::UnboundedSender<WsOutboundCmd>,
    ) -> Self {
        Self {
            owner,
            account_id,
            outbound_tx,
        }
    }

    pub fn send_stream_reply(
        &self,
        req_id: &str,
        stream_id: &str,
        content: &str,
        finish: bool,
    ) -> anyhow::Result<()> {
        self.outbound_tx
            .send(WsOutboundCmd::StreamReply {
                req_id: req_id.to_string(),
                stream_id: stream_id.to_string(),
                content: content.to_string(),
                finish,
            })
            .map_err(|e| anyhow::anyhow!("wecom ws outbound channel closed: {e}"))
    }

    pub fn send_markdown(&self, chat_id: &str, content: &str) -> anyhow::Result<()> {
        self.outbound_tx
            .send(WsOutboundCmd::SendMarkdown {
                chat_id: chat_id.to_string(),
                content: content.to_string(),
            })
            .map_err(|e| anyhow::anyhow!("wecom ws outbound channel closed: {e}"))
    }

    pub fn send_frame(&self, frame: serde_json::Value) -> anyhow::Result<()> {
        self.outbound_tx
            .send(WsOutboundCmd::SendFrame(frame))
            .map_err(|e| anyhow::anyhow!("wecom ws outbound channel closed: {e}"))
    }

    pub fn respond_media(
        &self,
        req_id: &str,
        msgtype: &str,
        media_id: &str,
    ) -> anyhow::Result<()> {
        self.outbound_tx
            .send(WsOutboundCmd::RespondMedia {
                req_id: req_id.to_string(),
                msgtype: msgtype.to_string(),
                media_id: media_id.to_string(),
            })
            .map_err(|e| anyhow::anyhow!("wecom ws outbound channel closed: {e}"))
    }

    pub fn send_media(&self, chat_id: &str, msgtype: &str, media_id: &str) -> anyhow::Result<()> {
        self.outbound_tx
            .send(WsOutboundCmd::SendMedia {
                chat_id: chat_id.to_string(),
                msgtype: msgtype.to_string(),
                media_id: media_id.to_string(),
            })
            .map_err(|e| anyhow::anyhow!("wecom ws outbound channel closed: {e}"))
    }
}

static SESSIONS: OnceLock<Mutex<HashMap<String, WeComWsSession>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, WeComWsSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn session_key(owner: &OwnerId, account_id: &str) -> String {
    ScopedAccountKey::new(owner.clone(), "wecom", account_id).namespace()
}

pub fn register_session(session: WeComWsSession) {
    let key = session_key(&session.owner, &session.account_id);
    sessions().lock().insert(key, session);
}

pub fn unregister_session(owner: &OwnerId, account_id: &str) {
    sessions().lock().remove(&session_key(owner, account_id));
}

pub fn get_session(owner: &OwnerId, account_id: &str) -> Option<WeComWsSession> {
    sessions().lock().get(&session_key(owner, account_id)).cloned()
}

pub fn is_connected(owner: &OwnerId, account_id: &str) -> bool {
    sessions().lock().contains_key(&session_key(owner, account_id))
}
