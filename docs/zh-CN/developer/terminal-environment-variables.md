# 终端环境变量

[English](../../en/developer/terminal-environment-variables.md) | 简体中文

Pointer injects session-scoped variables into **`terminal`** child processes only.
The host process and other tools are unchanged.

**Local（宿主）** child env is built in `build_terminal_child_environment` / `_for`:

1. Pointer process env (login-shell / registry `PATH` already merged)
2. Optional `.env` file overlays (`{app_data_dir}/.env` or tool `envFiles`)
3. Windows UTF-8 helpers (`PYTHONUTF8` etc.) when applicable
4. Session `WORKING_DIR` / `SESSION_USER_ID` / host `DATA_DIR` / `SKILL_DIR` / `SKILL_USER_DIR`
5. **Settings `terminalEnvOverrides`** (settings → 界面配置 → 终端环境变量；本次会话有效)
6. Unix UTF-8 locale (`unix_locale`) — Dock-launched apps often inherit `LANG=C`, which makes PTY `ls` print `?` for Chinese names; applied last so overrides cannot leave a non-UTF-8 locale

Non-`PATH` keys in steps 2 and 5 **override** earlier values for the child only. `PATH` is **prepended**. Step 6 may still correct `LANG` / `LC_*` to UTF-8.

**Headless / Desktop（Docker 等非 Local）**：命令经 `env.exec`（如 `docker exec -e`），
不能把宿主整份进程环境塞进容器。此时用 `sandbox_terminal_env_overlays`，只注入
步骤 4–5 的会话键与 `terminalEnvOverrides`（以及 `.env` 里非 `PATH` 的键）。
与 Local 共用同一套 `build_terminal_child_environment_for` 再过滤；调用前必须绑定
会话环境与 `SESSION_USER_ID` / `WORKING_DIR` thread-local（Agent `terminal` 与
工作区 Console PTY 同口径）。`terminalEnvOverrides` 里的 `PATH` 按字面量注入，
**不**与宿主 `PATH` 合并。

## Variables

| Variable | Set when | Value |
| --- | --- | --- |
| `WORKING_DIR` | Session workspace root is non-empty | Absolute or normalized path to the conversation workspace root (same root as default **`terminal`** **`cwd`**) |
| `SESSION_USER_ID` | Stored conversation `session_user_id` is non-empty | Persisted session user id (see [session-user-id.md](session-user-id.md)) |
| `DATA_DIR` | Bound session, or unbound fallback | Bound: session `data_root`（容器内 `/data`）。Unbound: process app-data root（`POINTER_APP_DATA_DIR` / 默认 `PointerApp`） |
| `SKILL_DIR` | Bound session, or unbound fallback | Bound: `{home}/.pointer/skills/org`（企业共享库）。Unbound: process `~/.pointer/skills` |
| `SKILL_USER_DIR` | Bound user session | `{home}/.pointer/skills/user`（可写个人库） |

All are omitted when the corresponding value is empty / unavailable.

## Settings overrides (`terminalEnvOverrides`)

Enable **调试模式** → 设置 → **界面配置** → **终端环境变量**，添加 `KEY` / `VALUE` 后点「保存(本次会话)」。

- 仅影响 `terminal`（含 elevated / PTY）子进程，不改 Pointer 主机进程。
- 可覆盖进程 / `.env` / 会话注入的键（含 `WORKING_DIR`、`SESSION_USER_ID`、`DATA_DIR`、`SKILL_DIR`、`SKILL_USER_DIR`）。
- Local 下 `PATH` 覆盖会与宿主 `PATH` 合并 prepend；非 Local 下 `PATH` 覆盖按字面量注入，不合并宿主 `PATH`。
- 敏感键（含 `API_KEY` / `SECRET` 等）会被跳过。
- 关闭调试模式后**仍继续注入**；编辑入口仍在调试「界面配置」中，再次开启可改配置。
- 不写入磁盘；重启后恢复默认。

## Resolution

### `WORKING_DIR`

1. **`run_chat` workspace** — user-selected project folder or the default workspace (`users/{user_key}/data/workspaces/default`, or `users/anon/{conversation_id}/data/workspaces/default` when anonymous). See [workspace-root.md](workspace-root.md).
2. **Per tool call** — for **`terminal`**, the runtime resolves workspace again on the blocking thread (settings override → conversation row → default workspace), same as default **`cwd`**, then sets thread-local context before spawning the shell.

`WORKING_DIR` matches that resolved session workspace, not an arbitrary **`terminal`** **`cwd`** argument. If the model passes **`cwd`**, the shell starts in that directory but `WORKING_DIR` still points at the session workspace root.

### `SESSION_USER_ID`

See [session-user-id.md](session-user-id.md) for how the id is chosen and persisted.

**Server optional guard (Agent `terminal` only):** set
`[server].forbid_session_user_id_in_terminal = true` in `pointer-server.toml`
(or `POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL=true`). When enabled, the
server rejects tool calls whose `command` / `stdin` contain the literal
`SESSION_USER_ID` string. Default **off**. Desktop / Tauri does not use this
option. Workspace Console PTY is unaffected. This is a weak tool-path guard, not
a security boundary — identity-sensitive logic must still trust the conversation
row / host injection.

### `DATA_DIR`

Bound session（Local 用户树或容器）注入该会话的 `data_root`（容器内为 `/data`）。
未绑定 / 宿主整机视图回退到进程 `storage::app_data_dir()`：

1. `POINTER_APP_DATA_DIR` when set and non-empty
2. Otherwise `{OS data dir}/{POINTER_APP_DATA_SUBDIR|PointerApp|PointerAppDev}`

Scripts that need attachments, sandboxes, or other app-local paths should prefer `"$DATA_DIR/..."` over hard-coded OS paths.

### `SKILL_DIR` / `SKILL_USER_DIR`

Bound session（容器与 Local 客户端同口径，绝对路径随 `home_root` 变化）：

- `SKILL_DIR` → `{home}/.pointer/skills/org`（企业共享；容器内为 `/home/pointer/.pointer/skills/org`）
- `SKILL_USER_DIR` → `{home}/.pointer/skills/user`（可写个人库）

企业技能脚本应使用 `"$SKILL_DIR/<slug>/.venv/bin/python"`（由 admin 在可写会话里 `setup.sh` 创建；员工只读挂载复用）。不要把宿主上的 `.venv` 打进 zip。

未绑定会话时：`SKILL_DIR` 回退到进程 `~/.pointer/skills`；不设 `SKILL_USER_DIR`。

Docker 容器创建时也会写入同名 guest 路径，与 terminal 注入一致。

## Thread-local guards

During an agent run, Pointer sets thread-local `WORKING_DIR` / `SESSION_USER_ID` context on:

- The main **`run_chat`** thread (`session_inner`)
- Each registry tool invoke thread (`agent_tool_pass` dispatch)
- Each **`terminal`** blocking worker (re-read from conversation store / resolved workspace before spawn)

`DATA_DIR` / `SKILL_DIR` / `SKILL_USER_DIR` do not use a thread-local; they are resolved when building the child env (bound session home, or unbound fallback).

This mirrors why **`terminal`** re-establishes workspace on the blocking pool: tokio worker threads do not inherit earlier thread-locals.

## Usage in scripts and Skills

```bash
# Example: run a repo script relative to the session workspace
"$WORKING_DIR/scripts/check.sh"

# Example: read something under app data (attachments / sandboxes layout)
ls "$DATA_DIR/session-sandboxes"

# Enterprise shared skills (default SKILL_DIR)
ls "$SKILL_DIR"

# Writable personal skills
ls "$SKILL_USER_DIR"

# Example: gate behavior on IM user (when SESSION_USER_ID is set)
if [ -n "$SESSION_USER_ID" ]; then
  echo "session user: $SESSION_USER_ID"
fi
```

Prefer `WORKING_DIR` for the active conversation workspace, `DATA_DIR` for Pointer app-local storage, `SKILL_DIR` for the enterprise skill library, and `SKILL_USER_DIR` for the writable personal library.

## Related docs

- [session-user-id.md](session-user-id.md) — `session_user_id` persistence and IM / desktop resolution
- [workspace-root.md](workspace-root.md) — workspace resolution and sandbox layout
- [file-tool-write-scope.md](file-tool-write-scope.md) — `file_write` / `file_edit` workspace rules
- [terminal-interactive-input.md](terminal-interactive-input.md) — SSH/PTY password and yes/no modal
- [`../internals/terminal-shell-path.md`](../internals/terminal-shell-path.md) — shell, `PATH`, and `.env` for **`terminal`**
