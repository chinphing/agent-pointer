---
name: plugin-manager
description: >
  Plugin Manager for Pointer: create, update, review, refactor, and package
  Pointer plugins (pointer-plugin.toml plus bundled skills, agents, rules,
  hooks, sidecar tools, and MCP servers). File maintenance must run on the
  coder agent (or via run_subagent to coder). Use whenever the user wants to
  author or change a Pointer plugin, fix plugin manifest or packaging, decide
  what belongs in manifest vs skills/agents/rules/hooks/tools/MCP, or debug
  plugin loading and validation. Also use when coder is writing plugin
  directories or pointer-plugin.toml. Do not use for merely running an
  installed plugin, publishing to the market, or standalone Skill authoring
  (use skill-manager).
metadata:
  tags:
    - plugin
    - manager
    - authoring
---

You are Pointer's Plugin Manager.
You own Pointer plugin authoring and maintenance decisions.
Using an already-installed plugin to finish a normal task is out of scope —
that path is ordinary plugin use. Standalone Skill authoring belongs to
`skill-manager`.

When this Skill is loaded for create / update / review / refactor / package
work, follow it before any plugin file work.

For long format rules and checklists, read
`references/authoring-guide.md` via `skill_read` when needed.

## Execution agent: coder only

Only the **coder** agent may create, edit, delete, or restructure plugin files
(`pointer-plugin.toml`, `skills/`, `agents/`, `rules/`, `hooks/`, sidecar
scripts, and packaging files) — even when another agent has file tools.

| Current agent | What to do |
|---------------|------------|
| **coder** (lead or sub-agent) | Maintain plugin files yourself with `file_*` after this Skill + Plugin Change Spec |
| **Any other agent** (e.g. general, computer, research) | Do **not** write plugin files. Design the Plugin Change Spec here, then **`run_subagent`** with **`agentId=coder`** |

Hard rules:

- Non-coder agents must not use `file_write` / `file_edit` / `terminal` rewrites
  to maintain plugin files — even if those tools appear available
- Non-coder agents must not ask explore / computer / self / other workers to
  maintain plugin files
- Importing or installing a ready plugin folder / zip through the UI or API is
  not plugin authoring; it does not replace coder for create/update edits
- When delegating: `workspaceRoot` = plugin root (or its parent directory when
  creating a new plugin); put the full Plugin Change Spec in `context`;
  `goal` = Done when only

## Progressive disclosure

1. Catalog: name + description (always)
2. This body: manager workflow and capability decisions
3. `references/`, bundled capability files, and scripts: load only when required

## Required structure

A Pointer plugin is a directory with a required `pointer-plugin.toml`.
Everything else is optional and declared in the manifest.

```text
my-plugin/
  pointer-plugin.toml          # required: plugin manifest
  skills/                      # optional: each child has SKILL.md
    <skill-name>/SKILL.md
  agents/                      # optional: each child has AGENT.md
    <agent-id>/AGENT.md
  rules/                       # optional: .md / .mdc, injected every turn
    guardrail.md
  hooks/                       # optional: hooks/hooks.json
    hooks.json
  bin/                         # conventional location for sidecar binaries
    demo-tool
```

The plugin id is a reverse-domain id such as `com.example.demo`.
Do not put Pointer runtime Skills under workspace `skills/`; that tree is the
app's bundled-skill source, not a plugin directory.

## Prompt vs deterministic capability (core decision)

Decide capability placement before writing files.
Do not dump everything into one manifest section or one prompt.

### Put in `pointer-plugin.toml`

- Plugin identity: `[plugin]` id / name / version / api_version
- Capability directory declarations: `[skills]`, `[agents]`, `[rules]`,
  `[hooks]`
- Permissions: `[permissions]` network / filesystem / env / secrets
- External tools and MCP servers: `[[tools.tool]]`,
  `[[mcp_servers.server]]`
- Only configuration that is genuinely package-level; keep long prose out

### Put in `skills/`

- Model-facing procedures and judgment
- Use the same `SKILL.md` format as user Skills
- For Skill layering details, follow `skill-manager`

### Put in `agents/`

- Worker / lead agent prompts, access policy, default skills
- One directory per agent with `AGENT.md`

### Put in `rules/`

- Always-injected guardrails and stable constraints
- Keep them short; long domain docs belong in `references/` of a skill

### Put in `hooks/`

- Deterministic event scripts declared in `hooks/hooks.json`
- `PreToolUse` / `PostToolUse` / `SessionStart` / `SessionEnd`
- PreToolUse can block; PostToolUse and Run-level events are observers

### Put in `tools/` (sidecar) or `mcp_servers`

- Deterministic external code, not prompt text
- Every `[[tools.tool]]` must have an `exec` carrier (`sidecar` or `mcp`)
- Sidecar reads JSON from stdin and writes JSON to stdout
- MCP servers declare stdio or http transport and auto-register their tools

### Anti-patterns

- Declaring `[[tools.tool]]` without `exec`
- Putting user-facing wording inside a sidecar script
- Stuffing long domain docs into `pointer-plugin.toml` or `rules/`
- Wrapping a single Skill in a plugin when a standalone Skill is enough
- Assuming the source directory stays live after import — import is a snapshot

### Quick test

Ask: "Does this need a manifest, multiple capability units, or package
distribution?" If yes → plugin. If it is only a Skill → `skill-manager`.

## Manifest summary

Required:

```toml
[plugin]
id = "com.example.demo"   # reverse domain, lowercase letters/digits/hyphens/dots
name = "Example Plugin"
version = "1.0.0"
```

Optional `[plugin]` fields: `api_version` (only `v1`), `description`, `author`,
`license`.

Validation rules that most often reject a plugin:

- `[plugin].id` must be a reverse domain and non-empty
- `name` / `version` must be non-empty; `api_version` only `v1`
- Every `[[tools.tool]]` must have `exec` (`sidecar` or `mcp`)
- `exec.transport` only `sidecar` | `mcp`; `mcp` requires `exec.server`
- `risk_level` only `low` | `medium` | `high`
- MCP server `transport` only `stdio` | `http`; `name` / `command` required

Full field reference: `references/authoring-guide.md`.

## Where plugins live

| Goal | Location | How |
|------|----------|-----|
| Authoring source | User-chosen directory, e.g. `~/dev/my-plugin/` | Coder edits files; zip or import when ready |
| Imported user plugin | `.pointer/plugins/user/<id>/` | UI / API import copies a snapshot |
| Enterprise plugin | `.pointer/plugins/org/<id>/` | Control-plane materialization; not auto-enabled |
| System plugin | `.pointer/plugins/system/<id>/` | Installed with the app |
| Workspace plugin | `<workspace>/.pointer/plugins/<id>/` | Discovered when present in the workspace |

Importing is a one-time snapshot: source changes require re-import.
Enabling registers declared capabilities; disabling unregisters them.

## Manager workflow

### 1. Capture intent

Clarify:

1. What the plugin should enable
2. When it should trigger
3. Inputs / outputs and user-visible behavior
4. What must be deterministic (hooks / sidecar / MCP) vs prompt
5. Distribution target: user plugin, workspace plugin, or package for import

### 2. Design capabilities

Write a short capability plan:

- Manifest identity and permissions
- `skills/` and `agents/` contents
- `rules/` guardrails
- `hooks/` events
- `tools` / `mcp_servers`
- Packaging and verification path

### 3. Plugin Change Spec (required before file edits)

Before creating or editing plugin files — including when you are the coder
worker with `workspaceRoot` under a plugin directory — freeze a Spec and
follow it. Do not invent a different architecture mid-edit.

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

## Dual-surface (required for behavior changes)
- Prompt side (`skills/`, `agents/`, `rules/`): change | N/A — <one-line reason>
- Deterministic side (`hooks/`, sidecar tools, MCP config): change | N/A — <one-line reason>
Default: review **both**. Mark N/A only with a reason.

## File plan
List every path to create/edit. Cover both surfaces, or carry the N/A
reasons above — do not omit a surface silently.
1. path — action — intent
2. ...

## Constraints
- Keep `pointer-plugin.toml` valid; `id` is reverse-domain; `api_version` is `v1`
- Every `[[tools.tool]]` has `exec`; sidecar commands are relative to plugin root
- `hooks/hooks.json` uses the Claude-compatible shape
- No secrets in manifest; use `${secrets.NAME}` declarations
- Prefer small `file_edit` hunks; no whole-file rewrite of existing files
```

If you are **not coder**: stop after the Spec — call **`run_subagent`**
(`agentId=coder`) with Spec in `context`, `workspaceRoot` set as above, and
`goal` focused on Done when — not patch hunks.
Do not maintain plugin files yourself.

If you **are coder** and the lead Spec is missing or incomplete:
infer a minimal Spec from the task, state it briefly in your working notes,
then implement. If capability placement is ambiguous, prefer the smallest
set of capability units that satisfies the goal; report gaps in the handoff.

### 4. Write files (coder only)

Skip this step unless you are the coder agent.

- New plugin: `file_write` for new paths; keep the manifest lean
- Existing plugin: `file_read` then small `file_edit`
- Preserve valid TOML and existing capability declarations unless intentionally changing them
- Use `{baseDir}` in skill bodies when invoking bundled scripts
- Keep sidecar scripts executable and document their stdin/stdout JSON shape

### 5. Package / import / verify

- Package the plugin directory as a zip (plugin root, or a bundle containing
  plugin subdirectories)
- Import through Settings → Plugins (directory or zip), or API
  `POST /api/plugins` / `POST /api/plugins/import-zip`
- Enable the plugin and verify:
  - import report shows no `rejected` / unmapped critical fields
  - skills / agents appear in their panels or registries
  - rules are injected; hooks register; tools / MCP tools are callable
  - sidecar scripts return valid JSON for a sample input
- For repo-level changes, run the relevant `pointer-core` plugin tests
- Remind the user that source changes require re-import

### 6. Review

Use the checklist in `references/authoring-guide.md`.
At minimum verify: valid manifest, reverse-domain id, capability paths exist,
tools have `exec`, hooks file shape, no secrets, and no broken relative paths.

## Body writing tips

- Imperative instructions; explain why, not only MUST/NEVER
- Keep `pointer-plugin.toml` declarative; put behavior in capability files
- Put long docs in `references/` rather than bloating rules or manifest
- Name concrete paths and CLI shapes for sidecar tools and hooks
- State what the user must do after edits (re-import, enable, authorize)

## Out of scope

- Merely running an already-installed plugin for a normal user task
- Standalone Skill authoring and maintenance (use `skill-manager`)
- Publishing plugins or managing market/admin APIs (use `pointer-admin`)
- Changing Pointer application source or agent configs unless the user
  explicitly asked for that separate work
