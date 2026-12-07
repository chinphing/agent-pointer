//! IM channel gateway: Webhook-first adapters for Feishu, DingTalk, WeCom, and Weixin (iLink).
// The DingTalk stream `tokio::spawn` wraps the whole inbound agent future; its `Send`
// check overflows the default 128 trait-solver recursion limit on Windows targets.
#![recursion_limit = "512"]

pub mod adapters;
pub mod bridge;
pub mod api;
pub mod chart_outbound;
mod im_chart_font;
pub mod config;
pub mod connection_state;
pub mod credentials;
pub mod crypto;
pub mod dedup;
pub mod dispatch;
pub mod gateway;
pub mod http_client;
pub mod im_deliver_hook;
pub mod im_delivery;
mod im_mirror;
pub mod im_send;
mod im_stream_outbound;
pub mod monitor_supervisor;
pub mod media;
mod outbound_delivery;
mod outbound_format;
pub mod outbound_reply;
pub mod outbound_resolve;
pub mod pairing;
pub mod registration;
pub mod registry;
pub mod session;
pub mod session_fork;
pub mod session_abort;
pub mod session_about;
pub mod session_agent;
pub mod session_reset;
pub mod token_cache;
pub mod traits;
pub mod webhook;

pub use config::{load_channels_config, save_channels_config, ChannelsConfig};
pub use connection_state::{is_connected as is_channel_runtime_connected, set_connected};
pub use bridge::install_channel_outbound_bridge;
pub use gateway::ChannelGateway;
pub use monitor_supervisor::MonitorSupervisor;
pub use registration::{ChannelRegistrationState, RegistrationSession};
pub use registry::ChannelRegistry;
pub use traits::{ChannelId, ChannelPlugin, InboundMessage, WebhookResponse};
