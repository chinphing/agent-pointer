# Standalone deployment: standalone-server

English | [简体中文](../../zh-CN/user/standalone-server.md)

pointer-server can be deployed independently of the official platform. Start with the package install below. A local build (unbound to a control plane) does **not** need a License from the issuer. Official standalone packages still need a License — see the end of this document. The difference between the two packages is in [which-build.md](which-build.md); read it after the service is installed.

---

## Quick start

### 1. Install

Using the Linux `.deb` as an example (the package name follows the actual delivery):

```bash
sudo dpkg -i pointer-server_0.1.0_amd64.deb
```

Common paths after installation:

| Item | Path |
|------|------|
| Executable | `/usr/bin/pointer-server` |
| Configuration directory | `/etc/pointer-server/` |
| Example configuration | `/etc/pointer-server/pointer-server.toml.example` |
| Live configuration | `/etc/pointer-server/pointer-server.toml` |
| systemd service | `pointer-server` |

### 2. Edit the configuration

```bash
sudo cp /etc/pointer-server/pointer-server.toml.example /etc/pointer-server/pointer-server.toml
sudo vi /etc/pointer-server/pointer-server.toml
```

Minimal configuration example:

```toml
[deployment]
mode = "standalone"

[auth.local]
username = "admin"
hmac_secret = "replace-with-long-random-secret"
# Generate with: pointer-server --hash-password --secret '<hmac_secret>' '<password>'
password_hmac = "..."

# Unbound (non-official) builds do not require [license]. Official packages do — see below.

[usage]
report_enabled = false

[server]
addr = "0.0.0.0:8787"
public_url = "https://pointer.example.com"
# Browser tab title (optional; default Pointer · AI 工作台)
# page_title = "Acme · AI Assistant"
# Composer placeholder (optional; default 告诉我你想做什么)
# composer_placeholder = "How can I help?"
# Empty-conversation tip (optional; only on brand-new empty chats)
# welcome_tip_title = "I'm your expense reimbursement assistant"
# welcome_tip_body = "Once you send the attachments I'll fill in the reimbursement form for you automatically; it takes about 10–30 minutes, you can leave in the meantime, and come back to confirm the details when it's done."
# Turn elapsed chip prefixes (optional; default Work → "Work N m SS s")
# turn_elapsed_active = "Filling in the reimbursement form"
# turn_elapsed_done = "Reimbursement form filled in"
# Brand name / logo (optional; top-left & bottom-left share brand_icon)
# brand_name = "Finance Assistant"
# brand_icon = "/branding/logo.png"
# SSE padding comment frame (to traverse buffering firewalls / reverse proxies; off by default, explicitly enable it with sse_padding_enabled = true when needed)
# Sends an initial padding frame on connect, then periodic padding after real events (default 3000ms; 0 disables) so mid-stream small events don't sit in proxy buffers
# sse_padding_enabled = false
# sse_padding_bytes = 10240
# sse_padding_periodic_bytes = 10240   # falls back to sse_padding_bytes when unset
# sse_padding_interval_ms = 3000
# Agent terminal: forbid SESSION_USER_ID in command/stdin (off by default)
# forbid_session_user_id_in_terminal = true
app_data_dir = "/var/lib/pointer"
```

Generate the sign-in password digest (written into `[auth.local].password_hmac`):

```bash
/usr/bin/pointer-server --hash-password --secret 'replace-with-long-random-secret' 'your-password'
# Output: password_hmac = "...."
```

### 4. Start

```bash
sudo systemctl enable --now pointer-server
sudo systemctl status pointer-server
```

Open the configured `public_url` in a browser (on the same machine you can start with `http://localhost:8787`) → sign in with account, password and captcha → **Settings → Models** → add a provider and fill in the API Key → start chatting.

Model providers in Settings are the same as the desktop client's custom services: you can change the address, model list, key, context, maximum output, thinking effort, vision and other capabilities.

### Web branding copy (optional)

In `[server]` you can override the browser tab title, the composer placeholder, the brand-new-empty-chat welcome tip, the turn elapsed prefixes and the brand name/icon (`page_title` / `composer_placeholder` / `welcome_tip_*` / `turn_elapsed_*` / `brand_name` / `brand_icon`). The matching environment variables are in the "Environment variables" table below. Behaviour is documented in [`../../ui/web-branding-welcome-elapsed.md`](../../zh-CN/ui/web-branding-welcome-elapsed.md) next to the developer docs.

---

## License for the official standalone package

Self-hosted deployments (unbound to a control plane) can skip this section. Only the officially signed `pointer-server` enforces verification at startup.

### Getting the machine binding on first deployment (official packages only)

```bash
/usr/bin/pointer-server --machine-id-json
```

Send the output to the License issuer.

## License mechanics

### What a License is

A License is an Ed25519-signed JSON string in the format `base64(payload).base64(signature)`, containing:

- `customer_id`: customer identifier
- `expires_at`: expiry timestamp
- `features`: licensed features (such as `chat`, `webhook`, `channels`)
- `max_seats`: maximum number of users (optional)
- `machine_id`: the bound machine token (`fp1:…` or a legacy os id, optional)
- `machine_board_fp` / `machine_cloud_fp`: drift anchors (v2, still verifiable after an OS reinstall)

### License verification flow

```
At startup → read the license key → unwrap the payload → Ed25519 signature check
  → check expiry → check the machine binding → pass → run normally
```

### How to check the License status

```bash
curl http://localhost:8787/api/license/status
```

Example response:

```json
{
  "status": "valid",
  "customerId": "acme",
  "expiresAt": 1893455999,
  "features": ["chat", "webhook"],
  "machineBound": true,
  "currentMachineId": "fp1:a1b2c3..."
}
```

Possible values of `status`:

| Value | Meaning |
|----|------|
| `valid` | normal |
| `expired` | expired |
| `notConfigured` | no License configured |
| `invalid` | invalid signature |
| `machineMismatch` | machine does not match |

### Hot-reloading the License (no restart)

```bash
# set the new key
export POINTER_LICENSE_KEY="new_payload.new_signature"
# hot reload
curl -X POST http://localhost:8787/api/license/reload
```

---

## Full flow for deploying on a new machine

```
Customer side                       Issuer (administrator)
─────────────                       ──────────────────────
1. Install the delivered pointer-server package
2. Get the binding information:
   /usr/bin/pointer-server --machine-id-json > identity.json
    ──── send identity.json to the issuer ─→
                                    3. Issue a machine-bound License
    ←──── receive the License Key ──
4. Write it into /etc/pointer-server/pointer-server.toml:
   [license]
   key = "base64_payload.base64_signature"
5. systemctl enable --now pointer-server → success
```

---

## Administrator sign-in

> For how staff and administrators sign in day to day, and how to debug a failed sign-in, see [Signing in to Pointer](login.md); this section covers configuration and endpoint details.

Standalone does **not** go through the official-site cloud PC `code/state` exchange. It supports:

1. **Third-party SSO**: the portal issues a short-lived ticket and then opens `https://{public_url}/api/auth/callback/portal?ticket=<ticket>` (configuration is in the developer doc [standalone-local-login.md](../developer/standalone-local-login.md)).
2. **Account, password and graphical captcha** (operations fallback):

```bash
# 1) start the login — this returns the captcha challenge only
curl -s -X POST 'http://localhost:8787/api/auth/login/start?provider=local_password'
# → {"provider":"local_password","kind":"local_password","captcha":{"captchaId":"...","imageSvg":"<svg>...</svg>"}}

# 2) finish the login (read the captcha from the SVG, then submit the credentials)
curl -X POST 'http://localhost:8787/api/auth/login/finish?provider=local_password' \
  -H "Content-Type: application/json" \
  -c /tmp/pointer-cookies.txt \
  -d '{"username":"admin","password":"your-password","captchaId":"...","captcha":"ABCD"}'
```

`GET /api/auth/providers` lists the enabled providers — the same list the login page renders.

On success the server returns a `Set-Cookie` (`pointer_web_session`), and later requests carry the session automatically.
A wrong captcha answers `401 invalid_captcha`, a wrong account/password `401 invalid_credentials`.

The login endpoints are throttled by default (`[auth.rate_limit]`). When a limit is hit the answer is **429** with a
plain-text error code as the body: `rate_limited` (too many `login/start` calls from one IP in a minute),
`too_many_attempts` (that IP is cooling down after a failed attempt) or `login_capacity_reached` (too many logins
in flight). Waiting a few seconds clears all three; a proxy in front needs its address listed in `trusted_proxies`,
otherwise every user shares the proxy's IP.

**One instance only:** web sessions and started-but-unfinished logins are kept in the server process memory.
A restart signs everyone out, and a second instance (or a load balancer in front of two of them) cannot finish a
login another one started — you get sent back to the login page or an `invalid_state` error.

**Preflight:** before exposing the service, run the read-only check `pointer-server auth doctor`
(add `--network` to also test outbound connectivity to the provider endpoints, and `--exchange` to send one
fake-code token request per `oauth2_userinfo` / `oidc` provider). It prints a verdict and a fix
hint per item, and exits with code 1 when something must be fixed.

Configuration: `[auth.local]` (password) and the optional `[auth.providers.<id>]` with `kind = "token_lookup"` (third-party redirect).
The old `admin_token` is deprecated and ignored.

---

## Model configuration

Model services have two layers:

- **Instance-wide platform services**: the administrator configures `[[llm_providers]]` in `pointer-server.toml`; restart to apply. Every signed-in user can use them in chat. They are read-only in the UI; ordinary users do not see the model settings section, while the administrator can view them and set a default under **Settings → Models**.
- **Custom services**: after signing in, the administrator opens **Settings → Models → Custom services** and adds a provider with its API Key. As with the desktop client's custom services you can configure provider ID, name, API address, model list, key, context, maximum output, thinking effort, vision and other capabilities, the extra parameter `extra_body` (root-level sampling parameters for local / vLLM, etc.) and per-model overrides. Saving writes to that administrator's user settings; the key is stored encrypted and is not shared with other users.

Instance-level example:

```toml
[[llm_providers]]
id = "qwen"
name = "Qwen"
base_url = "https://dashscope.aliyuncs.com/compatible-mode/v1"
api_key = "sk-..."
models = ["qwen3.5-plus"]
# Optional: root-level extra parameters (flattened to the chat/completions root, same level as temperature)
extra_body = { repetition_penalty = 1.1, top_p = 0.8 }

# Optional: per-model overlay (written to modelConfigs[model].extraBody, coexisting with template model parameters)
[llm_providers.model_extra_body."qwen3.5-plus"]
top_p = 0.9
```

`extra_body` / `model_extra_body` accept non-empty objects only; an empty object or non-object is treated as unset. `api_key` is plain text in the configuration file; restrict file permissions. The old `[llm]` section is ignored.

More parameter details are in [`../../llm/model-thinking-api.md`](../../zh-CN/llm/model-thinking-api.md).

---

## Limits in the browser

`pointer-server` serves the **same UI**, but a browser is not a desktop shell: a few **local OS capabilities** have no equivalent on the web, and other capabilities "work, but go through the server channel". Both are listed separately below.

### Not available at all

| Capability | Behaviour |
|------|------|
| **Reveal in Finder / the file manager** | The entry point is hidden; the only path still visible is the conversation context menu, and clicking it says "Reveal in Finder is not available on the web" |
| **Opening a file with the default app** | There is no "Open with default app" button in the workspace; for local files outside the workspace it says "Web cannot open local files outside the workspace" |
| **OS-native folder picker** | Browsers have no system folder dialog; use the in-app chooser under the `workspaces` catalog (project subfolders; can create new ones). Creating a project by name alone also creates `workspaces/{slug}` |
| **Updater** | The web has no notion of updating — what updates is `pointer-server` itself, by you redeploying it |
| **Tray icon** | Desktop only; the browser has no equivalent |
| **Cloud host shop** | There is no "Cloud host" section in Settings (that section only appears on the **desktop** and when it is **not standalone**) |

### Different, but usable

| Capability | How the web does it |
|------|--------------|
| **Attachments** | The desktop references local paths; the web switches to **multipart upload** (the same size limit, 100 MB by default) |
| **Opening attachments / media** | The desktop hands them to the system default app; the web uses a **browser download** or a new-window preview |
| **Terminal** | Available, and it is a real server-side PTY. **But it runs in the workspace directory on the host where `pointer-server` lives**, not on the browser's own machine |
| **Computer control (computer)** | Available, and it likewise acts on the desktop of the **`pointer-server` host** |
| **Plugin import** | The desktop picks a folder / zip; the web switches to entering a path or uploading a zip |
| **Webhook inbound** | Only appears on the web / server side (the desktop's "Automation" has no such block) |
| **Sign-in state** | The desktop keeps it in local credentials; the web uses **one HttpOnly cookie per browser** — switch browsers and you sign in again |

### Two more that are easy to misjudge

- **Platform-delivered items are read-only for non-administrators**: the "Platform services" under model configuration are read-only for every non-platform-administrator. This is **not a web-only limitation**; the desktop behaves the same way
- **Shared settings and Connections stay admin-gated**: when signing in with a platform account, a non-administrator does not see Agents / Models / System / Connections / Debug; the **workspace panel and personal Preferences** are available to any signed-in user

---

## Data directory

`[server].app_data_dir` sets the root directory for all runtime data:

| Item | Path |
|------|------|
| Conversation history | `{app_data_dir}/conversations.db` |
| Token usage | `{app_data_dir}/token_usage.db` |
| Task boards | `{app_data_dir}/task_boards.db` |
| Work items | `{app_data_dir}/work_items.db` |
| Session logs | `{app_data_dir}/logs/` |
| Attachment media | `{app_data_dir}/conversation-media/` |
| Memory | `{app_data_dir}/memories/` |

---

## Environment variables

| Variable | Description | Default |
|------|------|--------|
| `POINTER_DEPLOYMENT_MODE` | `platform` / `standalone` | `platform` |
| `POINTER_SERVER_ADMIN_USERNAME` | Administrator account | none |
| `POINTER_SERVER_ADMIN_PASSWORD_HMAC` | Password HMAC-SHA256 hex | none |
| `POINTER_SERVER_AUTH_HMAC_SECRET` | Secret used to compute password_hmac | none |
| `POINTER_LICENSE_KEY` | License key string | none |
| `POINTER_LICENSE_PUBLIC_KEY` | **debug binaries only** may override the compiled-in public key; release packages ignore this variable | none |
| `POINTER_USAGE_REPORT_ENABLED` | Whether to report usage | `false` (standalone) |
| `POINTER_SERVER_PUBLIC_URL` | Public address of the service | inferred automatically |
| `POINTER_SERVER_PAGE_TITLE` | Browser tab title (`index.html` `<title>`) | `Pointer · AI 工作台` (Pointer · AI workspace) |
| `POINTER_SERVER_COMPOSER_PLACEHOLDER` | Default composer placeholder (written into the `pointer-composer-placeholder` meta) | `告诉我你想做什么` (Tell me what you want to do) |
| `POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED` | Whether the composer `+` opens the add menu; when `false`, `+` opens the attachment picker (Web only) | `true` |
| `POINTER_SERVER_WELCOME_TIP_TITLE` | Title of the brand-new-empty-chat welcome tip (optional) | (no tip shown) |
| `POINTER_SERVER_WELCOME_TIP_BODY` | Body of the brand-new-empty-chat welcome tip (optional) | (no tip shown) |
| `POINTER_SERVER_TURN_ELAPSED_ACTIVE` | Prefix of the elapsed chip for an active turn (optional) | `Work` |
| `POINTER_SERVER_TURN_ELAPSED_DONE` | Prefix of the elapsed chip for a finished turn (optional) | `Work` |
| `POINTER_SERVER_BRAND_NAME` | Product name in the sidebar / top bar (optional) | `Pointer` |
| `POINTER_SERVER_BRAND_ICON` | Shared logo for top-left and bottom-left (optional) | `/app-icon.png` |
| `POINTER_SERVER_SSE_PADDING_ENABLED` | SSE padding (buffering reverse proxies): initial frame + periodic padding after real events | `false` |
| `POINTER_SERVER_SSE_PADDING_BYTES` | Initial padding byte count | `10240` |
| `POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES` | Periodic padding byte count (falls back to `POINTER_SERVER_SSE_PADDING_BYTES` when unset) | same as initial |
| `POINTER_SERVER_SSE_PADDING_INTERVAL_MS` | Periodic padding interval in ms (`0` disables periodic padding) | `3000` |
| `POINTER_APP_DATA_DIR` | Data directory | OS default |
| `POINTER_SERVER_STATIC_DIR` | Web UI `dist/` directory | auto-detected (including the deb's `/usr/share/pointer-server/dist`) |
| `POINTER_SERVER_SKILLS_DIR` | Bundled Skills source directory | auto-detected (including the deb's `/usr/share/pointer-server/skills`) |
| `POINTER_SERVER_ALLOWED_USER_IDS` | Platform user allowlist | empty |
| `POINTER_SERVER_CORS_ORIGINS` | Origins allowed for browser CORS (comma-separated; `*` mirrors any origin) | off (same-origin only) |

> This is a **curated subset**. For the full key table — including `require_allowed_users`, `forbid_session_user_id_in_terminal`, `[webhooks] bearer_token`, the `[auth.providers.<id>]` login providers, `[env]` and `[[mcp_servers.server]]` — see the "Configuration reference" in the [standalone deployment developer doc](../developer/standalone-deployment.md).

---

## FAQ

### Q: Startup reports "standalone mode requires a license key"

No License is configured. Set a valid License key in `[license].key`.

### Q: Startup reports "license bound to machine_id=... but this machine is ..."

The License is bound to another machine, so you need a License for the current machine. Run `/usr/bin/pointer-server --machine-id-json` to get the full binding information.

### Q: It says "please sign in"

The Web session is not signed in under standalone. Open the page and sign in with account, password and captcha; make sure `[auth.local]` is configured and that `password_hmac` matches `hmac_secret`.

### Q: After signing in I cannot chat / there is no model

Ask the administrator to configure `[[llm_providers]]` in `pointer-server.toml` and restart, or add a custom service and fill in the API Key under **Settings → Models**. The old `[llm]` section no longer takes effect.

---

## Related

| Document | Description |
|------|------|
| [Standalone deployment developer doc](../developer/standalone-deployment.md) | Full configuration reference, License module, API endpoints (developer-facing) |
| [standalone local sign-in](../developer/standalone-local-login.md) | Third-party SSO short-lived tickets and account/password sign-in |
| [Model providers](model-providers.md) | User-facing guide to configuring model services |
