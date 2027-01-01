# Computer Mouse Movement

## Goal

Standalone, extensible mouse movement for the computer agent. Path geometry and per-step timing are planned separately (aligned with Python `MouseMove._generate_path` / `_calculate_intervals`). Tool handlers call `ActionBackend::move_to_with_profile`; `human_like` in `tool_args` or `computerHumanLike` in agent config selects the profile.

## Current implementation

**Modules:** `crates/pointer-core/src/agents/computer/mouse_path.rs`, `mouse_move.rs`, `timing.rs`, `action_enigo.rs`

### Architecture

| Component | Role |
|-----------|------|
| `mouse_path::bezier_path` | Cubic Bézier waypoints (Python `mouse_path.py`) |
| `MouseMovePathPlanner` | `(from, to)` → waypoint list (geometry only) |
| `MouseMoveTimingPlanner` | waypoint count → per-step sleep intervals |
| `MouseMovePlanner` | composes path + timing + optional path jitter → `MouseMovePlan` |
| `build_move_schedule` / `execute_schedule` | flatten a plan (pre-delay / pre-jitter / waypoints / target / drag release pause) into steps with delays; host backends sleep on the host |
| `execute_move_plan` | build schedule → `execute_schedule`; shared by host path |
| `move_with_profile` | skip-if-same → plan → schedule → execute; shared by every backend |
| `EnigoBackend::move_to_with_profile` | read position → `move_with_profile` via enigo (local tier) |
| `SandboxActionBackend::move_to_with_profile` | read container pointer → `plan_move_with_profile` → whole schedule as one `xdotool mousemove … sleep …` command (container tier) |

### Profiles

| Profile | When | Path | Time |
|---------|------|------|------|
| `MouseMoveProfile::standard()` | Default (`human_like=false`) | Straight 10 pts | 按起终点直线距离 0.1–2s（2s / 1000px）ease-out |
| `MouseMoveProfile::human_like()` / `human_like_with_ratio(ratio)` | `human_like=true` or `computerHumanLike` | Bézier ~10 pts，波动率取 `computerMouseFluctuationPercent`（默认 2%，0–20%；控制点偏移 = 距离×波动率，最小 1px，最大 60px）+ 同比例 jitter（下限 1px） | 按起终点直线距离 0.1–2s（2s / 1000px）ease-in-out（慢起步→加速→减速）+ pre-jitter（2 steps，半径随波动率缩放，2% 时 ±2px，下限 1px）；普通 move/click 无 drag release pause |
| `drag_to_start()` / `drag_to_start_with_ratio(ratio)` | Drag `human_like=true` move to start | Bézier，波动率同设置 | 0.35s ease-in-out |
| `drag_segment(true, pre_jitter)` / `drag_segment_with_ratio(...)` | Drag `human_like=true` while button held | 同 `human_like()`，波动率同设置 | 同 `human_like()`（复用 profile；`pre_jitter` 可由工具参数关闭）；仅拖拽最后一段在松开左键前加 drag release pause 随机 1–2s |

### Click / hover flow (`actions.rs`)

All absolute moves go through `move_to_with_profile`. Additional delays:

| Constant | Value | When |
|----------|-------|------|
| `SETTLE_AFTER_ABSOLUTE_MOVE_MS` | 100ms | After move, before click / double-click / right-click / scroll-at |
| `POST_MOUSE_BUTTON_SETTLE_MS` | 50ms | After button gesture |
| — | — | `hover_at` / `hover_index`: move only, **no** settle |

### Configuration

- **Per tool call:** optional `human_like` (bool) in `tool_args` overrides default.
- **Settings UI:** 设置 → 执行智能体 → Computer → **人性化鼠标移动**（`computerHumanLike`）与其后的 **轨迹波动率**（`computerMouseFluctuationPercent`，默认 2%，范围 0–20%，共享设置）。
- **Agent config (fallback):** `computerHumanLike: "true"` in [`AGENT.md`](../../../crates/pointer-core/src/agents/computer/AGENT.md) front matter when settings cannot be loaded.
- **Ratio source:** `actions.rs::effective_fluctuation_ratio()` 读取 `effective_settings_global().computer_mouse_fluctuation_percent` 并除以 100，传入 `human_like_with_ratio` / `drag_to_start_with_ratio` / `drag_segment_with_ratio`；`computerHumanLike=false` 时仍走 `standard()`，不读取波动率。

### Backend

- **enigo** `move_mouse(Abs)` on macOS / Windows / Linux (HID-level synthetic events) — local tier (`LocalControl`).
- **容器 desktop 档位** (`SandboxControl`) 的鼠标动作走同一个 `ActionExecutor`：`SandboxActionBackend` 把整条移动时间表拼成一条 `xdotool mousemove … sleep …` 命令一次提交（不按 waypoint 逐次 exec），轨迹 / 节拍 / 拖拽 `pre_jitter` 与 local 完全一致（`human_like` 取 `computerHumanLike` 设置）。
- **remote** (`RemoteControl`, OSWorld) 直接发 pyautogui 脚本，不使用这套 profile。
- Prompt `human_like` is wired in `tool_mouse`, `tool_composite`, `tool_modified_click`.

## Tunables (`timing.rs` / `mouse_move.rs`)

```text
MOUSE_MOVE_DEFAULT_POINT_COUNT       = 10
MOUSE_MOVE_DURATION_SPAN_PX          = 1000
MOUSE_MOVE_DURATION_SECS_PER_SPAN    = 2.0
MOUSE_MOVE_DURATION_MIN_SECS         = 0.1
MOUSE_MOVE_DURATION_MAX_SECS         = 2.0
SETTLE_AFTER_ABSOLUTE_MOVE_MS        = 100
POST_MOUSE_BUTTON_SETTLE_MS          = 50
```

## Extension roadmap

### Phase 1 — Profiles (done)

- `standard` / `human_like` / drag presets
- `human_like` tool + `computerHumanLike` config default

### Phase 2 — Settings UI (done)

- Settings → Computer card toggle for `computerHumanLike` (persist in app settings, APP + WEB)

### Phase 3 — Guards

- Max duration, max points, fail-fast on repeated backend errors

## Cross-platform notes

- **macOS / Windows / Linux:** shared planner and enigo execution; Accessibility / input permissions required where applicable.
- **Surface:** runtime backend only; no protocol change between APP and WEB clients.

## Reference (Python)

| Aspect | Python (`human_like=True`) | Rust (`human_like=True`) |
|--------|---------------------------|-------------------------|
| Path | Bézier ~10 points | Bézier ~10 points |
| Time | 0.5–1.5s ease-out total (random) | 按距离 0.1–2s（2s / 1000px）ease-in-out total |
| Pre-click settle | 100ms | 100ms |

| Aspect | Python (`human_like=False`) | Rust (`human_like=False`) |
|--------|------------------------------|---------------------------|
| Path | ~instant (pyautogui) | Straight 10 pts, 按距离 0.1–2s ease-out (`standard`) |

See `D:\workspace\pointer\agents\computer\mouse_move.py`, `mouse_path.py`.
