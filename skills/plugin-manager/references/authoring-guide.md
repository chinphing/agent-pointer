# Plugin authoring guide

Load this when you need full manifest fields, capability formats, packaging
rules, or the final checklist.
The Plugin Manager body owns workflow and capability-placement decisions.

## Plugin manifest (`pointer-plugin.toml`)

The manifest is the single runtime format. A Pointer native plugin must contain
`pointer-plugin.toml` at its root.

### Identity and metadata

```toml
[plugin]
id = "com.example.demo"   # required: reverse domain, lowercase letters/digits/hyphens/dots
name = "示例插件"          # required
version = "1.0.0"         # required
api_version = "v1"        # optional, default v1; currently only v1 is supported
description = "做某件事"    # optional
author = "作者"            # optional
license = "MIT"           # optional
```

Rules:

- `id` must contain at least two dot-separated parts and use only lowercase
  ASCII letters, digits, hyphens, and dots.
- `name` and `version` must be non-empty.
- `api_version` only accepts `v1`.
- Keep identity fields in the manifest; do not duplicate them in skill bodies.

### Permissions

```toml
[permissions]
network = []       # network domain allowlist
filesystem = []    # filesystem path scopes
env = []           # process environment allowlist
secrets = []       # declarative secret references, e.g. ${secrets.DEMO_TOKEN}
```

Never embed real credentials in the manifest. Declare the secret name in
`secrets` and reference it from tool / MCP env values.

### Capability directories

```toml
[skills]
path = "skills/"

[agents]
path = "agents/"

[rules]
path = "rules/"

[hooks]
path = "hooks/"
```

- `[skills]` points at a directory whose immediate children are Skill
  directories containing `SKILL.md`.
- `[agents]` points at a directory whose immediate children contain `AGENT.md`.
- `[rules]` recursively collects `.md` / `.mdc` rule files.
- Hooks are read from the conventional file `hooks/hooks.json`; keep that path
  even when `[hooks] path` is declared.
- `[agents]` also accepts `lead = "<agent-id>"` for expert-style plugins.

### Sidecar tools

```toml
[tools]
[[tools.tool]]
name = "demo_hello"            # registered tool name
risk_level = "low"             # low | medium | high
requires_approval = false
parallel_eligible = false
description = "问候演示工具"
schema = { type = "object", properties = { name = { type = "string" } } }

[[tools.tool.exec]]
command = "bin/demo-tool"      # relative to plugin root, or absolute
transport = "sidecar"          # sidecar | mcp
timeout_ms = 30000
env = { KEY = "value" }
```

Validation rules:

- Every `[[tools.tool]]` must have `exec`; metadata-only tool declarations are
  rejected.
- `name` and `exec.command` must be non-empty.
- `exec.transport` only accepts `sidecar` or `mcp`.
- With `transport = "mcp"`, `exec.server` is required and must reference a
  declared `[[mcp_servers.server]].name`.
- `risk_level` only accepts `low`, `medium`, or `high`.

Sidecar contract:

- Pointer starts the command and writes the tool arguments as JSON to stdin.
- stdout must be valid JSON; return the result as JSON.
- Non-zero exit or invalid output is surfaced as a tool failure.
- `timeout_ms` controls the process timeout.
- Keep the executable inside the plugin (conventionally `bin/`) and use a
  plugin-root-relative `command` so imports remain portable.

### MCP servers

```toml
[[mcp_servers.server]]
name = "demo"
transport = "stdio"            # stdio | http
command = "bin/demo-mcp"       # required by current validation
args = ["serve"]
env = { DEMO_TOKEN = "${secrets.DEMO_TOKEN}" }

# optional filters / policy
enabled_tools = ["echo"]
disabled_tools = ["drop"]
default_tools_approval_mode = "prompt"
output_token_limit = 2000
timeout = 15000

[mcp_servers.server.tools.echo]
approval_mode = "auto"         # prompt/approve/manual/required/always need approval; auto/never/off do not
risk_level = "medium"          # low | medium | high
enabled = true
```

Rules:

- `name` and `command` must be non-empty; `transport` only `stdio` or `http`.
- MCP tools are registered under `mcp.<server>.<tool>`.
- `enabled_tools` / `disabled_tools` filter the exposed tool surface.
- `default_tools_approval_mode` applies when a per-tool policy is absent.
- `output_token_limit` truncates oversized tool output; `timeout` is in ms.

### Hooks

`hooks/hooks.json` uses the Claude-compatible shape:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "*", "command": "bin/check.sh", "fail_closed": true, "timeout_ms": 30000 }
    ],
    "PostToolUse": [
      { "matcher": "*", "command": "bin/observe.sh" }
    ],
    "SessionStart": [
      { "command": "bin/start.sh" }
    ],
    "SessionEnd": [
      { "command": "bin/end.sh" }
    ]
  }
}
```

Protocol:

- Input: stdin receives JSON such as
  `{"hook_event_name":"PreToolUse","tool_name":"…","tool_input":{…}}`.
- Output: stdout may be `"allow"`, `{"decision":"allow"}`, or
  `{"decision":"block","reason":"…"}`.
- PreToolUse can block a tool call; PostToolUse is an observer.
- Default failure policy is fail-open (log and continue). Set
  `"fail_closed": true` on a PreToolUse entry to block on script failure,
  timeout, or invalid output.
- `SessionStart` / `SessionEnd` are **Run-level** in Pointer: they fire once
  per Run start / end, not once per whole Claude session. They are observers
  and cannot block.
- `timeout_ms` defaults to 30 seconds per hook entry.

## Plugin Change Spec

Use this shape before editing plugin files:

```markdown
## Plugin Change Spec
- plugin_name:
- plugin_id:
- workspaceRoot:
- operation: create | update | refactor | package

## Capability decisions
- pointer-plugin.toml:
- skills/:
- agents/:
- rules/:
- hooks/:
- tools/sidecar:
- mcp_servers:

## Dual-surface
- Prompt side (`skills/`, `agents/`, `rules/`): change | N/A — reason
- Deterministic side (`hooks/`, sidecar tools, MCP config): change | N/A — reason

## File plan
1. path — action — intent
2. ...

## Constraints
- Valid manifest, reverse-domain id, api_version v1
- Every tool has exec; hooks file at hooks/hooks.json
- No secrets in manifest; use ${secrets.NAME}
```

## Packaging and import

- A plugin folder can be imported directly; zip is optional.
- Zip may contain a single plugin root or a bundle with multiple plugin
  subdirectories. The importer strips a common top-level folder.
- Import is a one-time snapshot. Re-import after editing the source directory.
- Pointer native plugins are copied as-is. Claude / Codex plugin formats are
  converted once to native format, with a report of converted / skipped /
  unmapped items.
- Import entry points:
  - Desktop: Settings → Plugins → choose directory or import zip
  - Web: Settings → Plugins → import path or upload zip
  - API: `POST /api/plugins` (path) / `POST /api/plugins/import-zip` (zip bytes)
- After import, enable the plugin. Enabling registers declared skills, agents,
  rules, tools, hooks, and MCP servers. Disabling unregisters them.
- Plugin skills are added to the general assistant's enabled list; disabling
  keeps the enabled list, uninstalling removes them.

## Lifecycle

```text
discovered → needs_reauth (manifest/file hash changed) → enabled
     └── rejected (validation failed, cannot enable)
enabled → disabled → enabled
enabled → uninstall (delete dir + clear auth + remove skills)
```

## Review checklist

Before finalizing:

- [ ] `pointer-plugin.toml` exists at the plugin root and parses
- [ ] `[plugin].id` is a reverse-domain id; name/version non-empty; api_version v1
- [ ] Every declared capability path exists and uses the expected layout
- [ ] Every `[[tools.tool]]` has `exec`; sidecar command is executable and returns JSON
- [ ] `hooks/hooks.json` is at the conventional path and uses valid event names
- [ ] MCP server names / transports / tool references are consistent
- [ ] Permissions declare only what is needed; no real secrets in files
- [ ] Long docs live in references rather than manifest / rules
- [ ] Behavior changes cover both prompt and deterministic sides, or explain N/A
- [ ] User knows to re-import the plugin and enable it
