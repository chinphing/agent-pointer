# Connector authentication integration guide

This guide explains how an external system should implement authentication so
Pointer can connect to it as a connector. It covers the five auth paths, with
the main detail on MCP OAuth.

Pointer implementation reference:
`crates/pointer-core/src/connectors/oauth.rs` and
`crates/pointer-core/src/connectors/runtime.rs`.

## 1. Choose the auth path

| Path | Pointer package shape | External system responsibility |
|---|---|---|
| No auth | `mcp.json` HTTP/stdio server | Allow unauthenticated MCP `initialize` |
| Token / API key | `mcp.json` + `token-schema.json` (or inline `x-workbuddy.auth.tokenSchema`) | Issue a token; host renders the form, stores it encrypted, resolves `${KEY}` |
| Static header / server-side | `mcp.json` with `staticHeaders` or `headers` | Validate a static key or server-managed token |
| CLI auth | `cli.json` with `init` / `auth` / `status` / `unAuth` | Provide a CLI that logs in and reports status |
| MCP OAuth | `mcp.json` HTTP server without a static `Authorization` header | Provide MCP resource server + OAuth authorization server |

A connector can combine `mcp.json` and `cli.json`: for example
`"preAuth": "cli"` means CLI login happens before the stdio MCP server is used.

## 2. MCP OAuth: the complete contract

### 2.1 Flow overview

```text
POST initialize to MCP endpoint
  -> 401 + WWW-Authenticate (recommended)
  -> GET resource metadata (RFC 9728)
  -> GET authorization server metadata (RFC 8414 / OIDC)
  -> POST dynamic client registration (RFC 7591)
  -> open browser: authorization endpoint + PKCE S256
  -> GET http://127.0.0.1:<port>/callback?code=...&state=...
  -> POST token endpoint: authorization_code + code_verifier
  -> save encrypted token
  -> MCP requests include Authorization: Bearer <access_token>
```

Pointer uses a **dynamic loopback redirect URI**:
`http://127.0.0.1:<random-port>/callback`. The authorization server must be
able to accept that redirect URI (normally through dynamic client registration
with the exact redirect URI returned to Pointer).

### 2.2 Step 1 — MCP endpoint returns 401

On an unauthenticated MCP `initialize` request, return `401` and preferably:

```http
WWW-Authenticate: Bearer resource_metadata="https://api.example.com/.well-known/oauth-protected-resource"
```

Pointer accepts either `resource_metadata` or `resource_metadata_uri`; a
relative URL is resolved against the MCP endpoint URL.

If the header is absent, Pointer still tries RFC 9728 default locations in
this order:

```text
{origin}/.well-known/oauth-protected-resource{path}
{origin}/.well-known/oauth-protected-resource
{origin}{path}/.well-known/oauth-protected-resource
```

where `{path}` is the MCP URL path without a trailing slash.

If the endpoint is SSE, Pointer retries with `GET Accept: text/event-stream`
when `POST` returns 400 / 404 / 405 / 406.

### 2.3 Step 2 — protected resource metadata (RFC 9728)

Serve JSON from the `resource_metadata` URL (or a fallback well-known URL):

```json
{
  "resource": "https://api.example.com/mcp",
  "authorization_servers": ["https://auth.example.com"],
  "scopes_supported": ["mcp:read", "mcp:write"]
}
```

Pointer reads:

- `authorization_servers[0]` — issuer of the authorization server
- `resource` — used as the OAuth `resource` parameter if present
- `scopes_supported` — used when no explicit scopes are requested

`authorization_servers` should be non-empty. If it is absent, Pointer can fall
back to the origin of `resource` or the metadata URL.

Pointer also accepts this URL returning authorization-server metadata directly
(a JSON object with `authorization_endpoint` and `token_endpoint`) as a
compatibility shortcut.

### 2.4 Step 3 — authorization server metadata

Pointer fetches, in order, until one returns `200` with valid metadata:

```text
{origin}/.well-known/oauth-authorization-server{path}
{origin}/.well-known/openid-configuration{path}
{origin}{path}/.well-known/oauth-authorization-server
{origin}{path}/.well-known/openid-configuration
```

where `{origin}` / `{path}` come from the issuer URL.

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

- `authorization_endpoint` non-empty
- `token_endpoint` non-empty
- `registration_endpoint` when it has no saved client — currently the normal
  first-time path

Optional but useful:

- `token_endpoint_auth_methods_supported`: Pointer selects `none` if the list
  is empty or contains `none`; otherwise selects `client_secret_post` if
  present; otherwise falls back to `none`. `client_secret_basic` is not
  supported.
- `revocation_endpoint`: used when unbinding to revoke the remote token.
- `scopes_supported`: informational; Pointer primarily uses the resource
  metadata scopes.

Pointer always sends PKCE with `code_challenge_method=S256`, so the
authorization server must support S256.

### 2.5 Step 4 — dynamic client registration (RFC 7591)

Pointer sends a `POST` to `registration_endpoint`:

```http
Content-Type: application/json
Accept: application/json
```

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

`scope` is included only when scopes are non-empty. Return `200` or `201`:

```json
{
  "client_id": "pointer-abc123",
  "client_secret": "optional-secret",
  "token_endpoint_auth_method": "none"
}
```

Requirements:

- `client_id` must be non-empty.
- If the server returns `client_secret`, Pointer uses it as
  `client_secret_post` in token exchange / refresh.
- The server must accept a loopback `redirect_uri` with a random port. The port
  can change each time the user authorizes.
- If the client is registered with a specific `redirect_uri`, Pointer reuses
  it only when the new redirect URI matches; otherwise it re-registers.

### 2.6 Step 5 — authorization endpoint

Pointer opens the browser with:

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

The authorization server must:

- authenticate the user
- obtain consent as needed
- validate `client_id`, `redirect_uri`, `code_challenge`, `state`
- redirect to `redirect_uri` with `code` and the same `state` on success
- redirect with an OAuth error (`error`, `error_description`, `state`) on
  failure

`resource` is sent when the protected resource metadata provides one (or when
the MCP URL is used as fallback). Accept it or ignore unknown parameters.

### 2.7 Step 6 — token endpoint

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
- `refresh_token` is optional, but without it Pointer cannot refresh an expired
  access token.
- `token_type` is optional; Pointer uses the token as a Bearer token.

Refresh (`application/x-www-form-urlencoded`):

```text
grant_type=refresh_token
refresh_token=...
client_id=...
[client_secret=...]
[resource=https://api.example.com/mcp]
```

Return a new `access_token`; a new `refresh_token` is optional (Pointer keeps
the old one when the response omits it).

Optional revocation (RFC 7009): if `revocation_endpoint` is declared, Pointer
can call it when unbinding. The endpoint should accept the token and
`client_id` per RFC 7009.

### 2.8 Step 7 — MCP resource server

After authorization, Pointer sends:

```http
Authorization: Bearer <access_token>
```

on MCP requests. The MCP server should validate the Bearer token and return
`401` with `WWW-Authenticate` when the token is missing, invalid, or expired.

Pointer injects the Bearer header after resolving configured headers, so an
OAuth token overrides any static `Authorization` header.

## 3. Pointer-side limitations to design around

These are current implementation constraints, not external-system
requirements:

1. **Dynamic client registration is required.** Pointer has no path to use a
   pre-registered `client_id` / `client_secret` from `mcp.json`. The
   `mcp.json` `oauth` field is parsed but unused. If the external system cannot
   provide `registration_endpoint`, OAuth cannot complete without a Pointer
   code change.
2. **Loopback redirect port changes.** Do not whitelist only one fixed port;
   support dynamic registration or a loopback redirect pattern.
3. **PKCE S256 only.** Authorization servers must accept `S256`.
4. **Token endpoint auth methods:** `none` and `client_secret_post` are
   supported; `client_secret_basic` is not.
5. **Only the first HTTP MCP server with a URL is used for OAuth discovery.**
   If a package declares multiple HTTP servers, make the intended auth target
   first or split connectors.
6. **Callback wait is 180 seconds**; the user must complete browser
   authorization within that window.
7. **Discovery HTTP timeout is 20 seconds** per request.
8. **No browser-based OAuth test is part of automated tests.** Mock flows cover
   discovery, DCR, PKCE, callback, exchange, refresh, and credential storage;
   real authorization needs manual verification.

## 4. Static header / server-side auth

Use `staticHeaders` for public static values and `headers` for dynamic values.
Both support `${NAME}` and `${secrets.NAME}`; `url` also supports them:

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
2. Pointer `secret_store` for scope `connector:<id>`
3. Missing placeholder → assembly fails closed; no request is sent with an
   empty value

`staticHeaders` are merged first; `headers` override them. `staticEnv` is
merged first; `env` overrides it; connector runtime environment is applied
last.

The external system only needs to validate the resulting header. If an HTTP
endpoint returns 401 even with static headers, Pointer may still treat it as
OAuth-capable and try discovery.

## 5. Token / API key auth

Use `token-schema.json` when the external service expects a static API key or
token and has no OAuth or CLI login flow.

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

Reference the field from `mcp.json`:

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

Flow:

1. Pointer reads `token-schema.json`; if absent, it falls back to
   `mcpServers.*.x-workbuddy.auth.tokenSchema`.
2. A schema with fields, `x-workbuddy.auth.type: "token"`, or
   `connector.json` `authMode: "token"` classifies the connector as
   `mcp-token` instead of OAuth.
3. The UI renders the schema fields. Saving writes values to the encrypted
   `secret_store` (scope `connector:<id>`) and enables the connector.
4. `${KEY}` and `${secrets.KEY}` resolve in `headers`, `env`, and `url`.
   Missing values fail closed.
5. Unbinding clears the saved token values and disables the connector.

Only schema-declared keys are accepted. Omitting a key keeps the existing
value; an empty value clears an optional field; required fields cannot be
cleared. Credentials are never written into package files or the merged
`mcp.json`.

## 6. CLI auth integration

Use `cli.json` when authentication is performed by a local CLI rather than an
OAuth browser flow.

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

External CLI contract:

- `init` installs or initializes the CLI.
- `auth` logs in; it may be one command or an array of steps.
- `status` exits 0 and/or prints output matching `statusMatch` (regex) or
  `statusMatchJson` (JSON subset).
- `unAuth` logs out; already-logged-out output is treated as success.
- Auth commands that wait for browser login should set `authWaitForExit` as
  appropriate; `authUrlDomain` helps Pointer extract the login URL.
- CLI commands run through `sh -c` on Unix and `cmd /C` on Windows, so provide
  platform-specific commands where needed.

## 7. External system go-live checklist

- [ ] MCP endpoint returns 401 with `WWW-Authenticate` for unauthenticated
      `initialize`
- [ ] RFC 9728 protected resource metadata is reachable and lists
      `authorization_servers`
- [ ] RFC 8414 or OIDC authorization server metadata is reachable
- [ ] `authorization_endpoint` and `token_endpoint` are present
- [ ] `registration_endpoint` accepts the RFC 7591 request and returns
      `client_id`
- [ ] Dynamic registration accepts a loopback redirect URI with a random port
- [ ] Authorization endpoint supports PKCE S256 and preserves `state`
- [ ] Token endpoint supports `authorization_code` and `refresh_token`
- [ ] Token response includes `access_token`; refresh token is returned if
      refresh is expected
- [ ] MCP server validates `Authorization: Bearer <token>`
- [ ] Error responses use standard OAuth JSON (`error`,
      `error_description`) so Pointer can surface them
- [ ] Manual test: import connector → enable → authorize in browser → tools
      callable → refresh/relogin works
