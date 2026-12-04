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
//! 4. `POST /api/sandbox/desktop/size` 在容器内跑 `xrandr --fb WxH`，让远端桌面跟着
//!    面板尺寸变（x11vnc 的 `-xrandr` 会把新尺寸广播给 noVNC）。
//!
//! 鉴权与工作区面板同一口径：`require_platform_access`（登录 + 允许名单）+
//! `require_conversation_access`（会话归属，管理员可跨会话）。升级握手在
//! `web_session_middleware` 之后，所以 cookie `pointer_web_session` 已经解析成
//! 请求身份；代理任务本身不再持有身份（升级前就把上游地址定下来了）。

use std::sync::Arc;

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
    Ok(ws.on_upgrade(move |socket| proxy_sandbox_ws(socket, upstream)))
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

/// `POST /api/sandbox/desktop/size`：把容器桌面改成面板尺寸。
///
/// 面板尺寸 → 容器内 `xrandr --fb WxH`，x11vnc（`-xrandr`）把新尺寸广播给 noVNC，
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
async fn proxy_sandbox_ws(client: WebSocket, upstream_url: String) {
    let upstream = match tokio_tungstenite::connect_async(upstream_url.as_str()).await {
        Ok((stream, _response)) => stream,
        Err(err) => {
            log::warn!("sandbox desktop proxy: 连接上游失败 url={upstream_url}: {err:#}");
            let mut client = client;
            let _ = client.send(Message::Close(None)).await;
            return;
        }
    };
    pump_frames(client, upstream).await;
}

/// 帧泵：两个方向各转发一次就写一次，不缓存、不攒整段。
///
/// 任一方向断开（对端关闭、读错误、写错误）都会跳出循环并把**另一侧**也关掉：
/// 半开连接会让 noVNC 一直停在「已连接」却收不到画面。
async fn pump_frames(client: WebSocket, upstream: UpstreamWs) {
    let mut client = client;
    let mut upstream = upstream;
    loop {
        tokio::select! {
            inbound = client.recv() => {
                let Some(inbound) = inbound else { break };
                let Ok(message) = inbound else { break };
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
        }
    }
    // 双向都收尾（幂等：已经关掉的一侧返回错误，忽略即可）。
    let _ = client.send(Message::Close(None)).await;
    let _ = upstream.close(None).await;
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
    }

    /// 端到端：真实 WS 升级 → 转发一帧 → 关闭传播到上游（不留半开连接）。
    ///
    /// 上游用本地 echo 服务，不碰 docker；代理跑在临时 axum app 上，
    /// 不依赖 `ServerState`（鉴权由上面的源码扫描锁）。
    #[tokio::test]
    async fn proxy_forwards_a_frame_and_propagates_close() {
        let echo_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind echo");
        let echo_addr = echo_listener.local_addr().expect("echo addr");
        let (close_tx, mut close_rx) = tokio::sync::mpsc::channel::<()>(1);
        tokio::spawn(async move {
            let (stream, _) = echo_listener.accept().await.expect("accept echo");
            let mut ws = tokio_tungstenite::accept_async(stream)
                .await
                .expect("accept ws");
            while let Some(Ok(message)) = ws.next().await {
                if matches!(message, TsMessage::Close(_)) {
                    let _ = close_tx.send(()).await;
                    break;
                }
                ws.send(message).await.expect("echo");
            }
        });

        let app = axum::Router::new().route(
            "/proxy",
            axum::routing::get(
                |ws: WebSocketUpgrade, Query(q): Query<ProxyQuery>| async move {
                    ws.on_upgrade(move |socket| proxy_sandbox_ws(socket, q.upstream))
                },
            ),
        );
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind proxy");
        let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
        tokio::spawn(async move {
            let _ = axum::serve(proxy_listener, app).await;
        });

        let upstream_url = format!("ws://{echo_addr}/websockify");
        let upstream = urlencoding::encode(&upstream_url);
        let url = format!("ws://{proxy_addr}/proxy?upstream={upstream}");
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
    }
}
