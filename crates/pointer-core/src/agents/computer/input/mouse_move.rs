//! Mouse movement planning/execution abstraction for computer agent backends.
//!
//! Geometry (waypoints) and timing (per-step delays) are planned separately, matching
//! the Python `MouseMove._generate_path` / `_calculate_intervals` split.
//!
//! See `docs/zh-CN/design/computer-mouse-movement-roadmap.md`.

use super::mouse_path::{
    bezier_path, jitter_px_for_ratio, BezierPathConfig, BASELINE_FLUCTUATION_RATIO,
    DEFAULT_FLUCTUATION_RATIO,
};
use super::timing::{
    mouse_move_duration_secs, MOUSE_MOVE_DEFAULT_POINT_COUNT, MOUSE_MOVE_DURATION_MIN_SECS,
};
use log::debug;
use rand::Rng;
use std::time::Duration;

/// Default pre-move jitter radius in pixels (Python `DEFAULT_JITTER_RADIUS_PX`).
pub const DEFAULT_PRE_JITTER_RADIUS_PX: i32 = 10;
pub const DEFAULT_PRE_JITTER_SLEEP_MIN_SECS: f64 = 0.2;
pub const DEFAULT_PRE_JITTER_SLEEP_MAX_SECS: f64 = 0.5;
pub const DEFAULT_PATH_JITTER_MAX_PX: f64 = 2.0;
pub const DEFAULT_INTERVAL_PERTURB_FACTOR: f64 = 0.2;

/// 拖拽最后一段结束、松开左键前的拟人停顿（1–2s）。
pub fn human_like_drag_release_pause_secs() -> f64 {
    1.0 + rand::thread_rng().gen::<f64>()
}

/// 波动率 → pre_jitter 半径（px）：以 12% ↔ 10px 为基准等比缩放，最低 1px。
pub fn pre_jitter_radius_px_for_ratio(ratio: f64) -> i32 {
    let scaled = DEFAULT_PRE_JITTER_RADIUS_PX as f64
        * (ratio.max(0.0) / BASELINE_FLUCTUATION_RATIO);
    scaled.max(1.0).round() as i32
}

fn normalize_fluctuation_ratio(ratio: f64) -> f64 {
    if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        DEFAULT_FLUCTUATION_RATIO
    }
}

/// Planned movement geometry only (excludes the current cursor point).
#[derive(Debug, Clone)]
pub struct MouseMovePath {
    pub points: Vec<(i32, i32)>,
}

/// Per-step sleep durations after each waypoint move (seconds).
#[derive(Debug, Clone)]
pub struct MouseMoveTimingPlan {
    pub step_intervals_secs: Vec<f64>,
}

/// Combined path + timing for execution.
#[derive(Debug, Clone)]
pub struct MouseMovePlan {
    pub path: MouseMovePath,
    pub timing: MouseMoveTimingPlan,
}

/// How total duration is interpreted (Python `MoveOptions.duration_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationMode {
    /// Fixed interval per step.
    Step,
    /// Intervals sum to `total_duration_secs` with easing.
    Total,
    /// Like Total, then random per-interval perturbation preserving sum.
    TotalPerturb,
}

/// Planned movement strategy kind (geometry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseMoveStrategy {
    /// Straight line with `point_count` uniformly spaced waypoints.
    LinearByPointCount,
    /// Cubic Bézier (~10 points), aligned with Python `mouse_path_spline`.
    Bezier,
}

/// Tunables for path (geometry) planning.
#[derive(Debug, Clone, Copy)]
pub struct MouseMovePathConfig {
    pub strategy: MouseMoveStrategy,
    pub point_count: usize,
    pub bezier: BezierPathConfig,
}

impl Default for MouseMovePathConfig {
    fn default() -> Self {
        Self {
            strategy: MouseMoveStrategy::LinearByPointCount,
            point_count: MOUSE_MOVE_DEFAULT_POINT_COUNT,
            bezier: BezierPathConfig::default(),
        }
    }
}

/// Tunables for timing (interval) planning.
#[derive(Debug, Clone, Copy)]
pub struct MouseMoveTimingConfig {
    pub duration_mode: DurationMode,
    /// Total seconds used when [`Self::use_distance_duration`] is false.
    pub total_duration_secs: f64,
    /// When true, the total comes from the straight-line distance between start
    /// and target ([`super::timing::mouse_move_duration_secs`]).
    pub use_distance_duration: bool,
    pub step_duration_secs: f64,
    pub ease_in_out: bool,
    pub interval_perturb_factor: f64,
}

impl Default for MouseMoveTimingConfig {
    fn default() -> Self {
        Self {
            duration_mode: DurationMode::Total,
            total_duration_secs: MOUSE_MOVE_DURATION_MIN_SECS,
            use_distance_duration: true,
            step_duration_secs: 0.03,
            ease_in_out: false,
            interval_perturb_factor: DEFAULT_INTERVAL_PERTURB_FACTOR,
        }
    }
}

/// Pre/post execution flags (Python `MoveOptions` jitter/delay fields).
#[derive(Debug, Clone, Copy)]
pub struct MouseMoveExecConfig {
    pub pre_delay_secs: f64,
    pub drag_release_pause_secs: f64,
    pub pre_jitter: bool,
    pub pre_jitter_steps: u32,
    pub pre_jitter_radius_px: i32,
    pub pre_jitter_sleep_min_secs: f64,
    pub pre_jitter_sleep_max_secs: f64,
    pub path_jitter: bool,
    pub path_jitter_max_px: f64,
}

impl Default for MouseMoveExecConfig {
    fn default() -> Self {
        Self {
            pre_delay_secs: 0.0,
            drag_release_pause_secs: 0.0,
            pre_jitter: false,
            pre_jitter_steps: 2,
            pre_jitter_radius_px: pre_jitter_radius_px_for_ratio(DEFAULT_FLUCTUATION_RATIO),
            pre_jitter_sleep_min_secs: DEFAULT_PRE_JITTER_SLEEP_MIN_SECS,
            pre_jitter_sleep_max_secs: DEFAULT_PRE_JITTER_SLEEP_MAX_SECS,
            path_jitter: false,
            path_jitter_max_px: DEFAULT_PATH_JITTER_MAX_PX,
        }
    }
}

/// Full movement profile: path + timing + execution (Python `MoveOptions` + `MouseMove` config).
#[derive(Debug, Clone, Copy)]
pub struct MouseMoveProfile {
    pub path: MouseMovePathConfig,
    pub timing: MouseMoveTimingConfig,
    pub exec: MouseMoveExecConfig,
}

impl MouseMoveProfile {
    /// Default when `human_like` is off: straight line, 10 waypoints, duration from
    /// distance (0.1–2s) with ease-out, no jitter.
    pub fn standard() -> Self {
        Self {
            path: MouseMovePathConfig::default(),
            timing: MouseMoveTimingConfig::default(),
            exec: MouseMoveExecConfig::default(),
        }
    }

    /// Human-like move (Python `MouseHelper.move_to_position(human_like=True)`).
    pub fn human_like() -> Self {
        Self::human_like_with_ratio(DEFAULT_FLUCTUATION_RATIO)
    }

    /// Human-like move with an explicit fluctuation ratio (0.02 = 2%).
    pub fn human_like_with_ratio(fluctuation_ratio: f64) -> Self {
        let ratio = normalize_fluctuation_ratio(fluctuation_ratio);
        let jitter = jitter_px_for_ratio(ratio);
        Self {
            path: MouseMovePathConfig {
                strategy: MouseMoveStrategy::Bezier,
                point_count: MOUSE_MOVE_DEFAULT_POINT_COUNT,
                bezier: BezierPathConfig {
                    num_points: MOUSE_MOVE_DEFAULT_POINT_COUNT,
                    curvature: 1.0,
                    fluctuation_ratio: ratio,
                    bend_sign: None,
                    bend_pixels: None,
                    control_jitter_px: Some(jitter),
                },
            },
            timing: MouseMoveTimingConfig {
                duration_mode: DurationMode::Total,
                // 人拖动是钟形速度曲线：慢起步 → 加速到峰值 → 减速收尾。
                // 只用 ease_out 会一上来就是最高速，缺起步加速段。
                ease_in_out: true,
                ..Default::default()
            },
            exec: MouseMoveExecConfig {
                pre_jitter: true,
                pre_jitter_steps: 2,
                pre_jitter_radius_px: pre_jitter_radius_px_for_ratio(ratio),
                path_jitter: true,
                path_jitter_max_px: jitter,
                ..Default::default()
            },
        }
    }

    /// Drag: move to start (Python `drag_from_to` first segment).
    pub fn drag_to_start() -> Self {
        Self::drag_to_start_with_ratio(DEFAULT_FLUCTUATION_RATIO)
    }

    /// Drag: move to start with an explicit fluctuation ratio.
    pub fn drag_to_start_with_ratio(fluctuation_ratio: f64) -> Self {
        let ratio = normalize_fluctuation_ratio(fluctuation_ratio);
        Self {
            path: MouseMovePathConfig {
                strategy: MouseMoveStrategy::Bezier,
                point_count: MOUSE_MOVE_DEFAULT_POINT_COUNT,
                bezier: BezierPathConfig {
                    fluctuation_ratio: ratio,
                    ..Default::default()
                },
            },
            timing: MouseMoveTimingConfig {
                duration_mode: DurationMode::Total,
                total_duration_secs: 0.35,
                use_distance_duration: false,
                ease_in_out: true,
                ..Default::default()
            },
            exec: MouseMoveExecConfig {
                pre_delay_secs: 0.05,
                ..Default::default()
            },
        }
    }

    /// Drag: segment while button held.
    ///
    /// With `human_like` on, this is the standard [`Self::human_like`] profile
    /// (same path, timing, and jitter as a normal human-like move); `pre_jitter`
    /// toggles its pre-move jitter so callers can turn it off while the button
    /// is held.
    pub fn drag_segment(human_like: bool, pre_jitter: bool) -> Self {
        Self::drag_segment_with_ratio(human_like, pre_jitter, DEFAULT_FLUCTUATION_RATIO)
    }

    /// Drag segment with an explicit fluctuation ratio.
    pub fn drag_segment_with_ratio(
        human_like: bool,
        pre_jitter: bool,
        fluctuation_ratio: f64,
    ) -> Self {
        if human_like {
            let mut profile = Self::human_like_with_ratio(fluctuation_ratio);
            profile.exec.pre_jitter = pre_jitter;
            profile
        } else {
            Self {
                path: MouseMovePathConfig {
                    strategy: MouseMoveStrategy::LinearByPointCount,
                    point_count: MOUSE_MOVE_DEFAULT_POINT_COUNT,
                    bezier: BezierPathConfig::default(),
                },
                timing: MouseMoveTimingConfig {
                    duration_mode: DurationMode::Total,
                    total_duration_secs: 0.18,
                    use_distance_duration: false,
                    ease_in_out: false,
                    ..Default::default()
                },
                exec: MouseMoveExecConfig::default(),
            }
        }
    }
}

impl Default for MouseMoveProfile {
    fn default() -> Self {
        Self::standard()
    }
}

/// Plans cursor geometry (waypoints).
pub struct MouseMovePathPlanner {
    config: MouseMovePathConfig,
}

impl MouseMovePathPlanner {
    pub fn new(config: MouseMovePathConfig) -> Self {
        Self { config }
    }

    pub fn plan(&self, from: (i32, i32), to: (i32, i32), rng: &mut impl Rng) -> MouseMovePath {
        let points = match self.config.strategy {
            MouseMoveStrategy::LinearByPointCount => {
                plan_linear_by_point_count(from, to, self.config.point_count)
            }
            MouseMoveStrategy::Bezier => {
                let from_f = (from.0 as f64, from.1 as f64);
                let to_f = (to.0 as f64, to.1 as f64);
                if from == to {
                    Vec::new()
                } else {
                    bezier_path(from_f, to_f, self.config.bezier, rng)
                }
            }
        };
        MouseMovePath { points }
    }
}

/// Plans per-step sleep intervals for a path with `num_steps` waypoints.
#[derive(Debug, Clone, Copy)]
pub struct MouseMoveTimingPlanner {
    config: MouseMoveTimingConfig,
}

impl MouseMoveTimingPlanner {
    pub fn new(config: MouseMoveTimingConfig) -> Self {
        Self { config }
    }

    pub fn plan(
        &self,
        num_steps: usize,
        distance_px: f64,
        rng: &mut impl Rng,
    ) -> MouseMoveTimingPlan {
        let total_secs = if self.config.use_distance_duration {
            mouse_move_duration_secs(distance_px)
        } else {
            self.config.total_duration_secs
        };
        let mut step_intervals_secs = match self.config.duration_mode {
            DurationMode::Step => vec![self.config.step_duration_secs; num_steps],
            DurationMode::Total | DurationMode::TotalPerturb => {
                if self.config.ease_in_out {
                    ease_in_out_intervals(num_steps, total_secs)
                } else {
                    ease_out_intervals(num_steps, total_secs)
                }
            }
        };
        if self.config.duration_mode == DurationMode::TotalPerturb && num_steps > 0 {
            step_intervals_secs = spread_interval_perturbation(
                &step_intervals_secs,
                self.config.interval_perturb_factor,
                rng,
            );
        }
        MouseMoveTimingPlan {
            step_intervals_secs,
        }
    }
}

/// Composes path and timing planners (Python `MouseMove` equivalent).
pub struct MouseMovePlanner {
    path: MouseMovePathPlanner,
    timing: MouseMoveTimingPlanner,
    exec: MouseMoveExecConfig,
}

impl MouseMovePlanner {
    pub fn from_profile(profile: MouseMoveProfile) -> Self {
        Self {
            path: MouseMovePathPlanner::new(profile.path),
            timing: MouseMoveTimingPlanner::new(profile.timing),
            exec: profile.exec,
        }
    }

    pub fn plan(&self, from: (i32, i32), to: (i32, i32), rng: &mut impl Rng) -> MouseMovePlan {
        let mut path = self.path.plan(from, to, rng);
        if self.exec.path_jitter && !path.points.is_empty() {
            path.points = add_path_jitter(&path.points, self.exec.path_jitter_max_px, rng);
        }
        let timing = self
            .timing
            .plan(path.points.len(), straight_line_distance_px(from, to), rng);
        MouseMovePlan { path, timing }
    }
}

/// One absolute pointer move in a flattened schedule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseMoveStep {
    pub x: i32,
    pub y: i32,
    /// Seconds to wait after issuing this move.
    pub delay_after_secs: f64,
}

/// Flattened execution order of one profiled move: optional pre-delay, then
/// pre-jitter points + path waypoints + final target, each with its post-move
/// delay, then optional drag release pause.
///
/// Host backends execute this with [`execute_schedule`] (sleeping on the host
/// between moves); backends that pay a per-call round trip (container
/// `xdotool`) can translate the whole schedule into a single command instead.
#[derive(Debug, Clone, PartialEq)]
pub struct MouseMoveSchedule {
    pub pre_delay_secs: f64,
    pub steps: Vec<MouseMoveStep>,
    pub drag_release_pause_secs: f64,
}

/// Straight-line distance between two screen points, in pixels.
fn straight_line_distance_px(from: (i32, i32), to: (i32, i32)) -> f64 {
    let dx = (to.0 - from.0) as f64;
    let dy = (to.1 - from.1) as f64;
    (dx * dx + dy * dy).sqrt()
}

fn positive_or_zero(secs: f64) -> f64 {
    if secs.is_finite() && secs > 0.0 {
        secs
    } else {
        0.0
    }
}

/// Generate the pre-jitter points (with their post-move sleeps) in RNG order.
pub fn pre_jitter_schedule(
    current: (i32, i32),
    jitter_radius_px: i32,
    steps: u32,
    sleep_min: f64,
    sleep_max: f64,
    rng: &mut impl Rng,
) -> Vec<MouseMoveStep> {
    let radius = jitter_radius_px.max(1);
    let count = steps.max(1);
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let dx: i32 = rng.gen_range(-radius..=radius);
        let dy: i32 = rng.gen_range(-radius..=radius);
        let sleep_secs = if sleep_max > sleep_min {
            sleep_min + rng.gen::<f64>() * (sleep_max - sleep_min)
        } else {
            sleep_min
        };
        out.push(MouseMoveStep {
            x: current.0 + dx,
            y: current.1 + dy,
            delay_after_secs: positive_or_zero(sleep_secs),
        });
    }
    out
}

/// Flatten a movement plan into the exact sequence [`execute_move_plan`] runs.
pub fn build_move_schedule(
    plan: &MouseMovePlan,
    from: (i32, i32),
    target: (i32, i32),
    exec: &MouseMoveExecConfig,
    rng: &mut impl Rng,
) -> MouseMoveSchedule {
    debug_assert_eq!(
        plan.path.points.len(),
        plan.timing.step_intervals_secs.len()
    );
    let mut steps = Vec::new();
    if exec.pre_jitter {
        steps.extend(pre_jitter_schedule(
            from,
            exec.pre_jitter_radius_px,
            exec.pre_jitter_steps,
            exec.pre_jitter_sleep_min_secs,
            exec.pre_jitter_sleep_max_secs,
            rng,
        ));
    }
    for ((x, y), dt) in plan
        .path
        .points
        .iter()
        .copied()
        .zip(plan.timing.step_intervals_secs.iter().copied())
    {
        steps.push(MouseMoveStep {
            x,
            y,
            delay_after_secs: positive_or_zero(dt),
        });
    }
    steps.push(MouseMoveStep {
        x: target.0,
        y: target.1,
        delay_after_secs: 0.0,
    });
    MouseMoveSchedule {
        pre_delay_secs: positive_or_zero(exec.pre_delay_secs),
        steps,
        drag_release_pause_secs: positive_or_zero(exec.drag_release_pause_secs),
    }
}

/// Execute a flattened schedule by sleeping on the host between moves.
pub fn execute_schedule<E>(
    schedule: &MouseMoveSchedule,
    mut move_abs: impl FnMut(i32, i32) -> Result<(), E>,
) -> Result<(), E> {
    if schedule.pre_delay_secs > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(schedule.pre_delay_secs));
    }
    for step in &schedule.steps {
        move_abs(step.x, step.y)?;
        if step.delay_after_secs > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(step.delay_after_secs));
        }
    }
    if schedule.drag_release_pause_secs > 0.0 {
        std::thread::sleep(Duration::from_secs_f64(schedule.drag_release_pause_secs));
    }
    Ok(())
}

/// Execute a movement plan with optional pre-jitter / delays.
pub fn execute_move_plan<E>(
    plan: &MouseMovePlan,
    from: (i32, i32),
    target: (i32, i32),
    exec: &MouseMoveExecConfig,
    mut move_abs: impl FnMut(i32, i32) -> Result<(), E>,
    rng: &mut impl Rng,
) -> Result<(), E> {
    let schedule = build_move_schedule(plan, from, target, exec, rng);
    execute_schedule(&schedule, &mut move_abs)?;
    debug!(
        "mouse move: final perception event at ({}, {}) ({} path points)",
        target.0,
        target.1,
        plan.path.points.len()
    );
    Ok(())
}

/// Plan one profiled move and flatten it into an executable schedule.
///
/// Returns `None` when the pointer already sits on `target` and the profile has
/// no pre-jitter (nothing to do).
pub fn plan_move_with_profile(
    from: (i32, i32),
    target: (i32, i32),
    profile: MouseMoveProfile,
    rng: &mut impl Rng,
) -> Option<(MouseMovePlan, MouseMoveSchedule)> {
    if from == target && !profile.exec.pre_jitter {
        return None;
    }
    let planner = MouseMovePlanner::from_profile(profile);
    let exec_cfg = profile.exec;
    let plan = planner.plan(from, target, rng);
    let schedule = build_move_schedule(&plan, from, target, &exec_cfg, rng);
    Some((plan, schedule))
}

/// Plan and execute one profiled pointer move from `from` to `target`.
///
/// Returns `None` when the pointer already sits on `target` and the profile has
/// no pre-jitter (nothing to do); otherwise the plan that was executed.
///
/// Every backend that can issue an absolute pointer move (host enigo, container
/// xdotool) goes through this so path geometry, easing, jitter and timing stay
/// identical across tiers.
pub fn move_with_profile<E>(
    from: (i32, i32),
    target: (i32, i32),
    profile: MouseMoveProfile,
    mut move_abs: impl FnMut(i32, i32) -> Result<(), E>,
    rng: &mut impl Rng,
) -> Result<Option<MouseMovePlan>, E> {
    let Some((plan, schedule)) = plan_move_with_profile(from, target, profile, rng) else {
        return Ok(None);
    };
    execute_schedule(&schedule, &mut move_abs)?;
    debug!(
        "mouse move: final perception event at ({}, {}) ({} path points)",
        target.0,
        target.1,
        plan.path.points.len()
    );
    Ok(Some(plan))
}

/// Random normal-offset jitter on interior path points (Python `_add_path_jitter`).
pub fn add_path_jitter(points: &[(i32, i32)], max_px: f64, rng: &mut impl Rng) -> Vec<(i32, i32)> {
    if points.is_empty() || max_px <= 0.0 {
        return points.to_vec();
    }
    let n = points.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (x, y) = points[i];
        if i == 0 || i == n - 1 {
            out.push((x, y));
            continue;
        }
        let (dx, dy) = if i == 0 {
            (points[1].0 as f64 - x as f64, points[1].1 as f64 - y as f64)
        } else if i == n - 1 {
            (
                x as f64 - points[i - 1].0 as f64,
                y as f64 - points[i - 1].1 as f64,
            )
        } else {
            (
                (points[i + 1].0 - points[i - 1].0) as f64 / 2.0,
                (points[i + 1].1 - points[i - 1].1) as f64 / 2.0,
            )
        };
        let length = (dx * dx + dy * dy).sqrt();
        if length < 1e-6 {
            out.push((x, y));
            continue;
        }
        let mut nx = -dy / length;
        let mut ny = dx / length;
        if rng.gen_bool(0.5) {
            nx = -nx;
            ny = -ny;
        }
        let jitter = max_px * (2.0 * rng.gen::<f64>() - 1.0);
        out.push((
            (x as f64 + nx * jitter).round() as i32,
            (y as f64 + ny * jitter).round() as i32,
        ));
    }
    dedupe_consecutive_points(out)
}

/// Random multiplicative perturbation; total sum preserved (Python `_spread_interval_perturbation`).
pub fn spread_interval_perturbation(
    intervals: &[f64],
    factor: f64,
    rng: &mut impl Rng,
) -> Vec<f64> {
    if intervals.is_empty() || factor <= 0.0 {
        return intervals.to_vec();
    }
    let total: f64 = intervals.iter().sum();
    let perturbed: Vec<f64> = intervals
        .iter()
        .map(|&iv| {
            let scale = 1.0 + factor * (2.0 * rng.gen::<f64>() - 1.0);
            (iv * scale).max(0.005)
        })
        .collect();
    let sum_p: f64 = perturbed.iter().sum();
    if sum_p <= 0.0 {
        return intervals.to_vec();
    }
    let scale = total / sum_p;
    perturbed.iter().map(|p| p * scale).collect()
}

/// Pre-jitter from a known cursor position (Python `_mouse_jitter_near_cursor`).
pub fn pre_jitter_near_cursor_from<E>(
    current: (i32, i32),
    jitter_radius_px: i32,
    steps: u32,
    sleep_min: f64,
    sleep_max: f64,
    mut move_abs: impl FnMut(i32, i32) -> Result<(), E>,
    rng: &mut impl Rng,
) -> Result<(), E> {
    for step in pre_jitter_schedule(
        current,
        jitter_radius_px,
        steps,
        sleep_min,
        sleep_max,
        rng,
    ) {
        move_abs(step.x, step.y)?;
        if step.delay_after_secs > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(step.delay_after_secs));
        }
    }
    Ok(())
}

/// Ease-out: `n` intervals (seconds) sum to `total_time` (Python `_ease_out_intervals`).
pub fn ease_out_intervals(n: usize, total_time: f64) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![total_time];
    }
    let n_f = n as f64;
    (0..n)
        .map(|i| {
            let progress_after = (i + 1) as f64 / n_f;
            let progress_before = i as f64 / n_f;
            let t_after = 1.0 - (1.0 - progress_after).max(0.0).sqrt();
            let t_before = 1.0 - (1.0 - progress_before).max(0.0).sqrt();
            total_time * (t_after - t_before)
        })
        .collect()
}

/// Ease-in-out: slow start/end, faster middle (Python `_ease_in_out_intervals`).
pub fn ease_in_out_intervals(n: usize, total_time: f64) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![total_time];
    }
    let n_f = n as f64;
    (0..n)
        .map(|i| {
            let progress_after = (i + 1) as f64 / n_f;
            let progress_before = i as f64 / n_f;
            let t_after = progress_to_ease_in_out(progress_after);
            let t_before = progress_to_ease_in_out(progress_before);
            total_time * (t_after - t_before)
        })
        .collect()
}

/// Inverse of the cosine ease-in-out position curve: maps distance fraction
/// `p` to time fraction. Slow at both ends, fast in the middle — so per-step
/// intervals are large at start/end and small in the middle (bell-shaped speed).
fn progress_to_ease_in_out(p: f64) -> f64 {
    let p = p.clamp(0.0, 1.0);
    (1.0 - 2.0 * p).acos() / std::f64::consts::PI
}

fn plan_linear_by_point_count(
    from: (i32, i32),
    to: (i32, i32),
    point_count: usize,
) -> Vec<(i32, i32)> {
    if from == to || point_count == 0 {
        return Vec::new();
    }
    let n = point_count.max(1);
    let dx = (to.0 - from.0) as f64;
    let dy = (to.1 - from.1) as f64;
    let mut out = Vec::with_capacity(n);
    for i in 1..=n {
        let t = i as f64 / n as f64;
        let x = from.0 as f64 + dx * t;
        let y = from.1 as f64 + dy * t;
        out.push((x.round() as i32, y.round() as i32));
    }
    dedupe_consecutive_points(out)
}

fn dedupe_consecutive_points(points: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
    let mut out = Vec::with_capacity(points.len());
    for p in points {
        if out.last() != Some(&p) {
            out.push(p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    #[test]
    fn linear_by_point_count_returns_empty_for_same_point() {
        let p = plan_linear_by_point_count((10, 10), (10, 10), 10);
        assert!(p.is_empty());
    }

    #[test]
    fn linear_by_point_count_default_has_ten_waypoints() {
        let p = plan_linear_by_point_count((0, 0), (100, 0), MOUSE_MOVE_DEFAULT_POINT_COUNT);
        assert_eq!(p.len(), MOUSE_MOVE_DEFAULT_POINT_COUNT);
        assert_eq!(p.last().copied(), Some((100, 0)));
    }

    #[test]
    fn human_like_profile_plans_bezier_points() {
        let mut rng = StdRng::seed_from_u64(99);
        let planner = MouseMovePlanner::from_profile(MouseMoveProfile::human_like());
        let plan = planner.plan((0, 0), (300, 0), &mut rng);
        assert_eq!(plan.path.points.len(), MOUSE_MOVE_DEFAULT_POINT_COUNT);
    }

    #[test]
    fn pre_jitter_radius_scales_with_fluctuation_ratio() {
        assert_eq!(pre_jitter_radius_px_for_ratio(0.02), 2);
        assert_eq!(pre_jitter_radius_px_for_ratio(0.12), 10);
        assert_eq!(pre_jitter_radius_px_for_ratio(0.0), 1);
    }

    #[test]
    fn human_like_and_drag_segment_use_unified_two_percent_fluctuation() {
        let expected_jitter = jitter_px_for_ratio(DEFAULT_FLUCTUATION_RATIO);
        let expected_pre_jitter_radius = pre_jitter_radius_px_for_ratio(DEFAULT_FLUCTUATION_RATIO);
        for profile in [
            MouseMoveProfile::human_like(),
            MouseMoveProfile::drag_segment(true, false),
        ] {
            assert!(
                (profile.path.bezier.fluctuation_ratio - DEFAULT_FLUCTUATION_RATIO).abs() < 1e-9,
                "波动率应统一为 2%：{:?}",
                profile.path.bezier.fluctuation_ratio
            );
            assert!(
                (profile.path.bezier.control_jitter_px.unwrap() - expected_jitter).abs() < 1e-9,
                "控制点 jitter 应随波动率缩放"
            );
            assert!(
                (profile.exec.path_jitter_max_px - expected_jitter).abs() < 1e-9,
                "路径 jitter 应随波动率缩放"
            );
            assert_eq!(
                profile.exec.pre_jitter_radius_px, expected_pre_jitter_radius,
                "pre_jitter 半径应随波动率缩放"
            );
            assert_eq!(
                profile.exec.drag_release_pause_secs, 0.0,
                "普通 move/click 不应带 drag release pause"
            );
        }
    }

    #[test]
    fn custom_fluctuation_ratio_scales_profile_jitter_and_pre_jitter() {
        let ratio = 0.10;
        for profile in [
            MouseMoveProfile::human_like_with_ratio(ratio),
            MouseMoveProfile::drag_segment_with_ratio(true, false, ratio),
        ] {
            assert!((profile.path.bezier.fluctuation_ratio - ratio).abs() < 1e-9);
            let expected_jitter = jitter_px_for_ratio(ratio);
            assert!((profile.path.bezier.control_jitter_px.unwrap() - expected_jitter).abs() < 1e-9);
            assert!((profile.exec.path_jitter_max_px - expected_jitter).abs() < 1e-9);
            assert_eq!(
                profile.exec.pre_jitter_radius_px,
                pre_jitter_radius_px_for_ratio(ratio)
            );
        }

        let drag_start = MouseMoveProfile::drag_to_start_with_ratio(ratio);
        assert!((drag_start.path.bezier.fluctuation_ratio - ratio).abs() < 1e-9);
    }

    #[test]
    fn human_like_drag_release_pause_is_random_between_one_and_two_seconds() {
        for _ in 0..20 {
            let delay = human_like_drag_release_pause_secs();
            assert!(
                (1.0..=2.0).contains(&delay),
                "drag release pause 应在 1–2s：{delay}"
            );
        }
    }

    #[test]
    fn drag_segment_human_like_reuses_human_like_profile() {
        let human = MouseMoveProfile::human_like();
        let drag = MouseMoveProfile::drag_segment(true, true);
        assert_eq!(format!("{:?}", drag), format!("{:?}", human));
    }

    #[test]
    fn drag_segment_pre_jitter_can_be_disabled() {
        let mut expected = MouseMoveProfile::human_like();
        expected.exec.pre_jitter = false;
        let actual = MouseMoveProfile::drag_segment(true, false);
        assert_eq!(format!("{:?}", actual), format!("{:?}", expected));
        assert!(MouseMoveProfile::drag_segment(true, true).exec.pre_jitter);
    }

    #[test]
    fn standard_profile_ten_linear_waypoints() {
        let mut rng = StdRng::seed_from_u64(1);
        let planner = MouseMovePlanner::from_profile(MouseMoveProfile::standard());
        let plan = planner.plan((0, 0), (100, 0), &mut rng);
        assert_eq!(plan.path.points.len(), MOUSE_MOVE_DEFAULT_POINT_COUNT);
        let sum: f64 = plan.timing.step_intervals_secs.iter().sum();
        // 100px 直线 → 0.2s（2s / 1000px 等比）。
        assert!((sum - 0.2).abs() < 1e-6, "{sum}");
    }

    #[test]
    fn move_duration_scales_with_straight_line_distance_and_clamps() {
        // 距离按起终点直线算，与路径弧度无关。
        let mut rng = StdRng::seed_from_u64(7);
        let planner = MouseMovePlanner::from_profile(MouseMoveProfile::standard());
        let total = |from: (i32, i32), to: (i32, i32), rng: &mut StdRng| {
            let plan = planner.plan(from, to, rng);
            plan.timing.step_intervals_secs.iter().sum::<f64>()
        };
        assert!((total((0, 0), (300, 400), &mut rng) - 1.0).abs() < 1e-6, "500px → 1.0s");
        assert!((total((0, 0), (1000, 0), &mut rng) - 2.0).abs() < 1e-6, "1000px → 2.0s");
        assert!((total((0, 0), (5000, 0), &mut rng) - 2.0).abs() < 1e-6, "超长触顶 2.0s");
        assert!((total((0, 0), (10, 0), &mut rng) - 0.1).abs() < 1e-6, "短距触底 0.1s");
        assert!(
            (total((0, 0), (250, 0), &mut rng) - 0.5).abs() < 1e-6,
            "250px → 0.5s"
        );
    }

    #[test]
    fn ease_out_intervals_sum_to_total() {
        let intervals = ease_out_intervals(10, 0.5);
        assert_eq!(intervals.len(), 10);
        let sum: f64 = intervals.iter().sum();
        assert!((sum - 0.5).abs() < 1e-6);
    }

    #[test]
    fn ease_in_out_intervals_slow_start_fast_middle_slow_end() {
        let intervals = ease_in_out_intervals(10, 1.0);
        assert_eq!(intervals.len(), 10);
        let sum: f64 = intervals.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
        assert!(
            intervals[0] > intervals[5],
            "起步应比中段慢（单步耗时应更长）：{intervals:?}"
        );
        assert!(
            intervals[9] > intervals[5],
            "收尾应比中段慢（单步耗时应更长）：{intervals:?}"
        );
    }

    #[test]
    fn human_like_profile_starts_and_ends_slow() {
        let mut profile = MouseMoveProfile::human_like();
        profile.timing.use_distance_duration = false;
        profile.timing.total_duration_secs = 1.0;
        let mut rng = StdRng::seed_from_u64(99);
        let planner = MouseMovePlanner::from_profile(profile);
        let plan = planner.plan((0, 0), (300, 0), &mut rng);
        let iv = &plan.timing.step_intervals_secs;
        let mid = iv.len() / 2;
        assert!(
            iv[0] > iv[mid] && iv[iv.len() - 1] > iv[mid],
            "human_like 应为钟形速度曲线：{iv:?}"
        );
    }

    #[test]
    fn spread_interval_perturbation_preserves_sum() {
        let mut rng = StdRng::seed_from_u64(42);
        let base = ease_out_intervals(8, 0.45);
        let perturbed = spread_interval_perturbation(&base, 0.15, &mut rng);
        let sum: f64 = perturbed.iter().sum();
        assert!((sum - 0.45).abs() < 1e-6);
    }

    #[test]
    fn add_path_jitter_keeps_endpoints() {
        let mut rng = StdRng::seed_from_u64(5);
        let points = vec![(0, 0), (50, 10), (100, 0)];
        let out = add_path_jitter(&points, 3.0, &mut rng);
        assert_eq!(out.first(), Some(&(0, 0)));
        assert_eq!(out.last(), Some(&(100, 0)));
    }

    #[test]
    fn schedule_flattens_pre_jitter_waypoints_final_target_and_delays() {
        let plan = MouseMovePlan {
            path: MouseMovePath {
                points: vec![(1, 1), (2, 2), (3, 3)],
            },
            timing: MouseMoveTimingPlan {
                step_intervals_secs: vec![0.1, 0.2, 0.0],
            },
        };
        let exec = MouseMoveExecConfig {
            pre_delay_secs: 0.05,
            drag_release_pause_secs: 0.02,
            pre_jitter: true,
            pre_jitter_steps: 2,
            pre_jitter_radius_px: 1,
            pre_jitter_sleep_min_secs: 0.01,
            pre_jitter_sleep_max_secs: 0.01,
            ..Default::default()
        };
        let mut rng = StdRng::seed_from_u64(7);
        let schedule = build_move_schedule(&plan, (0, 0), (4, 4), &exec, &mut rng);
        assert_eq!(schedule.pre_delay_secs, 0.05);
        assert_eq!(schedule.drag_release_pause_secs, 0.02);
        // 2 个预抖动点 + 3 个路径点 + 终点
        assert_eq!(schedule.steps.len(), 6);
        assert!((schedule.steps[0].delay_after_secs - 0.01).abs() < 1e-9);
        assert!((schedule.steps[1].delay_after_secs - 0.01).abs() < 1e-9);
        assert_eq!((schedule.steps[2].x, schedule.steps[2].y), (1, 1));
        assert!((schedule.steps[2].delay_after_secs - 0.1).abs() < 1e-9);
        assert_eq!((schedule.steps[3].x, schedule.steps[3].y), (2, 2));
        assert!((schedule.steps[3].delay_after_secs - 0.2).abs() < 1e-9);
        assert_eq!((schedule.steps[4].x, schedule.steps[4].y), (3, 3));
        assert_eq!(schedule.steps[4].delay_after_secs, 0.0);
        assert_eq!((schedule.steps[5].x, schedule.steps[5].y), (4, 4));
        assert_eq!(schedule.steps[5].delay_after_secs, 0.0);
    }

    #[test]
    fn execute_move_plan_calls_all_points_and_final_perception() {
        let plan = MouseMovePlan {
            path: MouseMovePath {
                points: vec![(1, 1), (2, 2), (3, 3)],
            },
            timing: MouseMoveTimingPlan {
                step_intervals_secs: vec![0.0, 0.0, 0.0],
            },
        };
        let mut seen = Vec::new();
        let mut rng = StdRng::seed_from_u64(0);
        execute_move_plan(
            &plan,
            (0, 0),
            (3, 3),
            &MouseMoveExecConfig::default(),
            |x, y| -> Result<(), ()> {
                seen.push((x, y));
                Ok(())
            },
            &mut rng,
        )
        .unwrap();
        assert_eq!(seen, vec![(1, 1), (2, 2), (3, 3), (3, 3)]);
    }
}
