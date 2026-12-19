import { defineStore } from 'pinia'
import { ref, computed } from 'vue'
import {
  getSettings,
  updateDebugSessionSettings,
  updateUserSettings,
  setApiKey,
  clearApiKey,
  testConnection
} from '../lib/api'
import type {
  AgentModelRef,
  AgentModeLlmMap,
  AgentUiConfig,
  ComputerDelegation,
  ComputerPipelineLlmSettings,
  PerformanceModeLlmConfig,
  PerformanceModeKey,
  TierPipelineLlm,
  DebugSessionSettings,
  EffectiveSettingsView,
  MediaModelOverrides,
  MediaKind,
  MediaUnderstandingModels,
  ModelSettings,
  PerformanceMode,
  PlatformSettings,
  ProviderConfig,
  ThemePreference,
  UserSettings
} from '../types/chat'
import { DEFAULT_LEAD_AGENT_ID } from '../types/chat'
import { GENERAL_AGENT_ID } from '../lib/agentUi'
import { applyTheme } from '../lib/theme'
import { applyUiLocale, normalizeUiLocalePreference } from '../lib/uiLocale'
import type { UiLocalePreference } from '../types/chat'
import {
  modelCanGenerateImage,
  modelCanGenerateVideo,
  modelSupportsAudioTranscription,
  modelSupportsVision
} from '../lib/modelCapabilities'
import {
  DEFAULT_CONTEXT_BUDGET_TOKENS,
  DEFAULT_MODEL_MAX_TOKENS,
  DEFAULT_MODEL_TEMPERATURE,
  clampContextBudgetTokens,
  pruneInheritedModelConfigs,
  type RuntimeGenFallback
} from '../composables/useRuntimeParams'
import { normalizePlatformProviderTemplates, mergePlatformModelConfigs } from '../lib/platformTierDefaults'
import {
  buildModelCatalog,
  compactModelRef,
  normalizeModelId,
  resolveModelRef,
  resolveModelRefSlots,
  type ModelCatalog
} from '../lib/modelCatalog'

// 场景档位默认由平台目录下发（tierDefaults）；本地不内置任何平台模型固定配置。
const defaultAgentModeLlm = () => ({})
/** 联网搜索单模型：没有值时也要给出完整形状（providerId / model 必填）。 */
const emptyWebSearchLlm = (): PerformanceModeLlmConfig => ({ providerId: '', model: '' })

const defaultPlatformSettings = (): PlatformSettings => ({
  providers: defaultProviders,
  modelCatalog: {},
  tierDefaults: {},
  mediaOss: undefined
})

function migratePlannerSettingsFields(
  s: ModelSettings & {
    taskBoardPlannerEnabled?: boolean
    taskBoardWorkItemsEnabled?: boolean
    taskBoardComputerNoExecInit?: boolean
    computerStandalonePlannerEnabled?: boolean
  }
): ModelSettings {
  const raw = s as unknown as Record<string, unknown>
  const {
    taskBoardPlannerEnabled: _p,
    taskBoardWorkItemsEnabled: _w,
    taskBoardComputerNoExecInit: _n,
    computerStandalonePlannerEnabled: _csp,
    ...rest
  } = raw
  return rest as unknown as ModelSettings
}

const DEFAULT_TOOL_ROUNDS = 5000
const DEFAULT_SUB_AGENT_TOOL_ROUNDS = 500
const CEILING_SUB_AGENT_TOOL_ROUNDS = 500
const LEGACY_SUB_AGENT_TOOL_ROUNDS = new Set([200])
const LEGACY_TOOL_ROUNDS = new Set([100, 200])

function normalizeToolRounds(raw?: number): number {
  if (!Number.isFinite(Number(raw)) || Number(raw) < 1) return DEFAULT_TOOL_ROUNDS
  const rounds = Math.floor(Number(raw))
  if (LEGACY_TOOL_ROUNDS.has(rounds)) return DEFAULT_TOOL_ROUNDS
  return rounds
}

function normalizeSubAgentToolRounds(raw?: number): number {
  if (!Number.isFinite(Number(raw)) || Number(raw) < 1) return DEFAULT_SUB_AGENT_TOOL_ROUNDS
  const rounds = Math.floor(Number(raw))
  if (LEGACY_SUB_AGENT_TOOL_ROUNDS.has(rounds)) return DEFAULT_SUB_AGENT_TOOL_ROUNDS
  return Math.min(rounds, CEILING_SUB_AGENT_TOOL_ROUNDS)
}

function normalizeContextBudgetTokens(raw?: number): number {
  if (!Number.isFinite(Number(raw)) || Number(raw) <= 0) return DEFAULT_CONTEXT_BUDGET_TOKENS
  return clampContextBudgetTokens(Math.floor(Number(raw)))
}

/** Deprecated: per-agent fan-out now follows `maxParallelSubAgents` (single knob). Kept for wire compatibility. */
export const MIN_MAX_CHILDREN_PER_AGENT = 1
/**
 * Floor for the dynamic ceiling. Mirrors the Rust side
 * (`MIN_CEILING_MAX_CHILDREN_PER_AGENT`): never drop below the previous fixed
 * ceiling (32), or low-core hosts would silently downgrade existing configs.
 */
const CEILING_FLOOR = 32
/** Multiplier applied to the reported logical CPU count (mirrors Rust). */
const CORE_MULTIPLIER = 10
/**
 * Hard cap for the dynamic ceiling. Mirrors Rust
 * (`MAX_CEILING_MAX_CHILDREN_PER_AGENT`): no host may exceed it, whatever core
 * count it reports.
 */
const CEILING_HARD_CAP = 100

/**
 * Logical cores the runtime reports. `navigator.hardwareConcurrency` may be
 * capped or absent (privacy settings, non-browser test env) → fall back to `1`,
 * the same deterministic fallback the Rust side uses.
 */
function reportedLogicalCores(): number {
  const cores = Number(globalThis.navigator?.hardwareConcurrency)
  return Number.isFinite(cores) && cores >= 1 ? Math.floor(cores) : 1
}

/**
 * Pure ceiling formula — mirrors Rust `ceiling_for_cores`:
 * `clamp(cores × 10, 32, 100)`. Exported so tests can pin the derivation without
 * depending on the host's core count.
 */
export function maxChildrenPerAgentCeilingForCores(cores: number): number {
  const n = Number.isFinite(cores) && cores >= 1 ? Math.floor(cores) : 1
  return Math.min(Math.max(n * CORE_MULTIPLIER, CEILING_FLOOR), CEILING_HARD_CAP)
}

/** Dynamic fan-out ceiling: logical CPU cores × 10, floored at 32, capped at 100. */
export function maxChildrenPerAgentCeiling(): number {
  return maxChildrenPerAgentCeilingForCores(reportedLogicalCores())
}

/** Default cap == the ceiling: new installs start at the maximum allowed value. */
export function defaultMaxChildrenPerAgent(): number {
  return maxChildrenPerAgentCeiling()
}

export function clampMaxChildrenPerAgent(raw?: number): number {
  const n = Math.floor(Number(raw))
  if (!Number.isFinite(n)) return defaultMaxChildrenPerAgent()
  return Math.min(maxChildrenPerAgentCeiling(), Math.max(MIN_MAX_CHILDREN_PER_AGENT, n))
}

export const DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT = 2
export const MIN_COMPUTER_MOUSE_FLUCTUATION_PERCENT = 0
export const MAX_COMPUTER_MOUSE_FLUCTUATION_PERCENT = 20

export function clampComputerMouseFluctuationPercent(raw?: number): number {
  const n = Number(raw)
  if (!Number.isFinite(n)) return DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT
  const rounded = Math.round(n * 10) / 10
  return Math.min(
    MAX_COMPUTER_MOUSE_FLUCTUATION_PERCENT,
    Math.max(MIN_COMPUTER_MOUSE_FLUCTUATION_PERCENT, rounded)
  )
}

/** 写盘前收敛引用槽：有显式 id 的只留 id（思考参数不动）。 */
function compactRefSlot(
  target: Record<string, unknown>,
  idKey: string,
  providerKey: string,
  modelKey: string
): void {
  if (!normalizeModelId(target[idKey])) return
  delete target[providerKey]
  delete target[modelKey]
}

/**
 * 写盘前收敛模型引用：有显式 `modelId` 的引用只写 id，不再回写
 * 「服务商 + 名字」（与后端「双读单写」一致）。没有 id 的保持老形状。
 */
function compactRefsForDisk(snapshot: UserSettings): UserSettings {
  const out: UserSettings = { ...snapshot }
  if (out.agentDefaultModels) {
    const map: Record<string, AgentModelRef> = {}
    for (const [key, ref] of Object.entries(out.agentDefaultModels)) {
      map[key] = compactModelRef({ ...ref } as AgentModelRef & Record<string, unknown>)
    }
    out.agentDefaultModels = map
  }
  if (out.mediaModelOverrides) {
    const map: MediaModelOverrides = {}
    for (const [key, ref] of Object.entries(out.mediaModelOverrides)) {
      if (!ref) continue
      map[key as keyof MediaModelOverrides] = compactModelRef({
        ...ref
      } as AgentModelRef & Record<string, unknown>)
    }
    out.mediaModelOverrides = map
  }
  if (out.mediaUnderstanding) {
    const map: MediaUnderstandingModels = {}
    for (const [key, cfg] of Object.entries(out.mediaUnderstanding)) {
      if (!cfg) continue
      map[key as MediaKind] = compactModelRef({
        ...cfg
      } as PerformanceModeLlmConfig & Record<string, unknown>)
    }
    out.mediaUnderstanding = map
  }
  if (out.webSearchLlm) {
    out.webSearchLlm = compactModelRef({
      ...out.webSearchLlm
    } as PerformanceModeLlmConfig & Record<string, unknown>)
  }
  if (out.agentModeLlm) {
    const map: AgentModeLlmMap = {}
    for (const [agentId, modes] of Object.entries(out.agentModeLlm)) {
      if (!modes) continue
      const next: Partial<Record<PerformanceModeKey, PerformanceModeLlmConfig>> = {}
      for (const [mode, cfg] of Object.entries(modes)) {
        if (!cfg) continue
        next[mode as PerformanceModeKey] = compactModelRef({
          ...cfg
        } as PerformanceModeLlmConfig & Record<string, unknown>)
      }
      map[agentId] = next
    }
    out.agentModeLlm = map
  }
  if (out.computerPipelineLlm) {
    const pipe = { ...out.computerPipelineLlm } as Record<string, unknown>
    for (const [idKey, providerKey, modelKey] of [
      ['decisionModelId', 'decisionProviderId', 'decision'],
      ['positionModelId', 'positionProviderId', 'position'],
      ['verifyModelId', 'verifyProviderId', 'verify'],
      ['locateModelId', 'locateProviderId', 'locate'],
      ['locateVerifyModelId', 'locateVerifyProviderId', 'locateVerify']
    ] as const) {
      compactRefSlot(pipe, idKey, providerKey, modelKey)
    }
    if (out.computerPipelineLlm.byTier) {
      const byTier: Record<string, TierPipelineLlm> = {}
      for (const [mode, tier] of Object.entries(out.computerPipelineLlm.byTier)) {
        const next = { ...(tier ?? {}) } as Record<string, unknown>
        compactRefSlot(next, 'locateModelId', 'locateProviderId', 'locate')
        compactRefSlot(next, 'locateVerifyModelId', 'locateVerifyProviderId', 'locateVerify')
        compactRefSlot(next, 'verifyModelId', 'verifyProviderId', 'verify')
        byTier[mode] = next as TierPipelineLlm
      }
      pipe.byTier = byTier
    }
    out.computerPipelineLlm = pipe as ComputerPipelineLlmSettings
  }
  return out
}

/** 只把「模型引用」相关字段按目录重新解析一遍（合并视图 / 保存回填共用）。 */
function normalizeModelRefMaps(s: ModelSettings): ModelSettings {
  const catalog = buildModelCatalog(s.providers)
  const activeProviderId = s.activeProviderId ?? ''
  return {
    ...s,
    agentDefaultModels: normalizeAgentDefaultModels(
      s.agentDefaultModels as Record<string, unknown>,
      activeProviderId,
      catalog
    ),
    mediaModelOverrides: normalizeMediaModelOverrides(
      s.mediaModelOverrides,
      activeProviderId,
      catalog
    ),
    mediaUnderstanding: normalizeMediaUnderstandingModels(
      s.mediaUnderstanding,
      activeProviderId,
      catalog
    ),
    webSearchLlm:
      normalizeTierLlmConfig(
        { ...emptyWebSearchLlm(), ...(s.webSearchLlm ?? {}) },
        activeProviderId,
        catalog
      ) ?? emptyWebSearchLlm(),
    agentModeLlm: normalizeAgentModeLlm(s.agentModeLlm, activeProviderId, catalog),
    computerPipelineLlm: normalizePipelineLlm(s.computerPipelineLlm, activeProviderId, catalog)
  }
}

function normalizeMergedSettings(s: ModelSettings, activeId: string): ModelSettings {
  const migrated = migratePlannerSettingsFields(s)
  const contextBudgetTokens = normalizeContextBudgetTokens(
    s.contextBudgetTokens ?? (s as { contextBudgetChars?: number }).contextBudgetChars
  )
  const providersNorm = normalizeProviders(
    migrated.providers,
    undefined,
    globalGenFallbackFrom({ ...migrated, contextBudgetTokens })
  )
  // 模型引用一律按目录里的显式 id 解析；解析不出来的（目录里没 id）继续用
  // 服务商 + 名字展示，写盘时也退回老形状。
  return normalizeModelRefMaps({
    ...migrated,
    providers: providersNorm,
    workspaceRoot: s.workspaceRoot ?? '',
    leadAgentId: (s.leadAgentId ?? '').trim() || DEFAULT_LEAD_AGENT_ID,
    contextCompressionEnabled: true,
    contextBudgetTokens,
    contextKeepRecentUserTurns: s.contextKeepRecentUserTurns ?? 3,
    contextSummaryMaxTokens: s.contextSummaryMaxTokens ?? 1024,
    maxToolRounds: normalizeToolRounds(s.maxToolRounds),
    fileReadMaxBytes: s.fileReadMaxBytes ?? 65_536,
    fileLineMaxBytes: s.fileLineMaxBytes ?? 1024,
    fileGrepMaxResults: s.fileGrepMaxResults ?? 50,
    terminalOutputMaxBytes: s.terminalOutputMaxBytes ?? 16_384,
    terminalTimeoutSeconds: s.terminalTimeoutSeconds ?? 30,
    terminalMaxWallHours: s.terminalMaxWallHours ?? 24,
    attachmentUploadMaxBytes: s.attachmentUploadMaxBytes ?? 100 * 1024 * 1024,
    maxSubAgentToolRounds: normalizeSubAgentToolRounds(s.maxSubAgentToolRounds),
    maxSubAgentSpawnDepth: s.maxSubAgentSpawnDepth ?? 2,
    maxChildrenPerAgent: clampMaxChildrenPerAgent(s.maxChildrenPerAgent),
    rawContentViewEnabled: s.rawContentViewEnabled === true,
    debugDumpLlmPrompts: s.debugDumpLlmPrompts === true,
    terminalEnvOverrides: { ...(s.terminalEnvOverrides ?? {}) },
    debugMenusEnabled: s.debugMenusEnabled === true,
    taskBoardShowChildBoards: migrated.taskBoardShowChildBoards === true,
    agentTaskBoardHistoryTrim: { ...(s.agentTaskBoardHistoryTrim ?? {}) },
    computerHumanLike: s.computerHumanLike === true,
    computerMouseFluctuationPercent: clampComputerMouseFluctuationPercent(
      s.computerMouseFluctuationPercent
    ),
    computerDelegation: normalizeComputerDelegation(s.computerDelegation),
    computerAutoSwitchMonitor: s.computerAutoSwitchMonitor !== false,
    theme: (s.theme as ThemePreference) ?? 'system',
    agentUiOverrides: { ...(s.agentUiOverrides ?? {}) },
    agentPerformanceModes: { ...(s.agentPerformanceModes ?? {}) },
    parallelToolExecutionEnabled: s.parallelToolExecutionEnabled !== false,
    maxParallelToolCalls: s.maxParallelToolCalls,
    maxParallelSubAgents: s.maxParallelSubAgents,
    maxParallelMediaJobs: s.maxParallelMediaJobs,
    maxConcurrentRuns: Number.isFinite(Number(s.maxConcurrentRuns)) && Number(s.maxConcurrentRuns) >= 1
      ? Math.floor(Number(s.maxConcurrentRuns))
      : 4
  })
}

function globalGenFallbackFrom(st?: Pick<ModelSettings, 'temperature' | 'maxTokens' | 'contextBudgetTokens'>): RuntimeGenFallback {
  return {
    temperature: () => st?.temperature ?? DEFAULT_MODEL_TEMPERATURE,
    maxTokens: () => st?.maxTokens ?? 64_000,
    contextBudgetTokens: () => st?.contextBudgetTokens ?? DEFAULT_CONTEXT_BUDGET_TOKENS
  }
}

/** 兜底：后端尚未把平台模板建成 provider 时，由前端按 platformProviders 构建平台服务商。 */
function platformTemplateProviders(
  templates?: PlatformSettings['platformProviders']
): ProviderConfig[] {
  return normalizePlatformProviderTemplates(templates)
}

/**
 * WEB non-admin responses omit `terminalEnvOverrides`. Keep the in-memory map when
 * the field is absent. Empty `{}` from an authoritative session save is kept as-is
 * (callers clear the local draft before save when deleting all rows).
 */
function retainTerminalEnvOverrides(
  mergedIn?: Record<string, string>,
  prevMerged?: Record<string, string>
): Record<string, string> {
  const previous = prevMerged ?? {}
  if (mergedIn === undefined) return { ...previous }
  return { ...mergedIn }
}

// 平台服务商完全由平台目录下发；本地不再内置任何平台模型固定配置。
const defaultProviders: ProviderConfig[] = []

/** Normalize provider entries from API; merge legacy root `reasoningInMessages` when per-provider value is absent. */
function normalizeProvider(
  p: ProviderConfig,
  legacyReasoning?: boolean,
  globalFallback?: RuntimeGenFallback
): ProviderConfig {
  const modelConfigs: NonNullable<ProviderConfig['modelConfigs']> = {}
  for (const [id, over] of Object.entries(p.modelConfigs ?? {})) {
    modelConfigs[id] =
      over.contextBudgetTokens !== undefined
        ? { ...over, contextBudgetTokens: clampContextBudgetTokens(over.contextBudgetTokens) }
        : { ...over }
  }
  const base: ProviderConfig = {
    ...p,
    // 旧数据或异常响应可能缺 models；设置页模板会读 models.length，必须是数组。
    models: Array.isArray(p.models) ? [...p.models] : [],
    modelConfigs,
    contextBudgetTokens:
      p.contextBudgetTokens !== undefined
        ? clampContextBudgetTokens(p.contextBudgetTokens)
        : p.contextBudgetTokens,
    reasoningInMessages:
      p.reasoningInMessages !== undefined
        ? p.reasoningInMessages
        : legacyReasoning !== undefined
          ? legacyReasoning
          : undefined
  }
  const fallback = globalFallback ?? {
    temperature: () => DEFAULT_MODEL_TEMPERATURE,
    maxTokens: () => DEFAULT_MODEL_MAX_TOKENS,
    contextBudgetTokens: () => DEFAULT_CONTEXT_BUDGET_TOKENS
  }
  return {
    ...base,
    modelConfigs: pruneInheritedModelConfigs(base, base.modelConfigs, fallback)
  }
}

function normalizeProviders(
  list: ProviderConfig[] | undefined,
  legacyReasoning?: boolean,
  globalFallback?: RuntimeGenFallback
): ProviderConfig[] {
  const raw = list ?? []
  return raw.map(p => normalizeProvider(p, legacyReasoning, globalFallback))
}

/** 一条引用槽（管道阶段 / 档位覆盖）：解析后的三键。 */
interface RefSlot {
  modelId?: string
  providerId: string
  model: string
}

function normalizeRefSlot(
  catalog: ModelCatalog,
  modelId: string | undefined,
  providerId: string | undefined,
  model: string | undefined,
  activeProviderId: string
): RefSlot {
  const resolved = resolveModelRefSlots(catalog, modelId, providerId, model, activeProviderId)
  if (!resolved) return { providerId: '', model: '' }
  const out: RefSlot = { providerId: resolved.providerId, model: resolved.model }
  if (resolved.modelId) out.modelId = resolved.modelId
  return out
}

/** 引用归一化：`{modelId}` / `{providerId, model}` / 裸字符串 都读成同一形状。 */
function normalizeModelRef(
  raw: unknown,
  catalog: ModelCatalog,
  activeProviderId: string
): AgentModelRef | undefined {
  const resolved = resolveModelRef(raw, catalog, activeProviderId)
  if (!resolved) return undefined
  const ref: AgentModelRef = { providerId: resolved.providerId, model: resolved.model }
  if (resolved.modelId) ref.modelId = resolved.modelId
  return ref
}

function normalizeAgentDefaultModels(
  raw: Record<string, AgentModelRef> | Record<string, unknown> | undefined,
  activeProviderId: string,
  catalog: ModelCatalog
): Record<string, AgentModelRef> {
  const out: Record<string, AgentModelRef> = {}
  if (!raw || typeof raw !== 'object') return out
  for (const [k, v] of Object.entries(raw)) {
    const ref = normalizeModelRef(v, catalog, activeProviderId)
    if (ref) out[k] = ref
  }
  return out
}

/** 媒体生成覆盖：同一条引用规则。 */
function normalizeMediaModelOverrides(
  raw: MediaModelOverrides | undefined,
  activeProviderId: string,
  catalog: ModelCatalog
): MediaModelOverrides {
  const out: MediaModelOverrides = {}
  for (const [kind, value] of Object.entries(raw ?? {})) {
    const ref = normalizeModelRef(value, catalog, activeProviderId)
    if (ref) out[kind as keyof MediaModelOverrides] = ref
  }
  return out
}

/** 档位配置：模型引用按 id 查表，思考参数原样保留。 */
function normalizeTierLlmConfig(
  raw: PerformanceModeLlmConfig | undefined,
  activeProviderId: string,
  catalog: ModelCatalog
): PerformanceModeLlmConfig | undefined {
  if (!raw) return undefined
  const slot = normalizeRefSlot(catalog, raw.modelId, raw.providerId, raw.model, activeProviderId)
  const out: PerformanceModeLlmConfig = { ...raw, providerId: slot.providerId, model: slot.model }
  if (slot.modelId) out.modelId = slot.modelId
  else delete out.modelId
  return out
}

function normalizeMediaUnderstandingModels(
  raw: MediaUnderstandingModels | undefined,
  activeProviderId: string,
  catalog: ModelCatalog
): MediaUnderstandingModels {
  const out: MediaUnderstandingModels = {}
  for (const [kind, cfg] of Object.entries(raw ?? {})) {
    const normalized = normalizeTierLlmConfig(cfg, activeProviderId, catalog)
    if (normalized) out[kind as MediaKind] = normalized
  }
  return out
}

function normalizeAgentModeLlm(
  raw: AgentModeLlmMap | undefined,
  activeProviderId: string,
  catalog: ModelCatalog
): AgentModeLlmMap {
  const out: AgentModeLlmMap = {}
  for (const [agentId, modes] of Object.entries(raw ?? {})) {
    if (!modes || typeof modes !== 'object') continue
    const next: Partial<Record<PerformanceModeKey, PerformanceModeLlmConfig>> = {}
    for (const [mode, cfg] of Object.entries(modes)) {
      const normalized = normalizeTierLlmConfig(
        cfg as PerformanceModeLlmConfig,
        activeProviderId,
        catalog
      )
      if (normalized) next[mode as PerformanceModeKey] = normalized
    }
    if (Object.keys(next).length) out[agentId] = next
  }
  return out
}

function normalizePipelineLlm(
  raw: ComputerPipelineLlmSettings | undefined,
  activeProviderId: string,
  catalog: ModelCatalog
): ComputerPipelineLlmSettings {
  const src = raw ?? {}
  const srcRec = src as Record<string, unknown>
  const out: ComputerPipelineLlmSettings = { ...src }
  const slots: Array<[string, string, string, string]> = [
    ['decisionModelId', 'decisionProviderId', 'decision', 'decisionModelId'],
    ['positionModelId', 'positionProviderId', 'position', 'positionModelId'],
    ['verifyModelId', 'verifyProviderId', 'verify', 'verifyModelId'],
    ['locateModelId', 'locateProviderId', 'locate', 'locateModelId'],
    ['locateVerifyModelId', 'locateVerifyProviderId', 'locateVerify', 'locateVerifyModelId']
  ]
  for (const [idKey, providerKey, modelKey, idOut] of slots) {
    const slot = normalizeRefSlot(
      catalog,
      srcRec[idKey] as string | undefined,
      srcRec[providerKey] as string | undefined,
      srcRec[modelKey] as string | undefined,
      activeProviderId
    )
    ;(out as Record<string, unknown>)[modelKey] = slot.model
    ;(out as Record<string, unknown>)[providerKey] = slot.providerId
    if (slot.modelId) (out as Record<string, unknown>)[idOut] = slot.modelId
    else delete (out as Record<string, unknown>)[idOut]
  }
  const byTier: Record<string, TierPipelineLlm> = {}
  for (const [mode, tier] of Object.entries(src.byTier ?? {})) {
    const next: TierPipelineLlm = { ...(tier ?? {}) }
    const tierSlots: Array<[string, string, string]> = [
      ['locateModelId', 'locateProviderId', 'locate'],
      ['locateVerifyModelId', 'locateVerifyProviderId', 'locateVerify'],
      ['verifyModelId', 'verifyProviderId', 'verify']
    ]
    for (const [idKey, providerKey, modelKey] of tierSlots) {
      const slot = normalizeRefSlot(
        catalog,
        (tier as Record<string, unknown> | undefined)?.[idKey] as string | undefined,
        (tier as Record<string, unknown> | undefined)?.[providerKey] as string | undefined,
        (tier as Record<string, unknown> | undefined)?.[modelKey] as string | undefined,
        activeProviderId
      )
      ;(next as Record<string, unknown>)[modelKey] = slot.model
      ;(next as Record<string, unknown>)[providerKey] = slot.providerId
      if (slot.modelId) (next as Record<string, unknown>)[idKey] = slot.modelId
      else delete (next as Record<string, unknown>)[idKey]
      // 档位只保留「真正写过」的槽位：空槽整体删掉，落回全局继承。
      if (!slot.model && !slot.modelId) {
        delete (next as Record<string, unknown>)[modelKey]
        delete (next as Record<string, unknown>)[providerKey]
      }
    }
    byTier[mode] = next
  }
  out.byTier = byTier
  return out
}

/** 三档取值只认 off/confirm/auto；未知值一律回落到默认档，避免放行。 */
function normalizeComputerDelegation(raw: unknown): ComputerDelegation {
  return raw === 'off' || raw === 'auto' ? raw : 'confirm'
}

export const useSettingsStore = defineStore('settings', () => {
  const userSettings = ref<UserSettings>({
    theme: 'system',
    uiLocale: 'system',
    agentSkillState: {}
  })
  const platformSettings = ref<PlatformSettings>(defaultPlatformSettings())
  const settings = ref<ModelSettings>({
    ...defaultPlatformSettings(),
    activeProviderId: '',
    model: '',
    temperature: DEFAULT_MODEL_TEMPERATURE,
    maxTokens: 64_000,
    hasKey: false,
    toolApprovalMode: 'auto',
    workspaceRoot: '',
    leadAgentId: 'general',
    contextCompressionEnabled: true,
    contextBudgetTokens: DEFAULT_CONTEXT_BUDGET_TOKENS,
    contextKeepRecentUserTurns: 3,
    contextSummaryMaxTokens: 1024,
    maxToolRounds: DEFAULT_TOOL_ROUNDS,
    fileReadMaxBytes: 65_536,
    fileLineMaxBytes: 1024,
    fileGrepMaxResults: 50,
    terminalOutputMaxBytes: 16_384,
    terminalTimeoutSeconds: 30,
    terminalMaxWallHours: 24,
    attachmentUploadMaxBytes: 100 * 1024 * 1024,
    maxSubAgentToolRounds: DEFAULT_SUB_AGENT_TOOL_ROUNDS,
    maxSubAgentSpawnDepth: 2,
    maxChildrenPerAgent: defaultMaxChildrenPerAgent(),
    rawContentViewEnabled: false,
    debugDumpLlmPrompts: false,
    terminalEnvOverrides: {},
    debugMenusEnabled: false,
    taskBoardShowChildBoards: false,
    agentDefaultModels: {},
    agentTaskBoardHistoryTrim: {},
    computerHumanLike: true,
    computerMouseFluctuationPercent: DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT,
    computerDelegation: 'confirm',
    computerAutoSwitchMonitor: true,
    agentUiOverrides: {},
    mediaModelOverrides: {},
    computerPipelineLlm: {
      decision: '',
      position: '',
      verify: '',
      decisionProviderId: '',
      positionProviderId: '',
      verifyProviderId: '',
      positionThinkingIntensity: 'medium',
      verifyThinkingIntensity: 'off'
    },
    agentModeLlm: defaultAgentModeLlm(),
    mediaUnderstanding: {},
    webSearchLlm: emptyWebSearchLlm(),
    agentPerformanceModes: { general: 'standard', coder: 'standard' },
    parallelToolExecutionEnabled: true,
    theme: 'system'
  } as ModelSettings)
  const canEditPlatform = ref(false)
  const isPlatformAdmin = ref(false)
  const isLocalAdmin = ref(false)
  const loading = ref(false)
  const testing = ref(false)
  const testResult = ref<{ ok: boolean; latencyMs: number; message: string } | null>(null)

  function applyEffectiveView(view: EffectiveSettingsView) {
    const uiLocale = normalizeUiLocalePreference(view.user.uiLocale) as UiLocalePreference
    userSettings.value = {
      ...view.user,
      theme: (view.user.theme as ThemePreference) ?? 'system',
      uiLocale
    }
    applyUiLocale(uiLocale)
    // WEB non-admin responses omit debug / mode-LLM fields. Preserve the current
    // in-memory values when the payload lacks them so save→reopen does not snap
    // back to built-in defaults (admins now receive these fields from the API).
    const platformIn = view.platform ?? ({} as PlatformSettings)
    const mergedIn = view.merged ?? ({} as ModelSettings)
    const prevPlatform = platformSettings.value
    const prevMerged = settings.value
    const retainedTerminalEnv = retainTerminalEnvOverrides(
      mergedIn.terminalEnvOverrides,
      prevMerged.terminalEnvOverrides
    )
    const fromTemplates = platformTemplateProviders(platformIn.platformProviders)
    const platformSource = platformIn.providers?.length
      ? platformIn.providers
      : fromTemplates
    const normalizedPlatformProviders = normalizeProviders(
      platformSource,
      undefined,
      globalGenFallbackFrom(mergedIn)
    )
    platformSettings.value = {
      ...defaultPlatformSettings(),
      ...platformIn,
      providers: normalizedPlatformProviders
    }
    canEditPlatform.value = view.canEditPlatform
    isPlatformAdmin.value = view.isPlatformAdmin
    isLocalAdmin.value = view.isLocalAdmin === true
    const activeId = mergedIn.activeProviderId || ''
    // 身份是 (source, id)：同名的用户服务商和平台服务商是两条独立记录，
    // 只按 id 匹配会把其中一条吞掉（平台服务商被显示成自定义服务）。
    const providerKey = (p: { id: string; source?: string }) =>
      `${p.source ?? 'platform'}::${p.id}`
    const platformByKey = new Map(normalizedPlatformProviders.map(provider => [providerKey(provider), provider]))
    const seenMerged = new Set<string>()
    const mergedProviders: ProviderConfig[] = (mergedIn.providers ?? []).map(provider => {
      seenMerged.add(providerKey(provider))
      const source = (provider.source ?? 'platform') as 'user' | 'platform'
      const plat = platformByKey.get(`${source}::${provider.id}`)
      if (!plat) return { ...provider, source }
      // 同 source 同 id 才合并：平台目录拥有 platform 条目的名称/地址/模型名单，
      // user 条目归用户自己管（桌面 fork 或 standalone 自定义服务）。
      if (source === 'user') {
        return {
          ...provider,
          source: 'user',
          modelConfigs: mergePlatformModelConfigs(plat.modelConfigs, provider.modelConfigs)
        }
      }
      return {
        ...provider,
        source: 'platform',
        name: plat.name || provider.name,
        baseUrl: plat.baseUrl || provider.baseUrl,
        models: plat.models.length ? [...plat.models] : (provider.models ?? []),
        modelConfigs: mergePlatformModelConfigs(plat.modelConfigs, provider.modelConfigs)
      }
    })
    for (const plat of normalizedPlatformProviders) {
      const key = providerKey({ ...plat, source: 'platform' })
      if (seenMerged.has(key)) continue
      mergedProviders.push({ ...plat, source: 'platform' })
    }
    // 历史数据里可能存在同 (source,id) 的重复条目（旧版本按 id 判定 source 时写进去的）。
    // 收敛成一条，优先保留带 key 的，避免设置页出现"同一服务两行、一行没密钥"。
    const dedupedProviders: ProviderConfig[] = []
    const indexByKey = new Map<string, number>()
    for (const provider of mergedProviders) {
      const key = providerKey(provider)
      const at = indexByKey.get(key)
      if (at === undefined) {
        indexByKey.set(key, dedupedProviders.length)
        dedupedProviders.push(provider)
        continue
      }
      const prev = dedupedProviders[at]
      if (!prev.apiKey && provider.apiKey) dedupedProviders[at] = provider
    }
    const nextMerged = {
      ...mergedIn,
      providers: dedupedProviders,
      // Keep session debug toggles when WEB omitted them from the response.
      debugMenusEnabled:
        mergedIn.debugMenusEnabled ?? prevMerged.debugMenusEnabled,
      rawContentViewEnabled:
        mergedIn.rawContentViewEnabled ?? prevMerged.rawContentViewEnabled,
      debugDumpLlmPrompts:
        mergedIn.debugDumpLlmPrompts ?? prevMerged.debugDumpLlmPrompts,
      // Same treatment as its neighbours: this switch decides whether captures
      // reach disk, and a response that omits it would otherwise leave the
      // dialog reading `undefined`, i.e. unticked, no matter what the file says.
      debugSaveComputerCaptures:
        mergedIn.debugSaveComputerCaptures ?? prevMerged.debugSaveComputerCaptures,
      terminalEnvOverrides: { ...retainedTerminalEnv },
      taskBoardShowChildBoards:
        mergedIn.taskBoardShowChildBoards ?? prevMerged.taskBoardShowChildBoards,
      agentUiOverrides:
        mergedIn.agentUiOverrides ?? prevMerged.agentUiOverrides,
      agentModeLlm: mergedIn.agentModeLlm ?? prevMerged.agentModeLlm ?? {},
      mediaUnderstanding: mergedIn.mediaUnderstanding ?? prevMerged.mediaUnderstanding ?? {},
      webSearchLlm: mergedIn.webSearchLlm ?? prevMerged.webSearchLlm ?? emptyWebSearchLlm(),
      computerPipelineLlm:
        mergedIn.computerPipelineLlm ?? prevMerged.computerPipelineLlm ?? {}
    }
    settings.value = normalizeMergedSettings(nextMerged, activeId)
    applyTheme(settings.value.theme)
  }

  function storeGlobalGenFallbackFrom(st?: Pick<ModelSettings, 'temperature' | 'maxTokens' | 'contextBudgetTokens'>): RuntimeGenFallback {
    return {
      temperature: () => st?.temperature ?? settings.value.temperature,
      maxTokens: () => st?.maxTokens ?? settings.value.maxTokens,
      contextBudgetTokens: () => st?.contextBudgetTokens ?? settings.value.contextBudgetTokens
    }
  }

  const activeProvider = computed((): ProviderConfig | undefined => {
    const list = settings.value.providers
    if (!list.length) return undefined
    return list.find(p => p.id === settings.value.activeProviderId) ?? list[0]
  })

  const activeBaseUrl = computed(() => activeProvider.value?.baseUrl ?? '')
  const activeModelList = computed(() => activeProvider.value?.models ?? [])

  /** Effective reasoning flag for active provider + current `settings.model` (model override wins). */
  const effectiveReasoningInMessages = computed((): boolean => {
    const st = settings.value
    const provs = st.providers
    if (!provs.length) return false
    const p = provs.find(x => x.id === st.activeProviderId) ?? provs[0]
    const model = st.model.trim()
    const over = p.modelConfigs?.[model]
    if (over?.reasoningInMessages !== undefined) return over.reasoningInMessages
    if (p.reasoningInMessages !== undefined) return p.reasoningInMessages
    return false
  })

  function modelGenerationFromConfig(
    p: ProviderConfig,
    model: string
  ): { temperature: number; maxTokens: number } {
    const over = p.modelConfigs?.[model.trim()]
    return {
      temperature: over?.temperature ?? p.temperature ?? stFallbackTemperature(),
      maxTokens: over?.maxTokens ?? p.maxTokens ?? stFallbackMaxTokens()
    }
  }

  function stFallbackTemperature(): number {
    const t = settings.value.temperature
    return Number.isFinite(t) && t >= 0 ? t : DEFAULT_MODEL_TEMPERATURE
  }

  function stFallbackMaxTokens(): number {
    const n = settings.value.maxTokens
    return n && n >= 64 ? n : DEFAULT_MODEL_MAX_TOKENS
  }

  /** Effective temperature for active provider + current model. */
  const effectiveTemperature = computed((): number => {
    const st = settings.value
    const p = st.providers.find(x => x.id === st.activeProviderId) ?? st.providers[0]
    if (!p) return stFallbackTemperature()
    return modelGenerationFromConfig(p, st.model).temperature
  })

  /** Effective max output tokens for active provider + current model. */
  const effectiveMaxTokens = computed((): number => {
    const st = settings.value
    const p = st.providers.find(x => x.id === st.activeProviderId) ?? st.providers[0]
    if (!p) return stFallbackMaxTokens()
    return modelGenerationFromConfig(p, st.model).maxTokens
  })

  /** 所有 provider 的所有模型合并列表（带 provider 标识） */
  /** 模型目录（显式 id → 服务商 + 名字）。所有引用展示/选择都过它。 */
  const modelCatalog = computed(() => buildModelCatalog(settings.value.providers))

  const allModels = computed(() => {
    const result: Array<{ model: string; providerId: string; providerName: string }> = []
    for (const p of settings.value.providers) {
      for (const m of p.models ?? []) {
        result.push({ model: m, providerId: p.id, providerName: p.name })
      }
    }
    return result
  })

  const visionModels = computed(() =>
    allModels.value.filter(item =>
      modelSupportsVision(settings.value.providers, item.providerId, item.model)
    )
  )

  const audioModels = computed(() =>
    allModels.value.filter(item =>
      modelSupportsAudioTranscription(settings.value.providers, item.providerId, item.model)
    )
  )

  const imageGenerationModels = computed(() =>
    allModels.value.filter(item =>
      modelCanGenerateImage(settings.value.providers, item.providerId, item.model)
    )
  )

  const videoGenerationModels = computed(() =>
    allModels.value.filter(item =>
      modelCanGenerateVideo(settings.value.providers, item.providerId, item.model)
    )
  )

  async function load() {
    loading.value = true
    const view = await getSettings().catch(() => null)
    if (view) {
      applyEffectiveView(view)
    }
    loading.value = false
  }

  function createUserSnapshot(patch: Partial<UserSettings>): UserSettings {
    // Live tier maps live on the merged view. userSettings can still be the
    // last GET (empty maps for non-admins before this fix). Spreading only
    // userSettings would persist stale defaults and wipe a custom fast tier
    // when saving another field (e.g. switching the standard-tier model).
    return compactRefsForDisk(
      cloneJson({
        ...userSettings.value,
        agentModeLlm: settings.value.agentModeLlm ?? userSettings.value.agentModeLlm,
        mediaUnderstanding: settings.value.mediaUnderstanding ?? userSettings.value.mediaUnderstanding,
        webSearchLlm: settings.value.webSearchLlm ?? userSettings.value.webSearchLlm ?? emptyWebSearchLlm(),
        ...patch
      })
    )
  }

  async function saveUserSnapshot(snapshot: UserSettings) {
    if (snapshot.theme !== undefined) applyTheme(snapshot.theme)
    if (snapshot.uiLocale !== undefined) applyUiLocale(snapshot.uiLocale)
    const view = await updateUserSettings(cloneJson(snapshot))
    // Only refresh the user slice. A full applyEffectiveView would re-apply the
    // still-stale platform map (often `terminalEnvOverrides: {}`) and wipe session
    // debug drafts captured earlier in the same settings-footer save.
    const uiLocale = normalizeUiLocalePreference(view.user.uiLocale) as UiLocalePreference
    const user = {
      ...view.user,
      theme: (view.user.theme as ThemePreference) ?? 'system',
      uiLocale
    }
    userSettings.value = user
    applyUiLocale(uiLocale)
    // 后端 update_user_settings 会把空/掩码的 apiKey 从内存 key 池回填后再落盘，
    // 返回的 merged.providers 才是最新的 key 状态。若不把 providers 同步回来，
    // 本地 merged 视图里编辑项的 apiKey 停留在保存前被置空的值，UI 会显示
    // 「保存后 key 丢了」（后端其实已存好，重启后又恢复）。只刷新 merged 的
    // provider/模型相关字段，不动 platform map 与 session debug drafts。
    const mergedIn = view.merged ?? ({} as ModelSettings)
    const nextMerged: ModelSettings = {
      ...settings.value,
      providers: normalizeProviders(
        mergedIn.providers,
        undefined,
        storeGlobalGenFallbackFrom(mergedIn)
      ),
      activeProviderId: mergedIn.activeProviderId ?? settings.value.activeProviderId,
      model: mergedIn.model ?? settings.value.model,
      temperature: mergedIn.temperature ?? settings.value.temperature,
      maxTokens: mergedIn.maxTokens ?? settings.value.maxTokens,
      fileReadMaxBytes: mergedIn.fileReadMaxBytes ?? user.fileReadMaxBytes ?? settings.value.fileReadMaxBytes,
      fileLineMaxBytes: mergedIn.fileLineMaxBytes ?? user.fileLineMaxBytes ?? settings.value.fileLineMaxBytes,
      fileGrepMaxResults:
        mergedIn.fileGrepMaxResults ?? user.fileGrepMaxResults ?? settings.value.fileGrepMaxResults,
      terminalOutputMaxBytes:
        mergedIn.terminalOutputMaxBytes
        ?? user.terminalOutputMaxBytes
        ?? settings.value.terminalOutputMaxBytes,
      terminalTimeoutSeconds:
        mergedIn.terminalTimeoutSeconds
        ?? user.terminalTimeoutSeconds
        ?? settings.value.terminalTimeoutSeconds,
      terminalMaxWallHours:
        mergedIn.terminalMaxWallHours
        ?? user.terminalMaxWallHours
        ?? settings.value.terminalMaxWallHours,
      attachmentUploadMaxBytes:
        mergedIn.attachmentUploadMaxBytes
        ?? user.attachmentUploadMaxBytes
        ?? settings.value.attachmentUploadMaxBytes,
      maxToolRounds: mergedIn.maxToolRounds ?? user.maxToolRounds ?? settings.value.maxToolRounds,
      maxSubAgentToolRounds: normalizeSubAgentToolRounds(
        mergedIn.maxSubAgentToolRounds
        ?? user.maxSubAgentToolRounds
        ?? settings.value.maxSubAgentToolRounds
      ),
      maxChildrenPerAgent: clampMaxChildrenPerAgent(
        mergedIn.maxChildrenPerAgent
        ?? user.maxChildrenPerAgent
        ?? settings.value.maxChildrenPerAgent
      ),
      toolApprovalMode: mergedIn.toolApprovalMode ?? user.toolApprovalMode ?? settings.value.toolApprovalMode,
      computerHumanLike: mergedIn.computerHumanLike ?? user.computerHumanLike ?? settings.value.computerHumanLike,
      computerMouseFluctuationPercent: clampComputerMouseFluctuationPercent(
        mergedIn.computerMouseFluctuationPercent
        ?? user.computerMouseFluctuationPercent
        ?? settings.value.computerMouseFluctuationPercent
      ),
      computerDelegation: normalizeComputerDelegation(
        mergedIn.computerDelegation ?? user.computerDelegation ?? settings.value.computerDelegation
      ),
      computerAutoSwitchMonitor:
        mergedIn.computerAutoSwitchMonitor
        ?? user.computerAutoSwitchMonitor
        ?? settings.value.computerAutoSwitchMonitor,
      contextCompressionEnabled: true,
      contextBudgetTokens:
        mergedIn.contextBudgetTokens
        ?? user.contextBudgetTokens
        ?? settings.value.contextBudgetTokens,
      contextKeepRecentUserTurns:
        mergedIn.contextKeepRecentUserTurns
        ?? user.contextKeepRecentUserTurns
        ?? settings.value.contextKeepRecentUserTurns,
      // WEB 非 admin 会剥掉调试字段：省略时保留内存值，不能当成 false。
      taskBoardShowChildBoards:
        mergedIn.taskBoardShowChildBoards
        ?? user.taskBoardShowChildBoards
        ?? settings.value.taskBoardShowChildBoards,
      rawContentViewEnabled:
        mergedIn.rawContentViewEnabled
        ?? user.rawContentViewEnabled
        ?? settings.value.rawContentViewEnabled,
      agentUiOverrides:
        mergedIn.agentUiOverrides
        ?? user.agentUiOverrides
        ?? settings.value.agentUiOverrides,
      mediaModelOverrides:
        mergedIn.mediaModelOverrides
        ?? user.mediaModelOverrides
        ?? settings.value.mediaModelOverrides,
      // 并发项必须写回 merged：设置弹窗关闭再开会从 settings 回填。
      // Option 字段省略表示「跟 CPU」，不能用旧 merged 数字兜底，否则改回自动后界面仍显示上次的值。
      parallelToolExecutionEnabled:
        mergedIn.parallelToolExecutionEnabled
        ?? user.parallelToolExecutionEnabled
        ?? settings.value.parallelToolExecutionEnabled
        ?? true,
      maxParallelToolCalls: mergedIn.maxParallelToolCalls ?? user.maxParallelToolCalls ?? null,
      maxParallelSubAgents: mergedIn.maxParallelSubAgents ?? user.maxParallelSubAgents ?? null,
      maxParallelMediaJobs: mergedIn.maxParallelMediaJobs ?? user.maxParallelMediaJobs ?? null,
      maxConcurrentRuns:
        mergedIn.maxConcurrentRuns ?? user.maxConcurrentRuns ?? settings.value.maxConcurrentRuns ?? 4,
      hasKey: mergedIn.hasKey ?? settings.value.hasKey,
      theme: user.theme,
      // 电脑模型是用户层配置，必须写回 merged，否则输入框/下一轮仍读旧值。
      agentPerformanceModes: {
        ...(settings.value.agentPerformanceModes ?? {}),
        ...(user.agentPerformanceModes ?? {}),
        ...(mergedIn.agentPerformanceModes ?? {})
      },
      mediaUnderstanding: {
        ...(settings.value.mediaUnderstanding ?? {}),
        ...(user.mediaUnderstanding ?? {}),
        ...(mergedIn.mediaUnderstanding ?? {})
      },
      webSearchLlm: {
        ...emptyWebSearchLlm(),
        ...(settings.value.webSearchLlm ?? {}),
        ...(user.webSearchLlm ?? {}),
        ...(mergedIn.webSearchLlm ?? {})
      },
      agentModeLlm: mergedIn.agentModeLlm ?? user.agentModeLlm ?? settings.value.agentModeLlm,
      computerPipelineLlm:
        mergedIn.computerPipelineLlm ?? user.computerPipelineLlm ?? settings.value.computerPipelineLlm
    }
    // 回填的引用可能是「只有 modelId」的线格式：先按目录解析出服务商 + 名字，
    // 否则保存后下拉框会空一格（读的是 providerId/model）。
    settings.value = normalizeModelRefMaps(nextMerged)
    applyTheme(user.theme)
  }

  async function saveUser(patch: Partial<UserSettings>) {
    if (patch.theme !== undefined) applyTheme(patch.theme)
    if (patch.uiLocale !== undefined) applyUiLocale(patch.uiLocale)
    await saveUserSnapshot(createUserSnapshot(patch))
  }

  function cloneJson<T>(value: T): T {
    return JSON.parse(JSON.stringify(value)) as T
  }

  function createDebugSessionSnapshot(
    patch: Partial<DebugSessionSettings> = {}
  ): DebugSessionSettings {
    return cloneJson({
      providers: settings.value.providers,
      activeProviderId: settings.value.activeProviderId,
      model: settings.value.model,
      temperature: settings.value.temperature,
      maxTokens: settings.value.maxTokens,
      computerPipelineLlm: settings.value.computerPipelineLlm ?? {},
      webSearchLlm: settings.value.webSearchLlm ?? emptyWebSearchLlm(),
      agentModeLlm: settings.value.agentModeLlm ?? {},
      mediaUnderstanding: settings.value.mediaUnderstanding ?? {},
      ...patch
    })
  }

  async function saveDebugSession(snapshot: DebugSessionSettings) {
    const applied = await updateDebugSessionSettings(cloneJson(snapshot))
    const activeProvider = applied.providers.find(
      provider => provider.id === applied.activeProviderId
    )
    const hasKey = Boolean(activeProvider?.apiKey?.trim())
    // The dedicated endpoint returns only the memory-scoped debug slice.
    // Merge it locally so WEB responses can retain debug mappings without
    // exposing the rest of the platform settings or provider credentials.
    applyEffectiveView({
      user: cloneJson(userSettings.value),
      platform: { ...platformSettings.value, ...cloneJson(applied) },
      merged: { ...settings.value, ...cloneJson(applied), hasKey },
      canEditPlatform: canEditPlatform.value,
      isPlatformAdmin: isPlatformAdmin.value,
      isLocalAdmin: isLocalAdmin.value
    })
  }

  async function saveUserPreferencesSnapshot(snapshot: UserSettings) {
    // 用户板块统一走 update_user_settings：前端只发「当前 user 层 + 板块 patch」
    // 的 UserSettings 快照，后端直接覆盖落盘，无需 merge。
    await saveUserSnapshot(snapshot)
  }

  async function saveSession(patch: Partial<UserSettings>) {
    if (patch.theme !== undefined) {
      applyTheme(patch.theme)
      settings.value.theme = patch.theme
    }
    if (Object.keys(patch).length === 0) return
    await saveUserPreferencesSnapshot(createUserSnapshot(patch))
  }

  async function saveAgentPreferences(patch: Partial<UserSettings>) {
    await saveUserPreferencesSnapshot(createUserSnapshot(patch))
  }

  async function saveModelService(patch: Partial<UserSettings>) {
    // 模型配置统一走 update_user_settings（唯一用户持久化端点）；
    // providers/activeProviderId/model/temperature/maxTokens 以板块快照落盘。
    await saveAgentPreferences(patch)
  }

  /** Apply agent UI debug/display overrides in memory (chat reflects immediately; persist via save). */
  function patchAgentUiOverride(agentId: string, patch: Partial<AgentUiConfig>) {
    const id = agentId.trim()
    if (!id) return
    const prev = settings.value.agentUiOverrides ?? {}
    settings.value.agentUiOverrides = {
      ...prev,
      [id]: { ...(prev[id] ?? {}), ...patch }
    }
  }

  async function save(patch: Partial<UserSettings>) {
    await saveSession(patch)
  }

  async function setActiveProvider(id: string) {
    const provider = settings.value.providers.find(p => p.id === id)
    if (provider) {
      settings.value.activeProviderId = id
      if (!provider.models.includes(settings.value.model)) {
        settings.value.model = provider.models[0]
      }
      // Sync the new provider's API key to backend storage and persist settings
      if (provider.apiKey) {
        await saveProviderKey(id, provider.apiKey)
      } else {
        // Clear key.dat when switching to a provider without a stored key
        // so the backend won't use a stale key from the previous provider
        await clearApiKey()
        settings.value.hasKey = false
      }
      await saveModelService({
        providers: settings.value.providers,
        activeProviderId: id,
        model: settings.value.model
      })
    }
  }

  function addProvider(provider: ProviderConfig) {
    const entry = normalizeProvider(provider, undefined, storeGlobalGenFallbackFrom())
    // 用新数组 append，勿 push 编辑中的同一对象引用，避免与 editingProvider 草稿互相污染。
    settings.value.providers = [...settings.value.providers, entry]
    settings.value.activeProviderId = entry.id
    const models = entry.models ?? []
    if (!models.includes(settings.value.model)) {
      settings.value.model = models[0] || settings.value.model
    }
  }

  function updateProvider(id: string, patch: Partial<ProviderConfig>, source?: 'user' | 'platform') {
    // 身份是 (source, id)：平台注入项和用户 fork 可能同 id 并存，
    // 只按 id 找会更新错那一条（用户点的是平台卡片，改的却是 fork）。
    const i = settings.value.providers.findIndex(
      p => p.id === id && (source === undefined || (p.source ?? 'user') === source)
    )
    if (i < 0) return
    const prev = settings.value.providers[i]
    // 勿 Object.assign(provider, patch)：嵌套 modelConfigs 在 Pinia 下可能不触发列表更新。
    // 须替换 providers[i] 并赋新数组，保证设置页服务商列表与编辑区同步刷新。
    const next = normalizeProvider(
      {
        ...prev,
        ...patch,
        models: patch.models ?? prev.models ?? [],
        modelConfigs:
          patch.modelConfigs !== undefined
            ? { ...patch.modelConfigs }
            : { ...(prev.modelConfigs ?? {}) }
      },
      undefined,
      storeGlobalGenFallbackFrom()
    )
    const list = [...settings.value.providers]
    list[i] = next
    settings.value.providers = list
    // Renaming/removing models on the active provider must keep settings.model in the list,
    // or debug-session save is rejected ("active model is not configured for provider").
    if (
      settings.value.activeProviderId === id &&
      next.models.length > 0 &&
      !next.models.includes(settings.value.model)
    ) {
      settings.value.model = next.models[0]
    }
  }

  function removeProvider(id: string) {
    const remaining = settings.value.providers.filter(p => p.id !== id)
    if (settings.value.activeProviderId === id) {
      const replacement = remaining.find(provider => provider.models.length > 0)
      if (!replacement) {
        console.warn('[settings] cannot remove the active provider without a replacement model')
        return
      }
      settings.value.activeProviderId = replacement.id
      if (!replacement.models.includes(settings.value.model)) {
        settings.value.model = replacement.models[0]
      }
    }
    settings.value.providers = remaining
  }

  async function saveProviderKey(providerId: string, key: string) {
    const provider = settings.value.providers.find(p => p.id === providerId)
    if (provider) {
      provider.apiKey = key
    }
    if (providerId === settings.value.activeProviderId) {
      await setApiKey(key)
      settings.value.hasKey = !!key
    }
  }

  async function saveKey(key: string) {
    await saveProviderKey(settings.value.activeProviderId, key)
  }

  async function removeKey() {
    await saveProviderKey(settings.value.activeProviderId, '')
    await clearApiKey()
    settings.value.hasKey = false
  }

  function getAgentDefaultModelRef(agentId: string): AgentModelRef | undefined {
    return settings.value.agentDefaultModels[agentId]
  }

  function defaultTaskBoardHistoryTrim(_agentId: string): boolean {
    return false
  }

  function isTaskBoardHistoryTrimEnabled(agentId: string): boolean {
    const id = agentId.trim() || GENERAL_AGENT_ID
    const v = settings.value.agentTaskBoardHistoryTrim?.[id]
    if (v !== undefined) return v
    return defaultTaskBoardHistoryTrim(id)
  }

  async function setTaskBoardHistoryTrim(agentId: string, enabled: boolean) {
    const id = agentId.trim() || GENERAL_AGENT_ID
    const next = { ...(settings.value.agentTaskBoardHistoryTrim ?? {}) }
    next[id] = enabled
    await save({ agentTaskBoardHistoryTrim: next })
  }

  function isComputerHumanLikeEnabled(): boolean {
    return settings.value.computerHumanLike === true
  }

  async function setComputerHumanLike(enabled: boolean) {
    await save({ computerHumanLike: enabled })
  }

  async function setAgentDefaultModel(agentId: string, ref: AgentModelRef | null) {
    const next = { ...settings.value.agentDefaultModels }
    const normalized = ref
      ? normalizeModelRef(ref, modelCatalog.value, settings.value.activeProviderId)
      : undefined
    if (!normalized) {
      delete next[agentId]
    } else {
      next[agentId] = normalized
    }
    // 弹窗里选完要能立刻读回（下拉 value 走 getAgentDefaultModelRef）。
    settings.value = { ...settings.value, agentDefaultModels: next }
    userSettings.value = { ...userSettings.value, agentDefaultModels: next }
    // 默认模型是用户配置，走持久化端点（agent-settings），重启保留。
    await saveAgentPreferences({ agentDefaultModels: next })
  }

  function getMediaModelOverride(kind: keyof MediaModelOverrides): AgentModelRef | undefined {
    return settings.value.mediaModelOverrides?.[kind]
  }

  async function setAgentPerformanceMode(agentId: string, mode: PerformanceMode) {
    const next = { ...(settings.value.agentPerformanceModes ?? {}) }
    next[agentId] = mode
    await saveAgentPreferences({ agentPerformanceModes: next })
  }

  function getAgentPerformanceMode(agentId: string): PerformanceMode {
    return settings.value.agentPerformanceModes?.[agentId] ?? 'standard'
  }

  async function setMediaUnderstandingModel(kind: MediaKind, ref: AgentModelRef | null) {
    const next: MediaUnderstandingModels = { ...(settings.value.mediaUnderstanding ?? {}) }
    const normalized = ref
      ? normalizeModelRef(ref, modelCatalog.value, settings.value.activeProviderId)
      : undefined
    if (!normalized) delete next[kind]
    else next[kind] = normalized
    await saveAgentPreferences({ mediaUnderstanding: next })
  }

  function getMediaUnderstandingModel(kind: MediaKind): AgentModelRef | undefined {
    return settings.value.mediaUnderstanding?.[kind]
  }

  async function setMediaModelOverride(
    kind: keyof MediaModelOverrides,
    ref: AgentModelRef | null
  ) {
    const next: MediaModelOverrides = { ...(settings.value.mediaModelOverrides ?? {}) }
    const normalized = ref
      ? normalizeModelRef(ref, modelCatalog.value, settings.value.activeProviderId)
      : undefined
    if (!normalized) {
      delete next[kind]
    } else {
      next[kind] = normalized
    }
    settings.value = { ...settings.value, mediaModelOverrides: next }
    userSettings.value = { ...userSettings.value, mediaModelOverrides: next }
    await saveAgentPreferences({ mediaModelOverrides: next })
  }

  async function runTest() {
    testing.value = true
    testResult.value = null
    const r = await testConnection().catch(e => ({ ok: false, latencyMs: 0, message: String(e) }))
    testResult.value = r
    testing.value = false
  }

  return {
    settings,
    userSettings,
    platformSettings,
    canEditPlatform,
    isPlatformAdmin,
    isLocalAdmin,
    loading,
    testing,
    testResult,
    activeProvider,
    activeBaseUrl,
    activeModelList,
    effectiveReasoningInMessages,
    effectiveTemperature,
    effectiveMaxTokens,
    allModels,
    modelCatalog,
    visionModels,
    audioModels,
    imageGenerationModels,
    videoGenerationModels,
    load,
    save,
    createUserSnapshot,
    saveUserSnapshot,
    saveSession,
    saveAgentPreferences,
    createDebugSessionSnapshot,
    saveDebugSession,
    applyEffectiveView,
    saveModelService,
    saveUser,
    setActiveProvider,
    addProvider,
    updateProvider,
    removeProvider,
    saveKey,
    removeKey,
    runTest,
    getAgentDefaultModelRef,
    setAgentDefaultModel,
    setAgentPerformanceMode,
    getAgentPerformanceMode,
    getMediaModelOverride,
    setMediaModelOverride,
    getMediaUnderstandingModel,
    setMediaUnderstandingModel,
    isTaskBoardHistoryTrimEnabled,
    setTaskBoardHistoryTrim,
    defaultTaskBoardHistoryTrim,
    isComputerHumanLikeEnabled,
    setComputerHumanLike,
    patchAgentUiOverride
  }
})
