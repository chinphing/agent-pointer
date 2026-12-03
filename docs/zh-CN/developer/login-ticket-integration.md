# 第三方登录对接：带票跳转

[English](../../en/developer/login-ticket-integration.md) | 简体中文

写给**门户 / IdP 对接方**：用户已经在你们那边登录，希望点一个入口就直接进 Pointer，不再输一遍 Pointer 的账号密码。

前置：`pointer-server` 已部署、`public_url` 能从用户浏览器访问、你有权修改服务端配置并重启进程。

契约一句话：**浏览器带着一张短时票打开入口地址，Pointer 验票后写入会话 Cookie 并跳回首页**。Pointer 不发起登录、不渲染按钮；票怎么产生由你们决定。

> 登录方式总览、逐场景时序图与 15 个失败码全表在 [login.md](login.md)。本页只讲对接方要落地的那部分契约，与 `login.md` 第三节口径一致。
>
> 由 Pointer 登录页发起、把浏览器跳到 IdP 的 OAuth2 / OIDC 对接是另一条路径，见 [login-oauth-integration.md](login-oauth-integration.md)。

## 一、责任划分

```mermaid
sequenceDiagram
    autonumber
    participant P as "第三方平台"
    participant B as "浏览器"
    participant S as "pointer-server"
    B->>P: 用户已在平台登录
    P->>P: 签一张短时票，或取一个不透明票
    P-->>B: 302 入口地址 + 票
    B->>S: GET {public_url}{callback_path}?{ticket_param}={ticket}
    S->>S: 验票或换票，校验 sub / exp / iat / aud / 防重放
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
    Note over B,S: 失败同样是 307，落到 /?platform_login_error=code
```

| 事项 | 第三方平台 | 浏览器 | pointer-server |
|------|------------|--------|----------------|
| 用户认证 | 完成并维持自己的会话 | 携带平台的登录态 | 不参与 |
| 票 | 签发（签名票），或提供「用票换用户信息」的接口（换票） | 只做一次跳转，不读票的内容 | 验证或换取 |
| 入口地址 | 配成按钮 / 菜单项，并 302 过来 | 导航 | 注册回调路由 |
| 会话 | 不感知 | 保存 `pointer_web_session` | 写入并校验 |
| 失败呈现 | 可以自己展示提示页 | 落到 `/?platform_login_error=code` | 只回码，原因写服务端日志 |
| 身份 | 保证 `sub` 稳定唯一 | — | 拼成 `{provider_id}:{subject}`，查白名单 |

## 二、先选一种票

| 你们能提供什么 | 用哪种票 | 服务端配置 | 你们要做什么 |
|----------------|----------|------------|--------------|
| 能与 Pointer 共享一把 HMAC 密钥，自己签发 JWT | **签名票**（推荐，登录时不产生额外请求） | `token_lookup.signing.secret` | 加签发逻辑 |
| 只能给不透明串（自己的 access_token、一次性 code），但能提供一个「用票换用户信息」的接口 | **换票** | `token_lookup.lookup.url` | 加一个校验接口 |
| 只有 RS256 / JWKS 签名，不能共享密钥 | **暂不支持**直接验签 | — | 加换票接口后走换票 |

两种形态由服务端配置二选一，**不是运行时回退**：`signing.secret` 与 `lookup.url` 都配、或都不配，服务都会**启动失败**。

签名票的链路最短、可离线验证，代价是密钥要落到两端；换票把验证责任留在你们这边，代价是每次登录多一次服务端调用，且 Pointer 必须能访问到那个接口。

## 三、入口契约

两种票形态的入口完全相同：

```text
GET {public_url}{callback_path}?{ticket_param}={ticket}
```

| 项 | 取值 / 行为 |
|----|-------------|
| 方法 | 只有 `GET`；由浏览器**导航**发起（`302` 或 `location.href` 都行），不是 XHR，因此没有 CORS 问题 |
| `{public_url}` | 服务端配置的对外地址，**不带结尾 `/`** |
| `{callback_path}` | 默认 `/api/auth/callback/{provider_id}`，可用 `callback_path` 覆盖 |
| `{provider_id}` | 服务端 `[auth.providers.<id>]` 的 id，区分大小写 |
| `{ticket_param}` | 默认 `ticket`，可用 `ticket_param` 改成你们习惯的名字（如 `token`） |
| 请求头 / Cookie | 不需要；票本身即凭据 |
| 成功 | `307` → `/?auth=success`，同时 `Set-Cookie: pointer_web_session=…`（`HttpOnly`、`SameSite=Lax`、30 天；`public_url` 是 https 时加 `Secure`） |
| 失败 | `307` → `/?platform_login_error={code}`，只带码，不带任何上游文案 |

示例：

```text
https://agent.example.com/api/auth/callback/portal?ticket=eyJhbGciOiJIUzI1NiIsInR5cCI6IlNTTyJ9.eyJzdWIiOiIxMDAxIn0.…
```

三条注意：

- **一张票只能用一次。** 成功后票即作废；刷新回调地址、按浏览器后退、把地址转给别人，都会得到 `ticket_replayed`。要再进，回你们平台重新取票。
- **同一浏览器换人，先让用户退出 Pointer。** 不退出的话浏览器仍带着上一个人的 Cookie，新票打开的还是上一个人。
- **不要手改入口地址。** 票是当场生成的，改一个字符就失效；也不要把它当长期链接保存或写进文档。

## 四、签名票规范

### 4.1 格式

紧凑 JWS，只接受 `HS256`（`none`、`RS256`、`ES256` 一律拒绝）：

```text
base64url(header) . base64url(payload) . base64url(HMAC-SHA256(secret, header + "." + payload))
```

Header 必须逐字为下面这一行（字段名、顺序、无空格都按这个写）：

```json
{"alg":"HS256","typ":"SSO"}
```

base64url 编码不带 `=` 填充。

### 4.2 claims

| 字段 | 必填 | 说明 |
|------|------|------|
| `sub` | 是 | 用户在你们平台的稳定唯一 id（工号 / 邮箱 / IdP subject）。同一个人的 `sub` 不能变，不同人不能重复 |
| `exp` | 强烈建议 | 过期时间，秒级 Unix；建议 TTL 60–120 秒。**不带 `exp` 的票不会过期** |
| `iat` | 建议 | 签发时间，秒级 Unix；晚于 Pointer 当前时间（含 30 秒偏移）会被拒 |
| `jti` | 建议 | 一次性随机 id，用作防重放键；不带时服务端用 `sha256(ticket)` 兜底 |
| `aud` | 按需 | 只有服务端同时配了 `signing.audience` 与 `audience_path` 才校验，此时必须相等 |
| `name` | 否 | 显示名 |

### 4.3 签发注意

- 密钥只放两端服务端，**不要下发到浏览器**。
- 每次跳转现签一张，不要复用。
- 时间统一用**秒**级 Unix 时间戳，两端做 NTP 对齐。
- 轮换密钥：服务端先试 `signing.secret`、再试 `signing.secret_prev`，所以可以先加 `secret_prev`、切完签发方之后再换新值。
- 服务端侧配置（供你们核对参数名）：

```toml
[auth.providers.portal]
kind = "token_lookup"
display_name = "统一认证"

[auth.providers.portal.token_lookup]
ticket_param = "ticket"
subject_path = "/sub"
audience_path = "/aud"                            # 想校验 aud 就必须写这一行

[auth.providers.portal.token_lookup.signing]
secret = "replace-with-shared-hmac-secret"
# secret_prev = "replace-with-previous-secret"   # 轮换窗口
audience = "https://agent.example.com"
```

### 4.4 Python 签发示例

```python
import base64, hashlib, hmac, json, time, uuid

def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()

def mint_sso(secret: str, aud: str, sub: str, name: str | None = None, ttl: int = 120) -> str:
    now = int(time.time())
    header = b64url(b'{"alg":"HS256","typ":"SSO"}')
    payload = {
        "sub": sub, "aud": aud, "iat": now, "exp": now + ttl,
        "jti": str(uuid.uuid4()),
    }
    if name:
        payload["name"] = name
    body = b64url(json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode())
    sig = b64url(hmac.new(secret.encode(), f"{header}.{body}".encode(), hashlib.sha256).digest())
    return f"{header}.{body}.{sig}"

# ticket = mint_sso("replace-with-shared-hmac-secret", "https://agent.example.com", "1001", "张三")
# 302 https://agent.example.com/api/auth/callback/portal?ticket={ticket}
```

### 4.5 用 CLI 造一张票自测

```bash
pointer-server --mint-sso-ticket --sub '1001' --name '张三' --ttl 120 \
  --secret 'replace-with-shared-hmac-secret' --audience 'https://agent.example.com'
```

把输出的票拼进入口地址在浏览器打开，能落到首页即链路通。`--secret` / `--audience` 缺省读 `POINTER_SERVER_SSO_SECRET` / `POINTER_SERVER_SSO_AUDIENCE`。

## 五、换票规范

适用：你们只能给一个不透明串（自己的 access_token、一次性 code），但愿意暴露一个「用票换用户信息」的接口。

### 5.1 Pointer 发出的请求

| 配置 | 实际请求 |
|------|----------|
| `method = "get"`（默认） | `GET {lookup.url}?{param}={ticket}` |
| `method = "post"` + `encoding = "form"`（默认） | `POST {lookup.url}`，`application/x-www-form-urlencoded`，body 是 `{param}={ticket}` |
| `method = "post"` + `encoding = "json"` | `POST {lookup.url}`，`application/json`，body 是 `{"{param}":"{ticket}"}` |
| `token` 非空 | 额外带 `Authorization: Bearer {token}`，作为 Pointer 调你们接口的机机凭据 |

`param` 默认 `ticket`，按你们的接口习惯改（如 `access_token` / `code`）。单次请求超时 **20 秒**。

### 5.2 接口必须返回

- HTTP **2xx**；
- **JSON 对象**（不是数组，也不是纯文本）；
- 票无效请回 **4xx**，不要回 `200` + 空对象——后者会被判成 `ticket_invalid`，排查时分不清是哪边的问题。

```json
{ "code": 0, "data": { "userId": "1001", "name": "张三", "exp": 1767225600, "jti": "abc" } }
```

### 5.3 字段映射

服务端按**受限 JSON Pointer** 从响应里取字段：段只允许 `A-Za-z0-9_.-`，空串表示整个文档；没有通配、过滤、表达式，也不支持 `~` 转义。

| 配置 | 默认 | 说明 |
|------|------|------|
| `subject_path` | `/sub` | **必填**；取到的必须是标量，去空白后非空 |
| `expires_at_path` | `/exp` | 配了才校验过期 |
| `issued_at_path` | `/iat` | 配了才校验签发时间 |
| `ticket_id_path` | `/jti` | 取不到就用 `sha256(ticket)` 做防重放键 |
| `audience_path` | 空 | 换票形态一般不用 |

```toml
[auth.providers.portal]
kind = "token_lookup"
display_name = "门户登录"

[auth.providers.portal.token_lookup]
ticket_param = "token"          # 参数名跟你们的接口习惯改
subject_path = "/data/userId"
expires_at_path = "/data/exp"   # 可选
issued_at_path = "/data/iat"    # 可选

[auth.providers.portal.token_lookup.lookup]
url = "https://portal.example.com/api/sso/verify"
method = "post"
encoding = "json"
param = "token"
token = "replace-with-portal-api-token"
```

跳转地址随之变成 `https://agent.example.com/api/auth/callback/portal?token=<票>`。

### 5.4 先手工 curl 一次

```bash
curl -sS -X POST 'https://portal.example.com/api/sso/verify' \
  -H 'Authorization: Bearer replace-with-portal-api-token' \
  -H 'Content-Type: application/json' \
  -d '{"token":"<一张有效的票>"}'
```

确认返回 2xx 与 JSON 对象，再对照 `*_path` 核对取值，最后才改 Pointer 配置。

换票形态不验签：安全性依赖 `lookup.url` 的 TLS、`token` 这把机机凭据，以及票本身的短有效期。

## 六、校验与重放语义

### 6.1 校验顺序

| 顺序 | 检查 | 失败码 |
|------|------|--------|
| 1 | 取 `sub`：`subject_path` 必须取到标量、去空白后非空 | `ticket_invalid` |
| 2 | `exp`：`exp + 时钟偏移 < 当前时间` | `ticket_expired` |
| 3 | `iat`：`iat > 当前时间 + 时钟偏移` | `exchange_failed` |
| 4 | `aud`：**仅当** `signing.audience` 与 `audience_path` 都非空才比对 | `ticket_invalid` |
| 5 | 防重放：这张票的 id 已经用过 | `ticket_replayed` |
| 6 | 签名（仅签名票）：`alg` 必须是 `HS256`，用 `secret` 与 `secret_prev` 依次试算 | `ticket_signature_invalid` |

### 6.2 时钟偏移

默认 30 秒（`clock_skew_secs`），过期判断与 `iat` 判断都留这个余量。两端时钟差超过它，会表现为「刚签的票就过期」或「`iat` 在未来」。

### 6.3 防重放与一次性

- 键：票里的 `jti`；没有就用 `sha256(ticket)`。
- 保留时长：`max(exp − 现在, 60) + 60` 秒，最少 60 秒。
- 作用域：按 provider 隔离，记账在进程内存。**进程重启后记账清空**，重启前用过的票理论上还能再用一次；把 TTL 压到 60–120 秒比依赖记账更可靠。

## 七、身份与访问控制

| 项 | 行为 |
|----|------|
| 会话身份 | `{provider_id}:{subject}`，如 `portal:1001`；`subject` 超过 120 字符会被截断 |
| 显示名 | 依次取 `name` → `preferred_username` → `nickname` → `email`，取首个非空 |
| 管理员 | 默认**不是**；只有命中服务端 `[auth].admins` 名单才提权 |
| 白名单 | `[server].allowed_user_ids` 非空时**全串精确**比对；不在名单 → `server_access_denied`，且不建会话 |
| 隔离 | 会话、项目、记忆、附件、`terminal` 子进程的 `SESSION_USER_ID` 都按这个身份分开 |
| 会话存储 | 进程内存，单实例；重启后所有在线会话失效，用户需要重新走一次入口 |

白名单写法最容易错：写 `portal:1001`，不要写 `1001`。留空表示不限制，公网可达的实例必须配。

## 八、错误码与排查

浏览器只会落到 `/?platform_login_error={code}`，码是闭合集合。与这个场景相关的 11 个：

| code | 含义 | 对接方该查什么 |
|------|------|----------------|
| `ticket_missing` | 入口没有票参数，或值为空 | 参数名是否等于 `ticket_param`；302 时有没有把票拼进去 |
| `ticket_expired` | 票已过期（含 30 秒偏移） | TTL 是否太短；两端时钟是否对齐 |
| `ticket_replayed` | 这张票已经用过 | 是否复用了同一张票；用户是否刷新过回调地址 |
| `ticket_signature_invalid` | 不是三段 JWS、header 不是 base64url JSON、`alg` 不是 `HS256`、签名不匹配；换票响应不是 JSON | header 是否逐字一致；两端是不是同一份密钥；换票响应是否 JSON 对象 |
| `ticket_invalid` | 取不到 `sub`、`aud` 不匹配 | 字段路径与类型；`audience_path` 是否配了 |
| `exchange_failed` | 其他未归类失败（例如票的 `iat` 晚于当前时间） | `iat` / `exp` 是否用秒级时间戳且时钟对齐 |
| `upstream_error` | 换票请求发不出去（DNS、连接、TLS、超时），或换票端点返回非 2xx | `lookup.url` 可达性与 TLS；能否在 20 秒内返回；状态码 |
| `ticket_entry_only` | 用了 `login/start` / `login/finish`（HTTP 400） | 这个 provider 只能由跳转进入，不要调登录接口 |
| `unknown_provider` | 回调路径里的 id 没配 | `{provider_id}` 是否与配置完全一致（区分大小写） |
| `provider_disabled` | provider 被停用或配置不可用 | `enabled`；启动日志里有没有该 provider 的校验失败 |
| `server_access_denied` | 白名单未命中 | `allowed_user_ids` 是否写成了全串 |

具体原因（含对方响应体前 200 字符）只写服务端日志，前缀 `auth provider:`，带 `provider=<id>` 与 `code=<码>`。排查时先 grep 这个前缀，再看码。全部 15 个码的表在 [login.md](login.md) 第九节。

## 九、联调清单

1. `public_url` 不带结尾 `/`。带了会拼出 `//api/auth/callback/<id>`，现象是「从平台点进来又回到登录页」，服务端日志里连回调请求都没有。
2. `{provider_id}` 与配置 id 完全一致，区分大小写。
3. 时间统一用秒级 Unix 时间戳，两端 NTP 对齐；`exp` 给 60–120 秒。
4. 每人的 `sub` 稳定唯一且不复用；不要用会变的值（手机号换了就变）。
5. 一张票一次：失败重试要重新签票，不要重放。
6. 换票先手工 `curl` 你们自己的接口，确认 2xx + JSON 对象、`*_path` 取到的值正确，再改 Pointer 配置。
7. 白名单写 `portal:1001` 全串。
8. 只跑单实例：会话与防重放都在进程内存，多副本或前面挂负载均衡会出现「有时能进、有时不能」；重启会让所有在线用户掉线。
9. 需要校验 `aud` 时，服务端必须显式配 `audience_path`；只配 `signing.audience` 不生效。
10. 这个 provider 不会出现在 Pointer 登录页，入口只能由你们发起。

## 十、相关文档

| 文档 | 说明 |
|------|------|
| [login.md](login.md) | 六种登录方式总览；第三节是本场景，第九节是失败码全表 |
| [login-oauth-integration.md](login-oauth-integration.md) | 另一条对接路径：OAuth2 / OIDC，由 Pointer 登录页发起并跳 IdP |
| [standalone-local-login.md](standalone-local-login.md) | 配置写法与 Java 签发样例 |
| [standalone-deployment.md](standalone-deployment.md) | `[auth.providers.<id>]` 字段表与默认值 |
| [../user/login.md](../user/login.md) | 员工与管理员视角的操作说明 |
