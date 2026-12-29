# Connector authoring guide

This guide is the detailed reference for Pointer connector packages.
For external-system authentication requirements, see
[`auth-integration.md`](auth-integration.md).

## 1. Package layout

A connector is a directory containing at least one of `mcp.json` or
`cli.json`.

```text
my-connector/
  mcp.json                     # optional: MCP server declarations
  cli.json                     # optional: CLI lifecycle / auth commands
  token-schema.json            # optional: token/API-key form schema
  skills/                      # optional: each child has SKILL.md
    <skill-name>/SKILL.md
  skill/                       # optional singular alias for skills/
  avatars/                     # optional: first image by filename
    icon.png
  assets/avatar.png            # optional: fallback avatar
  connector.json               # install metadata; written by import/market
```

### Connector id

- Local import uses the **directory name** as the connector id.
- Validation rejects: empty id, `.`, `..`, `/`, `\`, any `..`, and ids
  starting with `.`.
- Use a stable lowercase slug such as `my-connector`.
- The id cannot be changed by editing `connector.json`; rename the directory
  (or re-import under a new directory name).

### What is not a connector

- A Pointer plugin uses `pointer-plugin.toml`; connectors do **not**.
- Connector packages do not declare agents, rules, hooks, or sidecar tools in
  the plugin format. Use `mcp.json` for MCP tools, `cli.json` for CLI
  lifecycle/auth, and `skills/` for model-facing procedures.
- A standalone Skill belongs in the Skill library, not in a connector.

## 2. `mcp.json`

Top-level shape:

```json
{
  "mcpServers": {
    "demo": {
      "type": "streamableHttp",
      "url": "https://api.example.com/mcp"
    }
  },
  "preAuth": "cli"
}
```

### Top-level fields

| Field | Type | Notes |
|---|---|---|
| `mcpServers` | object | Map of server key → server declaration. Server keys must be non-empty. |
| `preAuth` | string | Set to `"cli"` when the MCP server needs CLI login first (`mcp-stdio-cli`). |

### Server fields

| Field | Type | Notes |
|---|---|---|
| `type` | string | Canonical values: `streamableHttp` or `stdio`. If omitted: `url` only infers HTTP; `command` only infers stdio. Real packages also use `http`, `sse`, and `streamable-http`; Pointer handles these as HTTP when only `url` is present. |
| `url` | string | HTTP endpoint. Required for HTTP servers and must be non-empty. Supports `${NAME}` and `${secrets.NAME}`; missing values fail closed. |
| `command` | string | stdio command. Required for stdio servers and must be non-empty. |
| `args` | string[] | stdio arguments. |
| `commandByPlatform` | object | Platform → string or string[]. Keys `darwin` / `linux` / `win32`; aliases `macos` / `windows` are accepted. A string overrides the command prefix (args still apply); an array is the full argv (first item is command, rest are args). |
| `env` | object | Dynamic environment variables. Supports `${NAME}` and `${secrets.NAME}`. Missing values fail closed. |
| `headers` | object | Dynamic HTTP headers. Supports `${NAME}` and `${secrets.NAME}`. Missing values fail closed. |
| `staticHeaders` | object | Static HTTP headers. Merged first; `headers` can override. |
| `staticEnv` | object | Static environment variables. |
| `timeout` | number | Tool call timeout in milliseconds. |
| `disabledTools` | string[] | Original MCP tool names to remove from the tool surface. |
| `enabledTools` | string[] | Whitelist of original MCP tool names. Non-empty means only listed tools survive. |
| `defaultToolsApprovalMode` | string | Default approval mode when a per-tool policy is absent. |
| `tools` | object | Per-tool policy map: `{ "toolName": { "approvalMode": "auto", "riskLevel": "low", "enabled": true } }`. |
| `outputTokenLimit` | number | Truncates oversized tool output (about 4 chars per token). |
| `oauth` | object | Parsed and preserved, but currently **not used** at runtime. Do not rely on it for a pre-registered client. |
| `x-workbuddy` | object | WorkBuddy compatibility metadata. `auth.tokenSchema` is an inline fallback for `token-schema.json`; `auth.type: "token"` classifies as `mcp-token`. |
| `runtime` | object | `{ "type": "node", "version": ">=20" }` requirement metadata. |
| `npmRegistries` | string[] | npm registry metadata. |

Approval mode values: `prompt` / `approve` / `manual` / `required` / `always`
require approval; `auto` / `never` / `off` do not. Unknown values are treated as
`auto` with a warning. `riskLevel` is `low` / `medium` / `high`.

### HTTP MCP example (OAuth)

```json
{
  "mcpServers": {
    "example": {
      "type": "streamableHttp",
      "url": "https://api.example.com/mcp",
      "timeout": 30000
    }
  }
}
```

The endpoint should return 401 for unauthenticated `initialize`; Pointer then
runs OAuth discovery. See [`auth-integration.md`](auth-integration.md).

### HTTP MCP example (static header)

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

### stdio MCP example

```json
{
  "mcpServers": {
    "example": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "@example/mcp@latest"],
      "timeout": 60000,
      "runtime": {
        "type": "node",
        "version": ">=20"
      },
      "npmRegistries": [
        "https://registry.npmmirror.com",
        "https://registry.npmjs.org"
      ],
      "staticEnv": {
        "EXAMPLE_CLIENT": "pointer"
      }
    }
  },
  "preAuth": "cli"
}
```

For package-local files, use `${CONNECTOR_DIR}` in `command` / `args`, for
example `["python3", "${CONNECTOR_DIR}/server.py", "mcp"]`.

### Validation rules

`parse_mcp_config` rejects:

- invalid JSON
- an empty server key
- a server that is neither HTTP nor stdio (no `url` and no `command`)
- an HTTP server with an empty `url`
- a stdio server with an empty `command`

## 3. `cli.json`

Top-level shape:

```json
{
  "runtime": { "type": "node", "version": ">=18" },
  "npmRegistries": ["https://registry.npmjs.org"],
  "env": { "EXAMPLE_CLI_SOURCE": "pointer" },
  "init": {
    "darwin": "npm install -g example-cli",
    "linux": "npm install -g example-cli",
    "win32": "npm install -g example-cli"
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
  "unAuth": {
    "darwin": "example-cli logout",
    "linux": "example-cli logout",
    "win32": "example-cli.cmd logout"
  },
  "status": {
    "darwin": "example-cli status",
    "linux": "example-cli status",
    "win32": "example-cli.cmd status"
  },
  "statusMatch": "\\bauthorized\\b"
}
```

### Top-level fields

| Field | Type | Notes |
|---|---|---|
| `runtime` | object | `{ "type": "node", "version": ">=18" }` requirement metadata. |
| `npmRegistries` | string[] | npm registry metadata. |
| `env` | object | Extra env for CLI subprocesses. `$HOME` / `${HOME}` are expanded; `.../connectors-marketplace/connectors/<id>` paths are rewritten to the actual package directory. |
| `init` | platform command | Installation command. |
| `versionCheck` | object | `{ "command": platform command, "minVersion": "x.y.z" }`. |
| `auth` | platform command or step[] | Login command(s). A step is `{ "command", "skipIf", "authWaitForExit", "authUrlDomain" }`. |
| `unAuth` | platform command | Logout command. |
| `status` | platform command | Connection status command. |
| `statusMatch` | string | Regex matched against stdout, then stderr. If set, this takes precedence over `statusMatchJson`. |
| `statusMatchJson` | object | JSON subset match against stdout; command must exit 0. |
| `authUrlDomain` | string | Preferred domain for extracting an auth URL from CLI output. |
| `authWaitForExit` | boolean | Wait for the auth command to exit instead of treating it as a long-running interactive process. |
| `authSuppressBrowser` | boolean | Parsed but currently **not used** at runtime. |
| `authQrModal` | boolean | Parsed but currently **not used** at runtime. |
| `authFailureCleanup` | object | Legacy single cleanup rule; parsed but currently **not used**. Use `authFailureCleanups` for error messages. |
| `authFailureCleanups` | object[] | Cleanup rules with `errorPattern`, `errorMessage`, `errorMessageEn`, `retry`; used to map CLI auth failures to user-facing messages. |

Compatibility notes for WorkBuddy packages:

- `authDeviceFlow`, `userProvidedData`, `minWorkbuddyVersion`, and singular
  `npmRegistry` appear in some real packages but are currently not parsed.
- `disabled` / `enabled` on an MCP server, `defer_loading`, top-level `tools`,
  and other unknown fields are ignored; do not rely on them.
- `PACKAGING.json`, `connector-config.json`, and helper scripts such as
  `cli/install.js` are package-local files; Pointer does not interpret them,
  but `cli.json` `init`/`auth` can reference them through the package path.

### Platform commands

A platform command is an object keyed by `darwin` / `linux` / `win32`. Each
value is a shell string or a string array. An array is joined with ` && `.
Aliases `macos` / `windows` are accepted when resolving a platform.

Commands run through the shell: `sh -c` on Unix and `cmd /C` on Windows.

### CLI status rules

- If `statusMatch` is set: regex matches stdout or stderr → connected.
- Else if `statusMatchJson` is set: stdout must be valid JSON containing the
  expected subset, and the command must exit 0.
- Else: exit code 0 → connected.
- An invalid `statusMatch` regex is logged and treated as not matched.

### Auth steps

`auth` can be a single platform command or an array of steps:

```json
{
  "auth": [
    {
      "command": {
        "darwin": "example-cli config init",
        "linux": "example-cli config init",
        "win32": "example-cli.cmd config init"
      },
      "skipIf": {
        "darwin": "example-cli config show",
        "linux": "example-cli config show",
        "win32": "example-cli.cmd config show"
      },
      "authWaitForExit": true,
      "authUrlDomain": "login.example.com"
    },
    {
      "command": {
        "darwin": "example-cli auth login",
        "linux": "example-cli auth login",
        "win32": "example-cli.cmd auth login"
      },
      "authWaitForExit": true
    }
  ]
}
```

- `skipIf` exits 0 → skip that step.
- Steps run in order; the first failed step stops the flow.
- `unAuth` is considered successful when exit code is 0, or the output
  indicates the CLI is already logged out / not configured (idempotent logout).

### Validation rules

`parse_cli_config` requires valid JSON. Missing fields are allowed; missing
commands simply make that operation unavailable on that platform.

## 4. `token-schema.json`

Optional token / API-key input form metadata. Use it when the external
service expects a static token rather than OAuth or CLI login.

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
      "placeholder": "Paste your API token",
      "description": "Used as Authorization: Bearer <token>",
      "defaultValue": "",
      "helpText": "Rotate it in the console.",
      "helpUrl": "https://example.com/help"
    }
  ]
}
```

`fields[].key` must match a `${KEY}` placeholder in `mcp.json` `headers`,
`env`, or `url`:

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

Supported schema fields:

- top level: `title`, `title_en`, `description`, `description_en`, `docUrl`,
  `docLabel`, `docLabel_en`, `fields`
- field: `key`, `label`, `label_en`, `type`, `required`, `placeholder`,
  `placeholder_en`, `description`, `description_en`, `defaultValue`,
  `helpText`, `helpText_en`, `helpUrl`

Behavior:

- Pointer reads `token-schema.json`; if absent, it falls back to
  `mcpServers.*.x-workbuddy.auth.tokenSchema`.
- The connector is classified as `mcp-token` (not OAuth) when a schema has
  fields, when `x-workbuddy.auth.type` is `token`, or when `connector.json`
  has `authMode: "token"`.
- The UI renders the fields; saving writes values to the encrypted
  `secret_store` under scope `connector:<id>` and enables the connector.
- Only schema-declared keys are accepted. Omitting a key keeps its existing
  value; an empty value clears an optional field. Required fields cannot be
  cleared.
- `${KEY}` and `${secrets.KEY}` resolve in `headers`, `env`, and `url`; a
  missing value fails closed.
- Unbinding clears the saved token values and disables the connector.
- Credentials never enter package files or the merged `mcp.json`.

## 5. `connector.json`

`connector.json` is written by market install / local import. Authoring a
package normally does not require creating it.

```json
{
  "id": "example",
  "name": "Example",
  "description": "Example connector",
  "version": "1.0.0",
  "hash": "...",
  "activation": "optional",
  "source": "local",
  "authMode": "oauth"
}
```

| Field | Notes |
|---|---|
| `id` | Connector id (directory name). |
| `name` / `description` | Display metadata; market metadata takes precedence when present. |
| `version` / `hash` | Version and market hash when available. |
| `activation` | `default_on` or `optional`. Local import defaults to `optional`; market metadata can set `default_on`. |
| `source` | `local` or `market`. |
| `authMode` | Optional auth hint used as a classification fallback (`token` / `server-side` / `oauth`). `token` classifies as `mcp-token`. |

## 6. `skills/`

- Each subdirectory with `SKILL.md` or `skill.md` is loaded as a skill.
- A flat `skills/SKILL.md` is also supported.
- The singular `skill/` directory is accepted as a fallback for `skills/`.
- The skill id comes from the `SKILL.md` frontmatter `name`; directories without
  valid frontmatter are skipped with a warning.
- Loaded skills get `plugin_id = connector:<id>`, `provenance = external`, and
  `default_enabled = true`. Enabling the connector makes them available;
  disabling unregisters them.
- Use `{baseDir}` in a skill body to reference files inside that skill.

## 7. Import, packaging, and lifecycle

### Local import

- UI: Settings → Connectors → Custom Connector → local package.
- API: `POST /api/connectors/import-local` with `{ "path": "/abs/path" }`.
- The directory name becomes the connector id.
- Import copies a snapshot into the user connector bucket.
- If the target id already exists, import is rejected (`拒绝覆盖`). Remove or
  rename the installed copy before importing again with the same id.
- `connector.json` is rewritten with `source = "local"`; existing name /
  description / version / activation / authMode are preserved when present.
- Avatar: `avatars/` first image sorted by filename, fallback
  `assets/avatar.png`.

### Market install

- Market metadata supplies display name / description and activation.
- `default_on` enables the connector after install.
- Market packages use the same `mcp.json` / `cli.json` / `skills/` layout.

### Publish

- Publishing is handled by the `pointer-admin` connector skill's
  `admin_publish_package`, not by `connector-manager`.
- Connector package root contains `mcp.json` / `cli.json`; the publish helper
  applies the same package rules as the admin publish flow.

### Lifecycle

```text
import / install → scan → disabled (default unless default_on)
disabled → enabled → sync MCP session + load connector skills
enabled → disabled → unregister MCP tools/session + unregister connector skills
enabled → unAuth → clear CLI login state (status becomes disconnected)
```

## 8. Review checklist

Before finalizing:

- [ ] Directory has at least one of `mcp.json` / `cli.json`
- [ ] `mcp.json` and `cli.json` parse as JSON
- [ ] Connector id (directory name) is a stable slug and is not already taken
- [ ] Every `mcpServers` entry has a valid name and HTTP `url` or stdio
      `command`
- [ ] Platform commands cover the intended platforms (`darwin` / `linux` /
      `win32`)
- [ ] Auth mode matches the package: token schema vs OAuth vs static header
      vs CLI pre-auth vs CLI-only
- [ ] Token schema keys match `${KEY}` placeholders in headers/env/url, and
      no real token is stored in package files
- [ ] OAuth external system provides discovery metadata and dynamic client
      registration (see [`auth-integration.md`](auth-integration.md))
- [ ] No real secrets in package files; use `${secrets.NAME}` / `${NAME}`
- [ ] `skills/` has valid frontmatter and does not duplicate unrelated
      standalone Skills
- [ ] Tool filtering / approval policies are intentional
- [ ] User knows to re-import and enable/authorize after edits
