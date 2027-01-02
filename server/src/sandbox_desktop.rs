//! 网页版沙箱桌面：端点查询 + 同源 WebSocket 代理。
//!
//! 容器把 VNC / websockify 端口只发布在宿主 `127.0.0.1`（`-p 127.0.0.1::5900` /
//! `-p 127.0.0.1::6080`），浏览器既连不上、也不该知道端口。所以网页端由
//! pointer-server 代理：
//!
//! 1. `GET /api/sandbox/desktop?conversationId=…` 告诉前端「有没有桌面」，
//!    并把 ws 地址改写成同源路径；
//! 2. `GET /api/sandbox/desktop/ws?conversationId=…` 完成 WebSocket 升级后，
//!    服务端去连上游 `ws://127.0.0.1:<port>/websockify`，双向转发帧；
//! 3. `GET/POST /api/sandbox/desktop/clipboard` 在容器内用 `xclip` 读写 X 剪贴板——
//!    RFB 剪贴板只支持 Latin-1（中文全变 `?`），中文必须绕开协议走这条路；
//! 4. `POST /api/sandbox/desktop/size` 在容器内跑 `xrandr --fb WxH`——**显式设置**容器
//!    桌面分辨率（运维 / 未来手动切换用）。网页接管面板**不再**调它：桌面固定
//!    1920×1080，面板只做等比缩放，避免人和 agent 看到的画布尺寸跟着窗口抖。
//!
//! 鉴权与工作区面板同一口径：`require_platform_access`（登录 + 允许名单）+
//! `require_conversation_access`（会话归属，管理员可跨会话）。升级握手在
//! `web_session_middleware` 之后，所以 cookie `pointer_web_session` 已经解析成
//! 请求身份；代理任务本身不再持有身份（升级前就把上游地址定下来了）。

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode as TsCloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as TsCloseFrame;
use tokio_tungstenite::tungstenite::Message as TsMessage;

use pointer_core::env::{DesktopEndpoint, Environment};

use crate::{
    platform_session_user_id, require_conversation_access, require_platform_access,
    stored_conversation_user_id, ApiError, ServerState,
};

/// 浏览器使用的同源代理路径（**不含**容器端口）。
const DESKTOP_WS_PATH: &str = "/api/sandbox/desktop/ws";

/// 上游 websockify 的连接类型（本机 TCP，不涉及 TLS）。
type UpstreamWs = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

#[derive(Deserialize)]
pub(crate) struct SandboxDesktopQuery {
    /// 面板所属会话。必填：缺失时 axum 直接 400，不会退化成「没有归属」。
    #[serde(rename = "conversationId")]
    conversation_id: String,
}

#[derive(Deserialize)]
pub(crate) struct SandboxDesktopActiveBody {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(default)]
    active: bool,
}

/// `POST /api/sandbox/desktop/clipboard` 的请求体。
///
/// `text` 是**网页传上来的**内容，只当数据用：它经 stdin 进容器，不参与任何命令行拼接。
#[derive(Deserialize)]
pub(crate) struct SandboxClipboardBody {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(default)]
    text: String,
}

/// 剪贴板读取的返回体。
#[derive(Serialize)]
pub(crate) struct SandboxClipboardView {
    text: String,
}

/// `POST /api/sandbox/desktop/size` 的请求体：面板的 CSS 像素尺寸（取整）。
///
/// 用 `i64` 而不是 `u32`：负数 / 0 是**请求形状不对**，要回 400 说清楚，而不是被
/// serde 变成 422 的裸反序列化错误。
#[derive(Deserialize)]
pub(crate) struct SandboxDesktopSizeBody {
    #[serde(rename = "conversationId")]
    conversation_id: String,
    #[serde(default)]
    width: i64,
    #[serde(default)]
    height: i64,
}

/// 端点查询的返回体（与桌面端 `get_sandbox_desktop` 同形）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SandboxDesktopView {
    /// 浏览器端没有「系统屏幕共享」退路，留空——容器端口不外露。
    url: String,
    /// 同源代理路径，前端按页面 origin 转成 `ws(s)://`。
    ws_url: Option<String>,
    /// noVNC 的 VNC 口令。VNC 认证是浏览器 ↔ 容器端到端握手，代理只转发字节，
    /// 所以口令必须交给浏览器（容器本身仍只发布在 127.0.0.1）。
    password: Option<String>,
}

/// `GET /api/sandbox/desktop?conversationId=…`
///
/// 拿不到容器、非 desktop 档位、或镜像没有 websockify（没有浏览器可用的通道）
/// 都返回 `null`——前端据此不出「桌面」标签。
pub(crate) async fn get_sandbox_desktop(
    State(state): State<ServerState>,
    Query(q): Query<SandboxDesktopQuery>,
) -> Result<Json<Option<SandboxDesktopView>>, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &q.conversation_id)?;
    let Some(endpoint) = resolve_desktop_endpoint(&state, &q.conversation_id).await else {
        return Ok(Json(None));
    };
    Ok(Json(desktop_view_for(&endpoint, &q.conversation_id)))
}

/// `GET /api/sandbox/desktop/ws?conversationId=…`（WebSocket upgrade）
///
/// 握手阶段鉴权：未登录 / 无权访问该会话直接拒绝升级，一个字节都不往容器转发。
pub(crate) async fn sandbox_desktop_ws(
    State(state): State<ServerState>,
    Query(q): Query<SandboxDesktopQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &q.conversation_id)?;
    let Some(endpoint) = resolve_desktop_endpoint(&state, &q.conversation_id).await else {
        return Ok(status_text(StatusCode::NOT_FOUND, "sandbox_desktop_unavailable"));
    };
    let Some(upstream) = endpoint.ws_url else {
        return Ok(status_text(
            StatusCode::NOT_FOUND,
            "sandbox_desktop_websockify_unavailable",
        ));
    };
    let conversation_id = q.conversation_id.trim().to_string();
    Ok(ws.on_upgrade(move |socket| {
        proxy_sandbox_ws(
            socket,
            upstream,
            conversation_id,
            WsKeepalive::from_config(),
        )
    }))
}

/// `POST /api/sandbox/desktop/active`：接管页打开/关闭时 pin / unpin。
///
/// 面板轮询走 `env_for_conversation_peek`（不刷活跃时间），所以「正在看」这件事要
/// 显式 pin，否则 30 分钟空闲回收会在用户看着画面时把容器收掉。
pub(crate) async fn set_sandbox_desktop_active(
    State(state): State<ServerState>,
    Json(body): Json<SandboxDesktopActiveBody>,
) -> Result<StatusCode, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &body.conversation_id)?;
    let id = body.conversation_id.trim();
    if id.is_empty() {
        return Err(ApiError(anyhow::anyhow!("conversationId required")));
    }
    pointer_core::env::session_env::set_pinned(id, body.active);
    Ok(StatusCode::NO_CONTENT)
}

/// 按会话解析桌面端点（只认已在跑的容器，不抢建沙箱）。
async fn resolve_desktop_endpoint(
    state: &ServerState,
    conversation_id: &str,
) -> Option<DesktopEndpoint> {
    resolve_desktop_env(state, conversation_id)
        .await?
        .desktop_endpoint()
}

/// 按会话解析容器环境（只认已在跑的容器，不抢建沙箱）。
///
/// 容器名按**会话归属 uid** 算（登录用户共用一个容器），与 `bind_workspace_env`
/// 同口径：会话行没有 uid（历史 / IM / webhook 建的会话）时退回请求身份。
async fn resolve_desktop_env(
    state: &ServerState,
    conversation_id: &str,
) -> Option<Arc<dyn Environment>> {
    let id = conversation_id.trim().to_string();
    if id.is_empty() {
        return None;
    }
    let user = stored_conversation_user_id(&id).unwrap_or_else(|| platform_session_user_id(state));
    // `docker inspect`（以及必要时收养容器）都是阻塞调用，别占 tokio worker。
    tokio::task::spawn_blocking(move || {
        let _actor = pointer_core::session_user_env::SessionUserIdGuard::enter(user.clone());
        pointer_core::env::session_env::desktop_env_for_conversation(&id, &user)
    })
    .await
    .ok()
    .flatten()
}

/// `POST /api/sandbox/desktop/clipboard`：把网页文本写进容器剪贴板。
///
/// RFB 剪贴板只有 Latin-1，中文经 `clipboardPasteFrom` 会变成 `?`；这里在容器内跑
/// `xclip`，UTF-8 原样。文本走 stdin（见 `pointer_core::env::clipboard`）。
pub(crate) async fn set_sandbox_clipboard(
    State(state): State<ServerState>,
    Json(body): Json<SandboxClipboardBody>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &body.conversation_id)?;
    let Some(env) = resolve_desktop_env(&state, &body.conversation_id).await else {
        return Ok(status_text(
            StatusCode::NOT_FOUND,
            "sandbox_desktop_unavailable",
        ));
    };
    let text = body.text;
    tokio::task::spawn_blocking(move || pointer_core::env::clipboard::write_clipboard(&*env, &text))
        .await
        .map_err(|err| ApiError(anyhow::anyhow!("sandbox clipboard write task failed: {err}")))??;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /api/sandbox/desktop/clipboard?conversationId=…`：读容器剪贴板的 UTF-8 文本。
///
/// 空剪贴板返回 `{"text": ""}`——那是正常状态，不是错误。
pub(crate) async fn get_sandbox_clipboard(
    State(state): State<ServerState>,
    Query(q): Query<SandboxDesktopQuery>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &q.conversation_id)?;
    let Some(env) = resolve_desktop_env(&state, &q.conversation_id).await else {
        return Ok(status_text(
            StatusCode::NOT_FOUND,
            "sandbox_desktop_unavailable",
        ));
    };
    let text =
        tokio::task::spawn_blocking(move || pointer_core::env::clipboard::read_clipboard(&*env))
            .await
            .map_err(|err| ApiError(anyhow::anyhow!("sandbox clipboard read task failed: {err}")))??;
    Ok(Json(SandboxClipboardView { text }).into_response())
}

/// `POST /api/sandbox/desktop/size`：显式设置容器桌面分辨率。
///
/// **网页接管面板不再调用它**（桌面固定 1920×1080，面板只等比缩放）；保留给运维脚本
/// 和将来的「手动切分辨率」。参数是目标分辨率（CSS / 物理像素都行，服务端会钳制）。
///
/// 目标尺寸 → 容器内 `xrandr --fb WxH`，x11vnc（`-xrandr`）把新尺寸广播给 noVNC，
/// 画面 1:1 铺满面板。客户端发 SetDesktopSize 在 Xvfb 上走不通（只有一个模式，
/// x11vnc 回 `resize prohibited`），所以改尺寸由服务端做，见
/// `pointer_core::env::desktop_size`。
///
/// 幂等：同一尺寸重复请求直接 204，不重复执行（见 `desktop_size::resize`）。
/// 鉴权与其它桌面接口同一口径：登录 + 会话归属，尺寸只落在调用者自己的容器里。
pub(crate) async fn set_sandbox_desktop_size(
    State(state): State<ServerState>,
    Json(body): Json<SandboxDesktopSizeBody>,
) -> Result<Response, ApiError> {
    require_platform_access(&state)?;
    require_conversation_access(&state, &body.conversation_id)?;
    // 钳制在服务端做：前端传的是布局尺寸，可能比 Xvfb 上限大，也可能是 0×0（塌陷）。
    let Some((width, height)) = pointer_core::env::desktop_size::clamp_size(body.width, body.height)
    else {
        return Ok(status_text(
            StatusCode::BAD_REQUEST,
            &format!(
                "invalid desktop size {}x{} (width/height must be positive)",
                body.width, body.height
            ),
        ));
    };
    let Some(env) = resolve_desktop_env(&state, &body.conversation_id).await else {
        return Ok(status_text(
            StatusCode::NOT_FOUND,
            "sandbox_desktop_unavailable",
        ));
    };
    match tokio::task::spawn_blocking(move || {
        pointer_core::env::desktop_size::resize(&*env, width, height)
    })
    .await
    {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT.into_response()),
        // 容器在、但 xrandr 失败（X 没起来 / 尺寸超上限）：把 xrandr 自己的话带出去，
        // 不要 500 裸错——前端只 warn，但日志里得能看出是哪一步挂了。
        Ok(Err(err)) => Ok(status_text(
            StatusCode::BAD_GATEWAY,
            &format!("sandbox_desktop_resize_failed: {err:#}"),
        )),
        Err(err) => Err(ApiError(anyhow::anyhow!(
            "sandbox desktop resize task failed: {err}"
        ))),
    }
}

/// 把容器端点改写成浏览器可用的形态：ws 走同源代理，端口只留在服务端。
fn desktop_view_for(
    endpoint: &DesktopEndpoint,
    conversation_id: &str,
) -> Option<SandboxDesktopView> {
    // 老镜像没有 websockify：浏览器没有可用的接管通道，当作「没有桌面」。
    if endpoint.ws_url.is_none() {
        return None;
    }
    Some(SandboxDesktopView {
        url: String::new(),
        ws_url: Some(format!(
            "{DESKTOP_WS_PATH}?conversationId={}",
            urlencoding::encode(conversation_id)
        )),
        password: endpoint.password.clone(),
    })
}

fn status_text(status: StatusCode, message: &str) -> Response {
    (status, message.to_string()).into_response()
}

/// 连上游并双向转发，直到任一方向断开。
async fn proxy_sandbox_ws(
    client: WebSocket,
    upstream_url: String,
    conversation_id: String,
    keepalive: WsKeepalive,
) {
    let upstream = match tokio_tungstenite::connect_async(upstream_url.as_str()).await {
        Ok((stream, _response)) => stream,
        Err(err) => {
            log::warn!("sandbox desktop proxy: 连接上游失败 url={upstream_url}: {err:#}");
            let mut client = client;
            let _ = client.send(Message::Close(None)).await;
            return;
        }
    };
    pump_frames(client, upstream, conversation_id, keepalive).await;
}

/// 保活参数：`ping_every` 为 `None` 时**整条保活链路关闭**（不发 Ping、也不做空闲判死）。
///
/// 为什么两个开关绑在一起：只发 Ping 不判死，静默死连接会一直挂着；只判死不发 Ping，
/// noVNC 空闲时本来就不发帧，60 秒后必然被自己掐断。所以 `desktop_ws_keepalive_secs = 0`
/// 表示「退回老的纯转发」，而不是半开。
#[derive(Debug, Clone, Copy)]
struct WsKeepalive {
    /// 每这么久向浏览器发一次 `Ping`。
    ping_every: Option<Duration>,
    /// 这么久没收到任何帧就判定对端已消失（只在 `ping_every` 有值且连接回过
    /// 至少一次 `Pong` 时生效）。
    idle_close: Option<Duration>,
}

impl WsKeepalive {
    fn from_config() -> Self {
        let tuning = pointer_core::server_config::desktop_tuning();
        if tuning.ws_keepalive_secs == 0 {
            return Self {
                ping_every: None,
                idle_close: None,
            };
        }
        Self {
            ping_every: Some(Duration::from_secs(tuning.ws_keepalive_secs)),
            idle_close: Some(Duration::from_secs(tuning.ws_idle_close_secs)),
        }
    }
}

/// 帧泵：两个方向各转发一次就写一次，不缓存、不攒整段。
///
/// 任一方向断开（对端关闭、读错误、写错误）都会跳出循环并把**另一侧**也关掉：
/// 半开连接会让 noVNC 一直停在「已连接」却收不到画面。
///
/// 保活（防反代掐断）：用户不动鼠标、画面不变时双向都是零字节，nginx 的
/// `proxy_read_timeout`（默认 60s）/ 云 LB 会把连接回收掉。所以每 `ping_every`
/// 主动发一个 `Ping`，浏览器（JS `WebSocket`）会自动回 `Pong`——那一个 `Pong` 就是
/// 「这条连接还活着」的凭证。
///
/// 判死用的是**收不到 `Pong`** 而不是「发送失败」：断网 / 合盖时本地 `send` 照样成功
/// （进内核缓冲），只有等回包才能发现对端已经不在了。
///
/// 但只在**这条连接回过至少一次 `Pong`** 之后才启用空闲判死：有些反代 / 云 LB 会
/// 自己消化控制帧（Ping/Pong 到不了两端），或者浏览器侧不按 RFC 回 Pong；这时
/// 「收不到 Pong」不能说明对端死了，按空闲关会把正常连接每分钟掐一次。没回过
/// Pong 的连接只保留 `Ping` 防反代回收，断开清理交给读结束 / 写失败 / Close。
///
/// 所有退出路径都在这里收口：断开即清掉接管页的 pin，否则浏览器直接关标签页时
/// 容器会一直停在「接管页开着」这条保留规则上，永不回收。
async fn pump_frames(
    client: WebSocket,
    upstream: UpstreamWs,
    conversation_id: String,
    keepalive: WsKeepalive,
) {
    let mut client = client;
    let mut upstream = upstream;
    // 最后一次**收到**任何帧（含 Pong / 客户端消息）的时刻。初始值取连接建立时刻：
    // 连上就静默也算空闲，但至少给满一个 idle 窗口。
    let mut last_rx = tokio::time::Instant::now();
    let mut ping_at = keepalive.ping_every.map(|every| last_rx + every);
    // 只有收到过 Pong 才证明「这条链路上的 Pong 能回来」；否则空闲判死会把
    // 正常但 Pong 被中间层吃掉的连接按周期掐断。
    let mut pong_seen = false;
    let mut idle_timeout = false;
    loop {
        let ping_deadline = ping_at;
        let idle_deadline = keepalive
            .idle_close
            .filter(|_| pong_seen)
            .map(|idle| last_rx + idle);
        // 两个定时分支都做成「到点就完成」的 future；没开保活时给一个永不完成的。
        let ping_tick = async move {
            if let Some(deadline) = ping_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let idle_tick = async move {
            if let Some(deadline) = idle_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            inbound = client.recv() => {
                let Some(inbound) = inbound else { break };
                let Ok(message) = inbound else { break };
                last_rx = tokio::time::Instant::now();
                if matches!(message, Message::Pong(_)) {
                    pong_seen = true;
                }
                let closing = matches!(message, Message::Close(_));
                if let Some(frame) = to_upstream(message) {
                    if upstream.send(frame).await.is_err() {
                        break;
                    }
                }
                if closing {
                    break;
                }
            }
            outbound = upstream.next() => {
                let Some(outbound) = outbound else { break };
                let Ok(message) = outbound else { break };
                let closing = matches!(message, TsMessage::Close(_));
                if let Some(frame) = to_client(message) {
                    if client.send(frame).await.is_err() {
                        break;
                    }
                }
                if closing {
                    break;
                }
            }
            _ = ping_tick => {
                if client.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
                ping_at = keepalive.ping_every.map(|every| tokio::time::Instant::now() + every);
            }
            _ = idle_tick => {
                log::info!(
                    "sandbox desktop proxy: 空闲超时，关闭连接 conversation={conversation_id}"
                );
                idle_timeout = true;
                break;
            }
        }
    }
    if idle_timeout {
        // 对端已经不在了，给浏览器一个明确的关闭码，别让它以为只是网络抖动。
        let _ = client
            .send(Message::Close(Some(CloseFrame {
                code: 1001,
                reason: "idle timeout".into(),
            })))
            .await;
    } else {
        // 双向都收尾（幂等：已经关掉的一侧返回错误，忽略即可）。
        let _ = client.send(Message::Close(None)).await;
    }
    let _ = upstream.close(None).await;
    // 断开即 unpin：浏览器关标签页 / 断网 / 合盖时前端发不出 `active=false`，
    // 这里补上那一次，容器立刻回到正常回收轨道（回收仍按原有规则，不引入新时机）。
    pointer_core::env::session_env::set_pinned(&conversation_id, false);
}

fn to_upstream(message: Message) -> Option<TsMessage> {
    Some(match message {
        Message::Text(text) => TsMessage::Text(text),
        Message::Binary(data) => TsMessage::Binary(data),
        Message::Ping(payload) => TsMessage::Ping(payload),
        Message::Pong(payload) => TsMessage::Pong(payload),
        Message::Close(frame) => TsMessage::Close(frame.map(|frame| TsCloseFrame {
            code: TsCloseCode::from(frame.code),
            reason: frame.reason,
        })),
    })
}

fn to_client(message: TsMessage) -> Option<Message> {
    Some(match message {
        TsMessage::Text(text) => Message::Text(text),
        TsMessage::Binary(data) => Message::Binary(data),
        TsMessage::Ping(payload) => Message::Ping(payload),
        TsMessage::Pong(payload) => Message::Pong(payload),
        TsMessage::Close(frame) => Message::Close(frame.map(|frame| CloseFrame {
            code: frame.code.into(),
            reason: frame.reason,
        })),
        // 底层帧（tungstenite 内部用），代理层不转发。
        TsMessage::Frame(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn endpoint(ws_url: Option<&str>) -> DesktopEndpoint {
        DesktopEndpoint {
            vnc_url: "vnc://127.0.0.1:5901".to_string(),
            ws_url: ws_url.map(str::to_string),
            password: Some("abcd2345".to_string()),
        }
    }

    /// 浏览器拿到的必须是同源代理路径：既不能带容器端口，也要带上会话 id。
    #[test]
    fn desktop_view_rewrites_ws_to_same_origin_proxy() {
        let view = desktop_view_for(&endpoint(Some("ws://127.0.0.1:6081/websockify")), "conv 1")
            .expect("websockify 存在时应有端点");
        let ws_url = view.ws_url.expect("ws url");
        assert_eq!(ws_url, "/api/sandbox/desktop/ws?conversationId=conv%201");
        assert!(!ws_url.contains("6081"), "容器端口不外露: {ws_url}");
        assert_eq!(view.url, "", "浏览器端没有系统屏幕共享退路");
        assert_eq!(view.password.as_deref(), Some("abcd2345"));
    }

    /// 镜像没有 websockify → 没有浏览器可用的通道 → 当作「没有桌面」。
    #[test]
    fn desktop_view_is_none_without_websockify() {
        assert!(desktop_view_for(&endpoint(None), "conv-1").is_none());
    }

    /// 鉴权必须留在 handler 里，且登录校验排在归属校验之前。
    ///
    /// handler 需要完整 `ServerState`（dispatcher / gateway / 会话存储 / 登录态），
    /// 单测里搭不出来；这里锁的是「守卫存在且顺序正确」——新增路由漏掉
    /// `require_platform_access` 会立刻失败。
    #[test]
    fn routes_guard_login_before_ownership() {
        let source = include_str!("sandbox_desktop.rs");
        for handler in [
            "get_sandbox_desktop",
            "sandbox_desktop_ws",
            "set_sandbox_desktop_active",
            "set_sandbox_clipboard",
            "get_sandbox_clipboard",
            "set_sandbox_desktop_size",
        ] {
            let marker = format!("async fn {handler}(");
            let start = source
                .find(&marker)
                .unwrap_or_else(|| panic!("{handler} 不在 sandbox_desktop.rs 里了"));
            let body_start = start
                + source[start..]
                    .find("{\n")
                    .unwrap_or_else(|| panic!("{handler} 找不到函数体"));
            let body = &source[body_start..];
            let body_end = body.find("\n}\n").map(|end| end + 3).unwrap_or(body.len());
            let body = &body[..body_end];
            let guard = body
                .find("require_platform_access(&state)?")
                .unwrap_or_else(|| panic!("{handler} 缺少 require_platform_access(&state)?"));
            let ownership = body
                .find("require_conversation_access(")
                .unwrap_or_else(|| panic!("{handler} 缺少 require_conversation_access("));
            assert!(
                guard < ownership,
                "{handler}: 登录校验必须排在归属校验之前"
            );
        }
    }

    /// 帧转换不能丢字段：二进制 / 文本 / 关闭码与原因都要原样过去。
    #[test]
    fn frames_round_trip_between_the_two_message_types() {
        let binary = to_upstream(Message::Binary(vec![1, 2, 3])).expect("binary");
        assert_eq!(binary, TsMessage::Binary(vec![1, 2, 3]));
        assert_eq!(
            to_client(TsMessage::Binary(vec![1, 2, 3])),
            Some(Message::Binary(vec![1, 2, 3]))
        );

        let close = to_upstream(Message::Close(Some(CloseFrame {
            code: 1000,
            reason: "bye".into(),
        })))
        .expect("close");
        let TsMessage::Close(Some(frame)) = close else {
            panic!("应为关闭帧");
        };
        assert_eq!(u16::from(frame.code), 1000);
        assert_eq!(frame.reason, "bye");

        let back = to_client(TsMessage::Close(Some(TsCloseFrame {
            code: TsCloseCode::Normal,
            reason: "bye".into(),
        })))
        .expect("close");
        let Message::Close(Some(frame)) = back else {
            panic!("应为关闭帧");
        };
        assert_eq!(frame.code, 1000);
        assert_eq!(frame.reason, "bye");
    }

    #[derive(Deserialize)]
    struct ProxyQuery {
        upstream: String,
        conversation: String,
        /// 保活间隔 / 空闲判死（毫秒）。0 = 关闭保活。
        ping_ms: u64,
        idle_ms: u64,
    }

    /// 起一个本地上游 WS：`echo` 为真就原样回帧，为假就只挂着收帧。
    /// 上游收到关闭帧时通过返回的 receiver 通知（用来断言代理真的断了）。
    async fn spawn_upstream(echo: bool) -> (std::net::SocketAddr, tokio::sync::mpsc::Receiver<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind upstream");
        let addr = listener.local_addr().expect("upstream addr");
        let (close_tx, close_rx) = tokio::sync::mpsc::channel::<()>(1);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept upstream");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept ws");
            while let Some(Ok(message)) = ws.next().await {
                if matches!(message, TsMessage::Close(_)) {
                    let _ = close_tx.send(()).await;
                    break;
                }
                if echo {
                    ws.send(message).await.expect("echo");
                }
            }
        });
        (addr, close_rx)
    }

    /// 起一个跑在临时端口上的代理（不依赖 `ServerState`，鉴权由上面的源码扫描锁）。
    async fn spawn_proxy() -> String {
        let app = axum::Router::new().route(
            "/proxy",
            axum::routing::get(
                |ws: WebSocketUpgrade, Query(q): Query<ProxyQuery>| async move {
                    let keepalive = if q.ping_ms == 0 {
                        WsKeepalive {
                            ping_every: None,
                            idle_close: None,
                        }
                    } else {
                        WsKeepalive {
                            ping_every: Some(Duration::from_millis(q.ping_ms)),
                            idle_close: Some(Duration::from_millis(q.idle_ms)),
                        }
                    };
                    ws.on_upgrade(move |socket| {
                        proxy_sandbox_ws(socket, q.upstream, q.conversation, keepalive)
                    })
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind proxy");
        let addr = listener.local_addr().expect("proxy addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("ws://{addr}/proxy")
    }

    fn proxy_url(
        proxy: &str,
        upstream: std::net::SocketAddr,
        conv: &str,
        ping_ms: u64,
        idle_ms: u64,
    ) -> String {
        let upstream_url = format!("ws://{upstream}/websockify");
        let upstream_url = urlencoding::encode(&upstream_url);
        format!(
            "{proxy}?upstream={upstream_url}&conversation={conv}&ping_ms={ping_ms}&idle_ms={idle_ms}"
        )
    }

    /// 端到端：真实 WS 升级 → 转发一帧 → 关闭传播到上游（不留半开连接）。
    ///
    /// 上游用本地 echo 服务，不碰 docker；代理跑在临时 axum app 上，
    /// 不依赖 `ServerState`（鉴权由上面的源码扫描锁）。
    #[tokio::test]
    async fn proxy_forwards_a_frame_and_propagates_close() {
        let (upstream_addr, mut close_rx) = spawn_upstream(true).await;
        let proxy = spawn_proxy().await;

        let conv = "conv-close-propagation";
        pointer_core::env::session_env::set_pinned(conv, true);
        let url = proxy_url(&proxy, upstream_addr, conv, 0, 0);
        let (mut client, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect proxy");

        client
            .send(TsMessage::Binary(vec![7, 8, 9]))
            .await
            .expect("send frame");
        let echoed = tokio::time::timeout(Duration::from_secs(5), client.next())
            .await
            .expect("echo timeout")
            .expect("echo stream ended")
            .expect("echo error");
        assert_eq!(echoed, TsMessage::Binary(vec![7, 8, 9]));

        client.close(None).await.expect("client close");
        tokio::time::timeout(Duration::from_secs(5), close_rx.recv())
            .await
            .expect("上游应收到关闭帧，不能留半开连接")
            .expect("close signal");
        // 正常 Close 也是退出路径：pin 必须清掉，否则容器永远不回收。
        assert!(
            !pointer_core::env::session_env::is_pinned(conv),
            "WS 断开后接管页的 pin 要清掉"
        );
    }

    /// 先回过一次 Pong（链路正常），之后对端消失（不再读帧、不再回 Pong）→
    /// 超过空闲阈值后连接被关闭，pin 被清。
    ///
    /// 假客户端读帧时 tungstenite 会自动回 Pong，一读就「活着」了；所以先读一次
    /// 证明 Pong 链路通，之后停读模拟断网 / 合盖。判据是「收不到 Pong」，
    /// 不是「发送失败」——断网时 send 照样成功。
    #[tokio::test]
    async fn client_that_stops_ponging_is_closed_after_idle_and_pin_cleared() {
        let (upstream_addr, mut close_rx) = spawn_upstream(false).await;
        let proxy = spawn_proxy().await;

        let conv = "conv-idle-timeout";
        pointer_core::env::session_env::set_pinned(conv, true);
        let url = proxy_url(&proxy, upstream_addr, conv, 50, 150);
        let (mut client, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect proxy");

        // 先读到一个 Ping 并回 Pong，让代理确认这条链路能收到 Pong。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let frame = tokio::time::timeout_at(deadline, client.next())
                .await
                .expect("等待 Ping 超时")
                .expect("流结束")
                .expect("帧错误");
            let _ = client.flush().await;
            if matches!(frame, TsMessage::Ping(_)) {
                break;
            }
        }

        // 之后不再读：Ping 进内核缓冲，没有 Pong 回来。
        let closed = tokio::time::timeout(Duration::from_secs(5), close_rx.recv()).await;
        assert!(
            closed.is_ok() && closed.unwrap().is_some(),
            "回过 Pong 后静默的连接应在空闲阈值后被关闭（上游应收到关闭帧）"
        );
        assert!(
            !pointer_core::env::session_env::is_pinned(conv),
            "空闲判死后接管页的 pin 要清掉"
        );
        drop(client);
    }

    /// 从没回过 Pong 的连接（反代 / 云 LB 吃掉控制帧）→ 不能按空闲误杀，pin 保留；
    /// 真正断开（读结束）时仍要清 pin。
    #[tokio::test]
    async fn client_that_never_pongs_is_not_idle_closed() {
        let (upstream_addr, mut close_rx) = spawn_upstream(false).await;
        let proxy = spawn_proxy().await;

        let conv = "conv-no-pong";
        pointer_core::env::session_env::set_pinned(conv, true);
        let url = proxy_url(&proxy, upstream_addr, conv, 50, 150);
        let (client, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect proxy");

        // 不读帧 → 永远不会回 Pong。跑 4 个空闲窗口，不能被判死。
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(
            close_rx.try_recv().is_err(),
            "从未回过 Pong 的连接不该被空闲判死"
        );
        assert!(
            pointer_core::env::session_env::is_pinned(conv),
            "未判死前 pin 应保留"
        );

        // 真正断开（drop → 读结束）仍要走清理路径。
        drop(client);
        tokio::time::timeout(Duration::from_secs(5), close_rx.recv())
            .await
            .expect("断开后上游应收到关闭帧")
            .expect("close signal");
        assert!(
            !pointer_core::env::session_env::is_pinned(conv),
            "断开后接管页的 pin 要清掉"
        );
    }

    /// 会回 Pong 的客户端（读帧即自动回 Pong）→ 不被关闭，pin 持续有效。
    #[tokio::test]
    async fn client_answering_pings_stays_connected_and_pin_survives() {
        let (upstream_addr, mut close_rx) = spawn_upstream(true).await;
        let proxy = spawn_proxy().await;

        let conv = "conv-keepalive";
        pointer_core::env::session_env::set_pinned(conv, true);
        let url = proxy_url(&proxy, upstream_addr, conv, 50, 150);
        let (mut client, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect proxy");

        // 跑 4 个空闲窗口（远超 idle 150ms）：期间一直读帧，Ping 自动换 Pong。
        let deadline = tokio::time::Instant::now() + Duration::from_millis(700);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(30), client.next()).await {
                // 读帧时 tungstenite 会把 Pong 排进发送队列；这里显式 flush，
                // 保证 Pong 真的回到代理（测试不靠「可能发生的隐式 flush」）。
                Ok(Some(Ok(_frame))) => {
                    let _ = client.flush().await;
                }
                Ok(Some(Err(err))) => panic!("连接被断开: {err}"),
                Ok(None) => panic!("连接被关闭"),
                Err(_) => {}
            }
        }
        assert!(
            close_rx.try_recv().is_err(),
            "会回 Pong 的连接不该被空闲判死"
        );
        assert!(
            pointer_core::env::session_env::is_pinned(conv),
            "pin 只有显式 unpin 才解除，回 Pong 的连接期间应一直有效"
        );

        // 连接仍可用：还能正常转发
        client
            .send(TsMessage::Binary(vec![1, 1, 1]))
            .await
            .expect("send frame");
        // 保活还在跑（50ms 一个 Ping），回显之前可能先收到 Ping/Pong 控制帧：
        // 跳过它们再取 Binary，否则这条用例会随调度抖动偶发失败。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let echoed = loop {
            let frame = tokio::time::timeout_at(deadline, client.next())
                .await
                .expect("echo timeout")
                .expect("echo stream ended")
                .expect("echo error");
            let _ = client.flush().await;
            let is_echo = matches!(&frame, TsMessage::Binary(bytes) if bytes == &vec![1u8, 1, 1]);
            if is_echo {
                break frame;
            }
            match &frame {
                TsMessage::Ping(_) | TsMessage::Pong(_) => continue,
                other => panic!("回显前收到意外帧: {other:?}"),
            }
        };
        assert_eq!(echoed, TsMessage::Binary(vec![1, 1, 1]));

        pointer_core::env::session_env::set_pinned(conv, false);
    }
}
