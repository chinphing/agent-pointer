# 第三方登录对接：OAuth2 / OIDC

[English](../../en/developer/login-oauth-integration.md) | 简体中文

写给**企业 IdP / 身份平台对接方**：Pointer 登录页上出现一个入口，用户点它跳到你们的授权页，认证完成后回到 Pointer，Pointer 用你们签发的令牌确认身份。

前置：

- `pointer-server` 已部署，`public_url` 能从用户浏览器访问；
- 你们那边能登记回调地址（`redirect_uri`），并能给 Pointer 分配一组 `client_id` / `client_secret`；
- 你有权修改服务端配置并重启进程。

**与[带票跳转](login-ticket-integration.md)的分工**：带票跳转**由你们发起** —— 用户已经在你们那边登录，你们签一张短时票把浏览器送进 Pointer；OAuth2 / OIDC **由 Pointer 发起** —— 用户在 Pointer 登录页点入口，浏览器被送到你们的授权端点，Pointer 拿 `code` 换令牌再取身份。两条路径是独立的 provider，可以同时存在，同一个用户走哪条由入口决定。

> 登录方式总览、逐场景时序图与 15 个失败码全表在 [login.md](login.md)。本页是 OAuth2 / OIDC 对接方要落地的那部分：选型、端点契约、厂商配置与联调。

## 一、选型

| 你们能提供什么 | 用哪个 `kind` | 关键区别 |
|----------------|--------------|----------|
| OIDC discovery（`.well-known/openid-configuration`），能签发 ID token，并公开 JWKS | `oidc` | 端点自动发现；身份取自 ID token；Pointer 本地验签并校验 `iss` / `aud` / `nonce` |
| 只有 authorize / token / userinfo 三段端点，或实现不完全按 RFC 6749 | `oauth2_userinfo` | 三段 URL 手填，没有 discovery；身份取自 userinfo 响应的 `subject_path` |
| 换身份时必须同时带 `code` 和 `access_token`（如企业微信网页授权） | 两者都不适用 | 见第七节 |

一句话判断：**能拿到 ID token 且愿意公开 JWKS → `oidc`；否则 `oauth2_userinfo`。** 两者都不满足时不要硬套，走第七节的替代路径。

## 二、流程

```mermaid
sequenceDiagram
    autonumber
    participant B as "浏览器 / SPA"
    participant S as "pointer-server"
    participant I as "企业 IdP"
    B->>S: POST /api/auth/login/start?provider=corp
    S->>S: 生成 state 与 PKCE，记 pending 600 秒
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>I: 302 授权端点?response_type=code&client_id=…&state=…&nonce=…
    I->>I: 用户认证并同意授权
    I-->>B: 302 {public_url}/api/auth/callback/corp?code=…&state=…
    B->>S: GET /api/auth/callback/corp?code=…&state=…
    S->>S: 比对 state Cookie 与内存 pending，一次性取出
    S->>I: POST token.url，用 code 换令牌
    I-->>S: access_token（OIDC 另有 id_token）
    S->>I: GET userinfo.url 带 access_token（仅 oauth2_userinfo）
    I-->>S: 身份 JSON
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

| 方法 / 路径 | 谁调 | 作用 |
|-------------|------|------|
| `POST /api/auth/login/start?provider=<id>` | 登录页 SPA | 返回 `{ "authorize_url": "…" }`，同时下发 `pointer_oauth_state`（HttpOnly、SameSite=Lax），并在内存记一条 pending，TTL **600 秒** |
| 你们的授权端点 | 浏览器 | 用户认证；完成后回跳 `redirect_uri?code=…&state=…` |
| `GET /api/auth/callback/<id>?code=&state=` | 浏览器 | 统一回调；`callback_path` 可覆盖 |
| 你们的 token 端点 | pointer-server | 用 `code` 换 `access_token` / `id_token` |
| 你们的 userinfo 端点 | pointer-server | 仅 `oauth2_userinfo`；**只带 access token，不带 code** |

成功与失败都是 **307**：成功 `/?auth=success`（同时 `Set-Cookie: pointer_web_session`，`HttpOnly`、`SameSite=Lax`、30 天，`public_url` 为 https 时加 `Secure`）；失败 `/?platform_login_error=<code>`。浏览器只拿到码，原因写服务端日志（前缀 `auth provider:`）。

## 三、公共配置

- **`redirect_uri` = `{public_url}{callback_path}`**。`callback_path` 默认 `/api/auth/callback/{provider_id}`，可覆盖。这个地址必须先在你们后台登记，且与 Pointer 实际发出的**一字不差**（包括结尾 `/` 的有无）。
- **`public_url` 不带结尾 `/`**。带了会拼出 `//api/auth/callback/<id>`，现象是「点登录又回到登录页」，服务端日志里连回调请求都没有。
- **`client_id` / `client_secret`**：机密客户端给一组；公共客户端用 `auth = "none"`，只给 `client_id`，并且必须开 PKCE。
- **PKCE 默认开启**（`authorize.pkce = true`，`code_challenge_method=S256`）。你们后台若校验 PKCE，要按 S256 计算；不支持就在 `authorize` 里关掉。
- **`scope`**：`authorize.scope` 空格分隔，非空才发送；OIDC 永远额外带 `openid`，重复项自动去掉。
- **`issuer`**：`oidc` 必填（provider 层），discovery 文档里的 `issuer` 必须与它相等，否则判失败（防 mix-up）。
- **一个 provider 一个 id**（`[auth.providers.<id>]`），区分大小写；它同时决定回调路径与身份前缀。

## 四、OIDC

| 项 | 行为 |
|----|------|
| discovery | `{issuer}/.well-known/openid-configuration`，可用 `oidc.discovery_url` 覆盖 |
| 缓存 | discovery 与 JWKS 各缓存 **1 小时**；验签失败或未知 `kid` 强制重取一次，但两次强制重取之间至少隔 **30 秒** |
| 验签 | 只接受 `RS256` / `RS384` / `RS512`（`oidc.algs`，默认 `RS256`）；`HS256` 在启动校验阶段就被拒 |
| 声明校验 | `iss` 等于配置 issuer、`aud` 等于 `oidc.audience`（默认 `client_id`）、`exp` 未过期、`nonce` 与本次登录一致（请求过就必须回） |
| 时钟 | `oidc.clock_skew_secs` 默认 **120 秒** |
| 客户端认证 | `oidc.auth`：`client_secret_post`（默认）/ `client_secret_basic` / `none`（公共客户端 + PKCE） |
| 身份 | ID token 的 `subject_path`（默认 `/sub`） |

```toml
[auth.providers.corp]
kind = "oidc"
display_name = "企业统一认证"
issuer = "https://sso.example.com/realms/acme"

[auth.providers.corp.oidc]
client_id = "pointer-web"
client_secret = "replace-with-client-secret"
scopes = ["profile", "email"]
# discovery_url 留空 → {issuer}/.well-known/openid-configuration
# audience 留空 → client_id；ID token 的 aud 不是 client_id 时在这里显式写
```

## 五、钉钉

钉钉的 token 端点不是 RFC 6749 形状：JSON body、参数名大小写不同、不回传 `redirect_uri`、access token 走自定义 header。用 `oauth2_userinfo` 加字段适配即可，不需要改代码。

```toml
[auth.providers.dingtalk]
kind = "oauth2_userinfo"
display_name = "钉钉"
issuer = "https://login.dingtalk.com"

[auth.providers.dingtalk.authorize]
url = "https://login.dingtalk.com/oauth2/auth"
scope = "openid"

[auth.providers.dingtalk.token]
url = "https://api.dingtalk.com/v1.0/oauth2/userAccessToken"
client_id = "replace-with-dingtalk-app-key"        # AppKey
client_secret = "replace-with-dingtalk-app-secret" # AppSecret
encoding = "json"
grant_type_param = "grantType"
client_id_param = "clientId"
client_secret_param = "clientSecret"
redirect_uri_param = ""                            # 钉钉换码不接受 redirect_uri
access_token_path = "/accessToken"
refresh_token_path = "/refreshToken"
expires_in_path = "/expireIn"

[auth.providers.dingtalk.userinfo]
url = "https://api.dingtalk.com/v1.0/contact/users/me"
token_auth = "header"
token_name = "x-acs-dingtalk-access-token"
token_prefix = ""                                  # 裸 token，不加 Bearer
subject_path = "/unionId"
```

| 配置 | 为什么这样写 |
|------|--------------|
| `token.encoding = "json"` | 钉钉换码收 JSON body，不是 `application/x-www-form-urlencoded` |
| `grant_type_param` / `client_id_param` / `client_secret_param` | 钉钉用 `grantType` / `clientId` / `clientSecret`，与 RFC 6749 的默认名不同 |
| `redirect_uri_param = ""` | 置空表示**不发送**该参数；钉钉换码不校验它 |
| `access_token_path = "/accessToken"` | 响应字段是驼峰 `accessToken`，不是 `access_token` |
| `userinfo.token_name` + `token_prefix = ""` | 钉钉用自定义 header 承载裸 token，不带 `Bearer ` |
| `userinfo.subject_path = "/unionId"` | `unionId` 是同一开发者下跨应用稳定的用户标识；`openId` 是应用维度，换应用就变 |

厂商端点以官方文档为准：<https://open.dingtalk.com/document/>。

## 六、飞书

飞书的授权与换码分属两个域名（`accounts.feishu.cn` 与 `open.feishu.cn`），换码是 JSON body，userinfo 用标准 `Authorization: Bearer`，身份字段在 `/data/union_id`。

```toml
[auth.providers.feishu]
kind = "oauth2_userinfo"
display_name = "飞书"

[auth.providers.feishu.authorize]
url = "https://accounts.feishu.cn/open-apis/authen/v1/authorize"
scope = "contact:contact.base:readonly"            # 按你们在开发者后台开通的权限写

[auth.providers.feishu.token]
url = "https://open.feishu.cn/open-apis/authen/v2/oauth/token"
client_id = "replace-with-feishu-app-id"
client_secret = "replace-with-feishu-app-secret"
encoding = "json"
error = { kind = "path_not_equal", path = "/code", ok_value = "0" }

[auth.providers.feishu.userinfo]
url = "https://open.feishu.cn/open-apis/authen/v1/user_info"
token_auth = "header"
subject_path = "/data/union_id"
```

| 步骤 | 端点 | 说明 |
|------|------|------|
| 1. 授权页 | `GET https://accounts.feishu.cn/open-apis/authen/v1/authorize` | 参数 `client_id`、`response_type=code`、`redirect_uri`（URL 编码且在开发者后台登记）、`scope`（空格分隔）、`state`，可选 `code_challenge` / `code_challenge_method=S256`。文档：<https://open.feishu.cn/document/common-capabilities/sso/api/obtain-oauth-code> |
| 2. 换 token | `POST https://open.feishu.cn/open-apis/authen/v2/oauth/token` | JSON body：`grant_type=authorization_code`、`client_id`、`client_secret`、`code`、`redirect_uri`（可选 `code_verifier`）；响应顶层 `access_token` / `expires_in` / `refresh_token`。文档：<https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/authentication-management/access-token/get-user-access-token> |
| 3. 取用户信息 | `GET https://open.feishu.cn/open-apis/authen/v1/user_info` | Header `Authorization: Bearer <user_access_token>`；响应 `{code, msg, data:{open_id, union_id, name, …}}`。文档：<https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/authen-v1/user_info/get> |

关键字段：

- `token.encoding = "json"` 正好是默认值，但显式写出来便于排障。
- `token.auth = "client_secret_post"`（默认）：`client_id` / `client_secret` 放 body。
- `error = { kind = "path_not_equal", path = "/code", ok_value = "0" }`：换码成功时 `code` 为 `0`，HTTP 状态码不总是可靠。
- `userinfo.subject_path = "/data/union_id"`：`union_id` 在同一开发者下跨应用稳定；`open_id` 是应用维度，不要拿来做会话身份。
- 飞书另有 v3 换码端点 `https://accounts.feishu.cn/oauth/v3/token`；本页写的是仍在广泛使用的 v2，迁到 v3 时改 `token.url` 并核对响应字段即可。

厂商端点与字段以官方文档为准。

## 七、企业微信：当前接不了

企业微信网页授权是**三步**链路，第三步同时要 `code` 和 `access_token`：

| 步骤 | 端点 | 输入 |
|------|------|------|
| 1. 网页授权 | `https://open.weixin.qq.com/connect/oauth2/authorize?appid=<CorpID>&redirect_uri=<urlencoded>&response_type=code&scope=snsapi_base&state=<state>&agentid=<AgentId>#wechat_redirect` | 企业成员在企微内打开 |
| 2. 取应用凭证 | `GET https://qyapi.weixin.qq.com/cgi-bin/gettoken?corpid=<CorpID>&corpsecret=<Secret>` | **不吃 `code`**，只换一个应用级 `access_token` |
| 3. 换用户身份 | `GET https://qyapi.weixin.qq.com/cgi-bin/auth/getuserinfo?access_token=<ACCESS_TOKEN>&code=<CODE>` | **同时需要 `access_token` 与 `code`**，返回 `userid`（企业成员）或 `openid`（非成员） |

文档：<https://developer.work.weixin.qq.com/document/path/96442>。

**为什么接不了**：Pointer 的 `userinfo` 步骤只携带 `access_token`，**不会把 `code` 一起发出去**（`oauth2_userinfo` 的模型是「token 端点换到 access token，userinfo 端点只凭 access token 取身份」）。所以第一步 authorize、第二步 gettoken 都能过，第三步拿不到身份，链路断在这里。这不是配置问题，改字段适配也补不回来。

两条替代路径：

1. **自建中转接口 + 带票跳转（无需改 Pointer）**。你们在企微内完成网页授权，自己用 `access_token` + `code` 调 `auth/getuserinfo` 拿到 `userid`，然后签一张短时票，把浏览器送到 Pointer 的 `token_lookup` 回调地址（`lookup.url` 模式或签名票）。身份由你们确定，Pointer 只验票。见[带票跳转](login-ticket-integration.md)。
2. **给 `userinfo` 增加「随请求附带 code」的能力**。这属于 Pointer 的代码改动，当前版本没有，也不是本页的配置项；有原生支持需求时按版本规划提。

在原生支持落地之前，不要在企业微信一侧承诺「直接对接」；明确告诉使用方走中转接口。

## 八、非标准实现的字段适配

| 你们的实现 | 配置 |
|------------|------|
| 公共客户端，没有 `client_secret` | `token.auth = "none"`，保留默认 PKCE |
| 标准 RFC 6749 端点（form body） | `token.encoding = "form"` |
| 参数名不标准（如 `grantType`） | `grant_type_param` / `grant_type_value` / `code_param` / `client_id_param` / `client_secret_param` / `redirect_uri_param` / `code_verifier_param` 逐个覆盖；置 `""` 表示**不发送**该参数 |
| 授权端点要求固定附加参数 | `authorize.extra_params`（如 `audience` / `prompt`） |
| 换码端点要求固定附加参数 | `token.extra_params` |
| token 放在自定义 header | `userinfo.token_name` + `userinfo.token_prefix`（`""` 发裸 token） |
| token 放 query 或 body | `userinfo.token_auth = "query"` / `"body"`；`body` 必须配 `method = "post"`，否则**启动失败** |
| 身份字段不是 `sub` | `userinfo.subject_path`（如 `/unionId`、`/data/union_id`） |
| 令牌字段不在响应顶层 | `access_token_path` / `refresh_token_path` / `expires_in_path` / `id_token_path` |
| 失败不靠 HTTP 状态码 | `error = { kind = "path_not_equal", path = "/code", ok_value = "0" }` 或 `path_present`；`error_code_path` / `error_message_path` 定位错误字段 |
| 客户端认证用 Basic | `token.auth = "client_secret_basic"` |
| 客户端认证用 GET 换码 | `token.method = "get"` |

字段完整清单与默认值见 [`standalone-deployment.md`](standalone-deployment.md) 的 `[auth.providers.<id>]` 一节。

## 九、身份与访问控制

| 项 | 行为 |
|----|------|
| 会话身份 | `{provider_id}:{subject}`，如 `corp:1001`；`subject` 超过 120 字符会被截断 |
| 管理员 | 默认**不是**；只有命中服务端 `[auth].admins` 名单才提权 |
| 白名单 | `[server].allowed_user_ids` 非空时**全串精确**比对；不在名单 → `server_access_denied`，且不建会话 |
| 隔离 | 会话、项目、记忆、附件、`terminal` 子进程的 `SESSION_USER_ID` 都按这个身份分开 |
| 会话存储 | 进程内存，单实例；重启后所有在线会话失效 |

口径建议：

- **选跨应用稳定的 id**。飞书用 `union_id`（同一开发者下跨应用稳定），不要用 `open_id`（应用维度）；钉钉用 `unionId`，不要用应用内的 `openId`；OIDC 用 `sub`，不要用 `email`（会变、可能重复）。
- **企业微信的中转方案**要自己定口径：`userid` 是企业成员 id，`openid` 是非成员 id，两类值语义不同，混在一个 provider 里时要么分开建 provider，要么在 `subject` 前加类型前缀。
- 白名单写 `corp:1001` 全串，不要只写 `1001`。

## 十、失败码与排查

浏览器只会落到 `/?platform_login_error=<code>`。与本场景相关的码：

| code | 含义 | 对接方该查什么 |
|------|------|----------------|
| `invalid_state` | state Cookie 与 query 不一致，或内存 pending 不存在 / 已兑换 / 已过期 | 是否多实例或重启（pending 在内存，**多实例或重启必现**）；回调是否落在发起登录的那个进程 |
| `provider_denied` | 你们的回调带了 `error` | 用户在授权页拒绝、或策略拦截；看回跳 URL 里的 `error` / `error_description` |
| `missing_code` | 回调里没有 `code` | 授权端点是否把 `code` 拼回 `redirect_uri`；`response_type` 是否为 `code` |
| `exchange_failed` | 换码失败、响应里没有 `access_token`、取不到 `subject_path`；OIDC 的 `iss` / `aud` / `nonce` 不匹配 | token 端点状态码与响应体；`*_path` 是否指对；OIDC 的 `audience` / `subject_path` |
| `ticket_signature_invalid` | ID token 验签失败（分类器与带票跳转共用） | `issuer` / JWKS 是否可达；`oidc.algs` 与 IdP 签名算法是否一致 |
| `upstream_error` | 请求发不出去：DNS、连接、TLS、超时 | 你们的端点是否对 `pointer-server` 出网可达；是否在 20 秒内返回 |
| `server_access_denied` | 白名单未命中 | `allowed_user_ids` 是否写成 `provider:subject` 全串 |
| `unknown_provider` | 回调路径里的 id 没配 | `{provider_id}` 是否与配置完全一致（区分大小写） |
| `provider_disabled` | provider 被停用或配置不可用 | `enabled`；启动日志里有没有该 provider 的校验失败 |

具体原因（含上游响应体前 200 字符）只写服务端日志，前缀 `auth provider:`，带 `provider=<id>` 与 `code=<码>`。全部 15 个码的表在 [login.md](login.md) 第九节。

## 十一、联调清单

1. **先在 IdP 控制台自测**：用你们的调试工具或 `curl` 走一遍授权 → 换码 → userinfo，确认三段都能通，再改 Pointer 配置。
2. **登记 `redirect_uri`**，与 `{public_url}{callback_path}` 一字不差；换环境（测试 / 生产）记得两边都改。
3. **`public_url` 不带结尾 `/`**，且浏览器能访问到。
4. **`scope` 与后台开通的权限一致**；飞书缺权限会在授权页直接报错，不会走到回调。
5. **时钟对齐**：OIDC 的 `exp` / `iat` 留 120 秒偏移，签名票一侧是 30 秒；两端做 NTP。
6. **只跑单实例**：pending、会话、防重放都在进程内存，多副本或重启会表现为「有时能进、有时 `invalid_state`」。
7. **`client_secret` 只放服务端**，不要下发到浏览器或写进前端构建产物。
8. **白名单写全串**：`corp:1001`。
9. **用 `auth doctor` 自检**：`pointer-server auth doctor --network --exchange`，它会探测 authorize / token / userinfo 的连通性并发一次假 code 的换码请求。
10. **登录页看不到入口**：检查 `enabled`、`allow_in_managed`（managed 部署下启用 `local_password` 需要显式打开），以及 `GET /api/auth/providers` 的返回。

## 十二、相关文档

| 文档 | 说明 |
|------|------|
| [login.md](login.md) | 六种登录方式总览；第四节是 OIDC，第五节是 `oauth2_userinfo`，第九节是失败码全表 |
| [login-ticket-integration.md](login-ticket-integration.md) | 另一条对接路径：由第三方平台发起，带票跳转 |
| [standalone-deployment.md](standalone-deployment.md) | `[auth.providers.<id>]` 字段表与默认值 |
| [standalone-local-login.md](standalone-local-login.md) | 配置写法与签发样例 |
| [../user/login.md](../user/login.md) | 员工与管理员视角的操作说明 |
