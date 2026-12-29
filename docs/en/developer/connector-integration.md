# Connector integration and authentication (developer)

English | [简体中文](../../zh-CN/developer/connector-integration.md)

> For **external system developers and connector authors**. Covers the Pointer connector package layout, the five authentication paths, and the endpoints and JSON an external system must provide for MCP OAuth.
> For the connector runtime internals see [`../../zh-CN/design/connector-runtime.md`](../../zh-CN/design/connector-runtime.md) (design doc, not published on the docs site).
> For the agent-facing authoring Skill see `skills/connector-manager/` in the repository.

---

## 1. Connector package layout

A connector is a directory containing at least one of `mcp.json` or `cli.json`:

```text
my-connector/
  mcp.json                     # optional: MCP server declarations
  cli.json                     # optional: CLI install / auth / status commands
  token-schema.json            # optional: token / API-key form schema
  skills/                      # optional: bundled connector skills
    <skill-name>/SKILL.md
  avatars/                     # optional: first image by filename
  assets/avatar.png            # optional: avatar fallback
  connector.json               # install metadata, written by market/import
```

Key rules:

- A connector is **not a Pointer plugin** and has no `pointer-plugin.toml`.
- On local import, the **directory name is the connector id**; validation rejects empty, `.`, `..`, path separators, `..`, and ids starting with `.`.
- Skills under `skills/` (or singular `skill/`) load when the connector is enabled, with `plugin_id = connector:<id>` and `default_enabled = true`; disabling the connector unregisters them.
- Top-level `preAuth: "cli"` in `mcp.json` means CLI login happens before the stdio MCP server is used.
- Local import is a **one-time snapshot** and refuses to overwrite an existing id. After editing the source directory, remove or rename the installed copy before re-importing.
- Do not put real secrets in the package; `headers` / `env` / `url` use `${NAME}` or `${secrets.NAME}`, and a missing value fails closed (assembly errors instead of sending an empty value).

### Five connector kinds and auth paths

| Kind | Detection | Auth path |
|------|-----------|-----------|
| `mcp-token` | `token-schema.json`, inline `x-workbuddy.auth.tokenSchema`, `x-workbuddy.auth.type=token`, or `authMode=token` | Render token form → save encrypted locally → resolve `${KEY}` in headers/env/url |
| `mcp-oauth` | HTTP MCP server without static-header metadata | 401 discovery → RFC 9728 → RFC 8414/OIDC → RFC 7591 dynamic registration → PKCE S256 → loopback callback |
| `mcp-server-side` | HTTP MCP with `staticHeaders`, or market metadata `auth_mode=server-side` | Static header / server-side auth; an HTTP endpoint returning 401 may still go through OAuth |
| `mcp-stdio-cli` | stdio MCP server | CLI pre-auth (`preAuth: "cli"`), then stdio MCP |
| `cli-only` | `cli.json` only | CLI `init` / `auth` / `status` / `unAuth` |

### 1.1 Token / API-key auth

When the external service only expects a static API key or token, provide
`token-schema.json` in the package:

```json
{
  "title": "Example API Token",
  "description": "Enter the token issued by the Example console.",
  "docUrl": "https://example.com/token",
  "docLabel": "Open token console",
  "fields": [
    {
      "key": "EXAMPLE_TOKEN",
      "label": "API Token",
      "type": "password",
      "required": true,
      "placeholder": "Paste your API token"
    }
  ]
}
```

Reference the same `${KEY}` from `mcp.json`:

```json
{
  "mcpServers": {
    "example": {
      "type": "streamableHttp",
      "url": "https://api.example.com/mcp?key=${EXAMPLE_TOKEN}",
      "headers": {
        "Authorization": "Bearer ${EXAMPLE_TOKEN}"
      }
    }
  }
}
```

Flow and rules:

- Pointer reads `token-schema.json`; if absent, it falls back to `mcpServers.*.x-workbuddy.auth.tokenSchema`.
- A schema with fields, `x-workbuddy.auth.type: "token"`, or `authMode: "token"` classifies the connector as `mcp-token` instead of OAuth.
- The settings page renders the schema fields; saving writes values to the encrypted `secret_store` (scope `connector:<id>`) and enables the connector.
- Only schema-declared keys are accepted; omitted keys keep their existing values, empty values clear optional fields, and required fields cannot be cleared.
- `${KEY}` / `${secrets.KEY}` resolve in `headers`, `env`, and `url`; missing values fail closed.
- Unbinding clears the saved token values and disables the connector; credentials never enter package files or the merged `mcp.json`.

---

## 2. MCP OAuth integration

### 2.1 Flow overview

```mermaid
sequenceDiagram
  participant P as Pointer
  participant M as MCP resource server
  participant A as Authorization server
  participant B as Browser
  P->>M: POST initialize (no token)
  M-->>P: 401 + WWW-Authenticate
  P->>M: GET resource metadata (RFC 9728)
  M-->>P: resource / authorization_servers / scopes_supported
  P->>A: GET authorization server metadata (RFC 8414 / OIDC)
  A-->>P: authorization_endpoint / token_endpoint / registration_endpoint
  P->>A: POST dynamic client registration (RFC 7591)
  A-->>P: client_id (optional client_secret)
  P->>B: open authorization_endpoint + PKCE S256
  B->>A: user login and consent
  A->>P: redirect http://127.0.0.1:<port>/callback?code=...&state=...
  P->>A: POST token_endpoint (code + code_verifier)
  A-->>P: access_token / refresh_token
  P->>M: MCP request + Authorization: Bearer <token>
```

### 2.2 MCP endpoint returns 401

An unauthenticated MCP `initialize` request should return `401`, preferably with:

```http
WWW-Authenticate: Bearer resource_metadata="https://api.example.com/.well-known/oauth-protected-resource"
```

Pointer accepts `resource_metadata` or `resource_metadata_uri`, resolving relative URLs against the MCP URL. Without that header it tries the RFC 9728 default locations:

```text
{origin}/.well-known/oauth-protected-resource{path}
{origin}/.well-known/oauth-protected-resource
{origin}{path}/.well-known/oauth-protected-resource
```

`{path}` is the MCP URL path without a trailing `/`. For SSE endpoints, when `POST` returns 400 / 404 / 405 / 406, Pointer retries with `GET Accept: text/event-stream`.

### 2.3 Protected resource metadata (RFC 9728)

The `resource_metadata` URL returns:

```json
{
  "resource": "https://api.example.com/mcp",
  "authorization_servers": ["https://auth.example.com"],
  "scopes_supported": ["mcp:read", "mcp:write"]
}
```

Pointer reads:

- `authorization_servers[0]`: authorization server issuer
- `resource`: used as the OAuth `resource` parameter when present
- `scopes_supported`: used when no explicit scopes are requested

`authorization_servers` should be non-empty; when absent, Pointer can fall back to the origin of `resource` or the metadata URL. Returning authorization server metadata (with `authorization_endpoint` and `token_endpoint`) directly from this URL is also accepted.

### 2.4 Authorization server metadata (RFC 8414 / OIDC)

Pointer tries these in order until one returns 200 with valid metadata:

```text
{origin}/.well-known/oauth-authorization-server{path}
{origin}/.well-known/openid-configuration{path}
{origin}{path}/.well-known/oauth-authorization-server
{origin}{path}/.well-known/openid-configuration
```

Required fields:

```json
{
  "issuer": "https://auth.example.com",
  "authorization_endpoint": "https://auth.example.com/authorize",
  "token_endpoint": "https://auth.example.com/token",
  "registration_endpoint": "https://auth.example.com/register",
  "scopes_supported": ["mcp:read", "mcp:write"],
  "code_challenge_methods_supported": ["S256"],
  "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
  "revocation_endpoint": "https://auth.example.com/revoke"
}
```

Pointer requires:

- non-empty `authorization_endpoint`
- non-empty `token_endpoint`
- `registration_endpoint` when it has no saved client

Optional fields:

- `token_endpoint_auth_methods_supported`: Pointer selects `none` if the list is empty or contains `none`; otherwise `client_secret_post` if present; otherwise falls back to `none`. **`client_secret_basic` is not supported.**
- `revocation_endpoint`: used to revoke the remote token on unbind.
- `scopes_supported`: informational; Pointer primarily uses the resource metadata scopes.

Pointer always uses PKCE S256, so the authorization server must support `S256`.

### 2.5 Dynamic client registration (RFC 7591)

Pointer sends to `registration_endpoint`:

```json
{
  "client_name": "Pointer",
  "redirect_uris": ["http://127.0.0.1:54321/callback"],
  "grant_types": ["authorization_code", "refresh_token"],
  "response_types": ["code"],
  "token_endpoint_auth_method": "none",
  "scope": "mcp:read mcp:write"
}
```

`scope` is sent only when non-empty. Return 200 / 201:

```json
{
  "client_id": "pointer-abc123",
  "client_secret": "optional-secret",
  "token_endpoint_auth_method": "none"
}
```

Requirements:

- `client_id` must be non-empty.
- If `client_secret` is returned, Pointer uses `client_secret_post` for exchange / refresh.
- The server must accept a **loopback redirect URI with a random port**; the port can change on each authorization.
- If the registered `redirect_uri` does not match the new callback, Pointer re-registers.

### 2.6 Authorization endpoint

Pointer opens in the browser:

```text
authorization_endpoint
  ?response_type=code
  &client_id=...
  &redirect_uri=http%3A%2F%2F127.0.0.1%3A<port>%2Fcallback
  &code_challenge=...
  &code_challenge_method=S256
  &state=...
  [&scope=mcp%3Aread%20mcp%3Awrite]
  [&resource=https%3A%2F%2Fapi.example.com%2Fmcp]
```

The authorization server must authenticate and authorize the user, validate `client_id`, `redirect_uri`, `code_challenge`, and `state`, then redirect to `redirect_uri` with `code` and the same `state`. On failure, return standard OAuth errors (`error` / `error_description` / `state`).

### 2.7 Token endpoint

Authorization code exchange (`application/x-www-form-urlencoded`):

```text
grant_type=authorization_code
code=...
client_id=...
code_verifier=...
redirect_uri=http://127.0.0.1:<port>/callback
[client_secret=...]
[resource=https://api.example.com/mcp]
```

Success response:

```json
{
  "access_token": "...",
  "token_type": "Bearer",
  "expires_in": 3600,
  "refresh_token": "...",
  "scope": "mcp:read mcp:write"
}
```

Requirements:

- `access_token` must be non-empty.
- `expires_in` is optional; when present Pointer computes an absolute expiry.
- `refresh_token` is optional; without it an expired access token cannot be refreshed.
- `token_type` is optional; Pointer uses the token as a Bearer token.

Refresh:

```text
grant_type=refresh_token
refresh_token=...
client_id=...
[client_secret=...]
[resource=https://api.example.com/mcp]
```

Return a new `access_token`; a new `refresh_token` is optional (Pointer keeps the old one when omitted).

Optional revocation (RFC 7009): when `revocation_endpoint` is declared, Pointer can call it on unbind per RFC 7009.

### 2.8 MCP resource server

After authorization, Pointer sends:

```http
Authorization: Bearer <access_token>
```

The MCP server should validate the Bearer token and return `401` with `WWW-Authenticate` when the token is missing, invalid, or expired. The OAuth token is injected after configured headers are resolved, so it overrides a static `Authorization` header.

---

## 3. Current Pointer-side limitations

These are current implementation constraints, not external-system requirements:

1. **Dynamic client registration is required.** Pointer currently has no path to use a pre-registered `client_id` / `client_secret`; the `mcp.json` `oauth` field is parsed but unused at runtime. Without `registration_endpoint`, OAuth cannot complete without a Pointer code change.
2. **The loopback callback port may change each time.** Do not whitelist only one fixed port; support dynamic registration or a loopback redirect pattern.
3. **PKCE S256 only.**
4. **Token endpoint auth supports only `none` / `client_secret_post`**, not `client_secret_basic`.
5. **OAuth discovery uses only the first HTTP MCP server with a URL.** If a package declares multiple HTTP servers, put the intended auth target first or split the connectors.
6. **The callback wait is 180 seconds**; the user must complete browser authorization within that window.
7. **Discovery HTTP timeout is 20 seconds per request.**
8. **Automated tests do not cover a real browser OAuth flow.** Unit tests cover discovery, DCR, PKCE, callback, exchange, refresh, and credential storage; real authorization needs manual verification.

---

## 4. Static header / server-side auth

Use `staticHeaders` for public static values and `headers` for dynamic values; both support `${NAME}` / `${secrets.NAME}`:

```json
{
  "mcpServers": {
    "example": {
      "type": "streamableHttp",
      "url": "https://api.example.com/mcp",
      "headers": {
        "Authorization": "Bearer ${secrets.EXAMPLE_TOKEN}"
      }
    }
  }
}
```

Resolution order:

1. User connector state `headerOverrides` / `envOverrides`
2. Pointer `secret_store` (scope = `connector:<id>`)
3. Missing placeholder → assembly fails closed

`staticHeaders` are applied first and `headers` override them; `staticEnv` is applied first and `env` overrides it; the connector runtime environment is applied last.

The external system only needs to validate the resulting header. Note: even with static headers configured, if the HTTP endpoint returns 401, Pointer may still attempt OAuth discovery.

---

## 5. CLI auth integration

Use `cli.json` when the external system authenticates through a local CLI:

```json
{
  "init": {
    "darwin": "npm install -g example-cli",
    "linux": "npm install -g example-cli",
    "win32": "npm install -g example-cli.cmd"
  },
  "versionCheck": {
    "command": {
      "darwin": "example-cli --version",
      "linux": "example-cli --version",
      "win32": "example-cli.cmd --version"
    },
    "minVersion": "1.2.3"
  },
  "auth": {
    "darwin": "example-cli login",
    "linux": "example-cli login",
    "win32": "example-cli.cmd login"
  },
  "status": {
    "darwin": "example-cli status",
    "linux": "example-cli status",
    "win32": "example-cli.cmd status"
  },
  "statusMatchJson": { "identity": "user" },
  "unAuth": {
    "darwin": "example-cli logout",
    "linux": "example-cli logout",
    "win32": "example-cli.cmd logout"
  }
}
```

CLI contract:

- `init` installs or initializes the CLI.
- `auth` logs in; it may be a single command or an array of steps. Steps support `skipIf`, `authWaitForExit`, `authUrlDomain`.
- `status` exits 0 and its output matches `statusMatch` (regex) or `statusMatchJson` (JSON subset).
- `unAuth` logs out; output indicating already logged out / not configured is treated as success (idempotent).
- Commands run through the shell: `sh -c` on Unix and `cmd /C` on Windows; provide `darwin` / `linux` / `win32` commands where needed.

---

## 6. Go-live checklist

- [ ] Unauthenticated `initialize` returns 401 with `WWW-Authenticate`
- [ ] RFC 9728 resource metadata is reachable and includes `authorization_servers`
- [ ] RFC 8414 or OIDC authorization server metadata is reachable
- [ ] `authorization_endpoint`, `token_endpoint`, and `registration_endpoint` exist
- [ ] Dynamic registration accepts a loopback redirect URI with a random port
- [ ] Authorization endpoint supports PKCE S256 and preserves `state`
- [ ] Token endpoint supports `authorization_code` and `refresh_token`
- [ ] Token response includes `access_token`; returns `refresh_token` when refresh is expected
- [ ] MCP server validates `Authorization: Bearer <token>`
- [ ] Error responses use standard OAuth JSON (`error` / `error_description`)
- [ ] Manual test: import connector → enable → browser authorization → tools callable → refresh / re-login works
