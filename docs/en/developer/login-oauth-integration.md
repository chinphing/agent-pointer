# Third-party sign-in: OAuth2 / OIDC

English | [简体中文](../../zh-CN/developer/login-oauth-integration.md)

For **enterprise IdP and identity-platform integrators**: an entry appears on the Pointer sign-in page, the user clicks it and lands on your authorization page, and after authenticating comes back to Pointer, which confirms the identity from the token you issue.

Before you start:

- `pointer-server` is deployed and `public_url` is reachable from users' browsers;
- you can register a callback address (`redirect_uri`) on your side and issue Pointer a `client_id` / `client_secret` pair;
- you can change the server configuration and restart the process.

**How this differs from [ticket redirect](login-ticket-integration.md)**: ticket redirect is **started by you** — the user is already signed in on your side, you sign a short-lived ticket and send the browser into Pointer. OAuth2 / OIDC is **started by Pointer** — the user clicks an entry on the Pointer sign-in page, the browser is sent to your authorization endpoint, and Pointer exchanges the `code` for a token and then reads the identity. The two paths are independent providers and can coexist; the entry decides which one a user takes.

> The overview of all login methods, the per-scenario sequence diagrams and the full table of 15 failure codes are in [login.md](login.md). This page is the OAuth2 / OIDC integrator-facing part: selection, endpoint contract, vendor configuration and go-live checks.

## 1. Choosing a kind

| What you can provide | Which `kind` | Key difference |
|----------------------|--------------|----------------|
| OIDC discovery (`.well-known/openid-configuration`), an ID token, and a public JWKS | `oidc` | Endpoints are discovered automatically; the identity comes from the ID token; Pointer verifies the signature locally and checks `iss` / `aud` / `nonce` |
| Only authorize / token / userinfo, or an implementation that does not fully follow RFC 6749 | `oauth2_userinfo` | The three URLs are entered by hand, there is no discovery; the identity comes from the userinfo response's `subject_path` |
| Identity requires sending `code` and `access_token` together (e.g. WeCom web authorization) | `oauth2_userinfo` + `userinfo.code_param` | See section 7 |

In one line: **an ID token plus a public JWKS → `oidc`; anything else → `oauth2_userinfo`.** When userinfo needs both the access token and the code, send the code with `userinfo.code_param` (section 7 is the full WeCom example). If even that does not fit, do not force it — take ticket redirect.

## 2. Flow

```mermaid
sequenceDiagram
    autonumber
    participant B as "Browser / SPA"
    participant S as "pointer-server"
    participant I as "Enterprise IdP"
    B->>S: POST /api/auth/login/start?provider=corp
    S->>S: generate state and PKCE, record pending for 600 s
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>I: 302 authorize endpoint?response_type=code&client_id=…&state=…&nonce=…
    I->>I: user authenticates and consents
    I-->>B: 302 {public_url}/api/auth/callback/corp?code=…&state=…
    B->>S: GET /api/auth/callback/corp?code=…&state=…
    S->>S: compare the state cookie with the in-memory pending entry, take it once
    S->>I: POST token.url, exchange the code for a token
    I-->>S: access_token (plus id_token for OIDC)
    S->>I: GET userinfo.url with the access token (oauth2_userinfo only)
    I-->>S: identity JSON
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

| Method / path | Called by | Purpose |
|---------------|-----------|---------|
| `POST /api/auth/login/start?provider=<id>` | The sign-in page SPA | Returns `{ "authorize_url": "…" }`, sets `pointer_oauth_state` (HttpOnly, SameSite=Lax) and records an in-memory pending entry with a **600-second** TTL |
| Your authorization endpoint | The browser | The user authenticates; it then redirects back to `redirect_uri?code=…&state=…` |
| `GET /api/auth/callback/<id>?code=&state=` | The browser | The unified callback; `callback_path` overrides it |
| Your token endpoint | pointer-server | Exchanges the `code` for an `access_token` / `id_token` |
| Your userinfo endpoint | pointer-server | `oauth2_userinfo` only; carries the access token, plus the `code` when `userinfo.code_param` is configured |

Success and failure are both a **307**: success lands on `/?auth=success` (with `Set-Cookie: pointer_web_session`, `HttpOnly`, `SameSite=Lax`, 30 days, `Secure` when `public_url` is https); failure lands on `/?platform_login_error=<code>`. The browser only ever sees the code; the reason goes to the server log (prefix `auth provider:`).

## 3. Shared configuration

- **`redirect_uri` = `{public_url}{callback_path}`**. `callback_path` defaults to `/api/auth/callback/{provider_id}` and can be overridden. Register this address on your side first, and make it **byte-for-byte identical** to what Pointer sends (including whether there is a trailing `/`).
- **No trailing `/` on `public_url`**. With one, the address becomes `//api/auth/callback/<id>`, the symptom is "clicked sign-in and landed back on the sign-in page", and the server log has no callback request at all.
- **`client_id` / `client_secret`**: issue a pair for a confidential client; for a public client use `auth = "none"`, issue only `client_id`, and keep PKCE on.
- **PKCE is on by default** (`authorize.pkce = true`, `code_challenge_method=S256`). If your side validates PKCE, compute it with S256; if you cannot, turn it off under `authorize`.
- **`scope`**: `authorize.scope` is space-separated and only sent when non-empty; OIDC always adds `openid`, with duplicates removed.
- **`issuer`**: required for `oidc` (at provider level); the `issuer` in the discovery document must equal it, otherwise the login fails (mix-up defence).
- **One provider, one id** (`[auth.providers.<id>]`), case-sensitive; it decides both the callback path and the identity prefix.

## 4. OIDC

| Item | Behaviour |
|------|-----------|
| Discovery | `{issuer}/.well-known/openid-configuration`, overridable with `oidc.discovery_url` |
| Caching | Discovery and JWKS are each cached for **one hour**; a bad signature or unknown `kid` forces one refetch, but two forced refetches are at least **30 seconds** apart |
| Signature | Only `RS256` / `RS384` / `RS512` are accepted (`oidc.algs`, default `RS256`); `HS256` is rejected during startup validation |
| Claim checks | `iss` equals the configured issuer, `aud` equals `oidc.audience` (defaults to `client_id`), `exp` is in the future, `nonce` matches this login attempt (a requested nonce must come back) |
| Clock | `oidc.clock_skew_secs` defaults to **120 seconds** |
| Client authentication | `oidc.auth`: `client_secret_post` (default) / `client_secret_basic` / `none` (public client with PKCE) |
| Identity | The ID token's `subject_path` (default `/sub`) |

```toml
[auth.providers.corp]
kind = "oidc"
display_name = "Corporate SSO"
issuer = "https://sso.example.com/realms/acme"

[auth.providers.corp.oidc]
client_id = "pointer-web"
client_secret = "replace-with-client-secret"
scopes = ["profile", "email"]
# discovery_url empty → {issuer}/.well-known/openid-configuration
# audience empty → client_id; set it explicitly when the ID token's aud is not client_id
```

## 5. DingTalk

DingTalk's token endpoint is not RFC 6749 shaped: a JSON body, differently cased parameter names, no `redirect_uri` echoed back, and the access token carried in a custom header. `oauth2_userinfo` plus field adaptation covers it — no code change.

```toml
[auth.providers.dingtalk]
kind = "oauth2_userinfo"
display_name = "DingTalk"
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
redirect_uri_param = ""                            # DingTalk does not accept redirect_uri here
access_token_path = "/accessToken"
refresh_token_path = "/refreshToken"
expires_in_path = "/expireIn"

[auth.providers.dingtalk.userinfo]
url = "https://api.dingtalk.com/v1.0/contact/users/me"
token_auth = "header"
token_name = "x-acs-dingtalk-access-token"
token_prefix = ""                                  # raw token, no Bearer prefix
subject_path = "/unionId"
```

| Setting | Why |
|---------|-----|
| `token.encoding = "json"` | DingTalk takes a JSON body, not `application/x-www-form-urlencoded` |
| `grant_type_param` / `client_id_param` / `client_secret_param` | DingTalk uses `grantType` / `clientId` / `clientSecret`, not the RFC 6749 defaults |
| `redirect_uri_param = ""` | An empty value means **do not send** the parameter; DingTalk does not check it |
| `access_token_path = "/accessToken"` | The response field is camelCase `accessToken`, not `access_token` |
| `userinfo.token_name` + `token_prefix = ""` | DingTalk uses a custom header carrying the raw token, without `Bearer ` |
| `userinfo.subject_path = "/unionId"` | `unionId` is stable across apps under one developer; `openId` is app-scoped and changes with the app |

Vendor endpoints: always confirm against the official documentation — <https://open.dingtalk.com/document/>.

## 6. Feishu

Feishu splits authorization and token exchange across two hosts (`accounts.feishu.cn` and `open.feishu.cn`), the exchange takes a JSON body, userinfo uses a standard `Authorization: Bearer`, and the identity field lives at `/data/union_id`.

```toml
[auth.providers.feishu]
kind = "oauth2_userinfo"
display_name = "Feishu"

[auth.providers.feishu.authorize]
url = "https://accounts.feishu.cn/open-apis/authen/v1/authorize"
scope = "contact:contact.base:readonly"            # match the scopes enabled in the developer console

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

| Step | Endpoint | Notes |
|------|----------|-------|
| 1. Authorization page | `GET https://accounts.feishu.cn/open-apis/authen/v1/authorize` | Parameters `client_id`, `response_type=code`, `redirect_uri` (URL-encoded and registered in the developer console), `scope` (space-separated), `state`, optionally `code_challenge` / `code_challenge_method=S256`. Docs: <https://open.feishu.cn/document/common-capabilities/sso/api/obtain-oauth-code> |
| 2. Token exchange | `POST https://open.feishu.cn/open-apis/authen/v2/oauth/token` | JSON body: `grant_type=authorization_code`, `client_id`, `client_secret`, `code`, `redirect_uri` (optionally `code_verifier`); the response has top-level `access_token` / `expires_in` / `refresh_token`. Docs: <https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/authentication-management/access-token/get-user-access-token> |
| 3. User info | `GET https://open.feishu.cn/open-apis/authen/v1/user_info` | Header `Authorization: Bearer <user_access_token>`; the response is `{code, msg, data:{open_id, union_id, name, …}}`. Docs: <https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/reference/authen-v1/user_info/get> |

Key fields:

- `token.encoding = "json"` is already the default; write it out anyway to make troubleshooting easier.
- `token.auth = "client_secret_post"` (default): `client_id` / `client_secret` go in the body.
- `error = { kind = "path_not_equal", path = "/code", ok_value = "0" }`: a successful exchange returns `code` 0, and the HTTP status is not always reliable.
- `userinfo.subject_path = "/data/union_id"`: `union_id` is stable across apps under one developer; `open_id` is app-scoped, so do not use it as the session identity.
- Feishu also offers a v3 token endpoint at `https://accounts.feishu.cn/oauth/v3/token`; this page documents v2, which is still widely used. To move to v3, change `token.url` and re-check the response fields.

Vendor endpoints and fields: always confirm against the official documentation.

## 7. WeCom

WeCom web authorization is a **three-step** chain, and the third step needs both `code` and `access_token`:

| Step | Endpoint | Input |
|------|----------|-------|
| 1. Web authorization | `https://open.weixin.qq.com/connect/oauth2/authorize?appid=<CorpID>&redirect_uri=<urlencoded>&response_type=code&scope=snsapi_base&state=<state>&agentid=<AgentId>#wechat_redirect` | A member opens it inside WeCom |
| 2. App credential | `GET https://qyapi.weixin.qq.com/cgi-bin/gettoken?corpid=<CorpID>&corpsecret=<Secret>` | **Does not take `code`**; it returns an app-level `access_token` |
| 3. Member identity | `GET https://qyapi.weixin.qq.com/cgi-bin/auth/getuserinfo?access_token=<ACCESS_TOKEN>&code=<CODE>` | **Needs `access_token` and `code` together**; returns `userid` (member) or `openid` (non-member) |

Docs: <https://developer.work.weixin.qq.com/document/path/96442>.

**Why it fits**: Pointer's `userinfo` step carries only the `access_token` by default; with `userinfo.code_param` set it also sends the `code` from this login under that parameter name. WeCom's third step — one call carrying `access_token` and `code` — is exactly that shape, so all three steps work and no relay endpoint is needed.

The full configuration (endpoints as documented by the vendor, secrets as placeholders):

```toml
[auth.providers.wecom]
kind = "oauth2_userinfo"
display_name = "WeCom"
issuer = "https://qyapi.weixin.qq.com"

[auth.providers.wecom.authorize]
# the trailing #wechat_redirect marker is required by WeCom; Pointer keeps it last
url = "https://open.weixin.qq.com/connect/oauth2/authorize#wechat_redirect"
scope = "snsapi_base"
extra_params = { appid = "replace-with-corp-id", agentid = "1000002" }

[auth.providers.wecom.token]
url = "https://qyapi.weixin.qq.com/cgi-bin/gettoken"
method = "get"
auth = "none"                                    # gettoken has no OAuth2 client auth
grant_type_param = ""                            # no grant_type
code_param = ""                                  # no code either: empty means "do not send"
client_id_param = ""
redirect_uri_param = ""
access_token_path = "/access_token"
expires_in_path = "/expires_in"
error = { kind = "path_not_equal", path = "/errcode", ok_value = "0" }
error_code_path = "/errcode"
error_message_path = "/errmsg"
extra_params = { corpid = "replace-with-corp-id", corpsecret = "replace-with-corp-secret" }

[auth.providers.wecom.userinfo]
url = "https://qyapi.weixin.qq.com/cgi-bin/auth/getuserinfo"
method = "get"
token_auth = "query"
token_name = "access_token"
token_prefix = ""
code_param = "code"                              # the key line: send the code with userinfo
subject_path = "/userid"
error = { kind = "path_not_equal", path = "/errcode", ok_value = "0" }
error_code_path = "/errcode"
error_message_path = "/errmsg"
```

| Setting | Why |
|---------|-----|
| `userinfo.code_param = "code"` | Turns on "send the code with userinfo": Pointer sends this login's `code` under that parameter name. **Without it only the access token is sent**, which is the default for every other vendor |
| `userinfo.code_auth` (not set here) | Where the code goes; defaults to `token_auth`. Both WeCom calls are GET + query, so it follows query. Set `code_auth = "header"` / `"body"` explicitly to move it (`body` requires `method = "post"`, otherwise **startup fails**) |
| `token.method = "get"` + `token.auth = "none"` | gettoken is not an OAuth2 exchange: GET query, only `corpid` / `corpsecret`, no client authentication |
| `token.code_param = ""` | gettoken takes no `code`; empty means **do not send**. Same for `grant_type_param` / `client_id_param` / `redirect_uri_param` |
| `token.extra_params` | `corpid` / `corpsecret` are fixed extra parameters, passed through `extra_params` |
| `error = { kind = "path_not_equal", path = "/errcode", ok_value = "0" }` | WeCom answers HTTP 200 for both success and failure and signals with `errcode`; set it on both steps |
| `authorize.extra_params` | The authorization page needs the fixed `appid` (CorpID) and `agentid` parameters; `scope = "snsapi_base"` is silent authorization, `snsapi_privateinfo` is needed for sensitive fields (and then `agentid` is mandatory) |
| `#wechat_redirect` at the end of `authorize.url` | The WeCom client uses that marker to decide whether to attach the identity; it is required, and Pointer keeps it last when appending the query |
| `userinfo.subject_path = "/userid"` | A member comes back as `userid`; a non-member (external contact) comes back as `openid`, a different field |

Go-live notes:

- **Register the callback**: `{public_url}/api/auth/callback/wecom` must be in the app's trusted domain list ("web authorization and JS-SDK trusted domain") in the WeCom admin console.
- **`userid` and `openid` are not the same thing**: keep `subject_path = "/userid"` when only employees sign in; if both kinds must sign in, use two providers or prefix the `subject` with the kind.
- **The code is a one-shot, short-lived credential** (up to 512 bytes) — never log it or reuse it.
- **If you would rather not hand `corpsecret` to Pointer**, the relay path still works: exchange the code for a `userid` on your side and send a signed ticket into `token_lookup`; see [ticket redirect](login-ticket-integration.md).

## 8. Field adaptation for non-standard implementations

| Your implementation | Configuration |
|---------------------|---------------|
| Public client, no `client_secret` | `token.auth = "none"`, keep PKCE on |
| Standard RFC 6749 endpoint (form body) | `token.encoding = "form"` |
| Non-standard parameter names (e.g. `grantType`) | Override `grant_type_param` / `grant_type_value` / `code_param` / `client_id_param` / `client_secret_param` / `redirect_uri_param` / `code_verifier_param`; `""` means **do not send** that parameter |
| The authorization endpoint needs fixed extra parameters | `authorize.extra_params` (e.g. `audience` / `prompt`) |
| The token endpoint needs fixed extra parameters | `token.extra_params` |
| The token goes in a custom header | `userinfo.token_name` + `userinfo.token_prefix` (`""` sends the raw token) |
| The token goes in the query or body | `userinfo.token_auth = "query"` / `"body"`; `body` requires `method = "post"`, otherwise **startup fails** |
| userinfo also needs the `code` (e.g. WeCom) | `userinfo.code_param = "code"` — use the parameter name from the vendor's docs; without it only the access token is sent |
| The code and the token travel in different places | `userinfo.code_auth = "header"` / `"query"` / `"body"`, defaulting to `token_auth`; `body` also requires `method = "post"` |
| The identity field is not `sub` | `userinfo.subject_path` (e.g. `/unionId`, `/data/union_id`) |
| Token fields are not at the response top level | `access_token_path` / `refresh_token_path` / `expires_in_path` / `id_token_path` |
| Failure is not signalled by the HTTP status | `error = { kind = "path_not_equal", path = "/code", ok_value = "0" }` or `path_present`; locate the error with `error_code_path` / `error_message_path` |
| Client authentication uses Basic | `token.auth = "client_secret_basic"` |
| The code is exchanged with GET | `token.method = "get"` |

The full field list with defaults is in the `[auth.providers.<id>]` section of [`standalone-deployment.md`](standalone-deployment.md).

## 9. Identity and access control

| Item | Behaviour |
|------|-----------|
| Session identity | `{provider_id}:{subject}`, e.g. `corp:1001`; `subject` is truncated at 120 characters |
| Administrator | **Not** by default; only an exact hit in the server's `[auth].admins` list elevates |
| Allowlist | When `[server].allowed_user_ids` is non-empty it is matched as an **exact whole string**; a miss yields `server_access_denied` and no session is created |
| Isolation | Conversations, projects, memories, attachments and the `SESSION_USER_ID` of `terminal` subprocesses are all scoped to this identity |
| Session storage | Process memory, single instance; a restart drops every live session |

Choosing the subject:

- **Pick an id that is stable across apps.** For Feishu use `union_id` (stable across apps under one developer), not `open_id` (app-scoped); for DingTalk use `unionId`, not the app-scoped `openId`; for OIDC use `sub`, not `email` (which changes and may repeat).
- **For WeCom** use `subject_path = "/userid"` for an employee id; `openid` is a non-member id. The two are semantically different — either split them into separate providers or prefix the `subject` with the kind.
- Write the allowlist entry as `corp:1001`, never just `1001`.

## 10. Failure codes and troubleshooting

The browser only ever lands on `/?platform_login_error=<code>`. The codes that belong to this scenario:

| Code | Meaning | What to check on your side |
|------|---------|----------------------------|
| `invalid_state` | The state cookie does not match the query, or the in-memory pending entry is missing / redeemed / expired | Are there replicas or was the process restarted (pending lives in memory, so **replicas or a restart always reproduce this**); did the callback land on the process that started the login |
| `provider_denied` | Your callback carried `error` | The user refused on the authorization page, or a policy blocked it; read `error` / `error_description` in the redirect URL |
| `missing_code` | The callback has no `code` | Does the authorization endpoint append `code` to `redirect_uri`; is `response_type` set to `code` |
| `exchange_failed` | The exchange failed, the response has no `access_token`, `subject_path` yielded nothing, or an OIDC `iss` / `aud` / `nonce` did not match | The token endpoint's status and body; are the `*_path` values right; for OIDC check `audience` / `subject_path` |
| `ticket_signature_invalid` | ID token signature verification failed (the classifier is shared with ticket redirect) | Is `issuer` / JWKS reachable; does `oidc.algs` match the IdP's signing algorithm |
| `upstream_error` | The request could not be sent: DNS, connection, TLS, timeout | Is your endpoint reachable outbound from `pointer-server`; does it answer within 20 seconds |
| `server_access_denied` | The allowlist did not match | Is `allowed_user_ids` written as the full `provider:subject` string |
| `unknown_provider` | The id in the callback path is not configured | Does `{provider_id}` match the configuration exactly (case-sensitive) |
| `provider_disabled` | The provider is disabled or its configuration is unusable | `enabled`; any validation failure for this provider in the startup log |

The specific reason (including the first 200 characters of the upstream response body) goes only to the server log, prefixed `auth provider:` with `provider=<id>` and `code=<code>`. The full table of all 15 codes is in section 9 of [login.md](login.md).

## 11. Go-live checklist

1. **Self-test in the IdP console first**: walk authorization → exchange → userinfo with your own debugger or `curl`, and only then change the Pointer configuration.
2. **Register `redirect_uri`** so it matches `{public_url}{callback_path}` byte for byte; update both sides when moving between test and production.
3. **No trailing `/` on `public_url`**, and make sure browsers can reach it.
4. **Keep `scope` aligned with the permissions enabled on your side**; for Feishu a missing scope fails on the authorization page and never reaches the callback.
5. **Align clocks**: OIDC allows 120 seconds of skew on `exp` / `iat`; the ticket path allows 30 seconds. Run NTP on both ends.
6. **Run exactly one instance**: pending entries, sessions and replay records live in process memory, so replicas or a restart show up as "sometimes it works, sometimes `invalid_state`".
7. **Keep `client_secret` on the server**, never in the browser or a front-end build artifact.
8. **Write the allowlist entry as the full string**: `corp:1001`.
9. **Run `auth doctor`**: `pointer-server auth doctor --network --exchange` probes authorize / token / userinfo reachability and sends one fake-code exchange.
10. **The entry is missing from the sign-in page**: check `enabled`, `allow_in_managed` (`local_password` needs it explicitly under a managed deployment) and what `GET /api/auth/providers` returns.

## 12. Related documents

| Document | Description |
|----------|-------------|
| [login.md](login.md) | All six login methods; section 4 is OIDC, section 5 is `oauth2_userinfo`, section 9 is the full failure-code table |
| [login-ticket-integration.md](login-ticket-integration.md) | The other integration path: started by the third-party platform, with ticket redirect |
| [standalone-deployment.md](standalone-deployment.md) | `[auth.providers.<id>]` field reference and defaults |
| [standalone-local-login.md](standalone-local-login.md) | Configuration and a signing sample |
| [../user/login.md](../user/login.md) | The end-user and administrator view |
