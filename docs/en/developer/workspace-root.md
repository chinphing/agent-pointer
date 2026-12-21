# Session workspace root

English | [简体中文](../../zh-CN/developer/workspace-root.md)

The **workspace root** is the directory used by `file`, `terminal`, `read_lints`, and related tools for a conversation. It is persisted as `workspaceRoot` on the conversation row and exposed to scripts as `WORKING_DIR` (see [terminal-environment-variables.md](terminal-environment-variables.md)). App-local storage (DB, sandboxes, system skills) is exposed separately as `DATA_DIR`; the enterprise skill library as `SKILL_DIR` (`skills/org`); the writable personal library as `SKILL_USER_DIR` (`skills/user`).

## Resolution order (`run_chat`)

When a chat run starts, the backend resolves the effective workspace in this order:

1. **Non-empty payload** — Client sends an existing directory → use it (user project folder, raw directory, or worktree).
2. **Persisted `workspaceRoot`** — The conversation row has a non-empty, non-legacy-sandbox directory → use it as-is.
3. **Persisted legacy sandbox path** — Stored path is under `{app_data}/session-sandboxes/` → the default workspace for this run. The legacy tree is **not** recreated.
4. **Default workspace** — Create or reuse:
   - `{app_data}/users/{user_key}/data/workspaces/default` when `session_user_id` is non-empty
   - `{app_data}/users/anon/{sanitize(conversation_id)}/data/workspaces/default` when it is empty
   - `/data/workspaces/default` inside a sandbox Environment (the mounted form of the same tree)

Single source: `user_data_paths::default_session_workspace` (`default_user_workspace` for the logged-in case).

**No cross-conversation inheritance.** The old `latest_other_workspace_root` behavior is removed.

`workspaceRoot` is the single source of truth: once a conversation has a non-empty root, later runs keep it. Clearing the composer before the first message just leaves `workspaceRoot` empty so the first run can fill the default. Legacy DB columns `workspace_user_set` / `workspace_inherit_disabled` are kept for compatibility but are no longer read or written.

Implementation: `chat_service/session_inner.rs` (`resolve_run_workspace`, `ensure_workspace_at_run_start`).

## Agent `terminal` cwd

Host default: omit **`cwd`** → session workspace (same as `$WORKING_DIR`).
All CLI reads/writes/mkdir/clone/install/git use that root via relative paths.

The OpenAI **function description** for `terminal` is compacted (`full usage in system Tools appendix`), so **`command` / `cwd` schema descriptions** are what the model sees on every call.

## Desktop conversation ids

Frontend `newConversation` / message client ids use **UUID v4** via `randomUuid()` in
`src/lib/randomUuid.ts` (chat helpers call it as `uid()`). Prefer `crypto.randomUUID()`;
fall back to `crypto.getRandomValues` (and last-resort Math.random) when the browser /
WebView lacks `randomUUID` — otherwise boot and send crash with
`TypeError: crypto.randomUUID is not a function`. Media dirs under `conversation-media/`
use the same id after `sanitize_storage_dir_segment` (hyphens kept). Do not invent ad-hoc
base36 session ids — opaque non-UUID strings are easy for models to mistype in tool args.

## Default workspace layout

| Case | Path |
| --- | --- |
| Logged-in / IM user id present | `{app_data}/users/{user_key}/data/workspaces/default` |
| Anonymous (no `session_user_id`) | `{app_data}/users/anon/{conversation_id}/data/workspaces/default` |
| Inside a sandbox Environment | `/data/workspaces/default` |

That logged-in path is also the **Default project** `workspaceRoot` for that user
(see [session-user-id.md](session-user-id.md) Projects section). Existing default
project rows are aligned to it on startup and on every meta save; folders the user
picked themselves are never rewritten.

- Multiple conversations for the same user **share** one default workspace.
- The default workspace is created on **first chat run**, not when clearing workspace in the UI.
- `session-sandboxes/{session_user_id}/` is **legacy**: it is still recognised, but a
  conversation or sub-agent setting that points there resolves to the default
  workspace instead (the old directory is left untouched, never migrated).
- **Legacy** `{session-sandboxes}/{conversation_id}/` dirs are deleted on conversation delete only; new runs do not use them.

`pointer-server` (web) uses the same tree — not a separate `{app_data}/{platform_user_id}/` default.

## Sub-agents (`run_subagent`)

Priority: explicit tool `workspaceRoot` → parent session workspace → default workspace (`workspace_delegation.rs`).

See [pointer-run-subagent.md](pointer-run-subagent.md).

## IM channels

IM sessions use the same rules: a non-empty stored `workspaceRoot` is used as-is; only an unset session falls back to the default workspace. See `channel_outbound::resolve_im_run_workspace`.

## Cleanup

On conversation delete, Pointer removes:

- Legacy `{session-sandboxes}/{conversation_id}/`
- Anonymous `{session-sandboxes}/_anonymous/{conversation_id}/`

It does **not** remove a legacy shared sandbox `{session-sandboxes}/{session_user_id}/`, and never removes the default workspace `users/{user_key}/data/workspaces/default`.

## AGENTS.md vs session workspace

Each LLM round, Pointer concatenates Codex-style layers (no sibling tree walk, no on-read nested inject) and appends them as system **cacheable** `# Project Context` (Hermes-style) — **not** a per-round user message:

1. **Global** — `~/.pointer/AGENTS.md` (`dirs::home_dir()` / `%USERPROFILE%\.pointer` on Windows). Missing home directory is a warn and skips this layer. Looking up the file does **not** create `~/.pointer`.
2. **Project chain** — session `workspace_root` is **cwd** (not process `cwd`). Walk **up** until a `.git` directory or file is found (git worktrees use a file). Then, from that git root **down the single path** to `workspace_root`, take at most one `AGENTS.md` per directory. If there is no git root, only `<workspace>/AGENTS.md`. A filesystem root (`/` / `C:\`) is never used as git root or as a search directory.

Merge order is global first, then git root → workspace (later files override). Duplicate paths (for example the workspace **is** `~/.pointer`) are injected once. `packages/api/AGENTS.md` is ignored when cwd is `packages/web`.

The block uses Hermes wording: files have been loaded and should be followed. Empty workspace still loads the global file. A missing file, an empty file, or a directory named `AGENTS.md` skips that layer (warn when the workspace is not a directory, the path is the filesystem root, or the path exists but is not a file). Read errors are logged and do not fail the round.

`resolve_tool_workspace_root()` (file / terminal / `read_lints` / workspace plugins) uses the conversation override or settings `workspaceRoot` only. It does **not** fall back to process `cwd`.

Do **not** join an already-absolute path onto `workspaceRoot`. Stripping a leading `/` and concatenating produces `{sandbox}/Users/…` (macOS/Linux) which is not the real file. `workspaceAbsolutePath` and media path resolve must keep or recover the original absolute path.

Logs:

- `agents_md: system cacheable inject enabled (global ~/.pointer/AGENTS.md + git-root-to-workspace chain)` at process start
- `agents_md: load conversation_id=... workspace=... git_root=... elapsed_ms=... files=... labels=... injected=... partition=cacheable` on each prompt round (`warn` if `elapsed_ms >= 1000`)
- Per-hook and other pre-stream phases: `phase_timing: phase=... conversation_id=... elapsed_ms=...`
- After HTTP POST: `stream_chat: http_until_headers_ms=...` then `stream_chat: first_token_ms=...`

## Related

- [session-user-id.md](session-user-id.md) — how `session_user_id` is set
- [terminal-environment-variables.md](terminal-environment-variables.md) — `WORKING_DIR` / `DATA_DIR` / `SKILL_DIR`
- [file-tool-write-scope.md](file-tool-write-scope.md) — write scope vs workspace root
