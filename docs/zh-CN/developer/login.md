# 登录总览：六种登录方式

[English](../../en/developer/login.md) | 简体中文

这一页把 `pointer-server` 支持的六种登录方式放在一起：谁发起、浏览器去哪、身份从哪来、失败时浏览器看到什么码。
配置字段的完整清单在 [`standalone-deployment.md`](standalone-deployment.md) 的 `[auth.providers.<id>]` 一节；
这一页只讲**流程与判定顺序**，字段只列流程相关的。

登录方式全部来自 provider 注册表（`[auth.providers.<id>]`）：登录页不写死入口，按 `GET /api/auth/providers` 的返回渲染。
部署模式决定默认注入哪一个 —— `standalone` 注入 `local_password`，`managed` 注入 `platform`；配置文件里的同名条目覆盖注入值，`enabled = false` 则移除。

## 一、总览

### 能力矩阵

| `kind` | 谁发起 | 浏览器是否离开 Pointer | 身份来源 | 典型场景 | 对接文档 |
|--------|--------|------------------------|----------|----------|----------|
| `platform` | 登录页点「平台账号」，服务端把浏览器交给控制面 | 是，跳控制面 `/oauth/authorize` | 控制面会话票里的 user id | 官网 / 云电脑 / managed 部署 | 无 |
| `oidc` | 登录页，`POST /api/auth/login/start` | 是，跳 IdP | ID token 的 `subject_path`（默认 `/sub`） | 有 discovery 的企业统一身份 | [OAuth2 / OIDC 对接](login-oauth-integration.md) |
| `oauth2_userinfo` | 登录页，`POST /api/auth/login/start` | 是，跳 `authorize.url` | userinfo 响应的 `subject_path` | 只有 authorize / token / userinfo 三段端点的 IdP，如钉钉 | [OAuth2 / OIDC 对接](login-oauth-integration.md) |
| `local_password` | 登录页表单，直接 `POST /api/auth/login/finish` | 否 | 固定 `local-admin` | 独立部署的运维备用入口 | 无 |
| `token_lookup` | 第三方门户，直接把浏览器打到回调地址 | 是，认证在门户侧完成 | 票里的 `sub`，或换票响应的 `subject_path` | 门户单点、第三方平台带票跳转 | [带票跳转对接](login-ticket-integration.md) |
| `platform`（桌面 loopback） | 桌面客户端 | 是，系统浏览器跳控制面 | 控制面 user id，落在本机 `auth.dat` | Tauri 桌面 App 登录 | 无 |

前五行是 provider `kind`，第六行是 `platform` 的桌面形态：它不走浏览器会话 Cookie，而是本机 loopback 回调 + 本地凭证文件。
`token_lookup` 永远不是登录页的主入口（`primary_provider_id` 把它排除，前端也不渲染它）。

### 端点一览

| 方法 / 路径 | 作用 | 备注 |
|-------------|------|------|
| `GET /api/auth/mode` | 部署模式 | `{"mode":"standalone"}` 或 `{"mode":"platform"}` |
| `GET /api/auth/providers` | 登录页要渲染的入口 | `[{id, display_name, kind, icon, primary}]`，按 id 排序 |
| `POST /api/auth/login/start?provider=<id>` | 发起登录 | 重定向类返回 `{authorize_url}` 并下发 `pointer_oauth_state`；`local_password` 只发验证码；`token_lookup` 拒绝 |
| `POST /api/auth/login/finish?provider=<id>` | 提交账号密码 | 只有 `local_password` 接受 body，其余 kind 一律拒绝 |
| `GET /api/auth/callback/:provider` | 统一回调 | provider 没配 `callback_path` 时走这条 |
| `GET /api/auth/oauth/callback` | `platform` 的默认回调 | `PLATFORM_CALLBACK_PATH`，为兼容控制面的 allowlist 而保留 |
| `POST /api/auth/logout` | 退出 | `204`，清 Cookie 与内存会话 |
| `POST /api/auth/refresh` | 刷新并回传会话视图 | 返回 `PlatformSessionView` |

`callback_path` 与统一路径不同的 provider 会在启动时单独注册路由；两个 provider 配到同一个回调路径会**启动失败**，不是运行时二选一。

回调的成功与失败都是 **307**（`Redirect::temporary`）：成功落到 `/?auth=success`，失败落到 `/?platform_login_error=<code>`。
浏览器只拿到码，不带任何上游文案；细节只写服务端日志。

## 二、场景 1：`platform`（官网 / 云电脑）

**适用场景**：managed 部署，用户身份由控制面（官网、云电脑）维护。服务端是**公共客户端**：用 PKCE，没有 `client_secret`。

```mermaid
sequenceDiagram
    autonumber
    participant B as "浏览器 / SPA"
    participant S as "pointer-server"
    participant C as "控制面"
    B->>S: POST /api/auth/login/start?provider=platform
    S->>S: 生成 PKCE 与 state，记 pending 600 秒
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>C: 跳 {api_base}/oauth/authorize?client_id=pointer-server&code_challenge_method=S256
    C->>C: 用户登录并同意授权
    C-->>B: 302 {public_url}/api/auth/oauth/callback?code=…&state=…
    B->>S: GET /api/auth/oauth/callback?code=…&state=…
    S->>S: 比对 state Cookie 与 query，一次性取出 pending
    S->>C: POST {api_base}/auth/app/token，grant_type=authorization_code
    C-->>S: access_token + refresh_token + 用户信息
    S->>S: set_session，issue_session 写 web_sessions
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
    B->>S: POST /api/auth/refresh，SPA 读到 auth=success 后触发
    S-->>B: PlatformSessionView
```

### 细节

| 项 | 取值 / 行为 |
|----|-------------|
| `login/start` 返回 | `{ "authorize_url": "…" }`，同时下发 `pointer_oauth_state`（HttpOnly、SameSite=Lax，`OAUTH_PENDING_TTL` = 600 秒） |
| 授权 URL | `{POINTER_API_BASE}/oauth/authorize?client_id=<id>&redirect_uri=<urlencoded>&code_challenge=<S256>&code_challenge_method=S256&state=<state>` |
| `client_id` | 服务端用 `POINTER_OAUTH_CLIENT_ID`，默认 `pointer-server`；桌面是 `pointer-desktop`。两者 redirect_uri 规则不同，**换码时必须用发起时的同一个 id** |
| `redirect_uri` | `{public_url}{callback_path}`，`callback_path` 默认 `/api/auth/oauth/callback` |
| state 绑定 | 两道都要过：`pointer_oauth_state` Cookie 与 query 的 `state` 一致，且内存 `auth_pending` 里有这条记录（按 `state` + provider id 取出并立即删除） |
| 换码请求 | `POST {api_base}/auth/app/token`，JSON：`grant_type` = `authorization_code`、`client_id`、`code`、`code_verifier`、`redirect_uri`、`client_env` |
| 刷新 | `POST /api/auth/refresh` → 服务端 `refresh_if_needed()`：access token 提前 300 秒视为过期；同端点发 `grant_type` = `refresh_token`、`client_id`、`refresh_token` |
| 刷新失败分类 | `401` / `403` / `invalid_refresh_token` 判为真失效；`408` / `429` / `5xx` 与无状态码的传输错误判为瞬时失败，按 1 次立即 + 3 次重试（800ms → 2s → 4s）退避，详见 [`platform-auth-refresh-errors.md`](platform-auth-refresh-errors.md) |
| 退出 | `POST /api/auth/logout` → `204`，清 `pointer_web_session` 并删除内存会话（控制面侧的会话不在这里回收） |
| 会话 Cookie | `pointer_web_session`，`Path=/; HttpOnly; SameSite=Lax; Max-Age=30 天`；`public_url` 是 `https://` 时加 `Secure` |

### 失败

| 码 | 触发条件 |
|----|----------|
| `missing_code` | 回调里没有 `code` |
| `invalid_state` | Cookie 缺失 / 与 query 不一致 / 内存里没有这条 pending（过期、已兑换、进程重启、落到别的实例） |
| `exchange_failed` | 换码请求失败（授权码无效、client 不匹配等） |
| `server_access_denied` | 身份拿到但不在 `allowed_user_ids` 里 |
| `provider_disabled` / `unknown_provider` | 回调打到一个被停用或不存在的 provider |
| `upstream_error` | 换码期间网络 / DNS / 超时 |
| `password_login_required` | 用 `login/finish` 提交凭据给重定向类 provider；`login/start` 阶段没有 `public_url` 则是 500 纯文本 |

## 三、场景 2：`token_lookup`（第三方平台带票跳转）

**适用场景**：用户在第三方门户里已经完成认证，门户用一张短时票把浏览器送到 Pointer。
Pointer 不发起登录、不渲染按钮，只在回调地址上把票换成会话。两种形态**互斥**，由配置决定走哪一种。
给对接方看的完整契约（票格式、换票接口要求、错误码与联调清单）见 [login-ticket-integration.md](login-ticket-integration.md)。

### 3.1 签名票（`signing.secret`）

```mermaid
sequenceDiagram
    autonumber
    participant B as "浏览器"
    participant P as "第三方门户"
    participant S as "pointer-server"
    B->>P: 用户已在门户登录
    P->>P: 用共享密钥签 HS256 短时票
    P-->>B: 302 {public_url}/api/auth/callback/portal?ticket=<jwt>
    B->>S: GET /api/auth/callback/portal?ticket=<jwt>
    S->>S: 本地验签，不调用门户
    S->>S: 校验 sub / exp / iat / aud / jti
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### 3.2 换票（`lookup.url`）

```mermaid
sequenceDiagram
    autonumber
    participant B as "浏览器"
    participant P as "第三方门户"
    participant S as "pointer-server"
    B->>P: 用户已在门户登录
    P-->>B: 302 {public_url}/api/auth/callback/portal?ticket=<opaque>
    B->>S: GET /api/auth/callback/portal?ticket=<opaque>
    S->>P: 调用 lookup.url，param=ticket
    P-->>S: 2xx + JSON 身份对象
    S->>S: 受限指针取 sub / exp / iat，做防重放
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### 细节

| 项 | 取值 / 行为 |
|----|-------------|
| 入口 URL | `GET {public_url}{callback_path}?{ticket_param}={ticket}`；`callback_path` 默认 `/api/auth/callback/{provider_id}`，`ticket_param` 默认 `ticket` |
| 两种形态 | `signing.secret`（签名票）与 `lookup.url`（换票）**二选一**；都配或都不配，**启动失败**；`secret_prev` 必须配 `signing.secret` |
| 签名票格式 | JWT compact：`base64url(header).base64url(payload).base64url(hmac-sha256)`，Header 固定 `{"alg":"HS256","typ":"SSO"}`，只接受 `HS256` |
| 签名密钥 | 先试 `signing.secret`，再试 `signing.secret_prev`（轮换窗口） |
| claims | `sub`（必填）、`aud`、`iat`、`exp`、`jti`、`name`；路径可用 `subject_path` / `audience_path` / `expires_at_path` / `issued_at_path` / `ticket_id_path` 覆盖 |
| 换票请求 | `method` 默认 `get`；`post` 时 `encoding` 默认 `form`，可改 `json`；参数名 `param` 默认 `ticket`；配了 `token` 则带 `Authorization: Bearer <token>`；超时 20 秒；响应必须是 2xx + JSON 对象 |
| 字段映射 | 受限 JSON Pointer：段只允许 `A-Za-z0-9_.-`，不支持 `~` 转义、通配、表达式；`subject_path` 默认 `/sub`，`expires_at_path` 默认 `/exp`，`issued_at_path` 默认 `/iat` |
| 校验顺序 | `sub` → `exp`（默认 `/exp`）→ `iat`（默认 `/iat`，晚于当前时间即失败）→ `aud`（**仅当** `signing.audience` 与 `audience_path` 都非空才校验）→ 防重放 → 签名（签名票） |
| 防重放 | 票里有 `jti`（默认 `/jti`）就用它，否则用 `sha256(ticket)`；保留 `max(exp-now, 60) + 60` 秒，最少 60 秒；按 provider 隔离，进程内存 |
| 时钟偏移 | `clock_skew_secs` 默认 30 秒 |
| 身份 | `{provider_id}:{subject}`，`subject` 截断 120 字符；昵称取 claims 里的 `name` / `preferred_username` / `nickname` / `email`（首个非空） |
| 登录页 | `token_lookup` 不出现在页面上；对它调 `login/start` 或 `login/finish` 返回 400 `ticket_entry_only` |

### 失败

| 码 | 触发条件 |
|----|----------|
| `ticket_missing` | 回调里没有 `ticket_param` 指定的参数，或值为空 |
| `ticket_expired` | `exp` 已过（含时钟偏移） |
| `ticket_replayed` | 该票 id 已被兑换过 |
| `ticket_signature_invalid` | 不是三段 JWS、header 不是 base64url JSON、`alg` 不是 `HS256`、签名不匹配；换票响应不是 JSON |
| `ticket_invalid` | 取不到 `sub`，或 `aud` 与 `signing.audience` 不一致 |
| `upstream_error` | 换票请求发不出去、超时、连接 / DNS 失败，或换票端点返回非 2xx |
| `exchange_failed` | 其他未归类失败（例如票的 `iat` 晚于当前时间） |
| `provider_disabled` / `unknown_provider` | 回调打到一个被停用或不存在的 provider |
| `server_access_denied` | 身份不在 `allowed_user_ids` 里 |

## 四、场景 3：`oidc`

**适用场景**：企业 IdP 提供 OIDC discovery，希望用 ID token 而不是 userinfo 端点确认身份。
对接方要落地的配置、验签要点与字段适配见 [login-oauth-integration.md](login-oauth-integration.md)。

```mermaid
sequenceDiagram
    autonumber
    participant B as "浏览器 / SPA"
    participant S as "pointer-server"
    participant I as "企业 IdP"
    B->>S: POST /api/auth/login/start?provider=corp
    S->>I: GET {issuer}/.well-known/openid-configuration
    I-->>S: authorization / token / jwks 端点
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>I: 302 authorize?response_type=code&state=…&nonce=…&code_challenge=…
    I->>I: 用户认证
    I-->>B: 302 {public_url}/api/auth/callback/corp?code=…&state=…
    B->>S: GET /api/auth/callback/corp?code=…&state=…
    S->>S: 校验 state Cookie 与 pending
    S->>I: POST token_endpoint 用 code 换 id_token
    I-->>S: id_token
    S->>I: GET jwks_uri
    I-->>S: 公钥
    S->>S: 验签，再校验 iss / aud / exp / nonce
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### 细节

| 项 | 取值 / 行为 |
|----|-------------|
| discovery | `{issuer}/.well-known/openid-configuration`，可用 `oidc.discovery_url` 覆盖；文档里的 `issuer` 必须等于配置的 `issuer`（否则判失败，防 mix-up） |
| 缓存 | discovery 与 JWKS 各缓存 1 小时；验签失败或未知 `kid` 会强制重取一次，但两次强制重取之间至少隔 30 秒 |
| 授权参数 | `response_type=code`、`client_id`、`redirect_uri`、`state`、`scope`（`openid` + `scopes` 去重）、`nonce`；`authorize.pkce` 默认开，开则带 `code_challenge` 与 `code_challenge_method=S256`；`authorize.url` 可覆盖发现的端点，`extra_params` 追加静态参数 |
| client 认证 | `oidc.auth`：`client_secret_post`（默认，body 带 id + secret）/ `client_secret_basic` / `none`（公共客户端，必须配 PKCE） |
| 换码请求 | `POST token_endpoint`，form：`grant_type=authorization_code`、`code`、`redirect_uri`、client 凭据、`code_verifier` |
| 验签 | 只接受 `RS256` / `RS384` / `RS512`（`oidc.algs`，默认 `RS256`）；`HS256` 在启动校验阶段就被拒 |
| 声明校验 | `iss` 与配置 issuer 一致、`aud` 与 `oidc.audience` 一致（默认取 `client_id`）、`exp` 未过期、`nonce` 与本次登录一致（请求过就必须回） |
| 时钟偏移 | `oidc.clock_skew_secs` 默认 120 秒 |
| 身份 | ID token 的 `subject_path`（默认 `/sub`）→ `{provider_id}:{subject}` |
| 回调路径 | 默认 `/api/auth/callback/{provider_id}`，可用 `callback_path` 改 |

### 失败

| 码 | 触发条件 |
|----|----------|
| `invalid_state` | state Cookie 缺失或不一致、pending 已被取出 / 过期 / 在别的实例 |
| `provider_denied` | IdP 回调带了 `error`（用户拒绝、策略拦截） |
| `missing_code` | 回调里没有 `code` |
| `ticket_signature_invalid` | ID token 验签失败（分类器共用，日志里写明 provider 与原因） |
| `exchange_failed` | 换码失败、没有 `id_token`、`iss` / `aud` / `nonce` 不匹配 |
| `upstream_error` | discovery、换码、JWKS 请求的网络 / DNS / 超时失败 |
| `server_access_denied` | 身份不在 `allowed_user_ids` 里 |

## 五、场景 4：`oauth2_userinfo`

**适用场景**：IdP 没有 discovery，只有 authorize / token / userinfo 三段端点；或者实现不按 RFC 6749（钉钉这类），靠字段适配。
钉钉、飞书、企业微信的具体配置见 [login-oauth-integration.md](login-oauth-integration.md)。

```mermaid
sequenceDiagram
    autonumber
    participant B as "浏览器 / SPA"
    participant S as "pointer-server"
    participant I as "IdP"
    B->>S: POST /api/auth/login/start?provider=corp-oauth
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>I: 302 authorize.url?response_type=code&client_id=…&scope=…&state=…
    I->>I: 用户认证
    I-->>B: 302 {public_url}/api/auth/callback/corp-oauth?code=…&state=…
    B->>S: GET /api/auth/callback/corp-oauth?code=…&state=…
    S->>S: 校验 state Cookie 与 pending
    S->>I: POST token.url 用 code 换 access_token
    I-->>S: access_token
    S->>I: GET userinfo.url，带 access_token（配了 code_param 时并带 code）
    I-->>S: 身份 JSON
    S->>S: 按 subject_path 取稳定 id
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### 细节

| 项 | 取值 / 行为 |
|----|-------------|
| 授权 URL | `authorize.url`（必填）+ `response_type=code`、`client_id`（取 `token.client_id`）、`redirect_uri`、`state`、`scope`；PKCE 默认开；`nonce` 会带上（服务端每次生成）；`extra_params` 追加 |
| 换码请求 | `token.url`；`token.method` 默认 `post`；`token.encoding` 默认 `json`，标准端点写 `form`；`token.auth` 默认 `client_secret_post`，另有 `client_secret_basic` / `none` |
| 参数名 | 逐个可覆盖：`grant_type_param` / `code_param` / `client_id_param` / `client_secret_param` / `redirect_uri_param` / `code_verifier_param`；置 `""` 表示**不发送**该参数 |
| token 取值 | `access_token_path` 默认 `/access_token`；`refresh_token_path` / `expires_in_path` / `id_token_path` 可选 |
| userinfo 请求 | `userinfo.method` 默认 `get`；`token_auth` 默认 `header`（`Authorization: Bearer <token>`），另有 `query` / `body`（`body` 必须 `post`）；`token_name` / `token_prefix` 可改，`token_prefix = ""` 发裸 token；`code_param` 非空时把本次授权的 `code` 一起发出去（企业微信），落点由 `code_auth` 决定，缺省跟随 `token_auth` |
| 身份 | `userinfo.subject_path` 默认 `/sub`，可写 `/unionId` 这类厂商字段 → `{provider_id}:{subject}` |
| 失败判定 | `error` 默认 `http_status`（非 2xx 即失败），可改 `path_not_equal`（如 `{ path = "/errcode", ok_value = "0" }`）或 `path_present`；错误字段用 `error_code_path` / `error_message_path` 定位 |
| 超时 | 每个请求 20 秒 |

### 失败

| 码 | 触发条件 |
|----|----------|
| `invalid_state` | state Cookie 缺失或不一致、pending 已失效 |
| `provider_denied` | 回调带了 `error` |
| `missing_code` | 回调里没有 `code` |
| `exchange_failed` | 换码或 userinfo 失败：非 2xx、命中 `error` 规则、缺 `access_token`、缺 `subject_path` |
| `upstream_error` | 网络 / DNS / 超时 |
| `server_access_denied` | 身份不在 `allowed_user_ids` 里 |

## 六、场景 5：`local_password`

**适用场景**：独立部署、没有 IdP 时的运维备用入口。账号只有一个（`[auth.local]` 里的 `username` + `password_hmac`），因此**不能用来做多人隔离**。

```mermaid
sequenceDiagram
    autonumber
    participant B as "浏览器 / SPA"
    participant S as "pointer-server"
    B->>S: POST /api/auth/login/start?provider=local_password
    S->>S: 生成一次性验证码，TTL 5 分钟
    S-->>B: 200 {provider, kind, captcha{captchaId, imageSvg}}
    B->>B: 用户填账号、密码、验证码
    B->>S: POST /api/auth/login/finish 带 username / password / captchaId / captcha
    S->>S: 冷却检查，验证码校验，密码摘要校验
    S-->>B: 200 PlatformSessionView + Set-Cookie pointer_web_session
```

### 细节

| 项 | 取值 / 行为 |
|----|-------------|
| `login/start` | 只发验证码，不接收凭据：`{ provider, kind, captcha: { captchaId, imageSvg } }` |
| 验证码 | 4 位，进程内存，TTL 5 分钟，**一次性**（校验即消费）；最多同时 512 条，超出淘汰最旧的 |
| `login/finish` body | `{ username, password, captchaId, captcha }`，字段名按 camelCase |
| 成功 | `200` + `PlatformSessionView` + `Set-Cookie: pointer_web_session`；不需要 `?auth=success` 回跳 |
| 身份 | 固定 `local-admin`，且是管理员（`ListScope::All`，能看到所有用户的会话与项目） |
| 失败顺序 | 先限流 / 冷却，再验证码，最后密码摘要 |
| 冷却 | `login/finish` 返回 401 后按 `finish_fail_backoff_secs`（默认 3 秒）对该 IP 冷却，成功即清除 |

### 失败

| 状态码 | 码 | 触发条件 |
|--------|-----|----------|
| 401 | `invalid_captcha` | 验证码错、过期、已用过 |
| 401 | `invalid_credentials` | 账号或密码错；账号未配置也是这个码（日志里区分） |
| 429 | `too_many_attempts` | 该 IP 处于失败冷却中 |
| 429 | `rate_limited` | 该 IP 本分钟 `login/start` 超过 `per_ip_per_minute` |
| 429 | `login_capacity_reached` | 在途登录已达 `max_pending` |

限流配置与 `trusted_proxies` 的取值规则见 [`standalone-deployment.md`](standalone-deployment.md) 的 `[auth.rate_limit]` 一节。

## 七、场景 6：桌面客户端 loopback

**适用场景**：Tauri 桌面 App 登录控制面。不经过 `pointer-server` 的浏览器会话，也没有 `pointer_web_session` Cookie。

```mermaid
sequenceDiagram
    autonumber
    participant D as "桌面客户端"
    participant B as "系统浏览器"
    participant C as "控制面"
    D->>D: 生成 PKCE，state 固定 pointer-app
    D->>D: bind 127.0.0.1 从 19427 起扫端口，再做回环自检
    D->>B: 打开 {api_base}/oauth/authorize?client_id=pointer-desktop&code_challenge_method=S256
    B->>C: 用户登录并同意授权
    C-->>B: 302 http://127.0.0.1:{port}/callback?code=…&state=…
    B->>D: GET /callback?code=…&state=…
    D-->>B: 302 {api_base}/?desktop_oauth=success
    D->>C: POST {api_base}/auth/app/token 换票
    C-->>D: 会话与凭证，写入本机 auth.dat
```

### 细节

| 项 | 取值 / 行为 |
|----|-------------|
| 回调地址 | `http://127.0.0.1:{port}/callback`，只监听回环地址 |
| 端口 | 首选 19427（`POINTER_OAUTH_LOOPBACK_PORT` 可改），向上扫 32 个；每次登录从**上次成功端口的下一个**开始，避免浏览器复用 keep-alive 连接导致「第一次成功、退出后再登卡住」 |
| 回环自检 | 打开浏览器之前先自连一次，确认监听真的可用 |
| `client_id` | 默认 `pointer-desktop`（`POINTER_OAUTH_CLIENT_ID` 可改）；服务端用的是 `pointer-server`，两者不能混用 |
| `state` | 固定 `pointer-app`，回调时比对 |
| 回调处理 | accept 循环并发处理连接：非法 / 空连接快速丢弃，不阻塞真正的回调；超时 `OAUTH_CALLBACK_TIMEOUT_SEC` = 300 秒 |
| 浏览器落地 | 收到合法 `code` 立刻 `302` 到 `{api_base}/?desktop_oauth=success`，换票期间 listener 保持，重复访问同样回首页，避免用户停在 `127.0.0.1` |
| 凭证存放 | 换票成功后写本机 `auth.dat`（refresh token），access token 在内存 |

### 失败

桌面流程没有 `platform_login_error` 回跳，失败直接报在客户端：

| 现象 | 原因 |
|------|------|
| `oauth callback timeout` | 300 秒内浏览器没带回合法 `code` |
| `platform_login_cancelled` | 用户取消等待 |
| `no free loopback port in range …` | 19427 起 32 个端口都被占 |
| 换票失败 | 按 [`platform-auth-refresh-errors.md`](platform-auth-refresh-errors.md) 的规则区分真失效与瞬时失败 |

## 八、会话与身份

### 浏览器会话

| 项 | 值 |
|----|-----|
| Cookie 名 | `pointer_web_session` |
| 属性 | `Path=/; HttpOnly; SameSite=Lax; Max-Age=30 天`；`public_url` 是 `https://` 时追加 `Secure` |
| 登录中状态 | `pointer_oauth_state` Cookie + 内存 `auth_pending`（TTL 600 秒），成功后清 Cookie |
| 存储位置 | 进程内存（`web_sessions` / `auth_pending` / 验证码 / 限流计数全部如此） |
| 单实例约束 | 不支持多副本、不挂负载均衡；进程重启 = 所有在线会话与未完成的登录失效；本版本没有外置会话存储 |

### user id 映射

| 登录方式 | 会话 `user.id` | 是否管理员 |
|----------|----------------|------------|
| `platform`（浏览器） | 控制面返回的 user id | 只认控制面票里的 `is_platform_admin` |
| `platform`（桌面） | 同上，存在本机凭证 | 同上 |
| `oidc` / `oauth2_userinfo` / `token_lookup` | `{provider_id}:{subject}`，`subject` 截断 120 字符 | 否，除非命中 `[auth].admins` 名单 |
| `local_password` | 固定 `local-admin` | 是 |
| IM 通道 | 单聊用 `sender_id`，群会话用 `conversation_key` | 否 |

管理员判定是「平台管理员」与「本地管理员」的并集：平台管理员只看控制面票；本地管理员 = 桌面壳 / `[auth].admins` 名单精确命中 / `standalone` 下的本地运维会话（`local-admin` 或无 Web 会话）。SSO 的 `{provider}:{subject}` 不算本地管理员。

### 隔离范围

| 对象 | 规则 |
|------|------|
| 会话列表 / 侧栏搜索 / 项目列表 | `ListScope`：管理员 `All`，其余只看到 `session_user_id` 与自己一致的行 |
| 项目增删改 | 始终按 owner 限定，管理员「看全部」不等于能改别人的 |
| 记忆与附件 | `memories/{session_user_id}/`、`session-sandboxes/{session_user_id}/`，空 id 落到 `_anonymous/` |
| 默认项目 | 每个非空 user id 各自一份 `users/{user-key}/data/workspaces/default` |
| `terminal` 子进程 | 非空 `session_user_id` 注入 `SESSION_USER_ID` |

细节见 [`session-user-id.md`](session-user-id.md)。

### 访问白名单

`[server].allowed_user_ids`（环境变量 `POINTER_SERVER_ALLOWED_USER_IDS`，逗号分隔）：

- 为空 = 不限制，任何能通过 provider 的身份都能登录。公网可达的实例必须配。
- 非空 = **全串精确匹配**。联邦身份的 id 是 `{provider_id}:{subject}`，白名单里要写整串，只写 `subject` 不匹配。
- `local_password` 豁免（运维应急账号）；其余 kind 未命中返回 `server_access_denied`，且**不建会话**。

### 刷新与退出

| 动作 | 端点 | 行为 |
|------|------|------|
| 刷新 | `POST /api/auth/refresh` | 需要时换票并回传 `PlatformSessionView`；浏览器侧由 `?auth=success` 或 `ensureFreshSession` 触发 |
| 退出 | `POST /api/auth/logout` | `204`，删内存会话、清 Cookie、清平台侧内存状态 |

## 九、失败码总表

### 回跳码（307 → `/?platform_login_error=<code>`）

| 码 | 含义 |
|----|------|
| `missing_code` | 回调缺 `code` |
| `invalid_state` | state Cookie 与 query 不一致，或 pending 不存在 / 已兑换 / 已过期 |
| `unknown_provider` | 回调或 `login/start` 指向不存在的 provider |
| `provider_disabled` | provider 存在但 `enabled = false` |
| `provider_denied` | IdP 回调带 `error`（用户拒绝或策略拦截） |
| `exchange_failed` | 换码 / 验签 / 字段映射等未分类失败 |
| `server_access_denied` | 身份不在 `allowed_user_ids` 里 |
| `password_login_required` | 对重定向类 provider 调 `login/finish`，或对 `local_password` 调回调 |
| `ticket_entry_only` | 对 `token_lookup` 调 `login/start` / `login/finish`（它只能由门户入口进入） |
| `ticket_missing` | 回调缺票参数或票为空 |
| `ticket_expired` | 票已过期 |
| `ticket_replayed` | 票已被兑换过 |
| `ticket_signature_invalid` | 票 / ID token 的格式或签名不合法；换票响应不是 JSON |
| `ticket_invalid` | 票缺 `sub`，或 `aud` 不匹配 |
| `upstream_error` | 上游请求发不出去 / 超时 / DNS / 连接失败，或换票端点返回非 2xx |

前六个与后两个由所有 kind 共用；`ticket_*` 主要出现在 `token_lookup`，其中 `ticket_signature_invalid` 也会被 OIDC 验签失败命中（分类器按失败文案共用，日志里带 provider 与原因）。

### 直接返回码（`login/start` / `login/finish`）

| 状态码 | body | 触发条件 |
|--------|------|----------|
| 400 | `unknown_provider` | provider id 不存在 |
| 400 | `provider_disabled` | provider 被停用 |
| 400 | `ticket_entry_only` | 对 `token_lookup` 调 start / finish |
| 400 | `password_login_required` | 对重定向类 provider 调 finish |
| 400 | `invalid_state` | 记录 pending 失败（非容量原因） |
| 401 | `invalid_captcha` | `local_password` 验证码不通过 |
| 401 | `invalid_credentials` | `local_password` 账号或密码不通过 |
| 429 | `rate_limited` | 该 IP 本分钟 start 次数超限 |
| 429 | `too_many_attempts` | 该 IP 处于失败冷却中 |
| 429 | `login_capacity_reached` | 在途登录达 `max_pending` |
| 500 | `POINTER_SERVER_PUBLIC_URL 未配置；…` | 发起重定向类登录但拿不到 `public_url`（纯文本，不是码） |
| 502 | `provider_authorize_failed` | 拼 authorize URL 失败（driver 报错） |

成功路径：`login/finish` 返回 `200` + 会话视图；重定向类以 `307 /?auth=success` 结束。

## 十、自检与排查

### auth doctor

```bash
pointer-server auth doctor                    # 只读，不联网
pointer-server auth doctor --network          # 加测 authorize / token / userinfo / lookup 的连通性
pointer-server auth doctor --exchange         # 对 oauth2_userinfo / oidc 发一次假 code 的 token 请求
pointer-server auth doctor --config /etc/pointer/pointer-server.toml
```

逐项输出「项 → 结论 → 修复建议」：配置能否解析、部署模式与注入的 provider、注册表校验、默认 provider 是否可用、`public_url` 是否 https、回调路径是否冲突、会话存储约束。有 `FAIL` 时退出码 1，可直接当部署门禁。参数细节见 [`cli.md`](cli.md)。

### 日志前缀

| 前缀 | 出现位置 |
|------|----------|
| `auth provider:` | provider 驱动的发起 / 回调 / 失败分类，带 `provider=<id>` 与 `code=<码>` |
| `platform_auth:` | 控制面换票、刷新、桌面 loopback（`bound port` / `loopback probe` / `accepted oauth callback` / `listener closed`） |
| `local_auth:` | 密码登录与本地账号 |
| `auth:` | 限流与在途容量（`login/start rate limited` / `in-flight login capacity reached`） |
| `server_access:` | 白名单拒绝与启动期白名单校验 |
| `captcha:` | 验证码签发与淘汰 |

失败回跳只带码，真正的原因在对应前缀的 warn 行里。

### 常见坑

| 现象 | 原因 | 处理 |
|------|------|------|
| 从门户点进来又回到登录页，服务端日志里没有回调请求 | `public_url` 带了结尾 `/`，拼出 `//api/auth/callback/<id>`，路由匹配不到 | 去掉结尾 `/`；`auth doctor` 会告警 |
| 票一直有效，过期了还能登 | 自定义了 `expires_at_path` 却写错路径，或票里没有 `exp` | 用默认 `/exp`，或核对票的 claim 布局 |
| `aud` 配了却不生效 | 只有 `signing.audience` 与 `audience_path` **都非空**才校验；`audience_path` 默认空 | 显式写 `audience_path = "/aud"` |
| 同一张票第二次登录报 `ticket_replayed` | 防重放按票 id（`jti`，缺省 `sha256(ticket)`）记账 | 每次跳转签新票；同浏览器换人要先退出 |
| 回调报 `invalid_state`，重启前明明正常 | 登录发起与回调落到了不同进程（多副本 / 滚动发布 / 重启） | 只跑单实例；见 [`standalone-local-login.md`](standalone-local-login.md) |
| 白名单里写了 `sub` 却仍被拒 | 联邦身份是 `{provider_id}:{subject}` 全串 | 白名单写整串 |
| 登录页看不到某个入口 | `enabled = false`，或它是 `token_lookup`（不出现在页面上） | 检查 `GET /api/auth/providers` 的返回 |

相关文档：[`standalone-local-login.md`](standalone-local-login.md)、[`standalone-deployment.md`](standalone-deployment.md)、[`session-user-id.md`](session-user-id.md)、[`platform-auth-refresh-errors.md`](platform-auth-refresh-errors.md)、[`desktop-oauth-web-integration.md`](desktop-oauth-web-integration.md)、[`cli.md`](cli.md)。
