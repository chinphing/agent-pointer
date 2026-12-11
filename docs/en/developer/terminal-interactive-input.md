# Terminal interactive input (SSH / PTY)

English | [简体中文](../../zh-CN/developer/terminal-interactive-input.md)

When the UI provides terminal input hooks, Pointer can show a modal for
interactive prompts instead of requiring a host TTY.

## Live output vs input modal

| UI | When it appears |
| --- | --- |
| **Terminal live output** (`TerminalLiveOutputModal`) | Manual only: tool row **View** after the command has run **≥5s** and has output. Does **not** auto-open. Place **View** immediately after the status text (left cluster), not at the row’s far right — do not put `flex-1` on `.tool-call-trigger` or it pushes the button away. |
| **Terminal input** (`TerminalInputModal`) | Auto-opens on `terminal_needs_input` (password / stdin / host-key). Unchanged by the live-output UX. |

Password / elevation stdin prompts always take priority: the live output modal is
dismissed and hidden while an input request is active.

Background `terminal` (`blockUntilMs` set) does **not** open the input modal.
Those commands run without interactive stdin; use foreground (omit `blockUntilMs`)
for SSH / sudo prompts. Elevated + `blockUntilMs` is rejected.

## Paths

Password delivery depends on the **tier**. The criterion is "does this command need
interaction" (`terminal_ssh::wants_interactive_ssh`: `ssh`/`scp`/`sftp`/`ssh-copy-id`
without `BatchMode=yes` / `PasswordAuthentication=no` / `PreferredAuthentications=publickey`):

| Tier / scenario | How input is collected |
| --- | --- |
| **Local** · SSH / SCP / SFTP | The askpass bridge is created **before** the command starts: `SSH_ASKPASS` + `SSH_ASKPASS_REQUIRE=force`, helper connects back to a unix socket; the password typed in the modal is written to that socket. host-key `yes/no` and `sudo` / `expect` use a PTY + heuristics |
| **Local** · PTY unavailable | Same, askpass only (no TTY, so host-key cannot be confirmed) |
| **Isolated tiers (container / desktop)** · PTY available | `Environment::pty_open` opens a PTY; output feeds the heuristics and the password is written back via `PtyHandle::write` (equivalent to a local TTY) |
| **Isolated tiers** · PTY unavailable (ssh only) | Ask first → write the password into a secret file inside the environment → `env.spawn` injects `SSH_ASKPASS` / `SSH_ASKPASS_REQUIRE=force` / `POINTER_ASKPASS_SECRET`; the helper polls for the file (≤120s), so a late password still works |
| **Windows / no askpass** | PTY + output heuristics; after the user already answered one prompt (e.g. host-key trust), a short-idle secret modal if `password:` is not clearly echoed |
| `sudo` / `expect` | Temporary PTY; heuristics for prompts |

askpass and heuristics are **not either/or**: the Local tier always creates the askpass
bridge for ssh, and the heuristic secret modal yields to it for a window
(`ASKPASS_GRACE_MS`, 600ms by default) — inside the window the socket connection drives
the modal. If no connection arrives in time (no python3, or OpenSSH < 8.4 ignoring
`SSH_ASKPASS_REQUIRE`), the heuristic modal takes over; otherwise the user would never see
an input box and the command would just run into the timeout. Output that was already
answered is not prompted again (`answered_len` dedupe).

Every location asks `Environment::scratch_dir()` instead of the host `temp_dir()`;
otherwise the file can be written but not removed (the path table only allows the
session's `home` / `data`). Socket paths are bounded by `SUN_LEN` (104 bytes on macOS),
so a long session data dir falls back to the host temp dir and the bridge removes that
socket in its own `Drop`.

## Timing

- Prompt heuristics run after ~**800ms** of idle output (`PROMPT_DETECT_IDLE_MS`), not the full command `timeoutMs`.
- A trailing `:` is treated as a prompt only for a **short** line (`Username:`).
  Section banners (`=== …:`), long echoed labels, and dotted host/file prefixes
  (`cipz.pfms:` from `printf "host: "; curl`) do **not** open the input modal.
- Full `timeoutMs` still governs killing non-interactive pipe commands with no output.
- Idle timeout (`timeoutMs`): user setting **Idle (sec)** is the default when omitted (1–86400, default 30). The tool arg may raise or lower it (hard cap 86400s).
- Wall clock (`maxWallMs`) is capped by user setting **Max runtime (hours)** (1–10000, default 24). The tool arg may only lower it.
- Do **not** force an SSH password modal on first connect with no prior input and no clear `password:` text (avoids false prompts for key auth / hanging connects).

## Agent guidance

`terminal` prompt: in-app password/host-key modals exist — run `ssh` /
`ssh-copy-id` / `scp` yourself and wait; never put secrets in tool args.

## Related code

- `crates/pointer-core/src/tools/terminal.rs` — main loop (tier dispatch, Local PTY, isolated PTY / pipe)
- `terminal_prompt.rs` — heuristics / post-interactive fallback
- `terminal_ssh.rs` — the single "does this command need interaction" criterion
- `terminal_askpass.rs` — Unix askpass bridge (socket listener + helper script)
- `terminal_secret.rs` — `SecretDelivery` plus its file / socket implementations; the guard cleans up on drop
- `terminal_pty.rs` — argv assembly, output pump, child tracking (the PTY itself comes from `Environment::pty_open`)
- `env/mod.rs` — `Environment::pty_open` / `scratch_dir` (one implementation per tier)
