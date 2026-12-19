//! Per-conversation session, screen capture pipeline, and tier-aware desktop logging.

use crate::agents::computer::control::{ComputerControl, LocalControl};
use crate::agents::computer::input::actions::{self, ActionExecutor};
#[cfg(feature = "computer")]
use crate::agents::computer::input::enigo::EnigoBackend;
use crate::agents::computer::input::mouse_move::MouseMoveProfile;
use crate::agents::computer::input::timing::is_desktop_vision_log_tool;
use crate::agents::computer::pipeline::types::{
    AdvancedPipelineSession, PipelineCaptureOrigin, VerifyConclusion,
};
use crate::agents::computer::pipeline::{verify_outcome_for_tier, verify_outcome_struct};
use crate::agents::computer::runtime::{
    format_history_block, normalize_tool_record, ComputerModelConfig, ComputerRuntime,
    PipelineLlmPhase,
};
use crate::agents::computer::vision::coord::CoordinateSystem;
use crate::agents::computer::vision::screen;
use crate::agents::computer::vision::screen_overlay::build_vision_overlay_pack;
use crate::agents::computer::vision::vision_state::VisionState;
use crate::agents::AgentRegistry;
use crate::models::ToolCall;
use crate::platform_auth::SharedPlatformAuth;
use crate::platform_config::SharedPlatformConfig;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Config key for the annotation service URL in Computer Agent's config.
/// Config key for default human-like mouse movement in Computer Agent's config.
/// Maximum number of concurrent sessions to retain before evicting the least recently used.
const MAX_SESSIONS: usize = 10;

/// Successful capture + annotation for one model turn (consumers: screen inject, UI preview).
#[derive(Debug, Clone)]
pub struct ScreenCaptureResult {
    /// OS capture JPEG **before** synthetic pointer/caret overlay (debug / inspection only).
    pub raw_unmarked_jpeg: Vec<u8>,
    /// The one screenshot the model sees: raw capture with the pointer and
    /// caret drawn on top. There used to be a second, annotated copy; it became
    /// identical once the annotation service was removed.
    pub screenshot_jpeg: Vec<u8>,
    /// Logical monitor bounds for this capture.
    pub monitor: screen::MonitorInfo,
    /// 这块屏的编号（`xcap:{os_id}`），截取时直接来自所选显示器。
    ///
    /// 不要用 `monitor` 的坐标去别处反查 —— 编号本来就在手上，坐标匹配在
    /// 显示器刚拔插或分辨率变化时会静默失配。
    pub monitor_id: String,
    /// 这张图**真实的像素尺寸**，`bbox` 就在这套坐标里。
    ///
    /// 正常路径下等于 `monitor` 的逻辑宽高（截完会重采样到逻辑尺寸），但契约是
    /// 「图多大就报多大」：注入文案直接引用它，模型据此把 0–1000 网格换成像素。
    /// 只信 `monitor` 的话，一旦哪天重采样比例变了，报出去的数字就是错的，
    /// 而错误是静默的 —— 每一次点击都会偏，且看不出原因。
    pub capture_px: (u32, u32),
}

/// Per-conversation state for computer use tools.
/// Each conversation gets its own instance, managed by [`ComputerState`].
/// Maximum recent desktop tool entries kept per session.
const MAX_RECENT_DESKTOP_TOOLS: usize = 10;

/// A single remembered desktop tool invocation for [Recent desktop tool calls] prompt block.
pub struct DesktopToolEntry {
    pub tool_name: String,
    pub arguments: serde_json::Value,
    pub failure_note: Option<String>,
}

/// Session lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    Active,
    Ended,
    Cancelled,
}

pub struct ComputerSession {
    pub vision_state: Arc<Mutex<VisionState>>,
    pub last_capture: Option<(Vec<u8>, screen::MonitorInfo)>,
    /// 最后一次截图时指针的**全局屏幕**坐标。和 `last_capture` 同源 —— 注入
    /// 文案报的坐标必须和图上十字星画的位置一致，所以存下来而不是再读一次。
    pub last_capture_pointer: Option<(i32, i32)>,
    /// Current turn capture size in pixels.
    pub current_turn_capture_px: Option<(u32, u32)>,
    pub selected_monitor: Option<String>,
    /// Set when monitor is configured via API or sub-agent pick gate (incl. single-monitor auto).
    pub monitor_selection_done: bool,
    pub created_at: u64,
    pub last_active_at: u64,
    pub status: SessionStatus,
    pub desktop_log: Vec<DesktopToolEntry>,
    pub runtime: ComputerRuntime,
    pub pipeline: AdvancedPipelineSession,
}

impl ComputerSession {
    fn new() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self {
            vision_state: Arc::new(Mutex::new(VisionState::new())),
            last_capture: None,
            last_capture_pointer: None,
            current_turn_capture_px: None,
            selected_monitor: None,
            monitor_selection_done: false,
            created_at: now,
            last_active_at: now,
            status: SessionStatus::Active,
            desktop_log: Vec::new(),
            runtime: ComputerRuntime::new(),
            pipeline: AdvancedPipelineSession::default(),
        }
    }
}

/// Shared state for computer use tools.
/// Holds the action executor, annotation client, and per-conversation sessions.
pub struct ComputerState {
    /// The action executor.
    pub executor: Arc<Mutex<ActionExecutor>>,
    /// L1 abstraction over the same executor. Tools that map onto the OSWorld
    /// 13 actions go through this, so a remote backend can be swapped in by
    /// changing one constructor instead of every tool.
    pub control: Arc<dyn ComputerControl>,
    /// The annotation service client.
    /// Default for `human_like` when omitted from tool args (Python `computer_human_like`).
    pub human_like_default: bool,
    /// Base tier options from agent manifest (overridden by app settings when loaded).
    pub pipeline_config: ComputerModelConfig,
    platform_config: Option<SharedPlatformConfig>,
    sessions: Arc<RwLock<HashMap<String, Arc<Mutex<ComputerSession>>>>>,
}

/// 容器桌面的一帧。
pub struct ContainerFrame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub pointer: (i32, i32),
}

impl ComputerState {
    /// Merge agent manifest tier config with persisted user settings.
    pub fn effective_pipeline_config(&self) -> ComputerModelConfig {
        let mut cfg = self.pipeline_config.clone();
        if let Some(pc) = &self.platform_config {
            let platform = pc.read();
            let user = crate::storage::load_user_settings().unwrap_or_default();
            let settings = crate::models::merge_user_platform(&user, &platform);
            cfg.apply_platform_pipeline_llm(&settings, &settings.computer_pipeline_llm);
            // 档位覆盖排在全局之后：用户/平台在某一档上显式选过的，盖掉全局值。
            let mode = settings
                .agent_performance_modes
                .get("computer")
                .map(|m| m.trim())
                .filter(|m| !m.is_empty())
                .unwrap_or("standard");
            cfg.apply_tier_overrides(&settings, &settings.computer_pipeline_llm, mode);
        }
        cfg
    }
}

impl std::fmt::Debug for ComputerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sessions_snapshot = self.sessions.read().ok().map(|g| g.len());
        f.debug_struct("ComputerState")
            .field("active_sessions", &sessions_snapshot)
            .finish_non_exhaustive()
    }
}

impl ComputerState {
    /// Create a new ComputerState, loading the annotation URL from the Computer Agent's config.
    ///
    /// # Arguments
    /// * `agents` - The agent registry to look up the Computer Agent's config.
    ///
    /// The backend will be initialized with the enigo implementation.
    /// If enigo fails to initialize, tools will return errors at runtime.
    pub fn new(
        agents: &AgentRegistry,
        _platform_auth: SharedPlatformAuth,
        platform_config: SharedPlatformConfig,
    ) -> Self {
        // The user-facing switch lives in settings (`computerHumanLike`,
        // default true). AGENT.md does not carry it, so reading the agent
        // config here always yielded `false` and silently disabled human-like
        // mouse movement no matter what the UI showed.
        let human_like_default =
            crate::platform_config::effective_settings_global().computer_human_like;
        let pipeline_config = ComputerModelConfig::from_agent_registry(agents);
        Self::with_config(human_like_default, pipeline_config, Some(platform_config))
    }

    /// Test convenience constructor with default pipeline config.
    pub fn default_for_test() -> Self {
        Self::with_config(false, ComputerModelConfig::default(), None)
    }

    pub fn with_config(
        human_like_default: bool,
        pipeline_config: ComputerModelConfig,
        platform_config: Option<SharedPlatformConfig>,
    ) -> Self {
        #[cfg(feature = "computer")]
        let executor = match EnigoBackend::new() {
            Ok(backend) => Arc::new(Mutex::new(ActionExecutor::new(Box::new(backend)))),
            Err(err) => {
                log::warn!(
                    "Failed to create enigo backend, computer tools will be unavailable: {}",
                    err
                );
                Arc::new(Mutex::new(ActionExecutor::new(Box::new(FallbackBackend))))
            }
        };
        #[cfg(not(feature = "computer"))]
        let executor = {
            log::debug!("computer feature disabled: desktop input backend unavailable");
            Arc::new(Mutex::new(ActionExecutor::new(Box::new(FallbackBackend))))
        };
        let control: Arc<dyn ComputerControl> =
            Arc::new(LocalControl::new(executor.clone(), human_like_default));
        Self {
            executor,
            control,
            human_like_default,
            pipeline_config,
            platform_config,
            sessions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns true when the tier runtime has flagged that the task is exhausted
    /// (repetition_count reached GIVE_UP_THRESHOLD) and the outer loop should exit.
    pub fn should_give_up(&self, conversation_id: &str) -> bool {
        let session = self.get_or_create_session(conversation_id);
        let g = session.lock().unwrap().runtime.should_give_up;
        g
    }

    /// Clears give-up and stuck-loop state when the user sends new guidance.
    ///
    /// A new user turn is a fresh start: the previous turn's post-action frame
    /// must not be reused by this turn's first `[CUR_SCREEN]`.
    pub fn reset_for_new_user_guidance(&self, conversation_id: &str) {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.runtime.reset_for_new_user_guidance();
        s.pipeline.cached_capture = None;
        s.pipeline.cached_capture_origin = PipelineCaptureOrigin::RoundFrame;
        s.pipeline.cached_capture_at = None;
    }

    /// Per-phase model for host verify pipeline (Verify phase).
    pub fn apply_pipeline_phase_settings(
        &self,
        conversation_id: &str,
        phase: PipelineLlmPhase,
        settings: &crate::models::ModelSettings,
    ) -> crate::models::ModelSettings {
        let cfg = self.effective_pipeline_config();
        let model = cfg.pipeline_llm.model_for_phase(phase).trim().to_string();
        let provider = cfg.pipeline_llm.provider_for_phase(phase).trim().to_string();
        let mut s = settings.clone();
        // 空模型 = 跟随本轮主模型：不能把 settings.model 覆盖成空串，否则
        // verify 会带着空模型名请求（HTTP 400），并伪装成「校验跳过」。
        // 只有阶段自己配了模型时才覆盖模型，并同时套用它的 provider；
        // 模型为空时 provider 也沿用本轮，避免拿主模型去请求别的服务商。
        if !model.is_empty() {
            s.model = model;
            if !provider.is_empty() {
                s.active_provider_id = provider;
            }
        }
        // Decision keeps the round thinking that the shared session-model path
        // already applied from `agentModeLlm[agentId][mode]`; Position / Verify /
        // Locate override it with their own budget (0 = thinking off).
        if !matches!(phase, PipelineLlmPhase::Decision) {
            self.apply_pipeline_thinking(phase, &mut s);
        }
        if crate::logging::internal_runtime_log_enabled() {
            log::debug!(
                "computer_pipeline_llm: conversation_id={conversation_id} phase={} provider={} model={} \
                 enable_thinking={:?} thinking_budget={:?}",
                phase.label(),
                s.active_provider_id,
                s.model,
                s.round_enable_thinking,
                s.round_thinking_budget
            );
        }
        s
    }

    /// Apply one phase's thinking intensity onto this round's settings.
    ///
    /// `off` locks thinking off; an absent value leaves the round unlocked so
    /// provider / model defaults apply. Verify and Locate default to `off`.
    pub fn apply_pipeline_thinking(
        &self,
        phase: PipelineLlmPhase,
        s: &mut crate::models::ModelSettings,
    ) {
        let cfg = self.effective_pipeline_config();
        crate::thinking_strategy::apply_thinking_intensity_to_round(
            s,
            cfg.pipeline_llm
                .thinking_intensity_for_phase(phase)
                .as_deref(),
        );
    }

    /// Retrieve or create the session for a conversation, updating last_active_at and evicting if needed.
    /// Eviction priority: ended → cancelled → least recently active among active sessions.
    fn get_or_create_session(&self, conversation_id: &str) -> Arc<Mutex<ComputerSession>> {
        let mut sessions = self.sessions.write().unwrap_or_else(|e| {
            log::warn!("sessions map RwLock poisoned; recovering");
            e.into_inner()
        });

        if let Some(entry) = sessions.get(conversation_id) {
            let mut session = entry.lock().unwrap();
            session.last_active_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            if session.status == SessionStatus::Active {
                // already active, just return
            }
            return Arc::clone(entry);
        }

        // Evict if at capacity: first ended, then cancelled, then LRU among active
        while sessions.len() >= MAX_SESSIONS {
            // Phase 1: remove any Ended session
            let ended_id = sessions
                .iter()
                .find(|(_, s)| s.lock().unwrap().status == SessionStatus::Ended)
                .map(|(id, _)| id.clone());
            if let Some(id) = ended_id {
                sessions.remove(&id);
                continue;
            }
            // Phase 2: remove any Cancelled session
            let cancelled_id = sessions
                .iter()
                .find(|(_, s)| s.lock().unwrap().status == SessionStatus::Cancelled)
                .map(|(id, _)| id.clone());
            if let Some(id) = cancelled_id {
                sessions.remove(&id);
                continue;
            }
            // Phase 3: remove least recently active among Active sessions
            let lru_id = sessions
                .iter()
                .filter(|(_, s)| s.lock().unwrap().status == SessionStatus::Active)
                .min_by_key(|(_, s)| s.lock().unwrap().last_active_at)
                .map(|(id, _)| id.clone());
            if let Some(id) = lru_id {
                sessions.remove(&id);
            } else {
                // No active sessions but map still full (shouldn't happen), just break
                break;
            }
        }

        let session = Arc::new(Mutex::new(ComputerSession::new()));
        sessions.insert(conversation_id.to_string(), Arc::clone(&session));
        session
    }

    /// Mark the session for `conversation_id` as ended (conversation finished normally).
    pub fn mark_ended(&self, conversation_id: &str) {
        let session = self.get_or_create_session(conversation_id);
        session.lock().unwrap().status = SessionStatus::Ended;
    }

    /// Mark the session for `conversation_id` as cancelled (conversation aborted).
    pub fn mark_cancelled(&self, conversation_id: &str) {
        let session = self.get_or_create_session(conversation_id);
        session.lock().unwrap().status = SessionStatus::Cancelled;
        // A cancelled run may have left MOUSE_DOWN / KEY_DOWN unpaired; release
        // them now or every later click becomes a modified click.
        if let Ok(exec) = self.executor.lock() {
            let _ = exec.release_stranded_input();
        }
    }

    /// Set the selected monitor id for a conversation (Computer agent).
    ///
    /// `monitor_id = None` resets to auto mode (monitor under cursor).
    pub fn set_conversation_monitor(&self, conversation_id: &str, monitor_id: Option<String>) {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        let prev = s.selected_monitor.clone();
        s.selected_monitor = monitor_id.clone();
        s.monitor_selection_done = true;
        if prev.as_deref() != monitor_id.as_deref() {
            // 换屏必须作废已缓存的帧。`[CUR_SCREEN]` 会复用 pipeline 缓存（最长 120s），
            // 不清理的话模型切到 3 号屏、下一轮拿到的还是 1 号屏的画面，于是反复
            // 调 `use_screen` —— 每次宿主都答「已经在这块屏了」，看起来像切换无效。
            s.pipeline.cached_capture = None;
            s.pipeline.cached_capture_origin = PipelineCaptureOrigin::RoundFrame;
            s.pipeline.cached_capture_at = None;
            s.last_capture = None;
            s.last_capture_pointer = None;
            log::info!(
                "computer monitor: conversation_id={conversation_id} {} -> {} (capture cache dropped)",
                prev.as_deref().unwrap_or("(none)"),
                monitor_id.as_deref().unwrap_or("(auto/cursor)")
            );
        }
    }

    pub fn is_monitor_selection_done(&self, conversation_id: &str) -> bool {
        let session = self.get_or_create_session(conversation_id);
        let done = session.lock().unwrap().monitor_selection_done;
        done
    }

    /// Current capture monitor id for a conversation (`None` = follow cursor).
    pub fn conversation_monitor_id(&self, conversation_id: &str) -> Option<String> {
        self.selected_monitor_id_for_conversation(conversation_id)
    }

    fn selected_monitor_id_for_conversation(&self, conversation_id: &str) -> Option<String> {
        let session = self.get_or_create_session(conversation_id);
        let s = session.lock().unwrap();
        s.selected_monitor.clone()
    }

    /// Run annotation + vision refresh for an already-captured desktop JPEG (integration tests, tooling).
    ///
    /// Stores this capture’s marked JPEG. The next turn reuses those bytes as the before frame.
    pub async fn apply_screen_capture(
        &self,
        conversation_id: &str,
        screen_capture: &[u8],
        monitor: screen::MonitorInfo,
        monitor_id: &str,
        capture_px: (u32, u32),
        global_pointer: (i32, i32),
        global_caret: Option<(i32, i32)>,
    ) -> anyhow::Result<ScreenCaptureResult> {
        let t_total = Instant::now();

        let session = self.get_or_create_session(conversation_id);

        let t = Instant::now();
        {
            let session_guard = session.lock().unwrap();
            let mut vs = session_guard.vision_state.lock().unwrap();
            vs.set_screen_bbox(monitor);
            vs.set_coordinate_system(CoordinateSystem::Pixel);
        }
        let vision_ms = t.elapsed().as_secs_f64() * 1000.0;

        let t = Instant::now();
        let pack =
            build_vision_overlay_pack(screen_capture, &monitor, global_pointer, global_caret)
                .map_err(|e| anyhow::anyhow!(e))?;
        let overlay_ms = t.elapsed().as_secs_f64() * 1000.0;

        {
            let mut session = session.lock().unwrap();
            session.current_turn_capture_px = Some(capture_px);
            session.last_capture = Some((pack.screenshot_jpeg.clone(), monitor));
            session.last_capture_pointer = Some(global_pointer);
        }

        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        log::info!(
            "apply_screen_capture: input={} out={} | vision_state {:.1}ms, overlay {:.1}ms, total {:.1}ms ({}x{} px)",
            screen::format_data_size_bytes(screen_capture.len()),
            screen::format_data_size_bytes(pack.screenshot_jpeg.len()),
            vision_ms,
            overlay_ms,
            total_ms,
            capture_px.0,
            capture_px.1
        );

        if capture_px != (monitor.width as u32, monitor.height as u32) {
            log::warn!(
                "apply_screen_capture: image {capture_px:?} != monitor logical {}x{} — \
                 bbox is reported in image pixels, clicks resolve in monitor space; \
                 these must agree",
                monitor.width,
                monitor.height
            );
        }
        Ok(ScreenCaptureResult {
            raw_unmarked_jpeg: screen_capture.to_vec(),
            screenshot_jpeg: pack.screenshot_jpeg,
            monitor,
            monitor_id: monitor_id.to_string(),
            capture_px,
        })
    }

    /// 容器桌面的一帧：截图 + 虚拟屏尺寸 + 指针位置。
    pub fn capture_container_frame(
        env: std::sync::Arc<dyn crate::env::Environment>,
    ) -> anyhow::Result<ContainerFrame> {
        use crate::agents::computer::control::{ComputerControl, SandboxControl};
        let control = SandboxControl::new(env);
        let (width, height) = control.screen_size()?;
        let jpeg = control.screenshot()?;
        let pointer = control.cursor_position().unwrap_or((0, 0));
        Ok(ContainerFrame {
            jpeg,
            width,
            height,
            pointer,
        })
    }

    /// Capture the display under the cursor, call the annotation service, and refresh state for this session.
    ///
    /// Returns the capture result and an optional refreshed monitor id when a stale selection was recovered.
    pub async fn capture_screen(
        &self,
        conversation_id: &str,
    ) -> anyhow::Result<(ScreenCaptureResult, Option<String>)> {
        let t_total = Instant::now();

        // 桌面由执行环境提供时（容器 / 远程沙箱），截图必须来自那块桌面。
        // 宿主截图 + 沙箱点击 = 模型看的是你的 Mac、点的是沙箱，坐标能对上但内容对不上。
        //
        // local 档位不算：`capabilities().desktop` 对 LocalEnv 也是 true（"这台机器有
        // 桌面"），但宿主桌面要走下面的 `screen::` 分支——SandboxControl 只会
        // xdotool / import，在宿主上跑不起来。
        let env = crate::env::session_env::env_for_conversation(conversation_id)
            // 没有环境缓存时先按宿主判断，真正是否允许宿主截屏由下方的准入判定决定
            // （远程部署下无记录直接拒绝；standalone 才视为宿主桌面）。
            // 不能用 `effective_env()`：沙箱部署下未绑定会拿到 `DeniedEnv`，
            // 把「没绑定」伪装成「没有桌面」。
            .unwrap_or_else(crate::env::host_env);
        if env.kind() != crate::env::EnvKind::Local && env.capabilities().desktop {
            use crate::agents::computer::control::{ComputerControl, SandboxControl};
            // 容器只有一个虚拟屏：清掉宿主显示器选择。
            // 不清的话 `ensure_pipeline_capture` 会拿 "1" 和 "container:desktop" 比对，
            // 每轮都判成"选中的屏变了"，缓存永远不命中、每轮白重抓一次。
            self.set_conversation_monitor(conversation_id, None);
            let t = Instant::now();
            let control = SandboxControl::new(env);
            let (width, height) = control.screen_size()?;
            let jpeg = control.screenshot()?;
            let pointer = control.cursor_position().unwrap_or((0, 0));
            let out = self
                .apply_screen_capture(
                    conversation_id,
                    &jpeg,
                    screen::MonitorInfo::new(0, 0, width as i32, height as i32),
                    crate::agents::computer::control::sandbox::CONTAINER_DISPLAY_ID,
                    (width, height),
                    pointer,
                    None,
                )
                .await?;
            log::info!(
                "capture_screen: 容器桌面 {}x{} jpeg={} ({:.1}ms)",
                width,
                height,
                screen::format_data_size_bytes(jpeg.len()),
                t.elapsed().as_secs_f64() * 1000.0
            );
            return Ok((out, None));
        }

        // 走到宿主截屏：只有 local 会话（或 standalone 无记录）才允许。
        // headless 等沙箱会话没有桌面，截到的宿主屏幕不属于它，必须拒绝。
        crate::env::ensure_host_execution_allowed(conversation_id, "屏幕截图")?;
        crate::agents::computer::control::require_host_display(&format!(
            "capture_screen conversation_id={conversation_id}"
        ))?;
        let t = Instant::now();
        let monitor_id = self.selected_monitor_id_for_conversation(conversation_id);
        log::info!(
            "capture_screen: using monitor_id={} conversation_id={conversation_id}",
            monitor_id.as_deref().unwrap_or("(cursor/auto)")
        );
        let plan = tokio::task::spawn_blocking(move || {
            screen::screenshot_for_selection(monitor_id.as_deref())
        })
        .await
        .map_err(|e| anyhow::anyhow!("screenshot task join: {e}"))??;
        let shot = plan.packet;
        if let Some(ref new_id) = plan.refreshed_monitor_id {
            self.set_conversation_monitor(conversation_id, Some(new_id.clone()));
            log::info!(
                "capture_screen: monitor id refreshed conversation_id={conversation_id} new_id={new_id} kind={:?}",
                plan.resolve_kind
            );
        }
        let screen_ms = t.elapsed().as_secs_f64() * 1000.0;

        let out = self
            .apply_screen_capture(
                conversation_id,
                &shot.jpeg,
                shot.monitor,
                &shot.monitor_id,
                shot.capture_px,
                shot.global_pointer,
                shot.global_caret,
            )
            .await?;

        log::info!(
            "capture_screen: jpeg={} ({}x{} px) screenshot {:.1}ms, total_with_pipeline {:.1}ms",
            screen::format_data_size_bytes(shot.jpeg.len()),
            shot.capture_px.0,
            shot.capture_px.1,
            screen_ms,
            t_total.elapsed().as_secs_f64() * 1000.0
        );

        Ok((out, plan.refreshed_monitor_id))
    }

    /// Latest screenshot (PNG bytes already shown to the model) for the given conversation, if any.
    pub fn cached_capture_for_conversation(
        &self,
        conversation_id: &str,
    ) -> Option<(Vec<u8>, screen::MonitorInfo)> {
        let session = self.get_or_create_session(conversation_id);
        let s = session.lock().unwrap();
        s.last_capture.clone()
    }

    /// 最后一次截图时指针的全局坐标（图上十字星就画在这里），没有截过图为 `None`。
    pub fn last_capture_pointer_for_conversation(
        &self,
        conversation_id: &str,
    ) -> Option<(i32, i32)> {
        let session = self.get_or_create_session(conversation_id);
        let s = session.lock().unwrap();
        s.last_capture_pointer
    }

    /// 这个会话的桌面有几块屏、编号是什么。
    ///
    /// **唯一的取法**：`[CUR_SCREEN]` 前导、`use_screen` 都从这里拿，不许直接问
    /// `xcap`。容器会话返回容器自己的那一块虚拟屏，宿主会话返回宿主的显示器。
    pub fn desktop_monitors_for_conversation(
        &self,
        conversation_id: &str,
    ) -> anyhow::Result<Vec<crate::models::ComputerMonitor>> {
        crate::agents::computer::control::control_for_conversation(&self.control, conversation_id)?
            .monitors()
    }

    /// 这个会话的桌面指针位置（容器内光标 / 宿主光标）。
    ///
    /// verify 帧上的十字标记、`[CUR_SCREEN]` 文案里的坐标都取自这里；直接读宿主
    /// 光标会在容器截图上画出一个属于另一台机器的位置。
    ///
    /// 读不到就是 `None`（文案里不提十字星，也不编坐标），不回落宿主。
    pub fn desktop_pointer_for_conversation(&self, conversation_id: &str) -> Option<(i32, i32)> {
        crate::agents::computer::control::control_for_conversation(&self.control, conversation_id)
            .ok()
            .and_then(|control| control.cursor_position().ok())
    }

    /// Get a reference to the vision state for a specific conversation.
    pub fn vision_state_for_conversation(&self, conversation_id: &str) -> Arc<Mutex<VisionState>> {
        let session = self.get_or_create_session(conversation_id);
        let guard = session.lock().unwrap();
        Arc::clone(&guard.vision_state)
    }

    /// Log a desktop tool invocation for the conversation's [Recent desktop tool calls] snippet.
    pub fn record_desktop_tool_if_applicable(
        &self,
        conversation_id: &str,
        tool_name: &str,
        args: &serde_json::Value,
        failure_note: Option<&str>,
    ) {
        if !is_desktop_vision_log_tool(tool_name) {
            return;
        }
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        let entry = DesktopToolEntry {
            tool_name: tool_name.to_string(),
            arguments: args.clone(),
            failure_note: failure_note.map(str::to_string),
        };
        s.desktop_log.push(entry);
        if s.desktop_log.len() > MAX_RECENT_DESKTOP_TOOLS {
            s.desktop_log.remove(0);
        }
        let vision = s.vision_state.lock().unwrap();
        if let Some(mut record) = normalize_tool_record(tool_name, args, &vision) {
            drop(vision);
            if let Some(note) = failure_note.map(str::trim).filter(|n| !n.is_empty()) {
                record.extra_args_hint = Some(format!("FAILED: {note}"));
            }
            s.runtime.last_executed_goal = Some(record.goal.clone());
            s.runtime.push_action(record);
        }
    }

    /// Build [Recent desktop tool calls] for `[CUR_SCREEN]`.
    pub fn recent_actions_prompt_block(&self, conversation_id: &str) -> Option<String> {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.runtime.auto_close_stale_open_rows();
        format_history_block(s.runtime.history(), s.runtime.give_up_reference())
    }

    /// Legacy hook after assistant round — verify is applied by host pipeline post-execute.
    pub fn on_assistant_round_complete(
        &self,
        _conversation_id: &str,
        _thoughts: Option<&str>,
        _tool_calls: Option<&[ToolCall]>,
    ) {
    }

    /// Reuse the current round's frame, or capture once when none exists.
    ///
    /// Used for verify's before frame and `locate_element`: both must judge the
    /// exact frame `[CUR_SCREEN]` showed the model this round. An `ActionAfter`
    /// frame is not accepted here — only `[CUR_SCREEN]` may consume it (and
    /// downgrades it to `RoundFrame` first).
    pub async fn ensure_pipeline_capture(
        &self,
        conversation_id: &str,
    ) -> anyhow::Result<ScreenCaptureResult> {
        {
            let session = self.get_or_create_session(conversation_id);
            let s = session.lock().unwrap();
            if s.pipeline.cached_capture_origin == PipelineCaptureOrigin::RoundFrame {
                if let Some(cap) = s.pipeline.cached_capture.clone() {
                    log::info!(
                        "pipeline capture: reuse current-round frame conversation_id={conversation_id} bytes={}",
                        cap.screenshot_jpeg.len()
                    );
                    return Ok(cap);
                }
            }
        }
        log::info!("pipeline capture: fresh OS screenshot conversation_id={conversation_id}");
        let (cap, _) = self.capture_screen(conversation_id).await?;
        self.store_round_capture(conversation_id, cap.clone());
        Ok(cap)
    }

    /// Store the frame currently shown to the model this round.
    ///
    /// Never eligible for reuse by the next round's `[CUR_SCREEN]`.
    pub fn store_round_capture(&self, conversation_id: &str, cap: ScreenCaptureResult) {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.pipeline.cached_capture = Some(cap);
        s.pipeline.cached_capture_origin = PipelineCaptureOrigin::RoundFrame;
        s.pipeline.cached_capture_at = None;
    }

    /// Store the post-action frame captured after a desktop action.
    ///
    /// Only the next round's `[CUR_SCREEN]` may reuse this frame, once; reading
    /// it downgrades the slot to `RoundFrame` so it cannot be reused again.
    pub fn store_action_after_capture(&self, conversation_id: &str, cap: ScreenCaptureResult) {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.pipeline.cached_capture = Some(cap);
        s.pipeline.cached_capture_origin = PipelineCaptureOrigin::ActionAfter;
        s.pipeline.cached_capture_at = Some(std::time::Instant::now());
    }

    /// Take the previous round's action-after frame for `[CUR_SCREEN]`, once.
    ///
    /// Returns `Some` only when the slot holds an `ActionAfter` frame younger
    /// than `max_age` from the current monitor. On hit the slot is downgraded
    /// to `RoundFrame` (the frame stays available to this round's verify
    /// before/locate) and the timestamp is not refreshed.
    pub fn take_action_after_capture(
        &self,
        conversation_id: &str,
        max_age: std::time::Duration,
    ) -> Option<ScreenCaptureResult> {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        if s.pipeline.cached_capture_origin != PipelineCaptureOrigin::ActionAfter {
            return None;
        }
        let stored_at = s.pipeline.cached_capture_at?;
        let age = stored_at.elapsed();
        let cap = s.pipeline.cached_capture.clone()?;
        if age > max_age {
            log::info!(
                "pipeline capture: cached action-after frame too old ({age:?} > {max_age:?}) — recapture"
            );
            return None;
        }
        // 帧必须来自当前选中的那块屏。选择刚变、缓存还没清（或清之前的老路径）时，
        // 复用会喂给模型另一块屏的画面，它就会一直要求换屏。
        if let Some(selected) = s.selected_monitor.as_deref() {
            if !selected.trim().is_empty() && cap.monitor_id.trim() != selected.trim() {
                log::info!(
                    "pipeline capture: cached action-after frame is display {} but selection is {selected} — recapture",
                    cap.monitor_id
                );
                return None;
            }
        }
        s.pipeline.cached_capture_origin = PipelineCaptureOrigin::RoundFrame;
        log::info!(
            "pipeline capture: reuse action-after frame for [CUR_SCREEN] bytes={} age={age:?}",
            cap.screenshot_jpeg.len()
        );
        Some(cap)
    }

    pub fn pipeline_context_fields(
        &self,
        conversation_id: &str,
    ) -> (Option<String>, Option<VerifyConclusion>) {
        let session = self.get_or_create_session(conversation_id);
        let s = session.lock().unwrap();
        (
            s.pipeline.last_operation_summary.clone(),
            s.pipeline.last_verify.clone(),
        )
    }

    /// Drop the cached conclusion before a round's verify runs.
    ///
    /// The post-execute card update reads `last_verify`. When this round's verify
    /// is **skipped** — grounding failed, nothing was clicked — the slot still
    /// holds the previous round's conclusion, and that stale verdict gets stamped
    /// onto the new cards. Observed: six consecutive steps all showed the same
    /// `Verify: pass` text from a click seven minutes earlier, so every card read
    /// as a success while nothing had actually been executed.
    pub fn clear_pipeline_last_verify(&self, conversation_id: &str) {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.pipeline.last_verify = None;
    }

    pub fn apply_pipeline_verify_result(
        &self,
        conversation_id: &str,
        conclusion: &VerifyConclusion,
    ) {
        let parsed = verify_outcome_for_tier(conclusion);
        let outcome = verify_outcome_struct(conclusion);
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.pipeline.last_verify = Some(conclusion.clone());
        let last_goal = s.runtime.last_executed_goal.clone();
        let filled = s.runtime.backfill_batch_open_verify(outcome);
        let backfilled = filled > 0;
        let host_repetition_count =
            crate::agents::computer::runtime::same_goal_repetition_count_in_history(
                s.runtime.history(),
            );
        let config = self.effective_pipeline_config();
        if backfilled {
            s.runtime.on_round_complete(
                &config,
                Some(&parsed),
                last_goal.as_deref(),
                None,
                host_repetition_count,
            );
            log::info!(
                "computer pipeline: verify applied conversation_id={conversation_id} result={}",
                conclusion.action_result.as_history_str()
            );
        } else {
            log::warn!(
                "computer pipeline: verify not backfilled conversation_id={conversation_id} result={}",
                conclusion.action_result.as_history_str()
            );
        }
    }

    /// Close every open history row as `skipped` when Verify will never run.
    ///
    /// Three paths used to leave a row marked `verifying` forever: grounding
    /// failed (nothing was clicked, so there is nothing to judge), the Verify
    /// LLM errored, and the host has verify disabled. `verifying` reads as
    /// "host still judging", and `communication.md` tells the model not to start
    /// a new desktop tool while it sees that — so one leak locks the agent out of
    /// retrying the very step that failed. `skipped` closes the row honestly:
    /// nobody looked at this one.
    ///
    /// Returns the number of rows closed.
    pub fn apply_pipeline_skipped_verify(&self, conversation_id: &str, reason: &str) -> usize {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.runtime
            .backfill_batch_open_verify(crate::agents::computer::runtime::VerifyOutcome {
                step_result: "skipped".into(),
                cause: Some(reason.to_string()),
            })
    }

    pub fn set_pipeline_last_operation(&self, conversation_id: &str, summary: String) {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.pipeline.last_operation_summary = Some(summary);
    }

    pub fn next_pipeline_round_seq(&self, conversation_id: &str) -> u32 {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.pipeline.pipeline_round_seq += 1;
        // New round → sample numbering restarts at 1, so a sample name always
        // reads `{conv8}_{round}_{msg}` with `msg` counting from the round start.
        s.pipeline.msg_seq = 0;
        s.pipeline.pipeline_round_seq
    }

    /// Next sample number inside the current round (1-based).
    ///
    /// One call per collected episode: a screen dump, a `locate_element` call,
    /// an action verify. Only feeds collected-sample file names — nothing in the
    /// pipeline reads it.
    pub fn next_msg_seq(&self, conversation_id: &str) -> u32 {
        let session = self.get_or_create_session(conversation_id);
        let mut s = session.lock().unwrap();
        s.pipeline.msg_seq += 1;
        s.pipeline.msg_seq
    }

    pub fn current_pipeline_round_seq(&self, conversation_id: &str) -> u32 {
        let session = self.get_or_create_session(conversation_id);
        let s = session.lock().unwrap();
        s.pipeline.pipeline_round_seq
    }

    pub fn tier_history_has_verify_pass(&self, conversation_id: &str) -> bool {
        let session = self.get_or_create_session(conversation_id);
        let s = session.lock().unwrap();
        s.runtime.history().iter().rev().any(|r| {
            r.verify_result
                .as_ref()
                .is_some_and(|v| v.step_result.eq_ignore_ascii_case("pass"))
        })
    }

    pub fn tier_history_has_verify_report(&self, conversation_id: &str) -> bool {
        let session = self.get_or_create_session(conversation_id);
        let s = session.lock().unwrap();
        s.runtime.history().iter().rev().any(|r| {
            r.verify_result.as_ref().is_some_and(|v| {
                let step = v.step_result.as_str();
                step != "skipped" && step != "pending"
            })
        })
    }

    pub fn locked_goal_dynamic_block(&self, conversation_id: &str) -> Option<String> {
        let session = self.get_or_create_session(conversation_id);
        let block = session.lock().unwrap().runtime.locked_goal_dynamic_block();
        block
    }

    pub fn locked_goal_label(&self, conversation_id: &str) -> Option<String> {
        let session = self.get_or_create_session(conversation_id);
        let guard = session.lock().unwrap();
        guard.runtime.locked_goal_label().map(str::to_string)
    }
}

/// Placeholder backend when enigo fails to initialize.
struct FallbackBackend;

impl actions::ActionBackend for FallbackBackend {
    fn click(&self) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn double_click(&self) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn right_click(&self) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn move_to_with_profile(
        &self,
        _x: i32,
        _y: i32,
        _profile: MouseMoveProfile,
    ) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn scroll(&self, _lines: i32) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn type_text(&self, _text: &str) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn hotkey(&self, _keys: &[&str]) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn get_position(&self) -> anyhow::Result<(i32, i32)> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn key_phase(
        &self,
        _name: &str,
        _phase: actions::KeyPhase,
    ) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
    fn mouse_phase(
        &self,
        _button: actions::MouseButton,
        _phase: actions::KeyPhase,
    ) -> anyhow::Result<actions::ActionResult> {
        anyhow::bail!("enigo backend not available; computer actions are disabled")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    fn make_state() -> ComputerState {
        ComputerState::default_for_test()
    }

    /// 容器会话的桌面事实必须来自容器，一次都不许走进宿主截图层。
    ///
    /// `vision::screen` 整体是宿主 OS 层（xcap 枚举 / CGEvent 光标 / osascript），
    /// 容器会话走到那里就是把 Mac 当成容器桌面：显示器编号、十字星位置、截图内容
    /// 全部错位。探针把「有没有走进去」变成可断言的事实。
    #[cfg(feature = "computer")]
    #[test]
    fn container_session_never_touches_host_capture() {
        let _data = crate::test_support::isolate_app_data_dir();
        let cid = "conv-container-desktop-facts";
        crate::agents::computer::tools::test_env::ContainerTestEnv::bind(cid);

        let state = make_state();
        crate::agents::computer::vision::screen::host_capture_probe::reset();

        let monitors = state
            .desktop_monitors_for_conversation(cid)
            .expect("容器会话必须有显示器列表");
        let pointer = state.desktop_pointer_for_conversation(cid);

        let host_calls = crate::agents::computer::vision::screen::host_capture_probe::count();
        crate::env::session_env::release(cid);

        assert_eq!(
            host_calls, 0,
            "容器会话问了宿主截图/显示器/光标层：宿主与容器的事实混在一起了"
        );
        assert_eq!(monitors.len(), 1, "容器只有一块虚拟屏");
        assert_eq!(
            monitors[0].id,
            crate::agents::computer::control::sandbox::CONTAINER_DISPLAY_ID
        );
        assert_eq!(
            pointer,
            Some((412, 233)),
            "十字标记必须画在容器内光标位置"
        );
    }

    /// 校验被跳过时，上一轮的结论不能留在槽位里被盖到本轮卡片上。
    #[test]
    fn clear_pipeline_last_verify_drops_the_previous_round_conclusion() {
        use crate::agents::computer::pipeline::types::{ActionResult, VerifyConclusion};
        let state = make_state();
        let conv = "conv-clear-last-verify";
        state.apply_pipeline_verify_result(
            conv,
            &VerifyConclusion {
                action_result: ActionResult::Pass,
                failure_cause: None,
                step_summary: Some("上一轮：点标题链接触发了跳转".into()),
                scroll: None,
            },
        );
        assert!(state.pipeline_context_fields(conv).1.is_some());

        state.clear_pipeline_last_verify(conv);
        assert!(
            state.pipeline_context_fields(conv).1.is_none(),
            "跳过校验的轮次不能拿到上一轮的结论"
        );
    }

    /// The pipeline cache holds exactly one frame: a round stores its after-frame
    /// and the next round reads it back as the before frame.
    ///
    /// This is the only test for that round-trip. An integration-test copy in
    /// `tests/computer_close_loop.rs` used to exist; it went stale when the
    /// before frame moved off `ScreenCaptureResult`, and when rewritten against
    /// the cache API it hung on macOS (`take_action_after_capture` returned once,
    /// then blocked on the second call inside an integration-test binary). This
    /// unit test exercises the same functions and finishes in a fraction of a
    /// second, so the integration copy was removed rather than kept as a hang.
    /// 定位阶段：配置了强度就用，默认 `off` 表示关闭。
    #[test]
    fn locate_phase_applies_configured_thinking_intensity() {
        let mut state = make_state();
        state.pipeline_config.pipeline_llm.thinking_intensity_locate = Some("high".into());
        let mut s = crate::models::ModelSettings::default();
        state.apply_pipeline_thinking(PipelineLlmPhase::Locate, &mut s);
        assert!(s.round_thinking_locked);
        assert_eq!(s.round_enable_thinking, Some(true));
        // `high` maps to the same 4096 a provider that speaks budgets expects.
        assert_eq!(s.round_thinking_budget, Some(4096));
        assert_eq!(s.round_thinking_intensity.as_deref(), Some("high"));

        let state = make_state();
        let mut s = crate::models::ModelSettings::default();
        state.apply_pipeline_thinking(PipelineLlmPhase::Locate, &mut s);
        assert_eq!(s.round_enable_thinking, Some(false));
        assert_eq!(s.round_thinking_budget, None);
        assert_eq!(s.round_thinking_intensity.as_deref(), Some("off"));
    }

    /// Verify 未单独配模型时必须跟随本轮主模型；旧实现会把 model 覆盖成空串，
    /// 请求直接 400，然后被记成「verify skipped」。
    #[test]
    fn verify_phase_empty_model_inherits_main_model() {
        let state = make_state();
        let main = crate::models::ModelSettings {
            model: "deepseek-flash".into(),
            active_provider_id: "deepseek".into(),
            ..Default::default()
        };

        let got = state.apply_pipeline_phase_settings(
            "conv-verify-inherit",
            PipelineLlmPhase::Verify,
            &main,
        );
        assert_eq!(got.model, "deepseek-flash");
        assert_eq!(got.active_provider_id, "deepseek");
        // 默认 verify 思考强度为 off：即使模型跟随主模型，也要显式锁关思考。
        assert!(got.round_thinking_locked);
        assert_eq!(got.round_enable_thinking, Some(false));
        assert_eq!(got.round_thinking_intensity.as_deref(), Some("off"));
    }

    #[test]
    fn verify_phase_configured_model_overrides_main_model() {
        let mut state = make_state();
        state.pipeline_config.pipeline_llm.model_verify = "qwen3.7-flash".into();
        state.pipeline_config.pipeline_llm.provider_verify = "qwen".into();
        let main = crate::models::ModelSettings {
            model: "deepseek-flash".into(),
            active_provider_id: "deepseek".into(),
            ..Default::default()
        };

        let got = state.apply_pipeline_phase_settings(
            "conv-verify-own",
            PipelineLlmPhase::Verify,
            &main,
        );
        assert_eq!(got.model, "qwen3.7-flash");
        assert_eq!(got.active_provider_id, "qwen");
    }

    #[test]
    fn ensure_pipeline_capture_reuses_round_frame() {
        let state = make_state();
        let cap = ScreenCaptureResult {
            raw_unmarked_jpeg: vec![7],
            screenshot_jpeg: vec![9, 9, 9],
            monitor: screen::MonitorInfo::new(0, 0, 100, 100),
            monitor_id: "xcap:0,0".into(),
            capture_px: (100, 100),
        };
        state.store_round_capture("reuse", cap);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let got = rt
            .block_on(state.ensure_pipeline_capture("reuse"))
            .expect("reuse");
        assert_eq!(got.screenshot_jpeg, vec![9, 9, 9]);
    }

    #[test]
    fn action_after_capture_is_reusable_once_within_age() {
        let state = make_state();
        let cap = ScreenCaptureResult {
            raw_unmarked_jpeg: vec![1],
            screenshot_jpeg: vec![9, 9, 9],
            monitor: screen::MonitorInfo::new(0, 0, 100, 100),
            monitor_id: "xcap:0,0".into(),
            capture_px: (100, 100),
        };
        state.store_action_after_capture("fresh", cap);

        let stored_at = state
            .get_or_create_session("fresh")
            .lock()
            .unwrap()
            .pipeline
            .cached_capture_at;
        let got = state
            .take_action_after_capture("fresh", Duration::from_secs(120))
            .expect("action-after frame is young enough");
        assert_eq!(got.screenshot_jpeg, vec![9, 9, 9]);
        let after_take_at = state
            .get_or_create_session("fresh")
            .lock()
            .unwrap()
            .pipeline
            .cached_capture_at;
        assert_eq!(stored_at, after_take_at, "reuse must not refresh the timestamp");
        assert!(
            state
                .take_action_after_capture("fresh", Duration::from_secs(120))
                .is_none(),
            "action-after frame must only be reused once"
        );
    }

    #[test]
    fn round_frame_is_not_reused_as_action_after() {
        let state = make_state();
        let cap = ScreenCaptureResult {
            raw_unmarked_jpeg: vec![1],
            screenshot_jpeg: vec![9, 9, 9],
            monitor: screen::MonitorInfo::new(0, 0, 100, 100),
            monitor_id: "xcap:0,0".into(),
            capture_px: (100, 100),
        };
        state.store_round_capture("round", cap);

        assert!(
            state
                .take_action_after_capture("round", Duration::from_secs(120))
                .is_none(),
            "a [CUR_SCREEN] fresh capture must not become next round's reuse cache"
        );
    }

    /// Full round-trip on a real screenshot, with no OS capture anywhere.
    ///
    /// `apply_screen_capture` takes the pixels as an argument, so the whole
    /// pipeline — JPEG decode, pointer overlay, cache store — runs on a fixture
    /// image. That is the shape every pipeline test should have: the only thing
    /// that must never happen under `cargo test` is a live `xcap` grab, and
    /// nothing here can reach one.
    #[test]
    fn real_screenshot_round_trips_through_the_pipeline_cache() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/locate_fixture/fixtures/sudoku.jpg");
        let jpeg = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&jpeg))
            .with_guessed_format()
            .expect("probe")
            .into_dimensions()
            .expect("dimensions");

        let state = make_state();
        let monitor = screen::MonitorInfo::new(0, 0, w as i32, h as i32);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");

        let cap = rt
            .block_on(state.apply_screen_capture(
                "real",
                &jpeg,
                monitor,
                "xcap:0,0",
                (w, h),
                (100, 100),
                None,
            ))
            .expect("pipeline ran on the fixture image");

        // The unmarked copy is the raw input, untouched.
        assert_eq!(
            cap.raw_unmarked_jpeg.as_slice(),
            jpeg.as_slice(),
            "raw_unmarked_jpeg must be the input bytes, not a re-encode"
        );
        assert!(
            !cap.screenshot_jpeg.is_empty(),
            "the overlay pass produced no image"
        );

        state.store_action_after_capture("real", cap.clone());
        let reused = state
            .take_action_after_capture("real", Duration::from_secs(120))
            .expect("action-after frame is fresh");
        assert_eq!(
            reused.screenshot_jpeg.as_slice(),
            cap.screenshot_jpeg.as_slice(),
            "the next round must read back exactly what this round produced"
        );
    }

    /// 换屏必须作废缓存帧：否则下一轮 `[CUR_SCREEN]` 复用的还是上一块屏的画面，
    /// 模型看不到变化就会反复调 `use_screen`（线上就是这样连调 23 次）。
    #[test]
    fn switching_monitor_drops_cached_frame() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/locate_fixture/fixtures/sudoku.jpg");
        let jpeg = std::fs::read(&path).expect("fixture");
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&jpeg))
            .with_guessed_format()
            .expect("probe")
            .into_dimensions()
            .expect("dimensions");
        let state = make_state();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let cap = rt
            .block_on(state.apply_screen_capture(
                "switch",
                &jpeg,
                screen::MonitorInfo::new(0, 0, w as i32, h as i32),
                "1",
                (w, h),
                (10, 10),
                None,
            ))
            .expect("capture");
        state.set_conversation_monitor("switch", Some("1".into()));
        state.store_action_after_capture("switch", cap.clone());
        assert!(
            state
                .take_action_after_capture("switch", Duration::from_secs(120))
                .is_some(),
            "同一块屏内应能复用"
        );

        state.store_action_after_capture("switch", cap);
        state.set_conversation_monitor("switch", Some("3".into()));
        assert!(
            state
                .take_action_after_capture("switch", Duration::from_secs(120))
                .is_none(),
            "换屏后旧帧必须作废"
        );
    }

    /// 缓存帧的显示器与当前选择不一致时，宁可不复用。
    #[test]
    fn cached_frame_from_another_display_is_not_reused() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/locate_fixture/fixtures/sudoku.jpg");
        let jpeg = std::fs::read(&path).expect("fixture");
        let (w, h) = image::ImageReader::new(std::io::Cursor::new(&jpeg))
            .with_guessed_format()
            .expect("probe")
            .into_dimensions()
            .expect("dimensions");
        let state = make_state();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let cap = rt
            .block_on(state.apply_screen_capture(
                "mismatch",
                &jpeg,
                screen::MonitorInfo::new(0, 0, w as i32, h as i32),
                "1",
                (w, h),
                (10, 10),
                None,
            ))
            .expect("capture");
        state.set_conversation_monitor("mismatch", Some("1".into()));
        state.store_action_after_capture("mismatch", cap);
        // 直接把选择改掉但不走 set（模拟外部写入）
        {
            let session = state.get_or_create_session("mismatch");
            session.lock().unwrap().selected_monitor = Some("3".into());
        }
        assert!(
            state
                .take_action_after_capture("mismatch", Duration::from_secs(120))
                .is_none(),
            "别的屏的帧不能复用"
        );
    }

    #[test]
    fn take_action_after_capture_rejects_stale_frame() {
        let state = make_state();
        let cap = ScreenCaptureResult {
            raw_unmarked_jpeg: vec![1],
            screenshot_jpeg: vec![9, 9, 9],
            monitor: screen::MonitorInfo::new(0, 0, 100, 100),
            monitor_id: "xcap:0,0".into(),
            capture_px: (100, 100),
        };
        state.store_action_after_capture("stale", cap);

        // Zero max age: any elapsed time is already too old.
        assert!(
            state
                .take_action_after_capture("stale", Duration::from_millis(0))
                .is_none(),
            "a frame past its max age must not be reused"
        );
    }

    #[test]
    fn take_action_after_capture_none_without_store() {
        let state = make_state();
        assert!(
            state
                .take_action_after_capture("empty", Duration::from_secs(120))
                .is_none(),
            "no stored frame means the caller must capture"
        );
    }

    #[test]
    fn take_action_after_capture_downgrades_to_round_frame() {
        let state = make_state();
        let cap = ScreenCaptureResult {
            raw_unmarked_jpeg: vec![1],
            screenshot_jpeg: vec![9, 9, 9],
            monitor: screen::MonitorInfo::new(0, 0, 100, 100),
            monitor_id: "xcap:0,0".into(),
            capture_px: (100, 100),
        };
        state.store_action_after_capture("keep", cap);

        // [CUR_SCREEN] takes it, then verify's `ensure_pipeline_capture` needs the
        // same frame as its before image — so taking must keep the frame as the
        // current round's frame, while making it ineligible for another reuse.
        assert!(state
            .take_action_after_capture("keep", Duration::from_secs(120))
            .is_some());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let got = rt
            .block_on(state.ensure_pipeline_capture("keep"))
            .expect("verify before frame");
        assert_eq!(got.screenshot_jpeg, vec![9, 9, 9]);
        assert!(
            state
                .take_action_after_capture("keep", Duration::from_secs(120))
                .is_none(),
            "a downgraded round frame must not be reused again"
        );
    }

    #[test]
    fn reset_for_new_user_guidance_clears_action_after_capture() {
        let state = make_state();
        let cap = ScreenCaptureResult {
            raw_unmarked_jpeg: vec![1],
            screenshot_jpeg: vec![9, 9, 9],
            monitor: screen::MonitorInfo::new(0, 0, 100, 100),
            monitor_id: "xcap:0,0".into(),
            capture_px: (100, 100),
        };
        state.store_action_after_capture("turn", cap);
        state.reset_for_new_user_guidance("turn");
        assert!(
            state
                .take_action_after_capture("turn", Duration::from_secs(120))
                .is_none(),
            "a new user turn must not reuse the previous turn's action-after frame"
        );
    }

    #[test]
    fn session_create_and_reuse() {
        let state = make_state();
        let s1 = state.vision_state_for_conversation("a");
        let s2 = state.vision_state_for_conversation("a");
        assert!(
            Arc::ptr_eq(&s1, &s2),
            "same conversation_id returns same session"
        );
    }

    #[test]
    fn distinct_sessions_are_isolated() {
        let state = make_state();
        let sa = state.vision_state_for_conversation("a");
        let sb = state.vision_state_for_conversation("b");
        assert!(
            !Arc::ptr_eq(&sa, &sb),
            "different conversation_id must yield different sessions"
        );
    }

    #[test]
    fn mark_ended_and_cancelled_status() {
        let state = make_state();
        state.mark_ended("x");
        assert_eq!(
            state.get_or_create_session("x").lock().unwrap().status,
            SessionStatus::Ended
        );

        state.mark_cancelled("y");
        assert_eq!(
            state.get_or_create_session("y").lock().unwrap().status,
            SessionStatus::Cancelled
        );
    }

    #[test]
    fn eviction_prioritises_ended_over_active() {
        let state = make_state();
        // Fill capacity with active sessions
        for i in 0..MAX_SESSIONS {
            state.get_or_create_session(&format!("conv-{}", i));
        }
        // Mark a few as ended
        state.mark_ended("conv-0");
        state.mark_ended("conv-2");
        // Add another session – should evict ended sessions first
        state.get_or_create_session("overflow");
        // Ended sessions may have been evicted; check that at most one ended survived
        let s0 = state.get_or_create_session("conv-0");
        let s2 = state.get_or_create_session("conv-2");
        let ended_before = [&s0, &s2]
            .iter()
            .filter(|s| s.lock().unwrap().status == SessionStatus::Ended)
            .count();
        assert!(
            ended_before <= 1,
            "at most one ended session should survive after evicting ended first"
        );
    }

    #[test]
    fn eviction_fallback_to_lru_for_active() {
        let state = make_state();
        for i in 0..MAX_SESSIONS {
            state.get_or_create_session(&format!("conv-{}", i));
            thread::sleep(Duration::from_millis(5)); // ensure distinct last_active_at
        }
        // conv-0 is oldest; overflow should evict it
        state.get_or_create_session("overflow");
        // conv-0 should be fresh now (recreated)
        let s0 = state.get_or_create_session("conv-0");
        assert_eq!(s0.lock().unwrap().status, SessionStatus::Active);
    }

    #[test]
    fn monitor_per_conversation_isolation() {
        let state = make_state();
        state.set_conversation_monitor("a", Some("m1".into()));
        state.set_conversation_monitor("b", None);
        assert_eq!(
            state
                .get_or_create_session("a")
                .lock()
                .unwrap()
                .selected_monitor
                .as_deref(),
            Some("m1")
        );
        assert!(state
            .get_or_create_session("b")
            .lock()
            .unwrap()
            .selected_monitor
            .is_none());
    }
}
