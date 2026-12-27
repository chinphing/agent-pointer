export type Role = 'system' | 'user' | 'assistant' | 'tool'

/** Unified product thinking intensity ladder (`off | low | medium | high | max`).
 *
 *  Defined here rather than in `lib/thinkingIntensity` so the shared types module
 *  stays dependency-free; the lib re-exports it for callers that also want the
 *  helpers. */
export type ThinkingIntensity = 'off' | 'low' | 'medium' | 'high' | 'max'

export interface WebSearchSourceEntry {
  index: number
  title: string
  url: string
  siteName?: string
}

export type MessageStatus = 'pending' | 'streaming' | 'done' | 'error' | 'cancelled'

export interface ToolCall {
  id: string
  name: string
  arguments: string
  status: 'pending' | 'pending_approval' | 'running' | 'success' | 'failed' | 'rejected'
  result?: string
  error?: string
  durationMs?: number
  riskLevel?: 'low' | 'medium' | 'high'
  terminalOutput?: string
  /** Streaming search answer text (web_search tool). */
  webSearchOutput?: string
  /** Sources ready from first SSE chunk (web_search tool). */
  webSearchSources?: WebSearchSourceEntry[]
  /** UI-only Chinese label from backend (not sent to the LLM). */
  displayLabel?: string
  /** UI-only short parameter summary from backend. */
  displaySummary?: string
  /**
   * UI-only arguments after host-side resolution (e.g. `ask_user` `file` → the
   * loaded card). Persisted so a reload can redraw the card; never sent to the LLM.
   */
  resolvedArguments?: string
  /** Terminal tool is waiting for user input in a modal. */
  waitingForInput?: boolean
  /**
   * Memory-only. The body group (`arguments`, `result`, `terminalOutput`,
   * `webSearchOutput`) was cleared together. Not written to the database.
   */
  bodyEvicted?: boolean
  /**
   * Memory-only +/- for the turn footer after the body is cleared.
   * Not written to the database.
   */
  fileChange?: {
    path: string
    kind: 'edit' | 'write'
    adds: number
    dels: number
  }
}

export const DEFAULT_LEAD_AGENT_ID = 'general'

/** Bundled skills enabled for new users when lead agent is `general`. Keep in sync with pointer-core `DEFAULT_ENABLED_SKILL_IDS`. */
/** @deprecated Runtime uses agentSkillState + agent defaultSkillIds. Kept for docs/sync. */
export const DEFAULT_ENABLED_SKILL_IDS = [
  'find-skills',
  'dev-env-setup',
  'skill-manager',
  'pointer-manager',
  'agent-browser'
] as const

export type ThemePreference = 'light' | 'dark' | 'system'

/** UI language: follow OS, Chinese, or English. Persisted in user_settings.json. */
export type UiLocalePreference = 'system' | 'zh-CN' | 'en'

/** Per-agent chat UI visibility (from AGENT.md `ui` block). */
export interface AgentUiConfig {
  showInComposer?: boolean
  /** Debug: show sidecar tool calls (`verify:*`, `task_board_patch`, etc.). */
  showSidecarToolCalls?: boolean
  /** Debug: show non-sidecar tool calls (real action tools). */
  showNonSidecarToolCalls?: boolean
  showReasoning?: boolean
  showSubAgentTrace?: boolean
  showToolCalls?: boolean
  /** Debug: show full tool result JSON in expanded tool cards. */
  showToolCallResults?: boolean
  hideToolNames?: string[]
  showWorkspacePicker?: boolean
  showComputerMonitorPicker?: boolean
  showTaskBoardPanel?: boolean
  /** Debug: show child task boards under parent board panel. */
  showTaskBoardChildren?: boolean
  /** When true, user may pick this agent in the chat composer (not settings smart mode). */
  userSelectable?: boolean
  /** Label shown in the chat composer agent picker (UI only). */
  composerLabel?: string
  avatar?: string
}

export interface SubAgentToolStats {
  /** file_grep / file_glob / file_list / session_search / memory */
  searchCount: number
  /** file_read */
  readCount: number
  /** file_write / file_edit */
  writeCount?: number
  /** terminal */
  terminalCount?: number
  /** web_search */
  webSearchCount?: number
  /** skill_read / skill_import */
  skillCount?: number
  /** media_understand / image_generate / video_generate */
  mediaCount?: number
  /** job — background job management from inside a sub-agent */
  jobCount?: number
  /** run_subagent — this spawn delegating further (re-delegation) */
  delegateCount?: number
  /** Computer: mouse_* */
  mouseCount?: number
  /** Computer: input_* */
  inputCount?: number
  /** Computer: hotkey, wait, clipboard, etc. */
  otherCount?: number
}

export interface SubAgentSessionUi {
  thoughts?: string
  headline?: string
  toolNamePreview?: string
  responseTextDraft?: string
  reasoning?: string
  rawContent?: string
  contentStreaming?: boolean
  toolCalls?: ToolCall[]
  stats: SubAgentToolStats
  summaryLine?: string
  collapsed: boolean
  userExpanded: boolean
  /**
   * Memory-only. `reasoning` and `thoughts` were cleared together.
   * Not written to the database.
   */
  asideEvicted?: boolean
}

/** Delegated computer task: automate Pointer UI vs external desktop apps. */
export type ComputerOperationTarget = 'self' | 'external'

export interface AgentTrace {
  /** SpawnId (`agentInstanceId`) for new traces. Legacy rows may still use `task:agent`. */
  id: string
  name: string
  role: string
  status: string
  detail?: string
  content?: string
  /** 0 = 顶格（主编排），1 = 委托子 Agent；缺省时 UI 对首条顶格、其余一级缩进 */
  depth?: number
  /** Legacy nested UI session; superseded by scoped child `ChatMessage` rows. Read-only for old data. */
  session?: SubAgentSessionUi
  /** Collapsed summary header (persisted index UI). */
  collapsed?: boolean
  userExpanded?: boolean
  /** Runtime child invocation UUID; v2 SpawnId (same as `id` for new traces). */
  agentInstanceId?: string
  /** Logical task id (v2 explicit; previously parsed from trace id). */
  taskId?: string
  /** Worker agent id (v2 explicit). */
  agentId?: string
  /** `run_subagent` → computer: task goal targets Pointer itself (`self`) or other apps (`external`). */
  computerTarget?: ComputerOperationTarget
  /** Parent assistant `run_subagent` tool-call id; nest the frame under that tool row. */
  parentToolCallId?: string
  /** The `ChatMessage.id` that owns this trace's scoped child messages (for nested sub-agents this differs from the lead anchor). */
  anchorMessageId?: string
  /** Persisted collapsed summary for stub UI when scoped rows are not loaded. */
  summaryLine?: string
  /** Tool-call ids in this spawn; stub search pin after scoped rows are evicted. */
  searchToolCallIds?: string[]
  /** `AgentTrace.id` of the agent instance that spawned this one; absent for lead-spawned (depth 1). */
  parentTraceId?: string
  /** `self` for a self fork, `registered` for a real worker — keeps forks distinguishable. */
  delegation?: 'self' | 'registered'
}

export type AgentProfile =
  | 'general'
  | 'planner'
  | 'coder'
  | 'reviewer'
  | 'writer'
  | 'analyst'
  | 'tool_user'
  | 'computer'
  | 'explore'
  | { custom: string }

export interface AccessPolicy {
  allowTools: string[]
  denyTools: string[]
  /** Legacy; ignored at runtime. Skill boundary is defaultSkillIds + override. */
  allowSkills: string[]
  /** Legacy; ignored at runtime. Skill boundary is defaultSkillIds + override. */
  denySkills: string[]
}

export interface AgentDef {
  id: string
  name: string
  description: string
  role: string
  profile: AgentProfile
  defaultSkillIds: string[]
  accessPolicy: AccessPolicy
  builtin: boolean
  enabled: boolean
  toolNames: string[]
  /** Worker ids this lead may pass to `run_subagent` (AGENT.md frontmatter). */
  allowAgents?: string[]
  source?: string
  /** 插件提供的 agent 归属插件 id（专家插件自带 agent，不进执行智能体选择器）。 */
  pluginId?: string | null
  /** 专家 agent 继承的基础 agent id（general / coder / computer）；基础 agent 无此字段。 */
  baseAgentId?: string
  resourceFiles: string[]
  ui?: AgentUiConfig
}

export interface MessageUiBindings {
  taskBoardAnchor?: boolean
  /**
   * When set, the user bubble shows this instead of full `content`.
   * Full `content` still goes to the LLM.
   */
  bubbleText?: string
  /** Host-generated row kind (e.g. `idle_job_push`). */
  hostKind?: string
  /** 用户发送时引用的技能 id（仅 UI 展示，不回灌模型上下文）。 */
  skillIds?: string[]
}

export type ExcludedReason =
  | 'context_compression'
  | 'task_board_trim'
  | 'planner_ui_shell'

export interface MessageContextState {
  included: boolean
  excludedReason?: ExcludedReason
}

export type MediaAttachmentKind = 'image' | 'document' | 'audio' | 'video' | 'file'

/** User message attachment metadata (wire may include contentBase64). */
export interface MediaAttachment {
  id: string
  kind: MediaAttachmentKind
  mimeType: string
  fileName: string
  sizeBytes: number
  storageRelPath?: string
  /** Absolute local path for assistant reply `MEDIA:` preview in App UI. */
  localAbsPath?: string
  /** Wire-only; stripped before disk persist. */
  contentBase64?: string
  derivedText?: string
  /** OSS HTTPS URL (video attachments uploaded at compose time). */
  remoteUrl?: string
  ossObjectKey?: string
  /** UI-only; stripped before disk persist. */
  previewUrl?: string
}

/** User send held in the outbound FIFO until the current session turn finishes. */
export interface OutboundQueueItem {
  id: string
  content: string
  attachments?: MediaAttachment[]
  skillIds?: string[]
  createdAt: number
}

export type VideoUploadState = 'pending' | 'compressing' | 'uploading' | 'done' | 'error'

export interface MediaModelOverrides {
  image?: AgentModelRef
  audio?: AgentModelRef
  video?: AgentModelRef
  /** Image generation tool (`image_generate`). */
  imageGeneration?: AgentModelRef
  /** Video generation tool (`video_generate`). */
  videoGeneration?: AgentModelRef
}

/** Pending composer attachment (metadata + optional preview URL). */
export interface ComposerAttachment extends MediaAttachment {
  previewUrl?: string
  /** Absolute source path while OSS upload runs (desktop file picker). */
  localSourcePath?: string
  /** Persist/upload progress (images/files and video OSS). */
  uploadState?: VideoUploadState
  uploadProgress?: number
  uploadError?: string
}

/** In-memory composer draft (text + pending attachments); not persisted to disk. */
export interface ComposerDraft {
  text: string
  attachments: ComposerAttachment[]
}

export interface ChatMessage {
  id: string
  role: Role
  content: string
  status: MessageStatus
  createdAt: number
  /** SQLite row position for the current turn-page window (wire-only; absent
   * for streamed/derived messages). Used to keep the paging cursor exact when
   * older in-memory messages are trimmed. */
  position?: number
  toolCalls?: ToolCall[]
  toolCallId?: string
  errorMessage?: string
  /** API `reasoning_content`（深度求索等）；仅「原始输出」调试用，主气泡不展示。 */
  reasoning?: string
  /** JSON `thoughts` from the model response object (last turn). */
  thoughts?: string
  /**
   * Memory-only. `reasoning` and `thoughts` were cleared together.
   * Not written to the database. `content` is never part of this.
   */
  asideEvicted?: boolean
  /** JSON `headline` from the model response object. */
  headline?: string
  /** Streaming preview of `tool_name` before the JSON object is complete. */
  toolNamePreview?: string
  /** Streaming `response` tool `tool_args.text` while JSON is still incomplete. */
  responseTextDraft?: string
  /** True while the current LLM round is actively streaming (false between tool rounds). */
  contentStreaming?: boolean
  rawContent?: string
  /** Concatenated raw outputs from tool invocations in this assistant turn. */
  toolRawOutput?: string
  agentId?: string
  /** Runtime agent launch UUID (one per lead / sub-agent invocation). */
  agentInstanceId?: string
  agentName?: string
  agentTrace?: AgentTrace[]
  /** Capture key `data:captures/...` (older date/conversation/file keys still load). */
  computerRoundScreenRelPath?: string
  /** UI mount hints (e.g. TaskBoard anchor). */
  uiBindings?: MessageUiBindings
  /** Whether this message participates in LLM context. */
  contextState?: MessageContextState
  attachments?: MediaAttachment[]
  /** Parent lead assistant message id (scoped sub-agent transcript rows). */
  anchorMessageId?: string
  /** Stable sub-task trace id; self-forks include a unique instance segment. */
  traceId?: string
  taskId?: string
  spawnDepth?: number
  /**
   * Authoritative AI work span of the turn this row anchors, in ms.
   *
   * Written by the backend when `run_chat` finishes and read from the
   * `messages.turn_elapsed_ms` column on hydrate — never stored in the message
   * payload. Only lead user turn anchors carry it.
   */
  turnElapsedMs?: number
}

export interface Conversation {
  id: string
  title: string
  createdAt: number
  updatedAt: number
  /** Pinned conversations stay above others in sidebar lists. */
  isPinned?: boolean
  messages: ChatMessage[]
  skillIds: string[]
  /** Cumulative tool rounds for single-agent replies (cap in settings). */
  toolRoundsUsed?: number
  /** Selected desktop monitor for Computer agent; empty = auto (monitor under cursor). */
  computerMonitorId?: string
  /** Persisted project that owns this conversation after first-send binding. */
  projectId?: string
  /** Composer-only project choice awaiting first-send binding. */
  pendingProjectId?: string
  /** Per-conversation workspace for coder/file tools (set in composer). */
  workspaceRoot?: string
  /** Per-conversation lead worker. */
  leadAgentId?: string
  /** Per-conversation performance tier override (Composer picker); unset = global default. */
  performanceMode?: PerformanceMode
  /** DB-backed message count (populated on meta-only list load; not present on legacy full-load). */
  messageCount?: number
}

/** Session shell fields for meta-only persistence (P1). */
export type ConversationMetaBase = Pick<
  Conversation,
  | 'id'
  | 'title'
  | 'createdAt'
  | 'updatedAt'
  | 'isPinned'
  | 'skillIds'
  | 'toolRoundsUsed'
  | 'computerMonitorId'
  | 'projectId'
  | 'workspaceRoot'
  | 'leadAgentId'
  | 'performanceMode'
>

/** Result of creating a project; duplicate workspace roots reuse the persisted project. */
export interface ProjectCreationResult {
  project: Project
  reusedExisting: boolean
}

/** A linked git worktree created for one conversation (session-level isolation). */
export interface ManagedWorktree {
  /** Checkout root under `{app_data}/worktrees/<bucket>/<repo>`. */
  root: string
  /** Working directory the conversation should use. */
  cwd: string
  /** Main checkout that owns the shared git directory. */
  sourceRoot: string
  sourceCwd: string
  headSha: string
  /** `null` means detached HEAD (the default for managed worktrees). */
  branch: string | null
  /** Ref requested at creation (`HEAD` when the default was used). */
  base: string | null
}

/** Read-only description of a workspace that is a linked worktree. */
export interface WorktreeInfo {
  root: string
  cwd: string
  sourceRoot: string
  headSha: string
  branch: string | null
  detached: boolean
  /** True only when the checkout lives under this app's managed worktree root. */
  managed: boolean
}

/** Conversation shell + DB-backed summary fields (no messages). */
export interface ConversationMeta extends ConversationMetaBase {
  /** Persisted message count (DB-backed; 0 when derived from in-memory Conversation). */
  messageCount?: number
  /** Short preview of latest messages (DB-backed; empty when derived from in-memory Conversation). */
  preview?: string
}

/** A persisted workspace project that owns conversations. */
export interface Project {
  id: string
  name: string
  workspaceRoot: string
  isDefault: boolean
  isPinned: boolean
  isArchived: boolean
  createdAt: number
  updatedAt: number
  /** Newest owned conversation activity, or createdAt when the project is empty. */
  lastActivityAt: number
  /** Owner (`SSO sub` / OAuth id / local-admin). Empty = legacy/anonymous. */
  sessionUserId?: string
}

export interface ProjectPage {
  items: Project[]
  nextCursor: ProjectCursor | null
}

/** Cursor for project paging (sort: pinned DESC, lastActivityAt DESC, id DESC). */
export interface ProjectCursor {
  lastActivityAt: number
  id: string
}

/** Cursor for paginated conversation-meta list (sort: pinned DESC, updatedAt DESC, id DESC). */
export interface ConversationCursor {
  updatedAt: number
  id: string
}

/** One page of conversation metas from the cursor-paginated list API. */
export interface ConversationMetaPage {
  items: ConversationMeta[]
  nextCursor: ConversationCursor | null
}

/** One real user-turn row in the in-chat 导航 list. */
export interface ConversationOutlineItem {
  messageId: string
  preview: string
  /** User-marked milestone. Absent when false. */
  milestone?: boolean
}

/** One message hit inside a sidebar / discovery conversation result. */
export interface ConversationSearchMatch {
  messageId: string
  role?: string
  snippet: string
}

/** Sidebar FTS search hit (message content and/or title/preview match). */
export interface ConversationSearchHit {
  id: string
  title: string
  updatedAt: number
  snippet?: string
  /** Matched message id when hit is from message body; omit for title-only matches. */
  messageId?: string
  messageCount?: number
  projectId?: string
  preview?: string
  matches?: ConversationSearchMatch[]
  /** Unique FTS hits; expand loads the full snippet list. */
  matchCount?: number
}

/** Per-model API/runtime overrides; unset fields inherit from the parent provider. */
export interface ModelRuntimeOverrides {
  /**
   * 平台下发的模型 id（32 位小写 hex）。模型能力的唯一键：显式值优先，
   * 缺失时由后端派生；前端只认显式值，不自己派生。
   */
  modelId?: string
  reasoningInMessages?: boolean
  temperature?: number
  /** Nucleus sampling (`top_p` on wire). */
  topP?: number
  maxTokens?: number
  /** Context budget in tokens; unset inherits the provider default. */
  contextBudgetTokens?: number
  /** Qwen: deep thinking (`enable_thinking` on wire). */
  enableThinking?: boolean
  /** Qwen: thinking token budget when `enableThinking` is true. */
  thinkingBudget?: number
  /** DeepSeek: `reasoning_effort` — `high` | `max`. */
  reasoningEffort?: 'high' | 'max'
  /** Thinking wire strategy: auto | budget | effort | openrouter | kimi | openai_effort | off | custom. */
  thinkingProtocol?:
    | 'auto'
    | 'budget'
    | 'effort'
    | 'openrouter'
    | 'kimi'
    | 'openai_effort'
    | 'off'
    | 'custom'
  /** Unified product thinking intensity: off | low | medium | high | max. */
  thinkingIntensity?: 'off' | 'low' | 'medium' | 'high' | 'max'
  /** Whether the model accepts vision / image understanding input. */
  supportsVision?: boolean
  /** Whether the model accepts speech-to-text / audio understanding input. */
  supportsAudio?: boolean
  /** Whether the model can generate images (`image_generate`). */
  canGenerateImage?: boolean
  /** Whether the model can generate videos (`video_generate`). */
  canGenerateVideo?: boolean
  /**
   * Hermes-style free-form chat/completions fields (JSON object).
   * Flattened to request root on wire (same level as temperature).
   */
  extraBody?: Record<string, unknown>
}

/** User-facing performance tier for chat / media understanding agents. */
export type PerformanceMode = 'fast' | 'standard' | 'expert'

export type PerformanceModeKey = PerformanceMode

/** Value-only mode options; UI labels via `chat.modeFast` / `settings.tiers.*`. */
export const PERFORMANCE_MODE_OPTIONS: { value: PerformanceMode; labelKey: string }[] = [
  { value: 'fast', labelKey: 'chat.modeFast' },
  { value: 'standard', labelKey: 'chat.modeStandard' },
  { value: 'expert', labelKey: 'chat.modeExpert' }
]

/** 媒体理解的三种附件类型。 */
export type MediaKind = 'image' | 'audio' | 'video'

/** 媒体理解：类型 → 单模型（无档位）。 */
export type MediaUnderstandingModels = Partial<Record<MediaKind, PerformanceModeLlmConfig>>

/** agentId → user-selected performance mode (general / coder). */
export type AgentPerformanceModes = Partial<Record<string, PerformanceMode>>

/** Debug: agentId → mode → LLM profile (like computer tier models). */
export type AgentModeLlmMap = Partial<
  Record<string, Partial<Record<PerformanceModeKey, PerformanceModeLlmConfig>>>
>

export interface ProviderConfig {
  id: string
  name: string
  baseUrl: string
  apiKey: string
  models: string[]
  /** Default for all models under this provider when `modelConfigs[model]` has no override. */
  reasoningInMessages?: boolean
  /** Default creativity for models without a per-model override. */
  temperature?: number
  /** Nucleus sampling; omitted models inherit the provider default (0.95). */
  topP?: number
  /** Default max output tokens for models without a per-model override. */
  maxTokens?: number
  /** Default context budget (tokens) for models without a per-model override. */
  contextBudgetTokens?: number
  modelConfigs?: Record<string, ModelRuntimeOverrides>
  /** Qwen: deep thinking (`enable_thinking` on wire). */
  enableThinking?: boolean
  /** Qwen: thinking token budget when `enableThinking` is true. */
  thinkingBudget?: number
  /** DeepSeek: `reasoning_effort` — `high` | `max`. */
  reasoningEffort?: 'high' | 'max'
  /** Thinking wire strategy: auto | budget | effort | openrouter | kimi | openai_effort | off | custom. */
  thinkingProtocol?:
    | 'auto'
    | 'budget'
    | 'effort'
    | 'openrouter'
    | 'kimi'
    | 'openai_effort'
    | 'off'
    | 'custom'
  /** Unified product thinking intensity: off | low | medium | high | max. */
  thinkingIntensity?: 'off' | 'low' | 'medium' | 'high' | 'max'
  /**
   * Hermes-style free-form chat/completions fields for this provider.
   * Per-model `extraBody` overlays; flattened to request root on wire.
   */
  extraBody?: Record<string, unknown>
  /**
   * Runtime provenance: `user` (persisted user layer) or `platform`
   * (injected by OAuth / login). Computed by the backend
   * merge; not persisted on disk. Used to filter what gets saved.
   */
  source?: 'user' | 'platform'
}

/**
 * 一条模型引用（agent 默认 / 媒体生成 / 媒体理解…）。
 *
 * 双读单写：磁盘/HTTP 上有显式 `modelId` 时只写 id；老数据仍是
 * `{providerId, model}`。内存里解析出的引用两者都带，方便展示。
 */
export interface AgentModelRef {
  providerId: string
  model: string
  /** 目录里的显式模型 id；空 = 这个模型没有显式 id。 */
  modelId?: string
}

/** How eagerly leads may delegate to the `computer` (desktop) agent. */
export type ComputerDelegation = 'off' | 'confirm' | 'auto'

/** 某 agent 的最终技能启用结果（与运行时 `build_plan` 同源，由后端解析）。 */
export interface EffectiveSkillIds {
  agentId: string
  ids: string[]
  /** 启用列表里注册表没有的 id：包没下载或被企业策略隐藏。 */
  missing: string[]
  /** 注册表里企业 `activation = default_on` 的技能 id。 */
  defaultEnabled: string[]
}

export interface UserSettings {
  theme?: ThemePreference
  /** UI language preference; default `system`. */
  uiLocale?: UiLocalePreference
  userNickname?: string
  /** Per-agent skill toggles (`on` / `off`) — sole runtime enablement source. */
  agentSkillState?: Record<string, Record<string, 'on' | 'off'>>
  /** Shrink app window to dock bar while computer agent is executing (default false). */
  computerAutoCompact?: boolean
  /** Play a short chime when a chat turn finishes (default true). */
  playSoundOnFinish?: boolean
  /** Global coding preferences injected as [USER RULES] in agent system prompt. */
  userCodingRules?: string
  /** Aliyun OSS for large video understanding (HTTP video_url to DashScope). */
  mediaOss?: MediaOssConfig
  /** Collapse intermediate process entries by default; only show final output for completed turns. */
  collapseProcessByDefault?: boolean
  /**
   * Show the per-turn file-change summary under the chat turn (default true).
   * Does not affect the workspace「变更文件」tab.
   */
  showTurnFileChanges?: boolean
  // --- Model-service config (user-owned; persisted in user_settings.json) ---
  providers?: ProviderConfig[]
  activeProviderId?: string
  model?: string
  temperature?: number
  maxTokens?: number
  toolApprovalMode?: 'auto' | 'manual'
  workspaceRoot?: string
  leadAgentId?: string
  /** Always on. Kept for older JSON; load/save force true. */
  contextCompressionEnabled?: boolean
  /** Legacy global fallback; compression uses provider / model `contextBudgetTokens`. */
  contextBudgetTokens?: number
  /** Legacy persisted field; split is token-tail + latest user, not keep-N. */
  contextKeepRecentUserTurns?: number
  /** Not used by chat compression (summary length is computed). Kept for other callers. */
  contextSummaryMaxTokens?: number
  maxToolRounds?: number
  /** Max UTF-8 bytes returned by one file_read (default 65536). */
  fileReadMaxBytes?: number
  /** Max UTF-8 bytes kept from one physical line in file_read / file_grep (default 1024). */
  fileLineMaxBytes?: number
  /** Max file_grep hit rows (default 50). */
  fileGrepMaxResults?: number
  /** Max UTF-8 bytes kept from each terminal stdout/stderr stream (default 16384). */
  terminalOutputMaxBytes?: number
  /** Idle timeout seconds for one terminal command when timeoutMs is omitted (default 30, max 86400). */
  terminalTimeoutSeconds?: number
  /** Max wall-clock hours for one terminal command (default 24, max 10000). Tool maxWallMs can only lower this. */
  terminalMaxWallHours?: number
  /** Max bytes for a non-video chat attachment upload (default 100 MiB). */
  attachmentUploadMaxBytes?: number
  /** Max tool rounds inside each sub-agent loop (default 500, max 500). */
  maxSubAgentToolRounds?: number
  maxSubAgentSpawnDepth?: number
  /** Max live sub-agent children one agent instance may have (default = ceiling = clamp(CPU logical cores × 10, 32, 100); min 1). */
  maxChildrenPerAgent?: number
  rawContentViewEnabled?: boolean
  debugDumpLlmPrompts?: boolean
  terminalEnvOverrides?: Record<string, string>
  debugMenusEnabled?: boolean
  /** Save each desktop screenshot into the user data directory (debug). */
  debugSaveComputerCaptures?: boolean
  taskBoardShowChildBoards?: boolean
  userDynamicInjectEnabled?: boolean
  agentDefaultModels?: Record<string, AgentModelRef>
  agentTaskBoardHistoryTrim?: Record<string, boolean>
  computerHumanLike?: boolean
  /** Mouse path fluctuation percent for human_like (0–20, default 2). */
  computerMouseFluctuationPercent?: number
  /** off | confirm (default) | auto — global desktop delegation tier */
  computerDelegation?: ComputerDelegation
  computerAutoSwitchMonitor?: boolean
  agentUiOverrides?: Record<string, Partial<AgentUiConfig>>
  webSearchModel?: string
  mediaModelOverrides?: MediaModelOverrides
  agentPerformanceModes?: AgentPerformanceModes
  mediaUnderstanding?: MediaUnderstandingModels
  /** 联网搜索：单模型，无档位。 */
  webSearchLlm?: PerformanceModeLlmConfig
  computerPipelineLlm?: ComputerPipelineLlmSettings
  agentModeLlm?: AgentModeLlmMap
  parallelToolExecutionEnabled?: boolean
  maxParallelToolCalls?: number | null
  maxParallelSubAgents?: number | null
  maxParallelMediaJobs?: number | null
  maxConcurrentRuns?: number
}

/** Aliyun OSS — large video temp upload for native DashScope `video_url`. */
export interface MediaOssConfig {
  enabled?: boolean
  bucket?: string
  /** Region id, e.g. `cn-hangzhou`. */
  region?: string
  /** Optional endpoint, e.g. `https://oss-cn-hangzhou.aliyuncs.com`. */
  endpoint?: string
  accessKeyId?: string
  accessKeySecret?: string
  keyPrefix?: string
  presignExpiresSec?: number
  deleteAfterUse?: boolean
}

export interface PerformanceModeLlmConfig {
  providerId: string
  model: string
  /** 目录里的显式模型 id；有 id 时它是权威键（providerId/model 仅供展示）。 */
  modelId?: string
  enableThinking?: boolean
  thinkingBudget?: number
  /** DeepSeek / effort protocol: `high` | `max`. */
  reasoningEffort?: 'high' | 'max'
  /** Unified product intensity; preferred over legacy budget/effort alone. */
  thinkingIntensity?: 'off' | 'low' | 'medium' | 'high' | 'max'
}

/**
 * Per-tier override for the three locate-chain slots.
 *
 * Every field is optional: empty means "inherit the same field from the global
 * `ComputerPipelineLlmSettings`. A missing tier inherits all three.
 */
export interface TierPipelineLlm {
  locate?: string
  locateProviderId?: string
  /** 显式模型 id：有 id 时只写这个键。 */
  locateModelId?: string
  locateThinkingIntensity?: ThinkingIntensity
  locateVerify?: string
  locateVerifyProviderId?: string
  locateVerifyModelId?: string
  locateVerifyThinkingIntensity?: ThinkingIntensity
  verify?: string
  verifyProviderId?: string
  verifyModelId?: string
  verifyThinkingIntensity?: ThinkingIntensity
}

/** Per-phase model ids and thinking intensity for the host verify pipeline. */
export interface ComputerPipelineLlmSettings {
  decision?: string
  position?: string
  verify?: string
  locate?: string
  /** 显式模型 id：有 id 时只写这个键，`*ProviderId` / 名字只用于老数据。 */
  decisionModelId?: string
  positionModelId?: string
  verifyModelId?: string
  locateModelId?: string
  decisionProviderId?: string
  positionProviderId?: string
  verifyProviderId?: string
  locateProviderId?: string
  /** Unset = inherit. `off` = explicitly no thinking. */
  positionThinkingIntensity?: ThinkingIntensity
  /** Unset = inherit. `off` = explicitly no thinking. Defaults to `off`. */
  verifyThinkingIntensity?: ThinkingIntensity
  /** Grounding defaults to off — P0 measured 20/20 with it off. */
  locateThinkingIntensity?: ThinkingIntensity
  /** Locate verifier model; empty = follow `locate`. */
  locateVerify?: string
  locateVerifyProviderId?: string
  locateVerifyModelId?: string
  /** Unset = follow the locate phase's thinking intensity. */
  locateVerifyThinkingIntensity?: ThinkingIntensity
  /** Keyed by tier (`fast` / `standard` / `expert`). Absent = inherit global. */
  byTier?: Record<string, TierPipelineLlm>
}


/** Process-local debug model configuration. Never persist this object. */
export interface DebugSessionSettings {
  providers: ProviderConfig[]
  activeProviderId: string
  model: string
  temperature: number
  maxTokens: number
  computerPipelineLlm: ComputerPipelineLlmSettings
  agentModeLlm: AgentModeLlmMap
  mediaUnderstanding: MediaUnderstandingModels
  webSearchLlm: PerformanceModeLlmConfig
}

/** 平台模型条目（name + 可选模型级参数；未设置的字段继承服务商默认）。 */
export interface PlatformProviderModelTemplate {
  name: string
  /** 平台下发的模型 id（32 位小写 hex）；缺失时后端派生，前端不派生。 */
  modelId?: string
  reasoningInMessages?: boolean
  temperature?: number
  topP?: number
  maxTokens?: number
  contextBudgetTokens?: number
  enableThinking?: boolean
  thinkingBudget?: number
  reasoningEffort?: string
  thinkingProtocol?: string
  thinkingIntensity?: string
  supportsVision?: boolean
  supportsAudio?: boolean
  canGenerateImage?: boolean
  canGenerateVideo?: boolean
}

/** 平台服务商完整模板（由平台目录下发；客户端据此创建服务商，不再本地内置）。 */
export interface PlatformProviderTemplate {
  id?: string
  name: string
  baseUrl: string
  models: Array<string | PlatformProviderModelTemplate>
  reasoningInMessages?: boolean
  enableThinking?: boolean
  thinkingBudget?: number
  reasoningEffort?: string
  thinkingProtocol?: string
  thinkingIntensity?: string
  temperature?: number
  topP?: number
  maxTokens?: number
  contextBudgetTokens?: number
}

/** Platform/runtime fields (in-memory only; never persisted). Only session-scoped /
 *  sensitive config lives here: runtime providers (with injected keys) and OAuth
 *  media OSS credentials. All user-editable preferences (incl. debug) live in
 *  `UserSettings` / merged `ModelSettings`. */
export interface PlatformSettings {
  providers: ProviderConfig[]
  /** Read-only platform model directory; never included in user settings saves. */
  modelCatalog?: Record<string, string[]>
  /** 平台服务商完整模板（数组或 id -> 模板；登录后据此创建服务商）。 */
  platformProviders?: Record<string, PlatformProviderTemplate> | PlatformProviderTemplate[]
  /** 场景档位默认（agent/media/computer 快速/标准/高级默认模型映射）。 */
  tierDefaults?: Record<string, unknown>
  mediaOss?: MediaOssConfig
}

export interface EffectiveSettingsView {
  user: UserSettings
  platform: PlatformSettings
  merged: ModelSettings
  canEditPlatform: boolean
  /** 平台管理员：只认平台身份（会话票），平台连接 / 分享面用它。 */
  isPlatformAdmin: boolean
  /** 本地管理员：后端按入口判定（桌面壳恒真 / 名单 / standalone 运维会话）。 */
  isLocalAdmin: boolean
}

export interface ModelSettings {
  providers: ProviderConfig[]
  activeProviderId: string
  model: string
  temperature: number
  maxTokens: number
  hasKey: boolean
  toolApprovalMode: 'auto' | 'manual'
  /** Absolute path to project root for coder file tools */
  workspaceRoot: string
  /** Worker agent id (kebab-case); empty = computer agent */
  leadAgentId: string
  /** Always on. Kept for older JSON; load/save force true. */
  contextCompressionEnabled: boolean
  /** Token budget; over this triggers compression. Verbatim tail is a fraction of this. */
  contextBudgetTokens: number
  /** Legacy persisted field; split is token-tail + latest user, not keep-N. */
  contextKeepRecentUserTurns: number
  /** Not used by chat compression (summary length is computed). Kept for other callers. */
  contextSummaryMaxTokens: number
  /** Max tool-call rounds per user message (assistant loop), default 100 */
  maxToolRounds: number
  /** Max UTF-8 bytes returned by one file_read (default 65536) */
  fileReadMaxBytes?: number
  /** Max UTF-8 bytes kept from one physical line (default 1024) */
  fileLineMaxBytes?: number
  /** Max file_grep hit rows (default 50) */
  fileGrepMaxResults?: number
  /** Max UTF-8 bytes kept from each terminal stdout/stderr stream (default 16384) */
  terminalOutputMaxBytes?: number
  /** Idle timeout seconds for one terminal command when timeoutMs is omitted (default 30, max 86400) */
  terminalTimeoutSeconds?: number
  /** Max wall-clock hours for one terminal command (default 24, max 10000) */
  terminalMaxWallHours?: number
  /** Max bytes for a non-video chat attachment upload (default 100 MiB) */
  attachmentUploadMaxBytes?: number
  /** Max tool rounds inside each `run_subagent` / `run_sub_agent` inner loop (default 500, max 500) */
  maxSubAgentToolRounds?: number
  maxSubAgentSpawnDepth?: number
  /** Max live sub-agent children one agent instance may have (default = ceiling = clamp(CPU logical cores × 10, 32, 100); min 1) */
  maxChildrenPerAgent?: number
  /** 助手消息上「原始输出」调试入口（代码图标）；含正文通道原始字串与 API reasoning，不在主气泡展示 reasoning */
  rawContentViewEnabled: boolean
  /** Write each LLM request payload to app data `logs/llm_prompts/{conversationId}/` (debug) */
  debugDumpLlmPrompts?: boolean
  /** Debug: KEY→VALUE overlays for `terminal` child env (session memory). */
  terminalEnvOverrides?: Record<string, string>
  /** Settings dialog debug sections toggle (independent of rawContentView / dump prompts) */
  debugMenusEnabled?: boolean
  /** Save each desktop screenshot into the user data directory (debug). */
  debugSaveComputerCaptures?: boolean
  /** Debug: show child task boards under parent board panel. */
  taskBoardShowChildBoards?: boolean
  /** agentId → 该 agent 的默认「服务商 + 模型」（显式存储，不从模型名反推服务商） */
  agentDefaultModels: Record<string, AgentModelRef>
  /** agentId → task_board 更新后是否硬截断较早对话（无 LLM 摘要） */
  agentTaskBoardHistoryTrim?: Record<string, boolean>
  /** Computer agent: default human-like mouse movement (Bézier path + jitter) */
  computerHumanLike?: boolean
  /** Mouse path fluctuation percent for human_like (0–20, default 2). */
  computerMouseFluctuationPercent?: number
  /** off | confirm (default) | auto — global desktop delegation tier */
  computerDelegation?: ComputerDelegation
  /** Computer agent: starting tier for new conversations */
  /** Auto-select primary monitor and follow launch_app window */
  computerAutoSwitchMonitor?: boolean
  /** UI color scheme */
  theme?: ThemePreference
  /** Per-agent UI overrides (merged over manifest `ui`) */
  agentUiOverrides?: Record<string, Partial<AgentUiConfig>>
  mediaModelOverrides?: MediaModelOverrides
  agentPerformanceModes?: AgentPerformanceModes
  mediaUnderstanding?: MediaUnderstandingModels
  webSearchLlm?: PerformanceModeLlmConfig
  agentModeLlm?: AgentModeLlmMap
  computerPipelineLlm?: ComputerPipelineLlmSettings
  mediaOss?: MediaOssConfig
  parallelToolExecutionEnabled?: boolean
  maxParallelToolCalls?: number | null
  maxParallelSubAgents?: number | null
  maxParallelMediaJobs?: number | null
  maxConcurrentRuns?: number
}

/**
 * 会话级召唤状态（按 conversationId 存）。
 * expertId 落库持久化（重启后恢复）；skillIds 是一次性回合引用（内存态）。
 * 空召唤（expertId 为空且 skillIds 为空）等价清除。
 */
export interface SessionSummons {
  expertId?: string | null
  skillIds: string[]
}

export interface SkillDef {
  id: string
  name: string
  /** 面向用户的展示名（平台技能中文名）；缺省时回退到 name。 */
  displayName?: string
  description: string
  tags: string[]
  /** Catalog responses omit body; instructions load via skill_read. */
  systemPrompt?: string
  toolNames: string[]
  scenario: string
  builtin: boolean
  /** Always empty in catalog responses; resources read on demand via skill_read. */
  resourceFiles?: string[]
  source?: string
  /** `system` = app data bundled; `user` = ~/.pointer/skills; `external` = ~/.agents/skills; `org` = 企业下发（只读） */
  provenance?: string
  /** 企业策略 `default_on`：没被显式关掉时默认启用。 */
  defaultEnabled?: boolean
  mutable?: boolean
  /** Set when the skill is provided by a plugin (P1). */
  pluginId?: string
  /** `user-invocable`（默认 true）：为 false 时不出现在输入框 `/` 技能菜单。 */
  userInvocable?: boolean
  /** `disable-model-invocation`：为 true 时不进模型可见技能列表。 */
  disableModelInvocation?: boolean
  /** 技能包内头像文件路径（`avatars/*` / `assets/avatar.png`）；没有头像时缺省。 */
  avatar?: string | null
  /** 技能分类（frontmatter `category` / `categories`，原文值；前端规范化后展示）。 */
  categories?: string[]
}

/**
 * 企业目录里「有、但本地还没下载」的平台技能（设置页「可启用」区）。
 *
 * `id` 用目录稳定 slug（缺 slug 才退回显示名）：勾选后写进 `agentSkillState`，
 * 后端保存设置时触发按需下载。包内 `SkillDef.id` 取 `SKILL.md` 的 name，可能
 * 与 slug 不同，注册表会按 slug / 显示名 / 包内 name 别名归一。
 */
export interface AvailableOrgSkill {
  id: string
  slug: string
  name: string
  description: string
  library: string
  version: string
  sizeBytes: number
  /** 该用户当前是否已启用：`true` 但不在技能列表里 = 正在下载。 */
  enabled: boolean
  /** 控制面头像地址（`/auth/partner/skills/<slug>/<version>/avatar`）；没有头像时为空串。 */
  avatarUrl?: string
  /** 平台技能分类（目录元数据；旧缓存可能没有）。 */
  categories?: string[]
}

/**
 * 某个平台技能键（slug / 显示名 / 包内 name）当前的落盘状态（下载轮询用）。
 *
 * 只读后端内存注册表得出，不触发全量重扫。
 */
export interface OrgSkillInstallStatus {
  key: string
  installed: boolean
  /** 落盘后的技能定义；未落盘时缺省。 */
  skill?: SkillDef
}

/**
 * 管理端配置的推荐位（有序 slug 列表，读本地目录缓存，不联网）。
 *
 * 未配置 / 老控制面 → 两个列表都是空数组（客户端推荐区整段隐藏）。
 */
export interface OrgRecommendations {
  skills: string[]
  experts: string[]
}

export interface ExternalSkillSource {
  id: string
  label: string
  path: string
  skillCount: number
  skillIds: string[]
}

export interface ExternalSkillsProbeResult {
  shouldPrompt: boolean
  sources: ExternalSkillSource[]
  totalSkills: number
}

export interface SkillImportResult {
  imported: SkillDef[]
  skipped: string[]
}

/**
 * 设置页技能详情正文（`SKILL.md`）。
 *
 * 已安装技能读注册表源目录；未安装但本地缓存里有企业包时读缓存。
 * 两者都没有时 `body` 为空串、`path` 缺省（不报错）。
 */
export interface SkillDetailContent {
  body: string
  path?: string | null
}


/** Tool id only; human-readable docs ship as markdown in pointer-core (`tools/*.md`). */
export interface ToolDef {
  name: string
}

/** Annotated desktop JPEG (base64) for UI preview; mirrors pointer-core `ComputerAnnotatedPreview`. */
export interface ComputerAnnotatedPreview {
  imageBase64: string
  /** `image/jpeg` or legacy `image/png`. */
  imageMime?: string
  caption: string
}

/** Chat attachment bytes for bubble preview reload. */
export interface ChatMediaPreview {
  dataBase64: string
  mimeType: string
  fileName: string
}

export interface MonitorWorkArea {
  left: number
  top: number
  width: number
  height: number
}

export interface ComputerMonitor {
  id: string
  left: number
  top: number
  width: number
  height: number
  isPrimary: boolean
  /** Excludes macOS Dock / menu bar when provided by the desktop host. */
  workArea?: MonitorWorkArea
}

export interface ComputerMonitorPickRequest {
  conversationId: string
  messageId: string
  toolCallId: string
  monitors: ComputerMonitor[]
}

export interface TerminalInputRequest {
  requestId: string
  messageId: string
  toolCallId: string
  command?: string
  outputContext?: string
  inputHint?: string
  inputClass: 'normal' | 'secret'
  traceId?: string
  scopedMessageId?: string
}

export interface ContextCompressionInfo {
  reason: 'budget' | 'tool_limit' | string
  messagesBefore: number
  messagesAfter: number
  droppedCount: number
  keepRecentUserTurns: number
  scope: 'main' | 'sub_agent' | string
  subAgentId?: string
  subAgentName?: string
  taskId?: string
}

export type StreamEvent =
  | { kind: 'message_start'; messageId: string; conversationId: string }
  | {
      kind: 'sub_message_start'
      conversationId: string
      anchorMessageId: string
      scopedMessageId: string
      traceId: string
      taskId: string
      spawnDepth: number
      agentInstanceId: string
      /** Parent `run_subagent` tool-call id; absent on older backends. */
      parentToolCallId?: string
    }
  | { kind: 'delta'; messageId: string; text: string }
  | { kind: 'raw_content_delta'; messageId: string; text: string; traceId?: string; scopedMessageId?: string }
  | { kind: 'reasoning_delta'; messageId: string; text: string; traceId?: string; scopedMessageId?: string }
  /** 正文里 XML 工具块尚未闭合时，已能读出的子标签（流式更新）。 */
  | {
      kind: 'assistant_json_partial'
      messageId: string
      thoughts?: string
      headline?: string
      toolName?: string
      responseText?: string
      traceId?: string
      scopedMessageId?: string
    }
  | { kind: 'agent_step'; messageId: string; agent: AgentTrace }
  | { kind: 'tool_call_start'; messageId: string; toolCall: ToolCall; traceId?: string; scopedMessageId?: string }
  | { kind: 'tool_call_args_delta'; messageId: string; toolCallId: string; argsDelta: string; traceId?: string; scopedMessageId?: string }
  | {
      kind: 'tool_call_status'
      messageId: string
      toolCallId: string
      status: ToolCall['status']
      result?: string
      error?: string
      durationMs?: number
      displayLabel?: string
      displaySummary?: string
      traceId?: string
      scopedMessageId?: string
    }
  | { kind: 'terminal_output_delta'; messageId: string; toolCallId: string; output: string; traceId?: string; scopedMessageId?: string }
  | { kind: 'console_output_delta'; sessionId: string; workspaceRoot: string; cwd: string; output: string }
  | { kind: 'console_session_exited'; sessionId: string; workspaceRoot: string; cwd: string; exitCode?: number }
  | {
      kind: 'terminal_needs_input'
      messageId: string
      toolCallId: string
      requestId: string
      command?: string
      outputContext?: string
      inputHint?: string
      inputClass: 'normal' | 'secret'
      traceId?: string
      scopedMessageId?: string
    }
  | { kind: 'web_search_output_delta'; messageId: string; toolCallId: string; text: string; traceId?: string; scopedMessageId?: string }
  | {
      kind: 'web_search_sources_ready'
      messageId: string
      toolCallId: string
      sources: WebSearchSourceEntry[]
      searchCount: number
      traceId?: string
      scopedMessageId?: string
    }
  | {
      kind: 'message_end'
      messageId: string
      content?: string
      rawContent?: string
      toolRawOutput?: string
      thoughts?: string
      headline?: string
      traceId?: string
      scopedMessageId?: string
      attachments?: MediaAttachment[]
    }
  | {
      kind: 'injected_user_message'
      conversationId: string
      messageId: string
      content: string
      attachments?: MediaAttachment[]
      uiBindings?: MessageUiBindings
    }
  | {
      kind: 'im_session_forked'
      conversationId: string
      baseConversationId: string
      title: string
      sessionEpoch: number
      leadAgentId: string
    }
  | {
      kind: 'im_session_agent_changed'
      conversationId: string
      baseConversationId: string
      leadAgentId: string
    }
  | {
      kind: 'user_message_attachments_updated'
      conversationId: string
      messageId: string
      attachments: MediaAttachment[]
      content?: string
    }
  /** 用户消息正文更新（本轮注入 `<skill>` 块 / 写入气泡展示原文）。 */
  | {
      kind: 'user_message_content_updated'
      conversationId: string
      messageId: string
      content: string
      uiBindings?: MessageUiBindings
    }
  /** App-injected assistant line (e.g. desktop capture status); shown in thread, not from model. */
  | { kind: 'injected_assistant_message'; conversationId: string; messageId: string; content: string }
  /** Same `messageId` as a prior `injected_assistant_message`; updates its `content` only. */
  | { kind: 'injected_assistant_message_update'; conversationId: string; messageId: string; content: string }
  | { kind: 'error'; conversationId?: string; messageId?: string; message: string }
  | { kind: 'cancelled'; conversationId?: string; messageId?: string }
  | { kind: 'done'; conversationId: string; toolRoundsUsedTotal?: number; maxToolRounds?: number; startedAtMs?: number; finishedAtMs?: number; backgroundRunningCount?: number }
  | { kind: 'context_trim_applied'; conversationId: string; excludedMessageIds: string[] }
  /** Ephemeral: compression in progress (tool-row marker); not persisted. */
  | {
      kind: 'context_compression_started'
      conversationId: string
      scope: 'main' | 'sub_agent' | string
      messageId?: string
      /** First kept message after the split; progress marker renders just before it. */
      insertBeforeMessageId?: string
      subAgentId?: string
      subAgentName?: string
    }
  | {
      kind: 'context_compression_applied'
      conversationId: string
      excludedMessageIds: string[]
      insertBeforeMessageId: string
      summaryMessage: ChatMessage
      compression: ContextCompressionInfo
    }
  | { kind: 'context_compressed'; conversationId: string; messageId: string; compression: ContextCompressionInfo }
  | { kind: 'tool_rounds_exhausted'; conversationId: string; maxRounds: number; message: string; willRetryAfterCompress: boolean }
  /**
   * Ephemeral run status for the live turn (e.g. environment-binding retry).
   * `messageId` is empty because the status arrives before `message_start` — the
   * line belongs to the conversation run state, never to a message row or history.
   * Empty `text` clears it.
   */
  | { kind: 'run_status'; conversationId: string; messageId: string; text: string }
  /** Ephemeral UI only; not saved as a chat message or sent to the model. */
  | { kind: 'ui_toast'; conversationId: string; message: string; level: string }
  /** IM DM pairing code issued — UI may prompt approval (poll only while armed). */
  | {
      kind: 'channel_pairing_pending'
      channel: string
      accountId: string
      code: string
      senderId: string
      issuedAt: number
    }
  /** Annotated screen for one assistant message (`data:captures/...`). */
  | { kind: 'assistant_round_screen'; conversationId: string; messageId: string; annotatedRelPath: string }
  | { kind: 'task_board_updated'; conversationId: string; storeKey: string; anchorMessageId?: string; document: TaskBoardDocument }
  | { kind: 'skills_updated'; conversationId: string; importedIds: string[]; enabledIds?: string[] }
  | { kind: 'workspace_updated'; conversationId: string; workspaceRoot: string; isEphemeralSandbox: boolean }
  | { kind: 'computer_monitor_pick_required'; conversationId: string; messageId: string; toolCallId: string; monitors: ComputerMonitor[] }
  | { kind: 'computer_monitor_updated'; conversationId: string; monitorId?: string | null }
  | {
      kind: 'background_jobs'
      conversationId: string
      runningCount: number
      /** Running/queued jobs from JobSupervisor (includes nested background terminals). */
      jobs?: BackgroundJobView[]
    }

/** One non-terminal background job (sub-agent or detached terminal). */
export interface BackgroundJobView {
  jobId: string
  status: string
  kind: string
  title?: string
  agentId?: string
}

export type TaskBoardItemStatus =
  | 'pending'
  | 'ready'
  | 'in_progress'
  | 'done'
  | 'cancelled'
  | 'failed'

export interface TaskBoardItem {
  id: string
  title: string
  status: TaskBoardItemStatus
  depends_on?: string[]
  retry_count?: number
  plan?: string
  done_when?: string
  remark?: string
  constraint?: string
  /** Milestone position, e.g. `3/10` or `batch 2/4`. Legacy boards may still send `checkpoint`. */
  progress?: string
  checkpoint?: string
  validate_requirement?: string
  validate_results?: string[]
  extract_requirement?: string
  extract_results?: string[]
  blocked_by?: string
  work_item_mode?: 'enumerated' | 'dynamic'
  dynamic_quota?: number
  delivery_format?: 'xlsx' | 'csv' | 'txt' | 'jsonl'
}

export interface TaskBoardGlobalContext {
  key_findings?: string[]
  artifacts?: Record<string, unknown>
}

export interface TaskBoardDocument {
  version: number
  task_id: string
  meta: {
    goal: string
    status: string
    max_depth?: number
    expected_total?: number
    done_when?: string
    constraint?: string
    context?: string
    work_item_mode?: 'enumerated' | 'dynamic'
    dynamic_quota?: number
    work_items_source_path?: string
    work_items_seeded_rows?: number
    scope?: 'parent' | 'child'
    root_target?: string
    parent_sub_task_id?: string
    parent_store_key?: string
  }
  global_context?: TaskBoardGlobalContext
  /** v4 global milestone rows (`g_plan` / `g_exec` / Type1 steps). */
  global_milestones?: TaskBoardItem[]
  /** v4 reusable per-item SOP template. */
  item_milestones?: TaskBoardItem[]
  /** Legacy v3 alias of `global_milestones`. */
  board?: TaskBoardItem[]
}


/** Shared workspace chooser policy returned by WorkspaceService. */
export interface WorkspacePolicy {
  selectableRoots: string[]
  canCreateDirectories: boolean
  reservedNames: string[]
}

export interface WorkspaceChooserEntry {
  name: string
  path: string
  isDir: boolean
}

export interface WorkspaceListResult {
  parent: string
  entries: WorkspaceChooserEntry[]
}

export interface WorkspaceSelectResult {
  path: string
  displayPath: string
}
