# Login overview: the six ways in

English | [简体中文](../../zh-CN/developer/login.md)

This page puts all six login methods `pointer-server` supports side by side: who starts it, where the browser goes,
where the identity comes from, and which code the browser sees when it fails.
The complete field list lives in the `[auth.providers.<id>]` section of [`standalone-deployment.md`](standalone-deployment.md);
this page is about **flows and decision order**, and only lists the fields a flow touches.

Every method comes from the provider registry (`[auth.providers.<id>]`): the login page hard-codes no entry and renders whatever
`GET /api/auth/providers` returns. The deployment mode decides the injected default — `standalone` injects `local_password`,
`managed` injects `platform`; an explicit entry with the same id wins, `enabled = false` removes it.

## 1. Overview

### Capability matrix

| `kind` | Started by | Does the browser leave Pointer | Identity source | Typical use | Integration doc |
|--------|------------|-------------------------------|-----------------|-------------|-----------------|
| `platform` | The login page's "platform account" entry; the server hands the browser to the control plane | Yes, to the control plane's `/oauth/authorize` | The user id in the control plane session ticket | Official site / cloud computer / managed deployments | None |
| `oidc` | The login page, `POST /api/auth/login/start` | Yes, to the IdP | The ID token's `subject_path` (default `/sub`) | Corporate SSO with discovery | [OAuth2 / OIDC integration](login-oauth-integration.md) |
| `oauth2_userinfo` | The login page, `POST /api/auth/login/start` | Yes, to `authorize.url` | The userinfo response's `subject_path` | IdPs with only authorize / token / userinfo, e.g. DingTalk | [OAuth2 / OIDC integration](login-oauth-integration.md) |
| `local_password` | The login page form, straight to `POST /api/auth/login/finish` | No | Fixed `local-admin` | The standalone break-glass entry | None |
| `token_lookup` | A third-party portal sends the browser to the callback | Yes, authentication happens on the portal | The ticket's `sub`, or the lookup response's `subject_path` | Portal SSO, a third party redirecting with a ticket | [Ticket redirect integration](login-ticket-integration.md) |
| `platform` (desktop loopback) | The desktop client | Yes, the system browser goes to the control plane | The control plane user id, stored in the local `auth.dat` | Tauri desktop app login | None |

The first five rows are provider `kind` values; the sixth is the desktop shape of `platform`: no browser session cookie,
a loopback callback on this machine plus a local credential file.
`token_lookup` is never the login page's primary entry (`primary_provider_id` excludes it, and the SPA does not render it).

### Endpoint list

| Method / path | Purpose | Notes |
|---------------|---------|-------|
| `GET /api/auth/mode` | Deployment mode | `{"mode":"standalone"}` or `{"mode":"platform"}` |
| `GET /api/auth/providers` | Entries the login page renders | `[{id, display_name, kind, icon, primary}]`, sorted by id |
| `POST /api/auth/login/start?provider=<id>` | Begin a login | Redirect kinds return `{authorize_url}` and set `pointer_oauth_state`; `local_password` only issues a captcha; `token_lookup` is rejected |
| `POST /api/auth/login/finish?provider=<id>` | Submit credentials | Only `local_password` accepts a body; every other kind is rejected |
| `GET /api/auth/callback/:provider` | Unified callback | Used when a provider sets no `callback_path` |
| `GET /api/auth/oauth/callback` | `platform`'s default callback | `PLATFORM_CALLBACK_PATH`, kept so the control plane's allowlist does not change |
| `POST /api/auth/logout` | Sign out | `204`; clears the cookie and the in-memory session |
| `POST /api/auth/refresh` | Refresh and return the session view | Returns `PlatformSessionView` |

A provider whose `callback_path` differs from the unified path gets its own route at startup; two providers configured on one
callback path **fail at startup** rather than being resolved at runtime.

Success and failure are both a **307** (`Redirect::temporary`): success lands on `/?auth=success`, failure on
`/?platform_login_error=<code>`. The browser only ever sees a code — no upstream prose; details go to the server log.

## 2. Scenario 1: `platform` (official site / cloud computer)

**When this applies**: a managed deployment where the control plane (official site, cloud computer) owns the identity.
The server is a **public client**: PKCE, no `client_secret`.

```mermaid
sequenceDiagram
    autonumber
    participant B as "Browser / SPA"
    participant S as "pointer-server"
    participant C as "Control plane"
    B->>S: POST /api/auth/login/start?provider=platform
    S->>S: generate PKCE and state, record pending for 600 s
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>C: go to {api_base}/oauth/authorize?client_id=pointer-server&code_challenge_method=S256
    C->>C: user signs in and consents
    C-->>B: 302 {public_url}/api/auth/oauth/callback?code=…&state=…
    B->>S: GET /api/auth/oauth/callback?code=…&state=…
    S->>S: compare state cookie with the query, take pending once
    S->>C: POST {api_base}/auth/app/token, grant_type=authorization_code
    C-->>S: access_token + refresh_token + user info
    S->>S: set_session, issue_session writes web_sessions
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
    B->>S: POST /api/auth/refresh, triggered by auth=success
    S-->>B: PlatformSessionView
```

### Details

| Item | Value / behaviour |
|------|-------------------|
| `login/start` response | `{ "authorize_url": "…" }` plus `pointer_oauth_state` (HttpOnly, SameSite=Lax, `OAUTH_PENDING_TTL` = 600 s) |
| Authorize URL | `{POINTER_API_BASE}/oauth/authorize?client_id=<id>&redirect_uri=<urlencoded>&code_challenge=<S256>&code_challenge_method=S256&state=<state>` |
| `client_id` | The server uses `POINTER_OAUTH_CLIENT_ID`, default `pointer-server`; the desktop uses `pointer-desktop`. Their redirect_uri rules differ, and **the exchange must reuse the id the authorize request used** |
| `redirect_uri` | `{public_url}{callback_path}`; `callback_path` defaults to `/api/auth/oauth/callback` |
| state binding | Two checks: the `pointer_oauth_state` cookie must match the query `state`, and the in-memory `auth_pending` entry must exist (taken by `state` + provider id and deleted immediately) |
| Exchange request | `POST {api_base}/auth/app/token`, JSON: `grant_type` = `authorization_code`, `client_id`, `code`, `code_verifier`, `redirect_uri`, `client_env` |
| Refresh | `POST /api/auth/refresh` → `refresh_if_needed()`: an access token counts as expired 300 s early; the same endpoint takes `grant_type` = `refresh_token`, `client_id`, `refresh_token` |
| Refresh failure classes | `401` / `403` / `invalid_refresh_token` are a real sign-out; `408` / `429` / `5xx` and transport errors without a status are transient and retried once plus three times (800 ms → 2 s → 4 s) — see [`platform-auth-refresh-errors.md`](platform-auth-refresh-errors.md) |
| Sign out | `POST /api/auth/logout` → `204`; clears `pointer_web_session` and deletes the in-memory session (the control plane session is not revoked here) |
| Session cookie | `pointer_web_session`, `Path=/; HttpOnly; SameSite=Lax; Max-Age=30 days`; `Secure` is appended when `public_url` is `https://` |

### Failure

| Code | Trigger |
|------|---------|
| `missing_code` | The callback carries no `code` |
| `invalid_state` | Cookie missing, cookie/query mismatch, or no pending entry (expired, already redeemed, process restarted, landed on another instance) |
| `exchange_failed` | The code exchange failed (invalid code, client mismatch, …) |
| `server_access_denied` | The identity resolved but is not in `allowed_user_ids` |
| `provider_disabled` / `unknown_provider` | The callback hit a disabled or unknown provider |
| `upstream_error` | Network / DNS / timeout during the exchange |
| `password_login_required` | Credentials submitted to `login/finish` for a redirect provider; a missing `public_url` at `login/start` is a plain-text 500 instead |

## 3. Scenario 2: `token_lookup` (a third party redirects with a ticket)

**When this applies**: the user is already authenticated on a third-party portal, which sends the browser to Pointer with a
short-lived ticket. Pointer starts nothing and renders no button; it only turns the ticket into a session at the callback.
The two verification shapes are **mutually exclusive** and chosen by configuration.
For the integrator-facing contract (ticket format, lookup endpoint requirements, error codes and go-live checklist)
see [login-ticket-integration.md](login-ticket-integration.md).

### 3.1 Signed ticket (`signing.secret`)

```mermaid
sequenceDiagram
    autonumber
    participant B as "Browser"
    participant P as "Third-party portal"
    participant S as "pointer-server"
    B->>P: the user signed in on the portal
    P->>P: sign a short-lived HS256 ticket
    P-->>B: 302 {public_url}/api/auth/callback/portal?ticket=<jwt>
    B->>S: GET /api/auth/callback/portal?ticket=<jwt>
    S->>S: verify locally, no call to the portal
    S->>S: check sub / exp / iat / aud / jti
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### 3.2 Ticket lookup (`lookup.url`)

```mermaid
sequenceDiagram
    autonumber
    participant B as "Browser"
    participant P as "Third-party portal"
    participant S as "pointer-server"
    B->>P: the user signed in on the portal
    P-->>B: 302 {public_url}/api/auth/callback/portal?ticket=<opaque>
    B->>S: GET /api/auth/callback/portal?ticket=<opaque>
    S->>P: call lookup.url with param=ticket
    P-->>S: 2xx + JSON identity object
    S->>S: read sub / exp / iat through restricted pointers, record replay
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### Details

| Item | Value / behaviour |
|------|-------------------|
| Entry URL | `GET {public_url}{callback_path}?{ticket_param}={ticket}`; `callback_path` defaults to `/api/auth/callback/{provider_id}`, `ticket_param` to `ticket` |
| Two shapes | `signing.secret` (signed ticket) and `lookup.url` (lookup) are **either / or**; setting both or neither **fails at startup**; `secret_prev` requires `signing.secret` |
| Ticket format | JWT compact: `base64url(header).base64url(payload).base64url(hmac-sha256)`, header fixed to `{"alg":"HS256","typ":"SSO"}`, `HS256` only |
| Signing keys | Try `signing.secret`, then `signing.secret_prev` (rotation window) |
| Claims | `sub` (required), `aud`, `iat`, `exp`, `jti`, `name`; the paths can be overridden with `subject_path` / `audience_path` / `expires_at_path` / `issued_at_path` / `ticket_id_path` |
| Lookup request | `method` defaults to `get`; for `post`, `encoding` defaults to `form` and accepts `json`; the parameter name `param` defaults to `ticket`; a configured `token` adds `Authorization: Bearer <token>`; 20 s timeout; the response must be 2xx + a JSON object |
| Field mapping | Restricted JSON Pointer: segments allow `A-Za-z0-9_.-` only, no `~` escapes, wildcards or expressions; `subject_path` defaults to `/sub`, `expires_at_path` to `/exp`, `issued_at_path` to `/iat` |
| Check order | `sub` → `exp` (default `/exp`) → `iat` (default `/iat`; later than now fails) → `aud` (**only** when both `signing.audience` and `audience_path` are non-empty) → replay → signature (signed tickets) |
| Replay protection | Use `jti` (default `/jti`) when present, else `sha256(ticket)`; kept for `max(exp-now, 60) + 60` seconds, 60 s minimum; scoped per provider, in process memory |
| Clock skew | `clock_skew_secs` defaults to 30 s |
| Identity | `{provider_id}:{subject}` with `subject` truncated to 120 characters; the nickname is the first non-empty of `name` / `preferred_username` / `nickname` / `email` |
| Login page | `token_lookup` never appears there; `login/start` or `login/finish` on it answers 400 `ticket_entry_only` |

### Failure

| Code | Trigger |
|------|---------|
| `ticket_missing` | The callback lacks the `ticket_param` parameter, or it is empty |
| `ticket_expired` | `exp` has passed (clock skew included) |
| `ticket_replayed` | That ticket id was already redeemed |
| `ticket_signature_invalid` | Not a three-part JWS, header is not base64url JSON, `alg` is not `HS256`, the signature does not match, or the lookup response is not JSON |
| `ticket_invalid` | No `sub`, or `aud` does not match `signing.audience` |
| `upstream_error` | The lookup request could not be sent, timed out, hit a connection / DNS error, or the endpoint answered non-2xx |
| `exchange_failed` | Another unclassified failure (for example `iat` in the future) |
| `provider_disabled` / `unknown_provider` | The callback hit a disabled or unknown provider |
| `server_access_denied` | The identity is not in `allowed_user_ids` |

## 4. Scenario 3: `oidc`

**When this applies**: the corporate IdP publishes OIDC discovery and you want the identity confirmed by the ID token rather
than a userinfo endpoint.
The integrator-facing configuration, signature checks and field adaptation are in [login-oauth-integration.md](login-oauth-integration.md).

```mermaid
sequenceDiagram
    autonumber
    participant B as "Browser / SPA"
    participant S as "pointer-server"
    participant I as "Corporate IdP"
    B->>S: POST /api/auth/login/start?provider=corp
    S->>I: GET {issuer}/.well-known/openid-configuration
    I-->>S: authorization / token / jwks endpoints
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>I: 302 authorize?response_type=code&state=…&nonce=…&code_challenge=…
    I->>I: user authenticates
    I-->>B: 302 {public_url}/api/auth/callback/corp?code=…&state=…
    B->>S: GET /api/auth/callback/corp?code=…&state=…
    S->>S: check the state cookie and the pending entry
    S->>I: POST token_endpoint, exchange the code for an id_token
    I-->>S: id_token
    S->>I: GET jwks_uri
    I-->>S: public keys
    S->>S: verify the signature, then iss / aud / exp / nonce
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### Details

| Item | Value / behaviour |
|------|-------------------|
| Discovery | `{issuer}/.well-known/openid-configuration`, overridable with `oidc.discovery_url`; the document's `issuer` must equal the configured one (mix-up defence) |
| Caching | Discovery and JWKS are each cached for one hour; a bad signature or unknown `kid` forces one refetch, but two forced refetches are at least 30 s apart |
| Authorize parameters | `response_type=code`, `client_id`, `redirect_uri`, `state`, `scope` (`openid` plus `scopes`, de-duplicated), `nonce`; `authorize.pkce` defaults on and then sends `code_challenge` and `code_challenge_method=S256`; `authorize.url` overrides the discovered endpoint and `extra_params` appends static parameters |
| Client authentication | `oidc.auth`: `client_secret_post` (default, id + secret in the body) / `client_secret_basic` / `none` (public client, PKCE required) |
| Exchange request | `POST token_endpoint`, form: `grant_type=authorization_code`, `code`, `redirect_uri`, client credentials, `code_verifier` |
| Signature | Only `RS256` / `RS384` / `RS512` are accepted (`oidc.algs`, default `RS256`); `HS256` is rejected during startup validation |
| Claim checks | `iss` equals the configured issuer, `aud` equals `oidc.audience` (defaults to `client_id`), `exp` is in the future, `nonce` matches this login attempt (a requested nonce must come back) |
| Clock skew | `oidc.clock_skew_secs` defaults to 120 s |
| Identity | The ID token's `subject_path` (default `/sub`) → `{provider_id}:{subject}` |
| Callback path | Defaults to `/api/auth/callback/{provider_id}`; `callback_path` overrides it |

### Failure

| Code | Trigger |
|------|---------|
| `invalid_state` | The state cookie is missing or mismatched, or the pending entry was taken / expired / lives on another instance |
| `provider_denied` | The IdP callback carried `error` (user refused, policy blocked) |
| `missing_code` | The callback has no `code` |
| `ticket_signature_invalid` | ID token verification failed (the classifier is shared; the log line names the provider and the reason) |
| `exchange_failed` | The exchange failed, no `id_token`, or `iss` / `aud` / `nonce` did not match |
| `upstream_error` | Network / DNS / timeout on discovery, the exchange, or JWKS |
| `server_access_denied` | The identity is not in `allowed_user_ids` |

## 5. Scenario 4: `oauth2_userinfo`

**When this applies**: the IdP has no discovery and only authorize / token / userinfo, or it does not follow RFC 6749
(DingTalk and friends) and needs field-level adaptation.
Concrete configuration for DingTalk, Feishu and WeCom is in [login-oauth-integration.md](login-oauth-integration.md).

```mermaid
sequenceDiagram
    autonumber
    participant B as "Browser / SPA"
    participant S as "pointer-server"
    participant I as "IdP"
    B->>S: POST /api/auth/login/start?provider=corp-oauth
    S-->>B: 200 {authorize_url} + Set-Cookie pointer_oauth_state
    B->>I: 302 authorize.url?response_type=code&client_id=…&scope=…&state=…
    I->>I: user authenticates
    I-->>B: 302 {public_url}/api/auth/callback/corp-oauth?code=…&state=…
    B->>S: GET /api/auth/callback/corp-oauth?code=…&state=…
    S->>S: check the state cookie and the pending entry
    S->>I: POST token.url, exchange the code for an access_token
    I-->>S: access_token
    S->>I: GET userinfo.url with the access token (plus the code when code_param is set)
    I-->>S: identity JSON
    S->>S: read the stable id from subject_path
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
```

### Details

| Item | Value / behaviour |
|------|-------------------|
| Authorize URL | `authorize.url` (required) plus `response_type=code`, `client_id` (from `token.client_id`), `redirect_uri`, `state`, `scope`; PKCE defaults on; `nonce` is sent (generated per attempt); `extra_params` appends more |
| Exchange request | `token.url`; `token.method` defaults to `post`; `token.encoding` defaults to `json`, so a standard endpoint needs `form`; `token.auth` defaults to `client_secret_post`, with `client_secret_basic` / `none` as alternatives |
| Parameter names | Overridable one by one: `grant_type_param` / `code_param` / `client_id_param` / `client_secret_param` / `redirect_uri_param` / `code_verifier_param`; `""` means **do not send** that parameter |
| Token extraction | `access_token_path` defaults to `/access_token`; `refresh_token_path` / `expires_in_path` / `id_token_path` are optional |
| Userinfo request | `userinfo.method` defaults to `get`; `token_auth` defaults to `header` (`Authorization: Bearer <token>`), with `query` / `body` (`body` requires `post`); `token_name` / `token_prefix` can be renamed, and `token_prefix = ""` sends the raw token; a non-empty `code_param` also sends this login's `code` (WeCom), placed by `code_auth`, which defaults to `token_auth` |
| Identity | `userinfo.subject_path` defaults to `/sub` and accepts vendor fields such as `/unionId` → `{provider_id}:{subject}` |
| Failure detection | `error` defaults to `http_status` (non-2xx fails) and can be `path_not_equal` (e.g. `{ path = "/errcode", ok_value = "0" }`) or `path_present`; `error_code_path` / `error_message_path` locate the error fields |
| Timeout | 20 s per request |

### Failure

| Code | Trigger |
|------|---------|
| `invalid_state` | The state cookie is missing or mismatched, or the pending entry is gone |
| `provider_denied` | The callback carried `error` |
| `missing_code` | The callback has no `code` |
| `exchange_failed` | The exchange or userinfo call failed: non-2xx, an `error` rule matched, no `access_token`, or no `subject_path` |
| `upstream_error` | Network / DNS / timeout |
| `server_access_denied` | The identity is not in `allowed_user_ids` |

## 6. Scenario 5: `local_password`

**When this applies**: a standalone deployment with no IdP needs a break-glass entry. There is exactly one account
(`username` + `password_hmac` under `[auth.local]`), so it **cannot** provide multi-user isolation.

```mermaid
sequenceDiagram
    autonumber
    participant B as "Browser / SPA"
    participant S as "pointer-server"
    B->>S: POST /api/auth/login/start?provider=local_password
    S->>S: issue a single-use captcha, 5 min TTL
    S-->>B: 200 {provider, kind, captcha{captchaId, imageSvg}}
    B->>B: user types username, password, captcha
    B->>S: POST /api/auth/login/finish with username / password / captchaId / captcha
    S->>S: cooldown check, captcha check, password digest check
    S-->>B: 200 PlatformSessionView + Set-Cookie pointer_web_session
```

### Details

| Item | Value / behaviour |
|------|-------------------|
| `login/start` | Issues a captcha only, takes no credentials: `{ provider, kind, captcha: { captchaId, imageSvg } }` |
| Captcha | Four characters, in process memory, 5 min TTL, **single use** (verified and consumed); at most 512 live challenges, the oldest is evicted |
| `login/finish` body | `{ username, password, captchaId, captcha }`, camelCase field names |
| Success | `200` + `PlatformSessionView` + `Set-Cookie: pointer_web_session`; no `?auth=success` redirect is involved |
| Identity | Fixed `local-admin`, and an administrator (`ListScope::All`: sees every user's conversations and projects) |
| Failure order | Rate limit / cooldown first, then the captcha, then the password digest |
| Cooldown | After a 401 from `login/finish`, that IP is cooled down for `finish_fail_backoff_secs` (default 3 s); a success clears it |

### Failure

| Status | Code | Trigger |
|--------|------|---------|
| 401 | `invalid_captcha` | Wrong, expired, or already used captcha |
| 401 | `invalid_credentials` | Wrong username or password; an unconfigured account returns the same code (the log distinguishes them) |
| 429 | `too_many_attempts` | That IP is inside the failure cooldown |
| 429 | `rate_limited` | That IP exceeded `per_ip_per_minute` `login/start` calls this minute |
| 429 | `login_capacity_reached` | In-flight logins already reached `max_pending` |

Rate-limit keys and the `trusted_proxies` rules live in the `[auth.rate_limit]` section of [`standalone-deployment.md`](standalone-deployment.md).

## 7. Scenario 6: desktop client loopback

**When this applies**: a Tauri desktop app signing in to the control plane. It does not go through `pointer-server`'s browser
session and has no `pointer_web_session` cookie.

```mermaid
sequenceDiagram
    autonumber
    participant D as "Desktop client"
    participant B as "System browser"
    participant C as "Control plane"
    D->>D: generate PKCE, state fixed to pointer-app
    D->>D: bind 127.0.0.1 scanning up from 19427, then probe loopback
    D->>B: open {api_base}/oauth/authorize?client_id=pointer-desktop&code_challenge_method=S256
    B->>C: user signs in and consents
    C-->>B: 302 http://127.0.0.1:{port}/callback?code=…&state=…
    B->>D: GET /callback?code=…&state=…
    D-->>B: 302 {api_base}/?desktop_oauth=success
    D->>C: POST {api_base}/auth/app/token to exchange the code
    C-->>D: session and credentials, written to the local auth.dat
```

### Details

| Item | Value / behaviour |
|------|-------------------|
| Callback address | `http://127.0.0.1:{port}/callback`, bound to the loopback interface only |
| Port | Preferred 19427 (`POINTER_OAUTH_LOOPBACK_PORT` overrides), scanning up to 32 ports; each login starts at **the port after the last success**, so a browser reusing a keep-alive connection cannot cause "first login works, the next one hangs" |
| Loopback probe | Self-connects before opening the browser, proving the listener actually works |
| `client_id` | Defaults to `pointer-desktop` (`POINTER_OAUTH_CLIENT_ID` overrides); the server uses `pointer-server`, and the two are not interchangeable |
| `state` | Fixed to `pointer-app` and compared on the callback |
| Callback handling | Connections are accepted concurrently: invalid or empty ones are dropped fast so they cannot block the real callback; timeout is `OAUTH_CALLBACK_TIMEOUT_SEC` = 300 s |
| Browser landing | On a valid `code` it immediately `302`s to `{api_base}/?desktop_oauth=success`; the listener keeps serving during the exchange, so repeat visits also land on the home page instead of stalling on `127.0.0.1` |
| Credential storage | After a successful exchange the refresh token is written to the local `auth.dat`; the access token stays in memory |

### Failure

The desktop flow has no `platform_login_error` redirect; failures surface in the client:

| Symptom | Cause |
|---------|-------|
| `oauth callback timeout` | No valid `code` reached the loopback listener within 300 s |
| `platform_login_cancelled` | The user cancelled the wait |
| `no free loopback port in range …` | All 32 ports from 19427 up are taken |
| Exchange failure | Classified as a real sign-out or a transient failure by the rules in [`platform-auth-refresh-errors.md`](platform-auth-refresh-errors.md) |

## 8. Sessions and identity

### Browser session

| Item | Value |
|------|-------|
| Cookie name | `pointer_web_session` |
| Attributes | `Path=/; HttpOnly; SameSite=Lax; Max-Age=30 days`; `Secure` is appended when `public_url` is `https://` |
| Login-in-progress state | The `pointer_oauth_state` cookie plus the in-memory `auth_pending` entry (600 s TTL); the cookie is cleared on success |
| Storage | Process memory (`web_sessions` / `auth_pending` / captchas / rate-limit counters are all in memory) |
| Single-instance rule | No replicas, no load balancer; a restart invalidates every live session and every unfinished login; this version ships no external session store |

### User id mapping

| Login method | Session `user.id` | Administrator |
|--------------|-------------------|---------------|
| `platform` (browser) | The user id returned by the control plane | Only via `is_platform_admin` in the control plane ticket |
| `platform` (desktop) | Same, kept in the local credential file | Same |
| `oidc` / `oauth2_userinfo` / `token_lookup` | `{provider_id}:{subject}`, `subject` truncated to 120 characters | No, unless it matches the `[auth].admins` list |
| `local_password` | Fixed `local-admin` | Yes |
| IM channels | `sender_id` for direct messages, `conversation_key` for group sessions | No |

Administrator status is the union of "platform admin" and "local admin": platform admin comes only from the control plane
ticket; local admin means the desktop shell, an exact hit in the `[auth].admins` list, or a local operator session under
`standalone` (`local-admin` or no web session). An SSO `{provider}:{subject}` id is not a local admin.

### Isolation

| Object | Rule |
|--------|------|
| Conversation list / sidebar search / project list | `ListScope`: administrators get `All`, everyone else only rows whose `session_user_id` matches |
| Project create / update / delete | Always owner-scoped; "see all" does not grant mutating someone else's project |
| Memories and attachments | `memories/{session_user_id}/`, `session-sandboxes/{session_user_id}/`; an empty id falls back to `_anonymous/` |
| Default project | One per non-empty user id at `users/{user-key}/data/workspaces/default` |
| `terminal` child process | A non-empty `session_user_id` is injected as `SESSION_USER_ID` |

Details: [`session-user-id.md`](session-user-id.md).

### Access allowlist

`[server].allowed_user_ids` (environment variable `POINTER_SERVER_ALLOWED_USER_IDS`, comma-separated):

- Empty means no restriction: any identity a provider accepts can sign in. A publicly reachable instance must set it.
- Non-empty means **exact full-string matching**. A federated id is `{provider_id}:{subject}`, so the list needs the whole
  string; listing only the `subject` will not match.
- `local_password` is exempt (the break-glass account); every other kind that misses the list gets `server_access_denied`
  and **no session is created**.

### Refresh and sign-out

| Action | Endpoint | Behaviour |
|--------|----------|-----------|
| Refresh | `POST /api/auth/refresh` | Exchanges the token when needed and returns `PlatformSessionView`; the browser triggers it via `?auth=success` or `ensureFreshSession` |
| Sign out | `POST /api/auth/logout` | `204`; deletes the in-memory session, clears the cookie, clears platform-side in-memory state |

## 9. Failure code reference

### Redirect codes (307 → `/?platform_login_error=<code>`)

| Code | Meaning |
|------|---------|
| `missing_code` | The callback has no `code` |
| `invalid_state` | The state cookie does not match the query, or the pending entry is missing / redeemed / expired |
| `unknown_provider` | The callback or `login/start` names a provider that does not exist |
| `provider_disabled` | The provider exists but has `enabled = false` |
| `provider_denied` | The IdP callback carried `error` (user refused or policy blocked) |
| `exchange_failed` | Unclassified failure in the exchange / signature / field mapping |
| `server_access_denied` | The identity is not in `allowed_user_ids` |
| `password_login_required` | `login/finish` on a redirect provider, or the callback on `local_password` |
| `ticket_entry_only` | `login/start` / `login/finish` on `token_lookup` (it is entered from the portal only) |
| `ticket_missing` | The callback lacks the ticket parameter, or the ticket is empty |
| `ticket_expired` | The ticket has expired |
| `ticket_replayed` | The ticket was already redeemed |
| `ticket_signature_invalid` | The ticket / ID token is malformed or its signature is invalid; the lookup response is not JSON |
| `ticket_invalid` | The ticket has no `sub`, or `aud` does not match |
| `upstream_error` | The upstream request could not be sent, timed out, hit DNS / connection errors, or the lookup endpoint answered non-2xx |

The first six and the last two are shared by every kind; `ticket_*` codes come mostly from `token_lookup`, though
`ticket_signature_invalid` also covers a failed OIDC signature (the classifier is shared and keys off the failure text; the
log line names the provider and the reason).

### Direct response codes (`login/start` / `login/finish`)

| Status | Body | Trigger |
|--------|------|---------|
| 400 | `unknown_provider` | The provider id does not exist |
| 400 | `provider_disabled` | The provider is disabled |
| 400 | `ticket_entry_only` | start / finish on `token_lookup` |
| 400 | `password_login_required` | finish on a redirect provider |
| 400 | `invalid_state` | Recording the pending entry failed (not a capacity problem) |
| 401 | `invalid_captcha` | The `local_password` captcha is wrong |
| 401 | `invalid_credentials` | The `local_password` username or password is wrong |
| 429 | `rate_limited` | This IP exceeded the per-minute start budget |
| 429 | `too_many_attempts` | This IP is inside the failure cooldown |
| 429 | `login_capacity_reached` | In-flight logins reached `max_pending` |
| 500 | `POINTER_SERVER_PUBLIC_URL 未配置；…` | A redirect login started without a `public_url` (plain text, not a code) |
| 502 | `provider_authorize_failed` | Building the authorize URL failed (the driver errored) |

Success paths: `login/finish` returns `200` plus the session view; redirect kinds end with `307 /?auth=success`.

## 10. Self-checks and troubleshooting

### auth doctor

```bash
pointer-server auth doctor                    # read-only, no network
pointer-server auth doctor --network          # also probe authorize / token / userinfo / lookup reachability
pointer-server auth doctor --exchange         # send one fake-code token request to oauth2_userinfo / oidc
pointer-server auth doctor --config /etc/pointer/pointer-server.toml
```

It prints "item → verdict → fix" for: config parsing, deployment mode and the injected provider, registry validation,
whether the default provider is usable, whether `public_url` is https, callback path conflicts, and the session-store
constraint. Any `FAIL` exits with code 1, so it works as a deployment gate. Parameter details: [`cli.md`](cli.md).

### Log prefixes

| Prefix | Where it comes from |
|--------|---------------------|
| `auth provider:` | Provider start / callback / failure classification, with `provider=<id>` and `code=<code>` |
| `platform_auth:` | Control plane exchange, refresh, and desktop loopback (`bound port` / `loopback probe` / `accepted oauth callback` / `listener closed`) |
| `local_auth:` | Password login and the local account |
| `auth:` | Rate limiting and in-flight capacity (`login/start rate limited` / `in-flight login capacity reached`) |
| `server_access:` | Allowlist rejections and the startup allowlist check |
| `captcha:` | Captcha issuance and eviction |

A failure redirect carries only the code; the real cause is in the warn line under the matching prefix.

### Common traps

| Symptom | Cause | Fix |
|---------|-------|-----|
| Coming back from the portal lands on the login page again and the server log shows no callback | `public_url` ends with `/`, so the path becomes `//api/auth/callback/<id>` and matches no route | Drop the trailing `/`; `auth doctor` warns about it |
| A ticket keeps working after it should have expired | A custom `expires_at_path` points at the wrong path, or the ticket carries no `exp` | Keep the default `/exp`, or check the ticket's claim layout |
| `aud` is configured but never enforced | It is only checked when both `signing.audience` and `audience_path` are non-empty; `audience_path` defaults to empty | Set `audience_path = "/aud"` explicitly |
| The same ticket fails the second time with `ticket_replayed` | Replay protection keys on the ticket id (`jti`, else `sha256(ticket)`) | Mint a fresh ticket per redirect; log out before switching users in one browser |
| The callback reports `invalid_state` although it worked before a restart | The login started on one process and the callback landed on another (replicas, rolling deploy, restart) | Run exactly one instance; see [`standalone-local-login.md`](standalone-local-login.md) |
| The allowlist contains the `sub` but login is still refused | A federated id is the full `{provider_id}:{subject}` string | List the whole string |
| An expected entry is missing from the login page | `enabled = false`, or it is a `token_lookup` provider (never rendered there) | Check what `GET /api/auth/providers` returns |

Related documents: [`standalone-local-login.md`](standalone-local-login.md), [`standalone-deployment.md`](standalone-deployment.md), [`session-user-id.md`](session-user-id.md), [`platform-auth-refresh-errors.md`](platform-auth-refresh-errors.md), [`desktop-oauth-web-integration.md`](desktop-oauth-web-integration.md), [`cli.md`](cli.md).
