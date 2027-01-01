# Standalone deployment developer documentation

English | [简体中文](../../zh-CN/developer/standalone-deployment.md)

pointer-server supports **being deployed standalone, detached from the official platform**. This document covers the architecture, configuration format, API endpoints and implementation modules.

> This document is about `pointer-server`. The control plane is a separate binary, `pointer-admin`; for its deployment and the client wiring see [Enterprise Internal Deployment](../deploy/enterprise.md).

## Table of contents

- [Deployment mode (deployment_mode.rs)](#deployment-mode)
- [Local authentication (local_auth.rs)](#local-authentication)
- [License system (license/)](#license-system)
- [Model configuration](#model-configuration)
- [API endpoints](#api-endpoints)
- [Configuration reference](#configuration-reference)
- [List of changed files](#list-of-changed-files)

---

## Deployment mode

**File:** `crates/pointer-core/src/deployment_mode.rs`


| Mode             | Description                                                                                 |
| -------------- | ---------------------------------------------------------------------------------- |
| `platform` (default when bound) | Connects to the control plane (the domain is pre-filled only for the **managed** flavour), OAuth + cloud keys |
| `standalone`   | Local username/password + model keys from the web settings. A **managed**-flavour standalone still validates the License; with no flavour set (self-built / unbound) it is not enforced |


**Balance / LLM gating:** the official account balance check (`ensure_llm_allowed`, `GET /auth/partner/llm-credentials`) takes effect only in `platform` mode; under `standalone` it is a no-op and the official balance API is not called.

```rust
pub fn deployment_mode() -> Mode;
pub fn is_standalone() -> bool;
```

Configuration source priority:

1. The `POINTER_DEPLOYMENT_MODE` environment variable (`platform` / `standalone`)
2. The `[deployment].mode` configuration file value
3. When neither is present, derive it from the control-plane binding: bound → `platform`, unbound → `standalone`

---



## Local authentication

**Files:** `crates/pointer-core/src/local_auth.rs`, `server/src/auth_routes.rs`

In standalone mode this replaces the official OAuth. The configuration stores `username` + `password_hmac` (HMAC-SHA256 hex) + `hmac_secret`; no plaintext password is stored.

```rust
pub fn hmac_sha256_hex(secret: &str, password: &str) -> String;
pub fn verify_local_password(username: &str, password: &str) -> bool;
pub fn local_password_auth_configured() -> bool;
```

Operations generate a digest:

```bash
pointer-server --hash-password --secret '<hmac_secret>' '<password>'
```

**Flow** (every login method is a provider in one registry — see [`standalone-local-login.md`](standalone-local-login.md)):

```
GET  /api/auth/mode              → { "mode": "standalone" | "platform" }
GET  /api/auth/providers         → { providers: [{ id, display_name, kind }] }
POST /api/auth/login/start?provider=local_password
  → { provider, kind, captcha: { captchaId, imageSvg } }  (in-memory, single-use, TTL 5min)
POST /api/auth/login/finish?provider=local_password
  { username, password, captchaId, captcha }
  → verify captcha → verify_local_password
  → success: create a WebSession (auth_kind = Local) + Set-Cookie
  → failure: 401 invalid_captcha | invalid_credentials
```

`start` only begins a login (redirect URL, or the captcha challenge above) and `finish` only submits
credentials; a credential body sent to `start` is rejected, and `finish` on a redirect provider answers
`password_login_required` (on a `token_lookup` provider, `ticket_entry_only`).

**Session:** `WebSessionAuthKind::Local`; in standalone mode every API that requires login requires a local session.

The old `admin_token` / `POINTER_SERVER_ADMIN_TOKEN` is deprecated (warned about and ignored at startup).

### LLM credential path in standalone mode

In `chat_service/session_inner.rs`:

- standalone + web_session + `has_local_llm` → skip `ensure_llm_allowed()` (no platform quota check)
- standalone + no local LLM key → error telling you to configure an LLM

---



## License system

**Files:** `crates/pointer-core/src/license/mod.rs` + `verify.rs` + `fingerprint.rs`

### Ed25519 offline signing scheme

```
┌─────────────────────────────────┐
│          License Key            │
│  base64url(payload) . base64url(sig)  │
└─────────────────────────────────┘

payload (JSON):
{
  "customer_id": "acme",
  "expires_at": 1893455999,
  "features": ["chat", "webhook"],
  "max_seats": 50,
  "machine_id": "fp1:a1b2c3...",
  "machine_board_fp": "…",
  "machine_cloud_fp": "…"
}
```



### Module structure

```rust
pub struct LicenseClaims {
    pub customer_id, pub expires_at, pub features, pub max_seats,
    pub machine_id, pub machine_board_fp, pub machine_cloud_fp,
}
pub struct MachineFactors { pub os_id, pub board_uuid, pub cloud_provider, pub cloud_instance_id }
pub struct MachineFingerprints { pub strict, pub board, pub cloud }  // fp1:… + drift anchors

// core functions
pub fn validate_license_at_startup() -> Result<()>
pub fn reload_license_from_env() -> Result<LicenseStatusView>
pub fn current_machine_id() -> anyhow::Result<String>           // fp1:… binding token
pub fn current_machine_identity() -> Result<MachineIdentityView> // --machine-id-json
pub fn verify_machine_binding(...) -> Result<()>
```



### Verification flow

```
main()
  → deployment_mode == standalone? (and only enforced for the managed flavour, see above)
    → read POINTER_LICENSE_KEY (from [license].key, or the file [license].license_file points at)
    → base64url-decode payload and signature
    → Ed25519 signature check (the public key is compiled in as license.pub; only debug builds allow POINTER_LICENSE_PUBLIC_KEY to override it, release ignores it)
    → check expiry
    → if claims.machine_id is non-empty, verify the v2 fingerprint or the legacy os id
    → v2: strict match, or the board/cloud drift anchors pass
    → cache claims → run
```

**Public key convention:** official release binaries only trust the compiled-in `license.pub`.
`POINTER_LICENSE_PUBLIC_KEY` can override it only in **debug** (`debug_assertions`), for local / e2e self-signing;
if a release build sets that variable it logs a warning and ignores it.


### Machine binding (v2 fingerprint)

`fingerprint.rs` collects multiple signals and produces a salted SHA-256:


| Signal         | Linux             | macOS          | Windows       | Cloud VM           |
| ---------- | ----------------- | -------------- | ------------- | -------------- |
| os_id      | `/etc/machine-id` | IOPlatformUUID | MachineGuid   | same as left             |
| board_uuid | DMI product_uuid  | IOPlatformUUID | WMI BIOS UUID | —              |
| cloud      | —                 | —              | —             | AWS/Azure IMDS |


- **strict** (`machine_id`): `fp1:` + SHA256(salt + os + board + cloud)
- **Drift anchors**: `machine_board_fp`, `machine_cloud_fp` — still verifiable after an OS reinstall changes strict
- **Legacy**: a bare os id string still matches exactly

```bash
./pointer-server --machine-id-json   # recommended for remote issuance
./pointer-server --machine-id        # fp1:… token only
```



### License generation CLI

**Files:** `tools/license-gen/`

```bash
# generate a key pair (keep the private key strictly offline, never in the repository)
cargo run -p pointer-license-gen -- gen-keypair \
  --private-key license.key \
  --public-key crates/pointer-core/license.pub

# sign (no machine binding)
cargo run -p pointer-license-gen -- sign \
  --private-key license.key \
  --customer-id acme \
  --expires 2027-12-31 \
  --features chat,webhook,channels

# sign (bind a specific machine JSON; recommended)
cargo run -p pointer-license-gen -- sign \
  --private-key license.key \
  --customer-id acme \
  --expires 2027-12-31 \
  --features chat,webhook \
  --machine-id-json ./identity.json

# sign (bind the current machine, including drift anchors)
cargo run -p pointer-license-gen -- sign \
  --private-key license.key \
  --customer-id acme \
  --expires 2027-12-31 \
  --features chat,webhook \
  --bind-machine

# sign (legacy bare os id, no drift)
cargo run -p pointer-license-gen -- sign \
  --private-key license.key \
  --customer-id acme \
  --expires 2027-12-31 \
  --machine-id "5A372B48-8721-5807-9645-8E7A560F2518"
```



### Hot reload (no restart)

```bash
# set a new license key
export POINTER_LICENSE_KEY="new_payload.new_signature"
# or edit pointer-server.toml [license].key
curl -X POST http://localhost:8787/api/license/reload
```

---



## Model configuration

### Instance-wide sharing (administrator)

The administrator writes `[[llm_providers]]` in `pointer-server.toml`; **restart to apply**. At startup they are loaded into the platform layer and shown as read-only **Platform services**, usable by every signed-in user in chat. Ordinary users do not see the model settings section; only the administrator can view them and set a default under **Settings → Models**.

```toml
[[llm_providers]]
id = "qwen"
name = "Qwen"
base_url = "https://dashscope.aliyuncs.com/compatible-mode/v1"
api_key = "sk-..."
models = ["qwen3.5-plus", "qwen3.5-max"]
# Optional: root-level extra parameters (flattened to the chat/completions root)
extra_body = { repetition_penalty = 1.1, top_p = 0.8 }

# Optional: per-model overlay (written to modelConfigs[model].extraBody)
[llm_providers.model_extra_body."qwen3.5-plus"]
top_p = 0.9
```

- `id`, `name`, `base_url`, and `models` are required. Fields match the platform-delivered template and also accept camelCase such as `baseUrl` / `apiKey`. A model may be a string or an object carrying `max_tokens`, `supports_vision`, and similar fields.
- `extra_body` is optional and writes the provider's `ProviderConfig.extra_body`; `model_extra_body.<model>` is optional and writes that model's `model_configs[model].extra_body` (coexisting with template model parameters; model names are trimmed and blank names are skipped). Both accept non-empty JSON objects only; an empty object or non-object is treated as unset.
- `api_key` is plain text — restrict the permissions of `pointer-server.toml`; it is never logged or written to user settings.
- When the list is non-empty, existing platform providers not listed are removed from the platform layer.
- If an ordinary user's `activeProviderId` / `model` is empty, the first configured provider with a key and its first model are selected automatically; an administrator's explicit choice in the UI is preserved.
- Read-only in the UI: configured platform services cannot be edited or deleted; change the TOML and restart.

### Custom services (per user)

After signing in, the administrator opens **Settings → Models → Custom services**, the same as custom services in the desktop client: add a provider (id, name, API address, model list, key), plus context, max output, thinking effort, capability checkboxes, `extra_body` and per-model overrides. Saving goes through `updateUserSettings` and writes that user's settings; the key is stored encrypted on disk as `enc:v1:` and is not shared with other users.

The old `[llm]` section and `POINTER_LLM_ACTIVE_PROVIDER` are still ignored (neither takes effect nor reports an error or warning). Chat is unavailable until `[[llm_providers]]` is configured or a custom service is added.

---



## Platform side-effect management


| Module                                   | Standalone behaviour                                           |
| ------------------------------------ | ------------------------------------------------------- |
| `platform_endpoints.rs`              | Does not fall back to the official default domain (the source hardcodes none, so no injection means unbound); warns when unconfigured                       |
| `cloud_agent_auth.rs`                | Disables the cloud OAuth code exchange                                 |
| `token_usage_store.rs`               | `usage_report_enabled()` defaults to false, reporting is skipped                  |
| `media/oss.rs`                       | Reads from `[media_oss]` or `OSS_*` environment variables, not injected from OAuth            |
| `experiences.rs`                     | **Does not load** the official experience catalogue (returns empty directly; the welcome page shows no experience area)                    |


---



## API endpoints


| Endpoint                        | Method   | Description                                                         |
| ------------------------- | ---- | ---------------------------------------------------------- |
| `/api/auth/mode`          | GET  | `{ "mode": "standalone" | "platform" }`                    |
| `/api/auth/providers`     | GET  | `{ providers: [{ id, display_name, kind, icon }] }` — enabled providers for the login page; `icon` is the icon name for that provider's login button |
| `/api/auth/login/start`   | POST | `?provider=<id>`; redirect kinds → `{ authorize_url }`; `local_password` → the captcha challenge only (no credentials) |
| `/api/auth/login/finish`  | POST | `?provider=<id>` + `{ username, password, captchaId, captcha }`; `local_password` only → session view + Set-Cookie; redirect kinds → `password_login_required`, ticket kinds → `ticket_entry_only` |
| `/api/auth/callback/:provider` | GET | Terminal hop for every kind (`platform` keeps `/api/auth/oauth/callback` unless `callback_path` overrides it) |
| `/api/license/status`     | GET  | Returns license claims, status and machine binding information                                |
| `/api/license/reload`     | POST | Hot-reloads a new license from `POINTER_LICENSE_KEY`                       |




### License status response

```json
{
  "status": "valid",
  "customerId": "acme",
  "expiresAt": 1893455999,
  "features": ["chat", "webhook"],
  "maxSeats": 50,
  "machineBound": true,
  "currentMachineId": "5A372B48-8721-5807-9645-8E7A560F2518"
}
```

---



## Configuration reference

See `[server/pointer-server.toml.example](../../../server/pointer-server.toml.example)` for a complete example.

```toml
[deployment]
mode = "standalone"                    # platform (default) | standalone

[auth.local]
username = "admin"
hmac_secret = "replace-with-long-random-secret"
# pointer-server --hash-password --secret '<hmac_secret>' '<password>'
password_hmac = "...."

# Login providers. Deployment mode injects the default (standalone → local_password,
# managed → platform); an explicit entry with the same id wins, `enabled = false` removes it.
# [auth.providers.local_password]
# kind = "local_password"
# display_name = "本地密码"
# allow_in_managed = true               # managed mode only: local_password bypasses the
#                                       # allow-list, so it stays disabled unless this is true
#
# Third-party SSO short-lived ticket: a `token_lookup` provider. The portal opens
# https://{public_url}/api/auth/callback/portal?ticket=<jwt>
# [auth.providers.portal]
# kind = "token_lookup"
# display_name = "SSO"
# callback_path = "/api/auth/callback/portal"   # optional; this is the default
#
# [auth.providers.portal.token_lookup]
# ticket_param = "ticket"               # query parameter carrying the ticket
# subject_path = "/sub"                 # stable user id claim
#
# [auth.providers.portal.token_lookup.signing]
# secret = "shared-with-portal"
# secret_prev = "rotating-old-secret"   # secondary key for the rotation window
# audience = "pointer-server"           # must match the ticket's aud

[license]
key = "base64_payload.base64_sig"      # license key string (takes precedence when non-empty)
# or: license_file = "license.key"     # read from a file; relative paths resolve against the directory containing this configuration file

[usage]
report_enabled = false                 # standalone does not report usage by default

# models, keys and extra_body go in Web settings → Model configuration, not in this file.

[server]
addr = "0.0.0.0:8787"
public_url = "https://pointer.example.com"
app_data_dir = "/var/lib/pointer"
# zip: skills beside binary; deb:
# static_dir = "/usr/share/pointer-server/dist"
# skills_dir = "/usr/share/pointer-server/skills"
static_dir = "dist"
skills_dir = "skills"

# --- Web branding copy (optional; see docs/ui/web-branding-welcome-elapsed.md) ---
# page_title = "Acme · AI 助手"                 # env POINTER_SERVER_PAGE_TITLE
# composer_placeholder = "有什么可以帮你？"      # env POINTER_SERVER_COMPOSER_PLACEHOLDER
# composer_add_menu_enabled = false              # env POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED (+ opens attachment picker when false)
# welcome_tip_title = "我是 Acme AI 助手"        # env POINTER_SERVER_WELCOME_TIP_TITLE
# welcome_tip_body = "提交附件后我会自动处理…"    # env POINTER_SERVER_WELCOME_TIP_BODY
# turn_elapsed_active = "任务处理中"             # env POINTER_SERVER_TURN_ELAPSED_ACTIVE
# turn_elapsed_done = "任务已完成"               # env POINTER_SERVER_TURN_ELAPSED_DONE
# brand_name = "Acme 助手"                      # env POINTER_SERVER_BRAND_NAME
# brand_icon = "/branding/logo.png"            # env POINTER_SERVER_BRAND_ICON (shared by top-left / bottom-left)
# (the in-progress collapse bar requires "collapse execution process by default" to be enabled in assistant settings; the server does not force it)

# SSE padding comment frame (tunnels buffer-type firewalls; off by default). Initial frame on connect; periodic padding after real events
# sse_padding_enabled = false        # env POINTER_SERVER_SSE_PADDING_ENABLED
# sse_padding_bytes = 10240         # env POINTER_SERVER_SSE_PADDING_BYTES
# sse_padding_periodic_bytes = 10240 # env POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES (unset → sse_padding_bytes)
# sse_padding_interval_ms = 3000    # env POINTER_SERVER_SSE_PADDING_INTERVAL_MS (0 disables periodic padding)

# Browser CORS (off by default, same-origin only). The desktop client goes through IPC and is unaffected.
# cors_origins = ["http://localhost:1420"]   # env POINTER_SERVER_CORS_ORIGINS

# Platform user allow-list (comma-separated). Empty = allow any platform user.
# allowed_user_ids = ["1001", "1002"]         # env POINTER_SERVER_ALLOWED_USER_IDS
# When true and the allow-list is empty, startup is refused
# require_allowed_users = false               # env POINTER_SERVER_REQUIRE_ALLOWED_USERS
# Forbid the literal SESSION_USER_ID in an agent terminal (default false)
# forbid_session_user_id_in_terminal = false  # env POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL

# Webhook inbound auth (when unset, /api/webhooks/:src always returns 401)
[webhooks]
# bearer_token = "long-random-token"         # env POINTER_WEBHOOK_BEARER_TOKEN

# Arbitrary environment-variable injection: takes effect only while that KEY is not already set by an OS environment variable
[env]
# OTEL_EXPORTER_OTLP_ENDPOINT = "http://127.0.0.1:4317"

# Global MCP servers (TOML only, no environment-variable form)
[[mcp_servers.server]]
# name = "weather"                           # required
# transport = "stdio"                        # stdio (default) | http
# command = "npx"                            # stdio: launch command
# args = ["-y", "mcp-weather"]
# url = "https://example.com/mcp"            # http: server address
# headers = { Authorization = "Bearer …" }   # http: extra request headers
```

> **Single instance only.** Web sessions (`web_sessions`) and pending logins (`auth_pending`, TTL 600 s)
> are kept in **process memory**: one configuration serves exactly one `pointer-server` process. Do not
> put two instances behind a load balancer — a login started on one cannot be finished on the other
> (`invalid_state`), and a restart signs every online session out. `pointer-server auth doctor` prints
> this as its session-store check and exits 1 when a real problem is found; see [cli.md](cli.md).

> **`public_url` must not end with `/`.** The server builds callback URLs as `{public_url}/api/auth/callback/<id>`; a trailing slash yields `//api/auth/callback/<id>`, which matches no route: the browser gets the SPA shell with 200, the user bounces back to the login page, and the server log shows no callback request at all. `pointer-server auth doctor` warns about the trailing slash.

### `[server]` web branding / copy parameters

| TOML | Environment variable | Purpose | When unset |
|------|----------|------|----------|
| `page_title` | `POINTER_SERVER_PAGE_TITLE` | Browser tab `<title>` | `Pointer · AI 工作台` (Pointer · AI workspace) |
| `composer_placeholder` | `POINTER_SERVER_COMPOSER_PLACEHOLDER` | Input placeholder once logged in and usable | `告诉我你想做什么` (Tell me what you want to do) |
| `composer_add_menu_enabled` | `POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED` | Whether the composer `+` opens the add menu; when `false`, `+` opens the attachment picker (Web only) | `true` |
| `welcome_tip_title` | `POINTER_SERVER_WELCOME_TIP_TITLE` | Title of the welcome tip in a brand-new empty conversation | no tip is shown |
| `welcome_tip_body` | `POINTER_SERVER_WELCOME_TIP_BODY` | Body of the welcome tip in a brand-new empty conversation | no tip is shown |
| `turn_elapsed_active` | `POINTER_SERVER_TURN_ELAPSED_ACTIVE` | Prefix for the elapsed time of an in-progress turn | `工作` (Working) |
| `turn_elapsed_done` | `POINTER_SERVER_TURN_ELAPSED_DONE` | Prefix for the elapsed time of a finished turn | `工作` (Working) |
| `brand_name` | `POINTER_SERVER_BRAND_NAME` | Product name in the sidebar / top bar | `Pointer` |
| `brand_icon` | `POINTER_SERVER_BRAND_ICON` | Logo shared by the top-left and bottom-left corners | `/app-icon.png` |
| `app_data_dir` | `POINTER_APP_DATA_DIR` | Runtime data root directory | OS default (the same rule as the desktop `PointerApp`) |
| `sse_padding_enabled` | `POINTER_SERVER_SSE_PADDING_ENABLED` | SSE padding: initial frame + periodic padding after real events | `false` |
| `sse_padding_bytes` | `POINTER_SERVER_SSE_PADDING_BYTES` | Initial padding byte count | `10240` |
| `sse_padding_periodic_bytes` | `POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES` | Periodic padding byte count (falls back to `sse_padding_bytes` when unset) | same as initial |
| `sse_padding_interval_ms` | `POINTER_SERVER_SSE_PADDING_INTERVAL_MS` | Periodic padding interval in ms (`0` disables periodic padding) | `3000` |
| `cors_origins` | `POINTER_SERVER_CORS_ORIGINS` | Origins allowed for browser CORS | off (same-origin only) |

The "when unset" column quotes the built-in defaults verbatim — the parenthesised text translates the Chinese copy the product ships with. Behaviour and the frontend contract are in [`../ui/web-branding-welcome-elapsed.md`](../../zh-CN/ui/web-branding-welcome-elapsed.md). For local Vite development the same-named `VITE_*` variables override the meta (an empty `VITE_WEB_API_BASE` goes through the same-origin `/api` proxy, avoiding cross-site cookie loss).

### CORS

Off by default: no CORS layer is mounted, and only same-origin browser requests are served. The desktop client goes through Tauri IPC and is unaffected; when pointer-server also hosts the static UI it is same-origin too, so there is no need to enable it.

| Configuration | Behaviour |
|------|------|
| omitted / empty | CORS off |
| `cors_origins = ["*"]` or `POINTER_SERVER_CORS_ORIGINS=*` | Mirror any `Origin`, and allow cookies |
| `cors_origins = ["http://localhost:1420"]` | Exact allow-list (`localhost` and `127.0.0.1` are not the same Origin) |
| `"*"` mixed with concrete origins | Startup fails |

Local `web:dev` is same-origin by default (Vite proxies `/api` to 8787). If the frontend still talks to `http://127.0.0.1:8787` directly, CORS must be enabled. A split frontend/backend deployment (static pages and API on different origins) likewise needs the allowed origins configured.

### Identity and access control (`[server]` / `[webhooks]`)

| TOML | Environment variable | Default | Description |
|------|----------|------|------|
| `allowed_user_ids` | `POINTER_SERVER_ALLOWED_USER_IDS` (comma-separated) | empty | Empty = allow any platform user; non-empty = exact allow-list |
| `require_allowed_users` | `POINTER_SERVER_REQUIRE_ALLOWED_USERS` | `false` | true with an empty allow-list → **startup fails** (`POINTER_SERVER_REQUIRE_ALLOWED_USERS is set but POINTER_SERVER_ALLOWED_USER_IDS is empty`) |
| `forbid_session_user_id_in_terminal` | `POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL` | `false` | When true, the agent's `terminal` rejects the literal `SESSION_USER_ID` in command / stdin (a soft guard against mixing up users) |
| `[webhooks] bearer_token` | `POINTER_WEBHOOK_BEARER_TOKEN` | empty | When unset, `POST /api/webhooks/:src` always returns 401 |

> For an externally reachable instance, set both `public_url` and `allowed_user_ids`. An empty allow-list on a publicly reachable instance hands it to any platform user.

### `[auth.providers.<id>]` (login providers)

The map key is the provider id; it appears in URLs and logs. The nested provider tables are TOML only (no environment-variable equivalent).

| TOML | Default | Description |
|------|----------|------|
| `kind` | required | `platform` \| `local_password` \| `token_lookup` \| `oauth2_userinfo` \| `oidc` |
| `enabled` | `true` | `false` disables the provider (and removes an injected default) |
| `display_name` | the provider id | Label on the login page |
| `allow_in_managed` | `false` | `local_password` only: managed mode refuses to start with it enabled unless this is `true` |
| `callback_path` | `/api/auth/callback/<id>` | Overrides the browser callback path; `platform` defaults to `/api/auth/oauth/callback` instead |
| `icon` | by `kind` | Login-button icon name; the SPA knows `building` / `key` / `ticket` / `user` / `shield` / `globe` and falls back to a circle with the display name's first letter for anything else |

Default `icon` per `kind`: `platform` → `building`, `local_password` → `key`, `token_lookup` → `ticket`, `oauth2_userinfo` → `user`, `oidc` → `shield`.

`token_lookup` (inbound SSO ticket):

| TOML | Default | Description |
|------|----------|------|
| `ticket_param` | `ticket` | Query parameter carrying the ticket |
| `subject_path` | `/sub` | Stable user id claim |
| `clock_skew_secs` | `30` | Tolerance for `exp` / `iat` |
| `lookup.url` | empty | Server-to-server verification of an **opaque** ticket; mutually exclusive with `signing.secret` |
| `signing.secret` | empty | HMAC secret for a **signed** JWT ticket |
| `signing.secret_prev` | empty | Secondary key, still accepted during rotation |
| `signing.audience` | empty | Expected `aud`; empty means "do not check" |

`oidc` (OpenID Connect: endpoints from discovery, ID token verified against the published JWKS):

| TOML | Default | Description |
|------|----------|------|
| `issuer` (provider level, not in the `oidc` table) | — | **Required**, e.g. `https://sso.example.com/realms/acme`; discovery is derived from it |
| `client_id` | — | **Required** |
| `client_secret` | — | **Required** unless `auth = "none"` (public client + PKCE) |
| `auth` | `client_secret_post` | Client authentication on the token request: `client_secret_post` / `client_secret_basic` / `none` |
| `scopes` | empty | Extra scopes; `openid` is always first and duplicates are dropped |
| `discovery_url` | `{issuer}/.well-known/openid-configuration` | Explicit override for the discovery document |
| `audience` | `client_id` | Expected `aud` of the ID token |
| `subject_path` | `/sub` | Pointer to the stable user id inside the ID token claims; must not be empty |
| `algs` | `RS256` | Accepted signing algorithms; only `RS256` / `RS384` / `RS512`, anything else **fails at startup** |
| `clock_skew_secs` | `120` | Tolerance for `exp` / `iat` (seconds) |

```toml
# Enterprise OIDC (Keycloak shape): every endpoint comes from discovery
[auth.providers.corp]
kind = "oidc"
display_name = "Corporate SSO"
issuer = "https://sso.example.com/realms/acme"

[auth.providers.corp.oidc]
client_id = "pointer-web"
client_secret = "replace-with-client-secret"
scopes = ["profile", "email"]
# discovery_url empty → {issuer}/.well-known/openid-configuration
# audience empty → client_id; set it explicitly when the IdP puts another value in aud
```

`oauth2_userinfo` (standard OAuth2 authorization code + a userinfo call): three sub-tables, `authorize` / `token` / `userinfo`, and every `url` is required — this path has no discovery.

| TOML (`authorize`) | Default | Description |
|------|----------|------|
| `url` | — | **Required**, the browser-facing authorization endpoint |
| `scope` | empty | Space separated, sent only when non-empty |
| `pkce` | `true` | Send a `code_challenge` (S256) |
| `extra_params` | empty | Static extra query parameters (`audience`, `prompt`, …) |

| TOML (`token`) | Default | Description |
|------|----------|------|
| `url` | — | **Required**, authorization code → token |
| `method` | `post` | `get` / `post` |
| `auth` | `client_secret_post` | `client_secret_post` / `client_secret_basic` / `none` |
| `client_id` / `client_secret` | — | Required unless `auth = "none"` |
| `encoding` | `json` | Body encoding for `post`; **use `form` for an RFC 6749 endpoint** |
| `grant_type_param` / `grant_type_value` | `grant_type` / `authorization_code` | Parameter name / value |
| `code_param` | `code` | Must not be empty |
| `client_id_param` / `client_secret_param` | `client_id` / `client_secret` | Each parameter name can be overridden |
| `redirect_uri_param` / `code_verifier_param` | `redirect_uri` / `code_verifier` | `""` means **omit** that parameter |
| `extra_params` | empty | Static extra parameters |
| `access_token_path` | `/access_token` | Pointer to the token in the response |
| `refresh_token_path` / `expires_in_path` / `id_token_path` | empty | Optional response pointers |
| `error` | `{ kind = "http_status" }` | Failure rule: `http_status` (any non-2xx fails) / `path_not_equal` / `path_present` |
| `error_code_path` / `error_message_path` | empty | Optional error pointers |

| TOML (`userinfo`) | Default | Description |
|------|----------|------|
| `url` | — | **Required** |
| `method` | `get` | `get` / `post` |
| `token_auth` | `header` | `header` / `query` / `body`; `body` requires `method = "post"` or **startup fails** |
| `token_name` | `header` → `Authorization`; `query` / `body` → `access_token` | Field carrying the token |
| `token_prefix` | `header` → `Bearer `; otherwise empty | `""` sends the **raw token** (e.g. `x-acs-dingtalk-access-token`) |
| `encoding` | `form` | Only used when `token_auth = "body"` |
| `code_param` | empty | When set, the authorization `code` is sent to the userinfo endpoint under this name (WeCom: `"code"`); empty = not sent |
| `code_auth` | follows `token_auth` | Where the code goes: `header` / `query` / `body`; `body` requires `method = "post"` or **startup fails** |
| `subject_path` | `/sub` | Stable user id; must not be empty |
| `issuer_path` | empty | Optional issuer claim pointer; falls back to the provider `issuer` |
| `error` / `error_code_path` / `error_message_path` | same as `token` | Failure rule and error pointers |

```toml
# Standard OAuth2 + userinfo (RFC 6749 shape)
[auth.providers.corp-oauth]
kind = "oauth2_userinfo"
display_name = "Corporate account"
issuer = "https://idp.example.com"

[auth.providers.corp-oauth.authorize]
url = "https://idp.example.com/oauth2/authorize"
scope = "openid profile"

[auth.providers.corp-oauth.token]
url = "https://idp.example.com/oauth2/token"
client_id = "pointer-web"
client_secret = "replace-with-client-secret"
encoding = "form"                 # the json default only suits a few non-standard implementations

[auth.providers.corp-oauth.userinfo]
url = "https://idp.example.com/oauth2/userinfo"
subject_path = "/sub"
```

Vendors that ignore RFC 6749 are handled with fields, not code: `token.auth = "none"` for a public client; `token.extra_params` for fixed parameters; `userinfo.token_name = "x-acs-dingtalk-access-token"` plus `userinfo.token_prefix = ""` to send the raw token; `userinfo.subject_path = "/unionId"` for a vendor-specific stable id; `userinfo.code_param = "code"` when the userinfo call also needs the authorization code (WeCom); and `error = { kind = "path_not_equal", path = "/errcode", ok_value = "0" }` when failures are not plain non-2xx statuses.

> Callback URLs are built from `public_url`: **never add a trailing `/`**, or you get `//api/auth/callback/<id>`, which matches no route — the user bounces back to the login page and the server log shows no callback request.

For the login flow see [`standalone-local-login.md`](standalone-local-login.md); for the operations view see [`../user/standalone-server.md`](../user/standalone-server.md).

### `[auth.rate_limit]` (login entry rate limiting)

On by default, and it protects `POST /api/auth/login/start` and `POST /api/auth/login/finish` against brute force and floods. The counters live in **process memory**: per instance, cleared on restart. TOML only — there is no environment-variable form.

| TOML | Default | Description |
|------|----------|------|
| `enabled` | `true` | Master switch; `false` drops the per-IP window, the capacity cap and the cooldown |
| `per_ip_per_minute` | `20` | `login/start` calls allowed per client IP per minute; `0` = no per-IP limit |
| `max_pending` | `256` | In-flight logins allowed at once; `0` = unlimited |
| `finish_fail_backoff_secs` | `3` | Cooldown after a failed `login/finish` (`401 invalid_captcha` / `401 invalid_credentials`), cleared by a success; `0` = off |
| `trusted_proxies` | empty | Proxy addresses whose `X-Forwarded-For` is trusted (exact IP or CIDR) |

Every rejection is **429** with a plain-text error code as the body:

| Body | Meaning |
|------|------|
| `rate_limited` | more than `per_ip_per_minute` `login/start` calls from that IP in the current minute |
| `too_many_attempts` | that IP is inside a `finish_fail_backoff_secs` cooldown |
| `login_capacity_reached` | `max_pending` logins are already in flight |

Over `max_pending` the server **rejects the new request and never evicts a login in progress** — evicting would hand that user an unexplained `invalid_state`.

`X-Forwarded-For` is read **only when the direct peer matches `trusted_proxies`**, and the client is then the rightmost hop that is itself not trusted, so appending a fake leftmost entry changes nothing; requests from anywhere else are keyed on the socket address. Behind a reverse proxy, list the proxy's address (exact IP, or a CIDR such as `10.0.0.0/8`), otherwise every user shares the proxy's bucket.

### `[env]` and `[[mcp_servers.server]]`

`[env]` is **arbitrary key-value injection**: the key name is the environment-variable name. The only rule is that it **takes effect only while that environment variable is not already set by the OS** — OS environment variables always win, and the injection only fills the gaps. For path-like keys (suffix `_DIR` / `_PATH`, equal to `PATH`, or containing `STATIC`) a relative value is resolved against the directory containing the configuration file.

`[[mcp_servers.server]]` declares **global MCP servers**, TOML only (there is no environment-variable form):

| Field | Required | Default | Description |
|------|------|------|------|
| `name` | ✅ | — | Server name |
| `transport` | — | `stdio` | `stdio` or `http` |
| `command` / `args` / `env` | — | — | used by `stdio` |
| `url` / `headers` | — | — | used by `http` |

### Configuration file discovery order

```
1. POINTER_SERVER_CONFIG             ← explicit path; set but unreadable → error out immediately, no fallback
2. {exe_dir}/pointer-server.toml
3. {exe_dir}/pointer-server.env
4. {cwd}/pointer-server.toml
5. {cwd}/pointer-server.env
```

**The first file that exists wins; only one is loaded, no merging.** Keys in the file are mapped to environment variables and injected into the process, but **OS environment variables always win**: keys already set by the OS are skipped. The startup log prints the applied / skipped lists (sensitive keys redacted).

> The second candidate extension is `pointer-server.env`, not `.env`.

---



## List of changed files



### New files (9)


| File                                           | Description                                          |
| -------------------------------------------- | ------------------------------------------- |
| `crates/pointer-core/src/deployment_mode.rs` | Deployment mode detection: `platform` / `standalone`            |
| `crates/pointer-core/src/local_auth.rs`      | Username/password HMAC local authentication                              |
| `crates/pointer-core/src/license/mod.rs`     | License module entry                                |
| `crates/pointer-core/src/license/verify.rs`  | Ed25519 verification, startup validation, hot reload, machine binding                    |
| `crates/pointer-core/license.pub`            | Public key file compiled in                                   |
| `server/src/auth_routes.rs`                  | `/api/auth/providers`, `/api/auth/login/start`, `/api/auth/login/finish`, `/api/auth/callback/:provider`, `/api/license/*` routes |
| `server/src/auth_doctor.rs`                  | `pointer-server auth doctor` — read-only login preflight (config → providers → callbacks → optional network), exit code 1 on any FAIL |
| `tools/license-gen/Cargo.toml`               | License issuance CLI                              |
| `tools/license-gen/src/main.rs`              | `gen-keypair` / `sign` subcommands                  |
| `tools/license-gen/dev-license.key.example`  | Example private key for development                                     |




### Changed files (12)


| File                                                      | Change                                                     |
| ------------------------------------------------------- | ------------------------------------------------------ |
| `Cargo.toml` (workspace)                                 | Add `tools/license-gen`                                 |
| `crates/pointer-core/Cargo.toml`                        | Add the `ed25519-dalek` dependency                                   |
| `crates/pointer-core/build.rs`                          | Compile in `license.pub`                                     |
| `crates/pointer-core/src/lib.rs`                        | Register the 3 new modules                                              |
| `crates/pointer-core/src/server_config.rs`              | Parse the `[deployment]`, `[auth.local]`, `[license]` sections |
| `crates/pointer-core/src/platform_endpoints.rs`         | standalone does not fall back to readflowai                              |
| `crates/pointer-core/src/web_request_auth.rs`           | `auth_kind` field                                         |
| `crates/pointer-core/src/cloud_agent_auth.rs`           | standalone disables cloud OAuth                                   |
| `crates/pointer-core/src/token_usage_store.rs`          | standalone does not report                                         |
| `crates/pointer-core/src/chat_service/session_inner.rs` | Local session skips the platform check                                      |
| `server/src/web_session.rs`                             | Session carries `auth_kind`                                 |
| `server/src/main.rs`                                    | Startup flow + `--machine-id` + routes + auth branching                      |


---



## Compilation and build



### Binary

```bash
cargo build -p pointer-server --release
```



### zip package (cross-platform, automatic)

```bash
npm run server:build
# macOS / Windows → zip
# Linux         → zip + .deb (when dpkg-deb is available)
```



### .deb package (Linux, already included in server:build)

Rebuilding the deb alone (an existing release binary is required):

```bash
npm run server:build:deb
# artifact: target/release/bundle/deb/pointer-server_0.1.0_*.deb
```



### Unit tests

```bash
cargo test -p pointer-core -- license::verify
```



### License issuance CLI

```bash
npm run license-gen:build
# artifact: target/release/license-gen-bundle/license-gen-{platform}-{arch}.zip
```

Development debugging:

```bash
npm run license-gen:dev -- sign --help
```

