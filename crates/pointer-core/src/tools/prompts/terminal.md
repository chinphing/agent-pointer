---
schema:
  type: object
  properties:
    command:
      type: string
      description: >
        Working directory defaults to the session workspace root
        (`$WORKING_DIR`); omit cwd.
    cwd:
      type: string
      description: Omit for session workspace (`$WORKING_DIR`).
    timeoutMs:
      type: integer
      minimum: 1000
      maximum: 86400000
    maxWallMs:
      type: integer
      minimum: 1000
      maximum: 36000000000
    maxOutputBytes:
      type: integer
      minimum: 1
    stdin:
      type: string
    waitForInputMs:
      type: integer
      minimum: 1000
    envFiles:
      oneOf:
        - type: string
        - type: array
          items:
            type: string
    elevated:
      type: boolean
    action:
      type: string
      description: >
        Short clause naming what this command is for, in the user's language.
        Shown as the tool row title.
    blockUntilMs:
      type: integer
      minimum: 0
      maximum: 60000
      description: >
        Omit = foreground (the turn waits). `0` = detach now, returns a job
        handle — default for long commands. `N>0` = hold the call up to N ms
        (capped at 60000) then detach; only for commands finishing in seconds.
  required:
    - command
    - action
  additionalProperties: true
---

### `terminal`

Run a shell command. Returns stdout, stderr, exit code, and timing.

Every call passes **`action`** — a short clause naming what the command is for, in the user's language. It is the tool row title the user reads; rows without it fall back to the first line of **`command`**.

#### When to use

- Builds, tests, git, and other CLI work in the project.
- Prefer answering from context when enough is already known.

#### Working directory and paths

- Default **cwd** is the session workspace root (`$WORKING_DIR`); omit **`cwd`**.
- Git in this project: omit **`cd`**, or **`git -C "<workspace_root>" …`**
  from session context.

#### Shell

**Windows**

- Omit a prefix — the session shell runs **PowerShell** with UTF-8 setup.
- Prefer PowerShell over Command Prompt; non-ASCII output often garbles under
  `cmd`.
- Use `cmd /c` only when the user asks or the command needs CMD-only syntax
  (`%VAR%`, `2>nul`, `||`, batch).

**macOS / Linux**

- The session shell runs **`sh -lc`**.

#### Safety

- No destructive commands unless the user clearly asked and approval allows.
- Do not read or exfiltrate secrets via the terminal.
- Summarize only output relevant to the task.

#### Elevation

Set **`elevated`: true** only for admin/root tasks (system install, protected
paths). Requires in-app approval; the OS may prompt again (UAC / password /
polkit).

- Do not add **`sudo`**, **`pkexec`**, or **`RunAs`** — the host elevates once.
- Batch admin steps in **one** call (chain with **`;`** on Windows PowerShell,
  **`&&`** on macOS/Linux).
- Each **`elevated`** call can trigger a new OS prompt.
- No live stream; result may include **`elevationDenied`** if the user declines
  the OS prompt.

#### Environment

- If **`envFiles`** is omitted, the app-data **`.env`** loads when present.
- Pass **`envFiles`** for project vars; later entries override earlier.
- Loaded vars apply to the child shell only; **`PATH`** is prepended.

#### Timeouts

Either limit can stop the process (**`timedOut`** in the result).

- **`timeoutMs`** — idle timeout: no new stdout/stderr for this long → kill.
  New output resets the timer.
  If omitted, the host default applies (typically 30 seconds).
  You may raise or lower it (1000–86400000 ms).
- **`maxWallMs`** — wall clock from process start.
  Settings cap this in hours (default 24, max 10000).
  The tool arg may only lower it.

Interactive waits (password, MFA, login) may be silent for minutes — raise both
limits.

#### Interactive input and secrets

Passwords and yes/no prompts use an **in-app modal** — never put secrets in
**`command`**, **`stdin`**, or tool args.

- For **`ssh`** / **`scp`** / **`sftp`** / **`ssh-copy-id`**: run via
  **`terminal`** and wait; raise **`timeoutMs`** / **`maxWallMs`** for slow
  entry. Do not ask the user to run these in their own terminal.
- Prefer keys when they already work; use **`BatchMode=yes`** only to verify
  key-only login.
- **`stdin`**: non-sensitive one-shot at spawn only (e.g. `y`).
- **`agentRetryForbidden`**: do not retry with secrets; user finishes the modal.
- **`needsInputLikely`**: retry with non-interactive flags or non-sensitive
  **`stdin`** only.

#### Host stop

- **`cancelled`** — the turn was stopped; subprocess force-terminated.
- **`runAborted`** — only this command was stopped; the turn continues.

#### Background (`blockUntilMs`)

A shell command, not a subagent. Same `job` table, different `kind`.

- Omit: foreground join — the turn waits for the command. Short commands only.
- **`0`**: return the `{ jobId, status: "running", kind: "terminal" }` handle
  now; the turn is not held. Use **`job.await`** for stdout/stderr/exit.
  **Default for anything long** — builds, tests, installs, servers, downloads.
- **`N>0`**: hold this call (and the turn) up to N ms, then detach to the same
  handle as `0`. Only for commands that finish in seconds. **`N` is capped at
  60000**; a bigger number does not wait longer.
- Do not set **`elevated: true`** with **`blockUntilMs`**.
  Background commands have no password/stdin modal.
- Do not tell the user the command finished while it is still running.

#### Parameters

| Parameter | Required | Notes |
|-----------|----------|-------|
| **`command`** | yes | Shell command to run |
| **`cwd`** | no | Existing directory |
| **`timeoutMs`** | no | See **Timeouts** |
| **`maxWallMs`** | no | See **Timeouts** |
| **`maxOutputBytes`** | no | Per stream; default and ceiling from host settings
  (default **16 KiB**). Tool arg can only **lower**. Oversize streams keep the
  **tail** (prefix `...[output truncated]`) |
| **`stdin`** | no | Non-sensitive one-shot stdin at spawn |
| **`waitForInputMs`** | no | Max wait for in-app input after prompt detect |
| **`envFiles`** | no | `.env` path or array |
| **`elevated`** | no | Admin/root; see **Elevation** |
| **`action`** | yes | Short clause naming what the command is for, in the user's language; the tool row title (falls back to the first line of `command`) |
| **`blockUntilMs`** | no | See **Background**. Omit = foreground join. `0` = job handle now (preferred for long commands). `N` = hold this call up to N ms (capped at **60000**) then detach |
