# 终端交互输入（SSH / PTY）

[English](../../en/developer/terminal-interactive-input.md) | 简体中文

When the UI provides terminal input hooks, Pointer can show a modal for
interactive prompts instead of requiring a host TTY.

## Live output vs input modal

| UI | When it appears |
| --- | --- |
| **Terminal live output** (`TerminalLiveOutputModal`) | Manual only: tool row **查看** after the command has run **≥5s** and has output. Does **not** auto-open. Place **查看** immediately after the status text (left cluster), not at the row’s far right — do not put `flex-1` on `.tool-call-trigger` or it pushes the button away. |
| **Terminal input** (`TerminalInputModal`) | Auto-opens on `terminal_needs_input` (password / stdin / host-key). Unchanged by the live-output UX. |

Password / elevation stdin prompts always take priority: the live output modal is
dismissed and hidden while an input request is active.

Background `terminal` (`blockUntilMs` set) does **not** open the input modal.
Those commands run without interactive stdin; use foreground (omit `blockUntilMs`)
for SSH / sudo prompts. Elevated + `blockUntilMs` is rejected.

## Paths

口令投递按**档位**分三种，判据是「这条命令要不要交互」（`terminal_ssh::wants_interactive_ssh`，
`ssh`/`scp`/`sftp`/`ssh-copy-id` 且没带 `BatchMode=yes` / `PasswordAuthentication=no` /
`PreferredAuthentications=publickey`）：

| 档位 / 场景 | 怎么拿到输入 |
| --- | --- |
| **Local** · SSH / SCP / SFTP | 命令**启动前**建 askpass 桥：`SSH_ASKPASS` + `SSH_ASKPASS_REQUIRE=force`，helper 回连 unix socket；口令在弹框里输入后送进 socket。host-key `yes/no` 与 `sudo` / `expect` 走 PTY + 启发式 |
| **Local** · PTY 打不开 | 同上，只有 askpass（没有 TTY，无法确认 host-key） |
| **隔离档位（容器 / 桌面）** · 有 PTY | `Environment::pty_open` 开 PTY，输出喂启发式，口令经 `PtyHandle::write` 写回（等同本地 TTY） |
| **隔离档位** · PTY 打不开（仅 ssh） | 先弹框要口令 → 写进环境里的口令文件 → `env.spawn` 注入 `SSH_ASKPASS` / `SSH_ASKPASS_REQUIRE=force` / `POINTER_ASKPASS_SECRET`；helper 轮询等文件出现（≤120s），口令晚到也不丢 |
| **Windows / 没有 askpass** | PTY + 输出启发式；用户已答过一次（如信任 host-key）后，短静默的 secret 弹框兜底 |
| `sudo` / `expect` | 临时 PTY；启发式判提示 |

askpass 与启发式**不是二选一**：Local 档位对 ssh 一定建 askpass 桥，启发式 Secret 弹框先让路
一个窗口（`ASKPASS_GRACE_MS`，默认 600ms），窗口内由 socket 连接触发弹框；窗口过了还没有连接
（没有 python3、或 OpenSSH < 8.4 不认 `SSH_ASKPASS_REQUIRE`）就回落启发式弹框——否则用户
永远等不到输入框，命令只能等到超时被杀。同一段输出答过一次就不再弹（`answered_len` 去重）。

所有落点都问 `Environment::scratch_dir()`，不按宿主 `temp_dir()` 取位置——否则「写得进、删不掉」
（路径表只放行会话的 home / data）。socket 路径受 `SUN_LEN`（macOS 104 字节）限制，
会话数据目录太长时会退到宿主临时目录，由桥自己在析构时删。

## Timing

- Prompt heuristics run after ~**800ms** of idle output (`PROMPT_DETECT_IDLE_MS`), not the full command `timeoutMs`.
- A trailing `:` is treated as a prompt only for a **short** line (`Username:`).
  Section banners (`=== …:`), long echoed labels, and dotted host/file prefixes
  (`cipz.pfms:` from `printf "host: "; curl`) do **not** open the input modal.
- Full `timeoutMs` still governs killing non-interactive pipe commands with no output.
- Idle timeout (`timeoutMs`): user setting **空闲（秒）** is the default when omitted (1–86400, default 30). The tool arg may raise or lower it (hard cap 86400s).
- Wall clock (`maxWallMs`) is capped by user setting **最长运行（小时）** (1–10000, default 24). The tool arg may only lower it.
- Do **not** force an SSH password modal on first connect with no prior input and no clear `password:` text (avoids false prompts for key auth / hanging connects).

## Agent guidance

`terminal` prompt: in-app password/host-key modals exist — run `ssh` /
`ssh-copy-id` / `scp` yourself and wait; never put secrets in tool args.

## Related code

- `crates/pointer-core/src/tools/terminal.rs` — main loop（档位分派、Local PTY、隔离档位 PTY / 管道）
- `terminal_prompt.rs` — heuristics / post-interactive fallback
- `terminal_ssh.rs` — 「这条命令要不要交互」的唯一判据
- `terminal_askpass.rs` — Unix askpass 桥（socket 监听 + helper 脚本）
- `terminal_secret.rs` — `SecretDelivery` 及其 file / socket 两个实现，守卫析构时回收
- `terminal_pty.rs` — argv 组装、输出泵、子进程跟踪（PTY 由 `Environment::pty_open` 开）
- `env/mod.rs` — `Environment::pty_open` / `scratch_dir`（Local 与容器各一份实现）
