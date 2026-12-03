# Third-party sign-in: ticket redirect

English | [简体中文](../../zh-CN/developer/login-ticket-integration.md)

For **portal and IdP integrators**: the user is already signed in on your side and should land in Pointer from one entry, without entering a separate Pointer account and password.

Before you start: `pointer-server` is deployed, `public_url` is reachable from users' browsers, and you can change the server configuration and restart the process.

The contract in one sentence: **the browser opens the entry address with a short-lived ticket, Pointer validates it, sets the session cookie and redirects to the home page**. Pointer starts no login and renders no button; how the ticket is produced is up to you.

> The overview of all login methods, the per-scenario sequence diagrams and the full table of 15 failure codes are in [login.md](login.md). This page is the integrator-facing part of that contract and matches section 3 there.
>
> OAuth2 / OIDC integration — the flow the Pointer sign-in page starts by sending the browser to the IdP — is a separate path: [login-oauth-integration.md](login-oauth-integration.md).

## 1. Who does what

```mermaid
sequenceDiagram
    autonumber
    participant P as "Third-party platform"
    participant B as "Browser"
    participant S as "pointer-server"
    B->>P: user already signed in on the platform
    P->>P: sign a short-lived ticket, or fetch an opaque ticket
    P-->>B: 302 entry address + ticket
    B->>S: GET {public_url}{callback_path}?{ticket_param}={ticket}
    S->>S: validate or exchange, check sub / exp / iat / aud / replay
    S-->>B: 307 /?auth=success + Set-Cookie pointer_web_session
    Note over B,S: failure is also 307, landing on /?platform_login_error=code
```

| Item | Third-party platform | Browser | pointer-server |
|------|----------------------|---------|----------------|
| User authentication | Runs and keeps its own session | Carries the platform session | Not involved |
| Ticket | Signs it (signed ticket), or exposes a "ticket to user info" endpoint (lookup) | Performs one redirect, never reads the ticket | Validates or exchanges it |
| Entry address | Configured as a button / menu item, then a 302 | Navigates | Registers the callback route |
| Session | Unaware | Stores `pointer_web_session` | Writes and checks it |
| Failure display | May show its own message page | Lands on `/?platform_login_error=code` | Returns only the code; the reason goes to the server log |
| Identity | Keeps `sub` stable and unique | — | Builds `{provider_id}:{subject}`, checks the allowlist |

## 2. Pick one ticket type first

| What you can provide | Ticket type | Server configuration | What you build |
|----------------------|-------------|----------------------|----------------|
| An HMAC key shared with Pointer, so you can sign a JWT | **Signed ticket** (recommended; no extra request at sign-in) | `token_lookup.signing.secret` | Ticket signing |
| Only an opaque string (your own access_token, a one-time code), but you can expose a "ticket to user info" endpoint | **Ticket lookup** | `token_lookup.lookup.url` | A validation endpoint |
| Only RS256 / JWKS signing, no shared secret | **Not supported** for direct validation | — | Add a lookup endpoint and use ticket lookup |

The server picks exactly one shape from configuration — **there is no runtime fallback**. Setting both `signing.secret` and `lookup.url`, or neither, makes the service **fail to start**.

A signed ticket has the shortest path and validates offline, at the cost of holding the key on both sides. Ticket lookup keeps validation on your side, at the cost of one extra server call per sign-in and requiring Pointer to reach that endpoint.

## 3. The entry contract

Both ticket types share the same entry:

```text
GET {public_url}{callback_path}?{ticket_param}={ticket}
```

| Item | Value / behaviour |
|------|-------------------|
| Method | `GET` only, issued as a browser **navigation** (`302` or `location.href`); not an XHR, so there is no CORS involved |
| `{public_url}` | The public address configured on the server, **without a trailing `/`** |
| `{callback_path}` | Defaults to `/api/auth/callback/{provider_id}`; can be overridden with `callback_path` |
| `{provider_id}` | The id of `[auth.providers.<id>]` in the server configuration; case-sensitive |
| `{ticket_param}` | Defaults to `ticket`; `ticket_param` renames it to whatever you prefer (e.g. `token`) |
| Headers / cookies | None needed; the ticket is the credential |
| Success | `307` → `/?auth=success` with `Set-Cookie: pointer_web_session=…` (`HttpOnly`, `SameSite=Lax`, 30 days; `Secure` added when `public_url` is https) |
| Failure | `307` → `/?platform_login_error={code}`; the code only, never any upstream text |

Example:

```text
https://agent.example.com/api/auth/callback/portal?ticket=eyJhbGciOiJIUzI1NiIsInR5cCI6IlNTTyJ9.eyJzdWIiOiIxMDAxIn0.…
```

Three things to keep in mind:

- **One ticket, one use.** The ticket is consumed on success; refreshing the callback URL, pressing Back, or forwarding the address to someone else yields `ticket_replayed`. To get back in, fetch a fresh ticket from your platform.
- **To switch users in one browser, sign out of Pointer first.** Otherwise the browser still carries the previous user's cookie and the new ticket opens the previous user's session.
- **Never edit the entry address by hand.** The ticket is generated on the spot; changing one character invalidates it. Do not save it as a long-lived link or put it in documentation.

## 4. Signed ticket specification

### 4.1 Format

A compact JWS. Only `HS256` is accepted (`none`, `RS256` and `ES256` are rejected):

```text
base64url(header) . base64url(payload) . base64url(HMAC-SHA256(secret, header + "." + payload))
```

The header must be exactly this line (field names, order, no spaces):

```json
{"alg":"HS256","typ":"SSO"}
```

base64url encoding without `=` padding.

### 4.2 Claims

| Field | Required | Description |
|-------|----------|-------------|
| `sub` | Yes | The user's stable, unique id on your platform (employee ID / email / IdP subject). It must never change for one person and never repeat across people |
| `exp` | Strongly recommended | Expiry as seconds since the Unix epoch; a TTL of 60–120 seconds is a good default. **A ticket without `exp` never expires** |
| `iat` | Recommended | Issue time in seconds since the epoch; a value later than Pointer's clock (plus the 30-second skew) is rejected |
| `jti` | Recommended | A random one-time id used as the replay key; without it the server falls back to `sha256(ticket)` |
| `aud` | As needed | Checked only when the server sets both `signing.audience` and `audience_path`; then it must match |
| `name` | No | Display name |

### 4.3 Signing notes

- Keep the secret on both servers only — **never ship it to the browser**.
- Sign a fresh ticket for every redirect; do not reuse one.
- Use **second**-precision Unix timestamps and keep both clocks NTP-synced.
- Key rotation: the server tries `signing.secret` first, then `signing.secret_prev`, so you can add `secret_prev`, switch the signer, and only then replace the new value.
- Server-side configuration (so you can confirm the parameter names):

```toml
[auth.providers.portal]
kind = "token_lookup"
display_name = "Corporate SSO"

[auth.providers.portal.token_lookup]
ticket_param = "ticket"
subject_path = "/sub"
audience_path = "/aud"                            # required if you want aud checked

[auth.providers.portal.token_lookup.signing]
secret = "replace-with-shared-hmac-secret"
# secret_prev = "replace-with-previous-secret"   # rotation window
audience = "https://agent.example.com"
```

### 4.4 Python signing example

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

# ticket = mint_sso("replace-with-shared-hmac-secret", "https://agent.example.com", "1001", "Alice")
# 302 https://agent.example.com/api/auth/callback/portal?ticket={ticket}
```

### 4.5 Mint a ticket from the CLI to self-test

```bash
pointer-server --mint-sso-ticket --sub '1001' --name 'Alice' --ttl 120 \
  --secret 'replace-with-shared-hmac-secret' --audience 'https://agent.example.com'
```

Paste the printed ticket into the entry address and open it in a browser; landing on the home page means the chain works. Without flags, `--secret` / `--audience` read `POINTER_SERVER_SSO_SECRET` / `POINTER_SERVER_SSO_AUDIENCE`.

## 5. Ticket lookup specification

Use this when you can only hand over an opaque string (your own access_token, a one-time code) but can expose a "ticket to user info" endpoint.

### 5.1 Requests Pointer sends

| Configuration | Actual request |
|---------------|----------------|
| `method = "get"` (default) | `GET {lookup.url}?{param}={ticket}` |
| `method = "post"` + `encoding = "form"` (default) | `POST {lookup.url}`, `application/x-www-form-urlencoded`, body `{param}={ticket}` |
| `method = "post"` + `encoding = "json"` | `POST {lookup.url}`, `application/json`, body `{"{param}":"{ticket}"}` |
| `token` non-empty | Adds `Authorization: Bearer {token}`, the machine credential for Pointer calling your endpoint |

`param` defaults to `ticket`; rename it to match your API (e.g. `access_token` / `code`). Each request times out after **20 seconds**.

### 5.2 What the endpoint must return

- HTTP **2xx**;
- a **JSON object** (not an array, not plain text);
- **4xx** for an invalid ticket — do not answer `200` with an empty object, which is classified as `ticket_invalid` and hides which side is at fault.

```json
{ "code": 0, "data": { "userId": "1001", "name": "Alice", "exp": 1767225600, "jti": "abc" } }
```

### 5.3 Field mapping

The server reads fields with a **restricted JSON Pointer**: segments allow `A-Za-z0-9_.-` only, an empty string means the whole document, and there are no wildcards, filters or expressions, nor `~` escapes.

| Configuration | Default | Description |
|---------------|---------|-------------|
| `subject_path` | `/sub` | **Required**; the value must be a scalar and non-empty after trimming |
| `expires_at_path` | `/exp` | Expiry is checked only when set |
| `issued_at_path` | `/iat` | Issue time is checked only when set |
| `ticket_id_path` | `/jti` | When absent, `sha256(ticket)` becomes the replay key |
| `audience_path` | empty | Rarely used in the lookup shape |

```toml
[auth.providers.portal]
kind = "token_lookup"
display_name = "Portal sign-in"

[auth.providers.portal.token_lookup]
ticket_param = "token"          # rename to match your API
subject_path = "/data/userId"
expires_at_path = "/data/exp"   # optional
issued_at_path = "/data/iat"    # optional

[auth.providers.portal.token_lookup.lookup]
url = "https://portal.example.com/api/sso/verify"
method = "post"
encoding = "json"
param = "token"
token = "replace-with-portal-api-token"
```

The redirect address becomes `https://agent.example.com/api/auth/callback/portal?token=<ticket>`.

### 5.4 Curl it by hand first

```bash
curl -sS -X POST 'https://portal.example.com/api/sso/verify' \
  -H 'Authorization: Bearer replace-with-portal-api-token' \
  -H 'Content-Type: application/json' \
  -d '{"token":"<a valid ticket>"}'
```

Confirm a 2xx and a JSON object, then check that every `*_path` picks the right value, and only then change the Pointer configuration.

The lookup shape does not verify signatures: security rests on TLS for `lookup.url`, the `token` machine credential, and the ticket's short lifetime.

## 6. Validation and replay semantics

### 6.1 Check order

| Order | Check | Failure code |
|-------|-------|--------------|
| 1 | Read `sub`: `subject_path` must yield a scalar that is non-empty after trimming | `ticket_invalid` |
| 2 | `exp`: `exp + clock skew < now` | `ticket_expired` |
| 3 | `iat`: `iat > now + clock skew` | `exchange_failed` |
| 4 | `aud`: compared **only** when both `signing.audience` and `audience_path` are non-empty | `ticket_invalid` |
| 5 | Replay: this ticket id was already used | `ticket_replayed` |
| 6 | Signature (signed tickets only): `alg` must be `HS256`; tried with `secret` then `secret_prev` | `ticket_signature_invalid` |

### 6.2 Clock skew

30 seconds by default (`clock_skew_secs`), applied to both the expiry and `iat` checks. A larger clock difference shows up as "a freshly signed ticket is already expired" or "`iat` is in the future".

### 6.3 Replay and one-time use

- Key: `jti` when present, otherwise `sha256(ticket)`.
- Retention: `max(exp − now, 60) + 60` seconds, 60 seconds minimum.
- Scope: per provider, recorded in process memory. **A restart clears the records**, so a ticket used before a restart could theoretically be used once more; keeping the TTL at 60–120 seconds is more reliable than relying on the records.

## 7. Identity and access control

| Item | Behaviour |
|------|-----------|
| Session identity | `{provider_id}:{subject}`, e.g. `portal:1001`; `subject` is truncated at 120 characters |
| Display name | First non-empty of `name` → `preferred_username` → `nickname` → `email` |
| Administrator | **Not** by default; only an exact hit in the server's `[auth].admins` list elevates |
| Allowlist | When `[server].allowed_user_ids` is non-empty it is matched as an **exact whole string**; a miss yields `server_access_denied` and no session is created |
| Isolation | Conversations, projects, memories, attachments and the `SESSION_USER_ID` of `terminal` subprocesses are all scoped to this identity |
| Session storage | Process memory, single instance; a restart drops every live session and users must go through the entry again |

The allowlist is the most common mistake: write `portal:1001`, not `1001`. Leaving it empty disables the check, and any instance reachable from the internet must set it.

## 8. Error codes and troubleshooting

The browser only ever lands on `/?platform_login_error={code}`, and the codes are a closed set. These 11 belong to this scenario:

| Code | Meaning | What to check on your side |
|------|---------|----------------------------|
| `ticket_missing` | No ticket parameter on the entry, or an empty value | Does the parameter name equal `ticket_param`; did the 302 include the ticket |
| `ticket_expired` | The ticket has expired (including the 30-second skew) | Is the TTL too short; are both clocks aligned |
| `ticket_replayed` | This ticket was already used | Was the same ticket reused; did the user refresh the callback URL |
| `ticket_signature_invalid` | Not a three-part JWS, header is not base64url JSON, `alg` is not `HS256`, the signature does not match, or the lookup response is not JSON | Is the header byte-for-byte identical; do both sides hold the same secret; is the lookup response a JSON object |
| `ticket_invalid` | No `sub`, or `aud` mismatch | Field paths and types; is `audience_path` configured |
| `exchange_failed` | Another unclassified failure (for example `iat` in the future) | Are `iat` / `exp` second-based and are the clocks aligned |
| `upstream_error` | The lookup request could not be sent (DNS, connection, TLS, timeout), or the endpoint answered non-2xx | Reachability and TLS of `lookup.url`; does it answer within 20 seconds; status code |
| `ticket_entry_only` | `login/start` / `login/finish` was used (HTTP 400) | This provider is entered by redirect only; do not call the login endpoints |
| `unknown_provider` | The id in the callback path is not configured | Does `{provider_id}` match the configuration exactly (case-sensitive) |
| `provider_disabled` | The provider is disabled or its configuration is unusable | `enabled`; any validation failure for this provider in the startup log |
| `server_access_denied` | The allowlist did not match | Is `allowed_user_ids` written as the full string |

The specific reason (including the first 200 characters of the upstream response body) goes only to the server log, prefixed `auth provider:` with `provider=<id>` and `code=<code>`. Grep that prefix first, then read the code. The full table of all 15 codes is in section 9 of [login.md](login.md).

## 9. Go-live checklist

1. No trailing `/` on `public_url`. With one, the address becomes `//api/auth/callback/<id>`, the symptom is "clicked in from the platform and landed back on the sign-in page", and the server log has no callback request at all.
2. `{provider_id}` matches the configured id exactly, including case.
3. Second-precision Unix timestamps on both sides with NTP alignment; `exp` at 60–120 seconds.
4. Every person's `sub` is stable, unique and never reused; avoid values that change (a phone number changes).
5. One ticket per use: retry with a freshly signed ticket, never a replay.
6. For ticket lookup, curl your own endpoint first and confirm a 2xx plus a JSON object with the right `*_path` values before touching the Pointer configuration.
7. Write the allowlist entry as `portal:1001`.
8. Run exactly one instance: sessions and replay records live in process memory, so replicas or a load balancer produce "sometimes it works, sometimes it does not", and a restart signs everyone out.
9. To have `aud` checked, the server must set `audience_path` explicitly; `signing.audience` alone has no effect.
10. This provider never appears on the Pointer sign-in page — the entry can only come from your side.

## 10. Related documents

| Document | Description |
|----------|-------------|
| [login.md](login.md) | All six login methods; section 3 is this scenario, section 9 is the full failure-code table |
| [login-oauth-integration.md](login-oauth-integration.md) | The other integration path: OAuth2 / OIDC, started by the Pointer sign-in page and redirected to the IdP |
| [standalone-local-login.md](standalone-local-login.md) | Configuration and a Java signing sample |
| [standalone-deployment.md](standalone-deployment.md) | `[auth.providers.<id>]` field reference and defaults |
| [../user/login.md](../user/login.md) | The end-user and administrator view |
