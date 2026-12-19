import { computed, getCurrentInstance, inject, nextTick, onScopeDispose, provide, ref, watch, type InjectionKey, type Ref } from 'vue'
import {
  Bot,
  CircleHelp,
  Cpu,
  Database,
  Gauge,
  Info,
  Monitor,
  Moon,
  Network,
  Sparkles,
  Sun,
  UserCircle,
  Users,
  Wrench
} from 'lucide-vue-next'
import type {
  AgentDef,
  AgentUiConfig,
  ComputerDelegation,
  ComputerPipelineLlmSettings,
  TierPipelineLlm,
  PerformanceModeLlmConfig,
  MediaModelOverrides,
  PerformanceMode,
  PerformanceModeKey,
  ThemePreference
} from '../types/chat'
import { PERFORMANCE_MODE_OPTIONS } from '../types/chat'
import { DEFAULT_LEAD_AGENT_ID } from '../types/chat'
import { applyTheme } from '../lib/theme'
import { randomUuid } from '../lib/randomUuid'
import { resolveAgentUi, composerAgentLabel } from '../lib/agentUi'
import { sortComposerAgents } from '../lib/agentIcons'
import { listAgents } from '../lib/api'
import { usePlatformAuthStore } from '../stores/platformAuth'
import { useChatStore } from '../stores/chat'
import {
  clampComputerMouseFluctuationPercent,
  useSettingsStore
} from '../stores/settings'
import { splitProviderModelValue } from '../lib/modelSelectValue'
import {
  modelRefValue,
  modelSelection,
  resolveModelRefSlots,
  type ModelSelection
} from '../lib/modelCatalog'
import {
  emptyTierConfig,
  platformAgentModeDefault,
  platformComputerPipelineDefault,
  platformComputerPipelineTierDefault,
  platformMediaUnderstandingDefault,
  platformWebSearchDefault,
  withInheritedThinking
} from '../lib/platformTierDefaults'
import { preferredWebSearchTier } from '../lib/providerParams'
import { mergeTierLlmPatch, thinkingPatchFromProviderModel } from '../lib/thinkingIntensity'
import { t } from '../i18n'

export type SettingsDialogForm = ReturnType<typeof createSettingsDialogForm>

export const SettingsDialogFormKey: InjectionKey<SettingsDialogForm> = Symbol.for('SettingsDialogForm')

let activeSettingsDialogForm: SettingsDialogForm | null = null

export function provideSettingsDialogForm(deps: {
  onClose: () => void
  activeSection: Ref<string>
  debugSectionIds: ReadonlySet<string>
}) {
  const form = createSettingsDialogForm(deps)
  activeSettingsDialogForm = form
  provide(SettingsDialogFormKey, form)
  if (getCurrentInstance()) {
    onScopeDispose(() => {
      if (activeSettingsDialogForm === form) {
        activeSettingsDialogForm = null
      }
    })
  }
  return form
}

export function useSettingsDialogForm() {
  const form = inject(SettingsDialogFormKey, null) ?? activeSettingsDialogForm
  if (!form) {
    throw new Error('useSettingsDialogForm() must be used inside SettingsDialog')
  }
  return form
}

function createSettingsDialogForm(deps: {
  onClose: () => void
  activeSection: Ref<string>
  debugSectionIds: ReadonlySet<string>
  }) {
  const { onClose, activeSection, debugSectionIds } = deps

  const s = useSettingsStore()
  const platformAuth = usePlatformAuthStore()
  const chat = useChatStore()

  const platformReadOnly = computed(() => !s.canEditPlatform)

  const PERFORMANCE_MODE_UI = computed(() =>
    PERFORMANCE_MODE_OPTIONS.map(o => ({
      value: o.value,
      label: t(o.labelKey)
    }))
  )

  const PERFORMANCE_MODE_HELP = computed(() => t('settings.tiers.help'))

  const MEDIA_DEBUG_KINDS = ['image', 'audio', 'video'] as const
  type MediaDebugKind = (typeof MEDIA_DEBUG_KINDS)[number]

  // Agents whose model is picked per performance mode (fast / standard / expert)
  // through `agentModeLlm[agentId][mode]`, each with its own thinking intensity.
  const MODE_AGENT_IDS = new Set(['general', 'coder', 'computer'])

  const AGENT_MODE_USER_ROWS = computed(() => [
  { id: 'general', label: t('agents.general') },
  { id: 'coder', label: t('agents.coder') },
  { id: 'computer', label: t('agents.computer') }
  ])

  const MEDIA_MODE_USER_ROWS = computed(() => [
  { key: 'image' as MediaDebugKind, label: t('settings.mediaKinds.image') },
  { key: 'audio' as MediaDebugKind, label: t('settings.mediaKinds.audio') },
  { key: 'video' as MediaDebugKind, label: t('settings.mediaKinds.video') }
  ])

  function isModeAgent(agentId: string): boolean {
  return MODE_AGENT_IDS.has(agentId)
  }

  let debugModelSaveTimer: number | undefined

  /** 读一条档位配置：先按目录里的 id 反查服务商 + 名字（`modelId` 是权威键）。 */
  function resolveTierConfig(
    cfg: PerformanceModeLlmConfig | undefined
  ): PerformanceModeLlmConfig | undefined {
    if (!cfg) return undefined
    const resolved = resolveModelRefSlots(
      s.modelCatalog,
      cfg.modelId,
      cfg.providerId,
      cfg.model
    )
    if (!resolved) return cfg
    const next: PerformanceModeLlmConfig = {
      ...cfg,
      providerId: resolved.providerId,
      model: resolved.model
    }
    if (resolved.modelId) next.modelId = resolved.modelId
    return next
  }

  /** 写一条档位配置：目录里有显式 id 就带 id，否则保持「服务商 + 名字」。 */
  function tierConfigFromSelection(
    selection: ModelSelection,
    thinking: Partial<PerformanceModeLlmConfig>
  ): PerformanceModeLlmConfig {
    const next: PerformanceModeLlmConfig = {
      providerId: selection.providerId,
      model: selection.model,
      ...thinking
    }
    if (selection.modelId) next.modelId = selection.modelId
    return next
  }

  /** 一条管道槽位的「解析后」三键；空槽返回 null（= 继承）。 */
  function resolvePipelineSlot(
    modelId: string | undefined,
    providerId: string | undefined,
    model: string | undefined
  ) {
    const resolved = resolveModelRefSlots(s.modelCatalog, modelId, providerId, model)
    return resolved && resolved.model ? resolved : null
  }

  function scheduleDebugModelSave() {
  if (debugModelSaveTimer) window.clearTimeout(debugModelSaveTimer)
  debugModelSaveTimer = window.setTimeout(() => {
    debugModelSaveTimer = undefined
    // 档位/管道模型映射统一走 agent-settings 持久化，重启保留。
    void s
      .saveAgentPreferences({
        computerPipelineLlm: s.settings.computerPipelineLlm,
        agentModeLlm: s.settings.agentModeLlm
      })
      .catch(error => {
        console.error('[settings] failed to save debug model mapping', error)
      })
  }, 250)
  }

  function patchAgentModeLlm(agentId: string, mode: PerformanceModeKey, patch: Partial<PerformanceModeLlmConfig>) {
  const next = { ...(s.settings.agentModeLlm ?? {}) }
  const agentMap = { ...(next[agentId] ?? {}) }
  const prev = agentMap[mode] ?? agentModeLlm(agentId, mode)
  agentMap[mode] = mergeTierLlmPatch(prev, patch)
  next[agentId] = agentMap
  s.settings.agentModeLlm = next
  scheduleDebugModelSave()
  }

  function agentModeLlm(agentId: string, mode: PerformanceModeKey): PerformanceModeLlmConfig {
  const m = resolveTierConfig(s.settings.agentModeLlm?.[agentId]?.[mode])
  if (m?.model) {
    // Built-in defaults carry a model but no provider: they run on whatever
    // provider the session is currently using.
    const providerId = m.providerId?.trim() || s.settings.activeProviderId || ''
    return providerId ? { ...m, providerId } : m
  }
  if (agentId === 'web_search') {
    const preferred = preferredWebSearchTier(s.settings.providers)
    if (preferred) return withInheritedThinking(preferred, s.settings.providers)
  }
  const fallback = platformAgentModeDefault(s.platformSettings.tierDefaults, agentId, mode)
  return fallback ? withInheritedThinking(fallback, s.settings.providers) : emptyTierConfig()
  }

  function patchMediaUnderstandingModel(kind: MediaDebugKind, patch: Partial<PerformanceModeLlmConfig>) {
  const next = { ...(s.settings.mediaUnderstanding ?? {}) }
  const prev = next[kind] ?? mediaUnderstanding(kind)
  next[kind] = mergeTierLlmPatch(prev, patch)
  s.settings.mediaUnderstanding = next
  scheduleDebugModelSave()
  }

  function mediaUnderstanding(kind: MediaDebugKind): PerformanceModeLlmConfig {
  const m = resolveTierConfig(s.settings.mediaUnderstanding?.[kind])
  if (m?.providerId && m.model) return m
  const fallback = platformMediaUnderstandingDefault(s.platformSettings.tierDefaults, kind)
  return fallback ? withInheritedThinking(fallback, s.settings.providers) : emptyTierConfig()
  }

  /** 联网搜索：单模型，无档位。 */
  function webSearchLlm(): PerformanceModeLlmConfig {
  const m = resolveTierConfig(s.settings.webSearchLlm)
  if (m?.providerId && m.model) return m
  const fallback = platformWebSearchDefault(s.platformSettings.tierDefaults)
  return fallback ? withInheritedThinking(fallback, s.settings.providers) : emptyTierConfig()
  }

  function patchWebSearchLlm(patch: Partial<PerformanceModeLlmConfig>) {
  s.settings.webSearchLlm = mergeTierLlmPatch(webSearchLlm(), patch)
  scheduleDebugModelSave()
  }

  function computerPipelineLlm(): ComputerPipelineLlmSettings {
  const platformPipe = platformComputerPipelineDefault(s.platformSettings.tierDefaults)
  const current = s.settings.computerPipelineLlm ?? {}
  // 每个槽位先按目录 id 反查（id 是权威键）；空槽回落到官网下发的档位默认。
  // 官网默认值不补 id：它仍是「继承」，平台换默认时用户配置要跟着走。
  const slot = (
    id: string | undefined,
    providerId: string | undefined,
    model: string | undefined,
    defProviderId: string | undefined,
    defModel: string | undefined
  ) => {
    const own = resolvePipelineSlot(id, providerId, model)
    if (own) return own
    if (defProviderId && defModel) {
      return { modelId: '', providerId: defProviderId, model: defModel }
    }
    return { modelId: '', providerId: '', model: '' }
  }
  const decision = slot(
    current.decisionModelId,
    current.decisionProviderId,
    current.decision,
    platformPipe.decisionProviderId,
    platformPipe.decision
  )
  const position = slot(
    current.positionModelId,
    current.positionProviderId,
    current.position,
    platformPipe.positionProviderId,
    platformPipe.position
  )
  const verify = slot(
    current.verifyModelId,
    current.verifyProviderId,
    current.verify,
    platformPipe.verifyProviderId,
    platformPipe.verify
  )
  const locate = slot(
    current.locateModelId,
    current.locateProviderId,
    current.locate,
    platformPipe.locateProviderId,
    platformPipe.locate
  )
  const locateVerify = slot(
    current.locateVerifyModelId,
    current.locateVerifyProviderId,
    current.locateVerify,
    platformPipe.locateVerifyProviderId,
    platformPipe.locateVerify
  )
  const out: ComputerPipelineLlmSettings = {
    decision: decision.model,
    position: position.model,
    verify: verify.model,
    locate: locate.model,
    decisionProviderId: decision.providerId,
    positionProviderId: position.providerId,
    verifyProviderId: verify.providerId,
    locateProviderId: locate.providerId,
    positionThinkingIntensity:
      current.positionThinkingIntensity ?? platformPipe.positionThinkingIntensity ?? 'medium',
    verifyThinkingIntensity:
      current.verifyThinkingIntensity ?? platformPipe.verifyThinkingIntensity ?? 'off',
    locateThinkingIntensity:
      current.locateThinkingIntensity ?? platformPipe.locateThinkingIntensity ?? 'off',
    locateVerify: locateVerify.model,
    locateVerifyProviderId: locateVerify.providerId,
    locateVerifyThinkingIntensity:
      current.locateVerifyThinkingIntensity ?? platformPipe.locateVerifyThinkingIntensity
  }
  if (decision.modelId) out.decisionModelId = decision.modelId
  if (position.modelId) out.positionModelId = position.modelId
  if (verify.modelId) out.verifyModelId = verify.modelId
  if (locate.modelId) out.locateModelId = locate.modelId
  if (locateVerify.modelId) out.locateVerifyModelId = locateVerify.modelId
  if (current.byTier) out.byTier = current.byTier
  return out
  }

  function patchComputerPipelineLlm(patch: Partial<ComputerPipelineLlmSettings>) {
  s.settings.computerPipelineLlm = { ...computerPipelineLlm(), ...patch }
  scheduleDebugModelSave()
  }

  /** 当前 computer 档位（fast / standard / expert）。 */
  function computerTier(): string {
    // 档位单选改的是表单里的**实时**值（agentPerformanceModesLocal），保存是
    // 防抖的；只读 store 会让下面三个下拉慢一拍，看起来像「档位没同步」。
    const m =
      agentPerformanceModesLocal.value.computer ??
      (s.settings.agentPerformanceModes ?? {}).computer
    return (m ?? '').trim() || 'standard'
  }

  /**
   * 某个档位的覆盖值（**原始值**，不含全局回退）。
   *
   * 下拉框要能显示「继承」这个状态，所以这里必须返回空值而不是全局值 ——
   * 把全局值填进来，用户就再也回不到「继承」了。
   */
  function pipelineTier(mode: string): TierPipelineLlm {
    return s.settings.computerPipelineLlm?.byTier?.[mode] ?? {}
  }

  /** 只写 byTier，不碰全局字段 —— 全局值仍是被继承的那一份。 */
  function patchPipelineTier(mode: string, patch: Partial<TierPipelineLlm>) {
    const cfg = s.settings.computerPipelineLlm ?? {}
    const byTier: Record<string, TierPipelineLlm> = { ...(cfg.byTier ?? {}) }
    byTier[mode] = { ...(byTier[mode] ?? {}), ...patch }
    s.settings.computerPipelineLlm = { ...cfg, byTier }
    scheduleDebugModelSave()
  }

  /**
   * 某个档位上**写过的**思考强度；空串 = 继承。
   *
   * 下拉框必须读这个原始值而不是合并后的全局值 —— 否则选完一档，控件
   * 立刻被全局值填回去，用户看不到自己刚设的东西。
   */
  function pipelineTierIntensity(
    kind: 'locate' | 'locateVerify' | 'verify',
    mode: string = computerTier()
  ): string {
    const t = pipelineTier(mode)
    const v =
      kind === 'locate'
        ? t.locateThinkingIntensity
        : kind === 'locateVerify'
          ? t.locateVerifyThinkingIntensity
          : t.verifyThinkingIntensity
    return v ?? ''
  }

  /** 某个档位某个槽位的 `provider:model`；空 = 继承全局。 */
  function pipelineTierValue(
    kind: 'locate' | 'locateVerify' | 'verify',
    mode: string = computerTier()
  ): string {
    const t = pipelineTier(mode)
    const slot =
      kind === 'locate'
        ? resolvePipelineSlot(t.locateModelId, t.locateProviderId, t.locate)
        : kind === 'locateVerify'
          ? resolvePipelineSlot(t.locateVerifyModelId, t.locateVerifyProviderId, t.locateVerify)
          : resolvePipelineSlot(t.verifyModelId, t.verifyProviderId, t.verify)
    return modelRefValue(slot)
  }

  /** 写某个档位某个槽位的模型；空值 = 清回「继承」。 */
  function selectPipelineTierModel(
    kind: 'locate' | 'locateVerify' | 'verify',
    mode: string,
    value: string
  ) {
    const providerKey =
      kind === 'locate'
        ? 'locateProviderId'
        : kind === 'locateVerify'
          ? 'locateVerifyProviderId'
          : 'verifyProviderId'
    const modelKey = kind === 'locate' ? 'locate' : kind === 'locateVerify' ? 'locateVerify' : 'verify'
    const idKey =
      kind === 'locate'
        ? 'locateModelId'
        : kind === 'locateVerify'
          ? 'locateVerifyModelId'
          : 'verifyModelId'
    if (!value) {
      patchPipelineTier(mode, { [providerKey]: '', [modelKey]: '', [idKey]: undefined })
      return
    }
    const parsed = splitProviderModelValue(value)
    const selection = parsed ? modelSelection(parsed.providerId, parsed.model, s.modelCatalog) : null
    if (!selection) {
      console.warn('[settings] selectPipelineTierModel: invalid value', value)
      return
    }
    patchPipelineTier(mode, {
      [providerKey]: selection.providerId,
      [modelKey]: selection.model,
      [idKey]: selection.modelId || undefined
    })
  }

  /** 写某个档位某个槽位的思考强度；空值 = 继承。 */
  function setPipelineTierIntensity(
    kind: 'locate' | 'locateVerify' | 'verify',
    mode: string,
    value: string
  ) {
    const key =
      kind === 'locate'
        ? 'locateThinkingIntensity'
        : kind === 'locateVerify'
          ? 'locateVerifyThinkingIntensity'
          : 'verifyThinkingIntensity'
    patchPipelineTier(mode, { [key]: (value || undefined) as never })
  }

  /** 该档位「继承」时实际会用的思考强度：官网档位值优先，其次全局。 */
  function inheritedPipelineIntensity(
    kind: 'locate' | 'locateVerify' | 'verify',
    mode: string = computerTier()
  ): string {
    const tier = platformComputerPipelineTierDefault(s.platformSettings.tierDefaults, mode)
    const global = computerPipelineLlm()
    const v =
      (kind === 'locate'
        ? tier.locateThinkingIntensity
        : kind === 'locateVerify'
          ? tier.locateVerifyThinkingIntensity
          : tier.verifyThinkingIntensity) ??
      (kind === 'locate'
        ? global.locateThinkingIntensity
        : kind === 'locateVerify'
          ? global.locateVerifyThinkingIntensity
          : global.verifyThinkingIntensity)
    return v ?? ''
  }

  /** 「继承」选项上显示的值：这个档位没配时，实际会用哪个。 */
  function inheritedPipelineLabel(
    kind: 'locate' | 'locateVerify' | 'verify',
    mode: string = computerTier()
  ): string {
    // 官网按档位下发过的值，运行时会盖掉全局 —— 标签必须跟着说真话。
    const tier = platformComputerPipelineTierDefault(s.platformSettings.tierDefaults, mode)
    const global = computerPipelineLlm()
    const provider =
      (kind === 'locate'
        ? tier.locateProviderId
        : kind === 'locateVerify'
          ? tier.locateVerifyProviderId
          : tier.verifyProviderId) ||
      (kind === 'locate'
        ? global.locateProviderId
        : kind === 'locateVerify'
          ? global.locateVerifyProviderId
          : global.verifyProviderId)
    const model =
      (kind === 'locate' ? tier.locate : kind === 'locateVerify' ? tier.locateVerify : tier.verify) ||
      (kind === 'locate' ? global.locate : kind === 'locateVerify' ? global.locateVerify : global.verify)
    return provider && model ? `${provider} / ${model}` : ''
  }

  /** 全局动作校验模型（不含档位覆盖）；档位值用 `pipelineTierValue`。 */
  function computerPipelineVerifyValue(): string {
  const p = computerPipelineLlm()
  return modelRefValue({ providerId: p.verifyProviderId, model: p.verify })
  }

  /** 全局定位模型（不含档位覆盖）。 */
  function computerPipelineLocateValue(): string {
  const p = computerPipelineLlm()
  return modelRefValue({ providerId: p.locateProviderId, model: p.locate })
  }

  function selectComputerPipelineLocate(value: string) {
  // 空值 = 「跟随主模型」，必须能清回空配置，否则选了具体模型就改不回去。
  if (!value) {
    patchComputerPipelineLlm({ locateProviderId: '', locate: '', locateModelId: undefined })
    return
  }
  const parsed = splitProviderModelValue(value)
  const selection = parsed ? modelSelection(parsed.providerId, parsed.model, s.modelCatalog) : null
  if (!selection) {
    console.warn('[settings] selectComputerPipelineLocate: invalid value', value)
    return
  }
  patchComputerPipelineLlm({
    locateProviderId: selection.providerId,
    locate: selection.model,
    locateModelId: selection.modelId || undefined
  })
  }

  function selectComputerPipelineVerify(value: string) {
  const parsed = splitProviderModelValue(value)
  const selection = parsed ? modelSelection(parsed.providerId, parsed.model, s.modelCatalog) : null
  if (!selection) {
    console.warn('[settings] selectComputerPipelineVerify: invalid value', value)
    return
  }
  patchComputerPipelineLlm({
    verifyProviderId: selection.providerId,
    verify: selection.model,
    verifyModelId: selection.modelId || undefined
  })
  }

  /** 全局定位校验模型（不含档位覆盖）。 */
  function computerPipelineLocateVerifyValue(): string {
  const p = computerPipelineLlm()
  return modelRefValue({ providerId: p.locateVerifyProviderId, model: p.locateVerify })
  }

  function selectComputerPipelineLocateVerify(value: string) {
  // 空值 = 「跟随定位」，必须能清回空配置。
  if (!value) {
    patchComputerPipelineLlm({
      locateVerifyProviderId: '',
      locateVerify: '',
      locateVerifyModelId: undefined
    })
    return
  }
  const parsed = splitProviderModelValue(value)
  const selection = parsed ? modelSelection(parsed.providerId, parsed.model, s.modelCatalog) : null
  if (!selection) {
    console.warn('[settings] selectComputerPipelineLocateVerify: invalid value', value)
    return
  }
  patchComputerPipelineLlm({
    locateVerifyProviderId: selection.providerId,
    locateVerify: selection.model,
    locateVerifyModelId: selection.modelId || undefined
  })
  }

  const toolApprovalMode = ref<'auto' | 'manual'>('auto')
  const leadAgentId = ref('')
  const contextKeepRecentUserTurns = ref(6)
  const DEFAULT_TOOL_ROUNDS = 5000
  const DEFAULT_SUB_AGENT_TOOL_ROUNDS = 500
  const CEILING_SUB_AGENT_TOOL_ROUNDS = 500
  const LEGACY_SUB_AGENT_TOOL_ROUNDS = new Set([200])
  const LEGACY_TOOL_ROUNDS = new Set([100, 200])
  function migrateToolRounds(raw?: number): number {
    const n = Number(raw)
    if (!Number.isFinite(n) || n < 1) return DEFAULT_TOOL_ROUNDS
    const rounds = Math.floor(n)
    if (LEGACY_TOOL_ROUNDS.has(rounds)) return DEFAULT_TOOL_ROUNDS
    return rounds
  }
  function migrateSubAgentToolRounds(raw?: number): number {
    const n = Number(raw)
    if (!Number.isFinite(n) || n < 1) return DEFAULT_SUB_AGENT_TOOL_ROUNDS
    const rounds = Math.floor(n)
    if (LEGACY_SUB_AGENT_TOOL_ROUNDS.has(rounds)) return DEFAULT_SUB_AGENT_TOOL_ROUNDS
    return Math.min(rounds, CEILING_SUB_AGENT_TOOL_ROUNDS)
  }
  const maxToolRounds = ref(DEFAULT_TOOL_ROUNDS)
  const fileReadMaxKb = ref(64)
  const fileLineMaxBytes = ref(1024)
  const fileGrepMaxResults = ref(50)
  const terminalOutputMaxKb = ref(16)
  const terminalTimeoutSeconds = ref(30)
  const terminalMaxWallHours = ref(24)
  const attachmentUploadMaxMb = ref(100)
  const maxSubAgentToolRounds = ref(DEFAULT_SUB_AGENT_TOOL_ROUNDS)
  const parallelToolExecutionEnabled = ref(true)
  const PARALLEL_LIMIT_CAP = 8
  function defaultParallelLimit(): number {
    const cores = Number(globalThis.navigator?.hardwareConcurrency)
    const n = Number.isFinite(cores) && cores >= 1 ? Math.floor(cores) : 1
    return Math.min(PARALLEL_LIMIT_CAP, Math.max(1, n))
  }
  const autoParallelLimit = defaultParallelLimit()
  const maxParallelToolCalls = ref(autoParallelLimit)
  const maxParallelSubAgents = ref(autoParallelLimit)
  const maxParallelMediaJobs = ref(autoParallelLimit)
  const maxConcurrentRuns = ref(4)
  function storedParallelLimit(v: number | null | undefined): number {
    const n = Number(v)
    return Number.isFinite(n) && n >= 1 ? Math.floor(n) : autoParallelLimit
  }
  const maxSubAgentSpawnDepth = ref(2)
  const rawContentViewEnabled = ref(false)
  const debugDumpLlmPrompts = ref(false)
  const terminalEnvRows = ref<Array<{ id: string; key: string; value: string }>>([])
  const taskBoardShowChildBoards = ref(false)
  const computerHumanLike = ref(false)
  const computerMouseFluctuationPercent = ref(2)
  const computerDelegation = ref<ComputerDelegation>('confirm')
  const computerAutoSwitchMonitor = ref(true)
  const computerAutoCompact = ref(false)
  const collapseProcessByDefault = ref(false)
  /** Default on — matches historical always-on ChangeSummary. */
  const showTurnFileChanges = ref(true)
  const userCodingRules = ref('')
  const debugSaveComputerCaptures = ref(false)
  const theme = ref<ThemePreference>('system')
  const debugMenusEnabled = ref(false)
  const agentUiLocal = ref<Partial<AgentUiConfig>>({})
  const mediaImageGenerationModel = ref('')
  const mediaVideoGenerationModel = ref('')

  const agentPerformanceModesLocal = ref<Record<string, PerformanceMode>>({})

  const agents = ref<AgentDef[]>([])

  const TOOL_CALL_UI_FIELDS = computed(() => [
  { key: 'showSidecarToolCalls' as keyof AgentUiConfig, label: t('settings.toolCallUi.showSidecar') },
  { key: 'showNonSidecarToolCalls' as keyof AgentUiConfig, label: t('settings.toolCallUi.showNonSidecar') },
  { key: 'showToolCalls' as keyof AgentUiConfig, label: t('settings.toolCallUi.showCards') },
  { key: 'showToolCallResults' as keyof AgentUiConfig, label: t('settings.toolCallUi.showResults') },
  ])

  const AGENT_OUTPUT_UI_FIELDS = computed(() => [
  { key: 'showReasoning' as keyof AgentUiConfig, label: t('settings.display.showReasoning') },
  { key: 'showTaskBoardPanel' as keyof AgentUiConfig, label: t('settings.display.showTaskBoard') },
  { key: 'showSubAgentTrace' as keyof AgentUiConfig, label: t('settings.display.showSubAgentTrace') },
  ])

  const showDebugMenus = computed(() => debugMenusEnabled.value)

  const platformAccountTitle = computed(() => {
  if (!platformAuth.session.logged_in) return t('settings.auth.notLoggedIn')
  return platformAuth.session.user_nickname?.trim() || t('settings.auth.loggedIn')
  })

  const platformLogoutBusy = ref(false)

  async function logoutPlatformAccount() {
  platformLogoutBusy.value = true
  try {
    await platformAuth.logout()
  } catch (e) {
    console.error('[settings] platform logout failed', e)
  } finally {
    platformLogoutBusy.value = false
  }
  }

  async function loginPlatformAccount() {
  try {
    await platformAuth.login()
    chat.clearPlatformLoginErrorMessages()
  } catch (e) {
    console.error('[settings] platform login failed', e)
  }
  }

  const enabledWorkers = computed(() =>
  sortComposerAgents(agents.value.filter(a => a.role === 'worker' && a.enabled))
  )

  /** Lead agents the user may pick in the chat composer (settings list shows all enabled workers). */
  const selectableWorkers = computed(() =>
  enabledWorkers.value.filter(a => resolveAgentUi(a, s.settings).userSelectable)
  )

  function isLeadAgentSelectable(agent: AgentDef): boolean {
  return resolveAgentUi(agent, s.settings).userSelectable
  }

  function selectLeadWorker(agent: AgentDef) {
  if (!isLeadAgentSelectable(agent)) return
  leadAgentId.value = agent.id
  }

  const activeUiAgentId = computed(() =>
  leadAgentId.value?.trim() || DEFAULT_LEAD_AGENT_ID
  )

  const activeUiAgentLabel = computed(() => {
  const id = activeUiAgentId.value
  const agent = selectableWorkers.value.find(w => w.id === id) ?? selectableWorkers.value.find(w => w.id === DEFAULT_LEAD_AGENT_ID)
  return composerAgentLabel(agent, s.settings)
  })

  const effectiveDisplayUi = computed(() => {
  const id = activeUiAgentId.value
  const agent =
    selectableWorkers.value.find(w => w.id === id) ?? selectableWorkers.value.find(w => w.id === DEFAULT_LEAD_AGENT_ID)
  return resolveAgentUi(agent, {
    agentUiOverrides: {
      ...(s.settings.agentUiOverrides ?? {}),
      [id]: agentUiLocal.value
    }
  })
  })

  function isLeadWorkerSelected(agentId: string): boolean {
  const id = leadAgentId.value?.trim() || DEFAULT_LEAD_AGENT_ID
  return id === agentId
  }

  function displayUiChecked(key: keyof AgentUiConfig): boolean {
  const map: Record<string, boolean> = {
    showSidecarToolCalls: effectiveDisplayUi.value.showSidecarToolCalls,
    showNonSidecarToolCalls: effectiveDisplayUi.value.showNonSidecarToolCalls,
    showReasoning: effectiveDisplayUi.value.showReasoning,
    showSubAgentTrace: effectiveDisplayUi.value.showSubAgentTrace,
    showToolCalls: effectiveDisplayUi.value.showToolCalls,
    showToolCallResults: effectiveDisplayUi.value.showToolCallResults,
    showTaskBoardPanel: effectiveDisplayUi.value.showTaskBoardPanel,
  }
  return map[key as string] ?? true
  }

  function setDisplayUi(key: keyof AgentUiConfig, checked: boolean) {
  agentUiLocal.value = { ...agentUiLocal.value, [key]: checked }
  s.patchAgentUiOverride(activeUiAgentId.value, { [key]: checked })
  scheduleAssistantSave()
  }

  async function applyThemeChoice(t: ThemePreference) {
  theme.value = t
  applyTheme(t)
  // Keep both mirrors in sync before persistence so concurrent settings updates
  // cannot temporarily restore the previous theme.
  s.settings.theme = t
  s.userSettings.theme = t
  try {
    await s.saveUser({ theme: t })
  } catch (e) {
    console.error('[settings] failed to save theme', e)
  }
  }

  function themeLabel(themePref: ThemePreference): string {
  if (themePref === 'light') return t('settings.theme.light')
  if (themePref === 'dark') return t('settings.theme.dark')
  return t('settings.theme.system')
  }

  function nextTheme(t: ThemePreference): ThemePreference {
  if (t === 'system') return 'light'
  if (t === 'light') return 'dark'
  return 'system'
  }

  async function cycleTheme() {
  await applyThemeChoice(nextTheme(theme.value))
  }

  const currentThemeIcon = computed(() => {
  if (theme.value === 'light') return Sun
  if (theme.value === 'dark') return Moon
  return Monitor
  })

  async function loadAgents() {
  try {
    agents.value = await listAgents()
  } catch (e) {
    console.error(e)
  }
  }

  function initFormFromStore() {
  toolApprovalMode.value = s.settings.toolApprovalMode || 'auto'
  leadAgentId.value = s.settings.leadAgentId || DEFAULT_LEAD_AGENT_ID
  contextKeepRecentUserTurns.value = s.settings.contextKeepRecentUserTurns ?? 6
  maxToolRounds.value = migrateToolRounds(s.settings.maxToolRounds)
  fileReadMaxKb.value = Math.max(4, Math.round((s.settings.fileReadMaxBytes ?? 65_536) / 1024))
  fileLineMaxBytes.value = s.settings.fileLineMaxBytes ?? 1024
  fileGrepMaxResults.value = s.settings.fileGrepMaxResults ?? 50
  terminalOutputMaxKb.value = Math.max(
    4,
    Math.round((s.settings.terminalOutputMaxBytes ?? 16_384) / 1024)
  )
  terminalTimeoutSeconds.value = Math.min(
    86_400,
    Math.max(1, Math.round(Number(s.settings.terminalTimeoutSeconds) || 30))
  )
  terminalMaxWallHours.value = Math.min(
    10_000,
    Math.max(1, Math.round(Number(s.settings.terminalMaxWallHours) || 24))
  )
  attachmentUploadMaxMb.value = Math.max(
    1,
    Math.round((s.settings.attachmentUploadMaxBytes ?? 100 * 1024 * 1024) / (1024 * 1024))
  )
  parallelToolExecutionEnabled.value = s.settings.parallelToolExecutionEnabled !== false
  maxParallelToolCalls.value = storedParallelLimit(s.settings.maxParallelToolCalls)
  maxParallelSubAgents.value = storedParallelLimit(s.settings.maxParallelSubAgents)
  maxParallelMediaJobs.value = storedParallelLimit(s.settings.maxParallelMediaJobs)
  maxConcurrentRuns.value = s.settings.maxConcurrentRuns ?? 4
  maxSubAgentToolRounds.value = migrateSubAgentToolRounds(s.settings.maxSubAgentToolRounds)
  maxSubAgentSpawnDepth.value = s.settings.maxSubAgentSpawnDepth ?? 2
  rawContentViewEnabled.value = s.settings.rawContentViewEnabled === true
  debugDumpLlmPrompts.value = s.settings.debugDumpLlmPrompts === true
  terminalEnvRows.value = Object.entries(s.settings.terminalEnvOverrides ?? {}).map(([key, value]) => ({
    id: randomUuid(),
    key,
    value
  }))
  taskBoardShowChildBoards.value = s.settings.taskBoardShowChildBoards === true
  computerHumanLike.value = s.settings.computerHumanLike === true
  computerMouseFluctuationPercent.value = clampComputerMouseFluctuationPercent(
    s.settings.computerMouseFluctuationPercent
  )
  computerDelegation.value = s.settings.computerDelegation ?? 'confirm'
  computerAutoSwitchMonitor.value = s.settings.computerAutoSwitchMonitor !== false
  computerAutoCompact.value = s.userSettings.computerAutoCompact === true
  collapseProcessByDefault.value = s.userSettings.collapseProcessByDefault === true
  showTurnFileChanges.value = s.userSettings.showTurnFileChanges !== false
  userCodingRules.value = s.userSettings.userCodingRules ?? ''
  debugSaveComputerCaptures.value = s.settings.debugSaveComputerCaptures === true
  theme.value = (s.settings.theme as ThemePreference) || 'system'
  debugMenusEnabled.value = s.canEditPlatform && s.settings.debugMenusEnabled === true
  agentUiLocal.value = { ...(s.settings.agentUiOverrides?.[activeUiAgentId.value] ?? {}) }
  mediaImageGenerationModel.value = getMediaModelWithProvider('imageGeneration')
  mediaVideoGenerationModel.value = getMediaModelWithProvider('videoGeneration')
  agentPerformanceModesLocal.value = {
    ...(s.settings.agentPerformanceModes ?? {}),
    general: s.getAgentPerformanceMode('general'),
    coder: s.getAgentPerformanceMode('coder')
  }
  void nextTick(() => {
    autosaveReady = true
  })
  void loadAgents()
  }

  watch(activeUiAgentId, id => {
  agentUiLocal.value = { ...(s.settings.agentUiOverrides?.[id] ?? {}) }
  })

  watch(showDebugMenus, enabled => {
  if (!enabled) {
    if (debugSectionIds.has(activeSection.value)) {
      activeSection.value = 'assistant'
    }
  }
  })

  function getMediaModelWithProvider(kind: keyof MediaModelOverrides): string {
  return modelRefValue(s.getMediaModelOverride(kind))
  }

  async function selectMediaModelWithProvider(
  kind: keyof MediaModelOverrides,
  value: string
  ) {
  if (!value) {
    await s.setMediaModelOverride(kind, null)
    if (kind === 'imageGeneration') mediaImageGenerationModel.value = ''
    if (kind === 'videoGeneration') mediaVideoGenerationModel.value = ''
    return
  }
  // 老形状兜底：没有服务商前缀时按当前服务商解释。
  const parsed = splitProviderModelValue(value) ?? {
    providerId: s.settings.activeProviderId,
    model: value.trim()
  }
  const selection = modelSelection(parsed.providerId, parsed.model, s.modelCatalog)
  if (!selection) {
    console.warn('[settings] selectMediaModelWithProvider: invalid value', value)
    return
  }
  await s.setMediaModelOverride(kind, {
    providerId: selection.providerId,
    model: selection.model,
    ...(selection.modelId ? { modelId: selection.modelId } : {})
  })
  if (kind === 'imageGeneration' || kind === 'videoGeneration') {
    const next = `${selection.providerId}:${selection.model}`
    if (kind === 'imageGeneration') mediaImageGenerationModel.value = next
    else mediaVideoGenerationModel.value = next
  }
  }

  function selectAgentModeModel(agentId: string, mode: PerformanceModeKey, value: string) {
    const parsed = splitProviderModelValue(value)
    const selection = parsed ? modelSelection(parsed.providerId, parsed.model, s.modelCatalog) : null
    if (!selection) {
      console.warn('[settings] selectAgentModeModel: invalid value', value)
      return
    }
    const next = { ...(s.settings.agentModeLlm ?? {}) }
    const agentMap = { ...(next[agentId] ?? {}) }
    agentMap[mode] = tierConfigFromSelection(
      selection,
      thinkingPatchFromProviderModel(s.settings.providers, selection.providerId, selection.model)
    )
    next[agentId] = agentMap
    s.settings.agentModeLlm = next
    scheduleDebugModelSave()
  }

  function selectWebSearchModel(value: string) {
    const parsed = splitProviderModelValue(value)
    const selection = parsed ? modelSelection(parsed.providerId, parsed.model, s.modelCatalog) : null
    if (!selection) {
      console.warn('[settings] selectWebSearchModel: invalid value', value)
      return
    }
    s.settings.webSearchLlm = tierConfigFromSelection(
      selection,
      thinkingPatchFromProviderModel(s.settings.providers, selection.providerId, selection.model)
    )
    scheduleDebugModelSave()
  }

  function selectMediaUnderstandingModel(kind: MediaDebugKind, value: string) {
    const parsed = splitProviderModelValue(value)
    const selection = parsed ? modelSelection(parsed.providerId, parsed.model, s.modelCatalog) : null
    if (!selection) {
      console.warn('[settings] selectMediaUnderstandingModel: invalid value', value)
      return
    }
    const next = { ...(s.settings.mediaUnderstanding ?? {}) }
    next[kind] = tierConfigFromSelection(
      selection,
      thinkingPatchFromProviderModel(s.settings.providers, selection.providerId, selection.model)
    )
    s.settings.mediaUnderstanding = next
    scheduleDebugModelSave()
  }

  /** Get agent default model with provider prefix: "providerId:model" */
  function getAgentModelWithProvider(agentId: string): string {
  return modelRefValue(s.getAgentDefaultModelRef(agentId))
  }

  /** Select agent model with provider prefix: "providerId:model" */
  async function selectAgentModelWithProvider(agentId: string, value: string) {
  if (!value) {
    await s.setAgentDefaultModel(agentId, null)
    return
  }
  const parsed = splitProviderModelValue(value) ?? {
    providerId: s.settings.activeProviderId,
    model: value.trim()
  }
  const selection = modelSelection(parsed.providerId, parsed.model, s.modelCatalog)
  if (!selection) {
    console.warn('[settings] selectAgentModelWithProvider: invalid value', value)
    return
  }
  if (s.settings.activeProviderId !== selection.providerId) {
    await s.setActiveProvider(selection.providerId)
  }
  await s.setAgentDefaultModel(agentId, {
    providerId: selection.providerId,
    model: selection.model,
    ...(selection.modelId ? { modelId: selection.modelId } : {})
  })
  }

  /**
   * 调试开关只控制调试入口可见性。
   * 其它运行时开关及智能体显示覆盖保持原值，避免打开/关闭设置影响正常默认行为。
   */
  async function toggleDebugMenus() {
  const next = !debugMenusEnabled.value
  debugMenusEnabled.value = next
  await s.save({ debugMenusEnabled: next })
  }

  function terminalEnvOverridesFromRows(): Record<string, string> {
    const out: Record<string, string> = {}
    for (const row of terminalEnvRows.value) {
      const key = row.key.trim()
      if (!key) continue
      out[key] = row.value
    }
    return out
  }

  function addTerminalEnvRow() {
    terminalEnvRows.value = [
      ...terminalEnvRows.value,
      { id: randomUuid(), key: '', value: '' }
    ]
  }

  function removeTerminalEnvRow(id: string) {
    terminalEnvRows.value = terminalEnvRows.value.filter(row => row.id !== id)
  }

  function saveTerminalEnvRows() {
    const next = terminalEnvOverridesFromRows()
    s.settings.terminalEnvOverrides = next
    void s.saveUser({ terminalEnvOverrides: next }).catch(error => {
      console.error('[settings] failed to save terminalEnvOverrides', error)
    })
  }

  function optionalParallelLimit(v: number | ''): number | null {
    if (v === '') return null
    const n = Number(v)
    if (!Number.isFinite(n) || n < 1) return null
    const limit = Math.floor(n)
    if (limit === autoParallelLimit) return null
    return limit
  }

  function clampParallelLimit(raw: unknown): number {
    const n = Number(raw)
    if (!Number.isFinite(n) || n < 1) return autoParallelLimit
    return Math.min(64, Math.max(1, Math.floor(n)))
  }

  /**
   * Number steppers commit here (not via the deep watch) so intermediate empty/NaN
   * values never hit Pinia, and we soft-patch only the one field before debounced IPC.
   */
  function commitMaxParallelToolCalls(raw: unknown) {
    const next = clampParallelLimit(raw)
    if (next === maxParallelToolCalls.value) return
    maxParallelToolCalls.value = next
    const stored = optionalParallelLimit(next)
    s.settings.maxParallelToolCalls = stored
    s.userSettings.maxParallelToolCalls = stored
    scheduleAssistantSave()
  }

  function commitMaxParallelSubAgents(raw: unknown) {
    const next = clampParallelLimit(raw)
    if (next === maxParallelSubAgents.value) return
    maxParallelSubAgents.value = next
    const stored = optionalParallelLimit(next)
    s.settings.maxParallelSubAgents = stored
    s.userSettings.maxParallelSubAgents = stored
    scheduleAssistantSave()
  }

  function commitMaxParallelMediaJobs(raw: unknown) {
    const next = clampParallelLimit(raw)
    if (next === maxParallelMediaJobs.value) return
    maxParallelMediaJobs.value = next
    const stored = optionalParallelLimit(next)
    s.settings.maxParallelMediaJobs = stored
    s.userSettings.maxParallelMediaJobs = stored
    scheduleAssistantSave()
  }

  function assistantPreferencesPayload() {
  return {
    computerAutoCompact: computerAutoCompact.value,
    collapseProcessByDefault: collapseProcessByDefault.value,
    showTurnFileChanges: showTurnFileChanges.value,
    userCodingRules: userCodingRules.value.trim(),
    toolApprovalMode: toolApprovalMode.value,
    computerHumanLike: computerHumanLike.value,
    computerMouseFluctuationPercent: clampComputerMouseFluctuationPercent(
      computerMouseFluctuationPercent.value
    ),
    computerDelegation: computerDelegation.value,
    computerAutoSwitchMonitor: computerAutoSwitchMonitor.value,
    parallelToolExecutionEnabled: parallelToolExecutionEnabled.value,
    maxParallelToolCalls: parallelToolExecutionEnabled.value
      ? optionalParallelLimit(maxParallelToolCalls.value)
      : null,
    maxParallelSubAgents: parallelToolExecutionEnabled.value
      ? optionalParallelLimit(maxParallelSubAgents.value)
      : null,
    maxParallelMediaJobs: parallelToolExecutionEnabled.value
      ? optionalParallelLimit(maxParallelMediaJobs.value)
      : null,
    maxConcurrentRuns: Math.max(1, Math.min(64, Number(maxConcurrentRuns.value) || 4)),
    contextCompressionEnabled: true,
    contextKeepRecentUserTurns: Number(contextKeepRecentUserTurns.value),
    maxToolRounds: Number(maxToolRounds.value),
    maxSubAgentToolRounds: migrateSubAgentToolRounds(maxSubAgentToolRounds.value),
    fileReadMaxBytes: Math.min(1024 * 1024, Math.max(4096, Math.round(Number(fileReadMaxKb.value) || 64) * 1024)),
    fileLineMaxBytes: Math.min(16 * 1024, Math.max(256, Math.floor(Number(fileLineMaxBytes.value) || 1024))),
    fileGrepMaxResults: Math.min(200, Math.max(1, Math.floor(Number(fileGrepMaxResults.value) || 50))),
    terminalOutputMaxBytes: Math.min(
      256 * 1024,
      Math.max(4096, Math.round(Number(terminalOutputMaxKb.value) || 16) * 1024)
    ),
    terminalTimeoutSeconds: Math.min(
      86_400,
      Math.max(1, Math.round(Number(terminalTimeoutSeconds.value) || 30))
    ),
    terminalMaxWallHours: Math.min(
      10_000,
      Math.max(1, Math.round(Number(terminalMaxWallHours.value) || 24))
    ),
    attachmentUploadMaxBytes: Math.min(
      512 * 1024 * 1024,
      Math.max(1024 * 1024, Math.round(Number(attachmentUploadMaxMb.value) || 100) * 1024 * 1024)
    ),
    agentPerformanceModes: { ...agentPerformanceModesLocal.value },
    rawContentViewEnabled: rawContentViewEnabled.value,
    debugSaveComputerCaptures: debugSaveComputerCaptures.value,
    taskBoardShowChildBoards: taskBoardShowChildBoards.value,
    agentUiOverrides: { ...(s.settings.agentUiOverrides ?? {}) },
  }
  }

  let autosaveReady = false
  let assistantSaveTimer: number | undefined
  let debugSaveTimer: number | undefined

  function applyAssistantPrefsToRuntime() {
    const payload = assistantPreferencesPayload()
    const prevModes = s.settings.agentPerformanceModes ?? {}
    // 弹窗关闭再打开从 settings / userSettings 回填。payload 里的项必须两边都写，
    // 否则后续只带部分字段的 saveUser 会用旧 userSettings 把刚改的值盖掉。
    s.settings.toolApprovalMode = payload.toolApprovalMode
    s.settings.agentPerformanceModes = { ...payload.agentPerformanceModes }
    s.settings.computerHumanLike = payload.computerHumanLike
    s.settings.computerMouseFluctuationPercent = payload.computerMouseFluctuationPercent
    s.settings.computerDelegation = payload.computerDelegation
    s.settings.computerAutoSwitchMonitor = payload.computerAutoSwitchMonitor
    s.settings.fileReadMaxBytes = payload.fileReadMaxBytes
    s.settings.fileLineMaxBytes = payload.fileLineMaxBytes
    s.settings.fileGrepMaxResults = payload.fileGrepMaxResults
    s.settings.terminalOutputMaxBytes = payload.terminalOutputMaxBytes
    s.settings.terminalTimeoutSeconds = payload.terminalTimeoutSeconds
    s.settings.terminalMaxWallHours = payload.terminalMaxWallHours
    s.settings.attachmentUploadMaxBytes = payload.attachmentUploadMaxBytes
    s.settings.maxToolRounds = payload.maxToolRounds
    s.settings.maxSubAgentToolRounds = payload.maxSubAgentToolRounds
    s.settings.contextCompressionEnabled = payload.contextCompressionEnabled
    s.settings.contextKeepRecentUserTurns = payload.contextKeepRecentUserTurns
    s.settings.parallelToolExecutionEnabled = payload.parallelToolExecutionEnabled
    s.settings.maxParallelToolCalls = payload.maxParallelToolCalls
    s.settings.maxParallelSubAgents = payload.maxParallelSubAgents
    s.settings.maxParallelMediaJobs = payload.maxParallelMediaJobs
    s.settings.maxConcurrentRuns = payload.maxConcurrentRuns
    s.settings.rawContentViewEnabled = payload.rawContentViewEnabled
    s.settings.debugSaveComputerCaptures = payload.debugSaveComputerCaptures
    s.settings.taskBoardShowChildBoards = payload.taskBoardShowChildBoards
    s.settings.agentUiOverrides = { ...payload.agentUiOverrides }
    s.userSettings.computerAutoCompact = payload.computerAutoCompact
    s.userSettings.collapseProcessByDefault = payload.collapseProcessByDefault
    s.userSettings.showTurnFileChanges = payload.showTurnFileChanges
    s.userSettings.userCodingRules = payload.userCodingRules
    s.userSettings.toolApprovalMode = payload.toolApprovalMode
    s.userSettings.agentPerformanceModes = { ...payload.agentPerformanceModes }
    s.userSettings.computerHumanLike = payload.computerHumanLike
    s.userSettings.computerMouseFluctuationPercent = payload.computerMouseFluctuationPercent
    s.userSettings.computerDelegation = payload.computerDelegation
    s.userSettings.computerAutoSwitchMonitor = payload.computerAutoSwitchMonitor
    s.userSettings.fileReadMaxBytes = payload.fileReadMaxBytes
    s.userSettings.fileLineMaxBytes = payload.fileLineMaxBytes
    s.userSettings.fileGrepMaxResults = payload.fileGrepMaxResults
    s.userSettings.terminalOutputMaxBytes = payload.terminalOutputMaxBytes
    s.userSettings.terminalTimeoutSeconds = payload.terminalTimeoutSeconds
    s.userSettings.terminalMaxWallHours = payload.terminalMaxWallHours
    s.userSettings.attachmentUploadMaxBytes = payload.attachmentUploadMaxBytes
    s.userSettings.maxToolRounds = payload.maxToolRounds
    s.userSettings.maxSubAgentToolRounds = payload.maxSubAgentToolRounds
    s.userSettings.contextCompressionEnabled = payload.contextCompressionEnabled
    s.userSettings.contextKeepRecentUserTurns = payload.contextKeepRecentUserTurns
    s.userSettings.parallelToolExecutionEnabled = payload.parallelToolExecutionEnabled
    s.userSettings.maxParallelToolCalls = payload.maxParallelToolCalls
    s.userSettings.maxParallelSubAgents = payload.maxParallelSubAgents
    s.userSettings.maxParallelMediaJobs = payload.maxParallelMediaJobs
    s.userSettings.maxConcurrentRuns = payload.maxConcurrentRuns
    s.userSettings.rawContentViewEnabled = payload.rawContentViewEnabled
    s.userSettings.debugSaveComputerCaptures = payload.debugSaveComputerCaptures
    s.userSettings.taskBoardShowChildBoards = payload.taskBoardShowChildBoards
    s.userSettings.agentUiOverrides = { ...payload.agentUiOverrides }
    const conv = chat.current
    if (conv) {
      const lead = chat.effectiveConversationLeadAgentId(conv)
      const mode = payload.agentPerformanceModes[lead]
      if (
        (mode === 'fast' || mode === 'standard' || mode === 'expert') &&
        mode !== prevModes[lead]
      ) {
        chat.setConversationPerformanceMode(mode)
      }
    }
    return payload
  }

  let assistantSaveInFlight = false
  let assistantSaveQueued = false

  async function persistAssistantPreferences() {
    const payload = applyAssistantPrefsToRuntime()
    try {
      await s.saveAgentPreferences(payload)
    } catch (error) {
      console.error('[settings] failed to save assistant preferences', error)
    }
  }

  function flushAssistantPreferences() {
    return (async () => {
      if (assistantSaveInFlight) {
        assistantSaveQueued = true
        return
      }
      assistantSaveInFlight = true
      try {
        do {
          assistantSaveQueued = false
          await persistAssistantPreferences()
        } while (assistantSaveQueued)
      } finally {
        assistantSaveInFlight = false
      }
    })()
  }

  function scheduleAssistantSave() {
    if (!autosaveReady) return
    // Do not apply to Pinia on every keystroke / spinner tick. The form binds
    // local refs; mutating settings + userSettings here re-renders the shell.
    if (assistantSaveTimer) window.clearTimeout(assistantSaveTimer)
    assistantSaveTimer = window.setTimeout(() => {
      assistantSaveTimer = undefined
      void flushAssistantPreferences()
    }, 350)
  }

  function scheduleDebugSave() {
    if (!autosaveReady) return
    if (debugSaveTimer) window.clearTimeout(debugSaveTimer)
    debugSaveTimer = window.setTimeout(() => {
      debugSaveTimer = undefined
      // Both switches share this watcher, so both must be in the payload. Sending
      // only `debugDumpLlmPrompts` is how 「保存截图到本地」 stayed off on disk no
      // matter how many times it was ticked: the watcher fired, the save ran, and
      // the value it was watching was not in it.
      void s
        .save({
          debugDumpLlmPrompts: debugDumpLlmPrompts.value,
          debugSaveComputerCaptures: debugSaveComputerCaptures.value,
        })
        .catch(error => {
          console.error('[settings] failed to save debug preferences', error)
        })
    }, 250)
  }

  watch(
    [
      toolApprovalMode,
      contextKeepRecentUserTurns,
      maxToolRounds,
      maxSubAgentToolRounds,
      fileReadMaxKb,
      fileLineMaxBytes,
      fileGrepMaxResults,
      terminalOutputMaxKb,
      terminalTimeoutSeconds,
      terminalMaxWallHours,
      attachmentUploadMaxMb,
      parallelToolExecutionEnabled,
      maxConcurrentRuns,
      computerHumanLike,
      computerMouseFluctuationPercent,
      computerDelegation,
      computerAutoSwitchMonitor,
      computerAutoCompact,
      collapseProcessByDefault,
      showTurnFileChanges,
      userCodingRules,
      rawContentViewEnabled,
      taskBoardShowChildBoards,
      agentPerformanceModesLocal
    ],
    scheduleAssistantSave,
    { deep: true }
  )
  watch(debugDumpLlmPrompts, scheduleDebugSave)
  watch(debugSaveComputerCaptures, scheduleDebugSave)

  onScopeDispose(() => {
    if (assistantSaveTimer) {
      window.clearTimeout(assistantSaveTimer)
      assistantSaveTimer = undefined
      void flushAssistantPreferences()
    } else if (assistantSaveQueued) {
      void flushAssistantPreferences()
    }
    if (debugSaveTimer) window.clearTimeout(debugSaveTimer)
    if (debugModelSaveTimer) window.clearTimeout(debugModelSaveTimer)
  })

  return {
    s,
    platformAuth,
    chat,
    activeSection,
    platformReadOnly,
    composerAgentLabel,
    PERFORMANCE_MODE_UI,
    PERFORMANCE_MODE_HELP,
    MEDIA_DEBUG_KINDS,
    AGENT_MODE_USER_ROWS,
    MEDIA_MODE_USER_ROWS,
    TOOL_CALL_UI_FIELDS,
    AGENT_OUTPUT_UI_FIELDS,
    toolApprovalMode,
    leadAgentId,
    contextKeepRecentUserTurns,
    maxToolRounds,
    fileReadMaxKb,
    fileLineMaxBytes,
    fileGrepMaxResults,
    terminalOutputMaxKb,
    terminalTimeoutSeconds,
    terminalMaxWallHours,
    attachmentUploadMaxMb,
    parallelToolExecutionEnabled,
    autoParallelLimit,
    maxParallelToolCalls,
    maxParallelSubAgents,
    maxParallelMediaJobs,
    commitMaxParallelToolCalls,
    commitMaxParallelSubAgents,
    commitMaxParallelMediaJobs,
    maxConcurrentRuns,
    maxSubAgentToolRounds,
    maxSubAgentSpawnDepth,
    rawContentViewEnabled,
    debugDumpLlmPrompts,
    terminalEnvRows,
    addTerminalEnvRow,
    removeTerminalEnvRow,
    saveTerminalEnvRows,
    taskBoardShowChildBoards,
    computerHumanLike,
    computerMouseFluctuationPercent,
    computerDelegation,
    computerAutoSwitchMonitor,
    computerAutoCompact,
    collapseProcessByDefault,
    showTurnFileChanges,
    userCodingRules,
    theme,
    debugMenusEnabled,
    debugSaveComputerCaptures,
    agentUiLocal,
    mediaImageGenerationModel,
    mediaVideoGenerationModel,
    agentPerformanceModesLocal,
    agents,
    enabledWorkers,
    selectableWorkers,
    activeUiAgentId,
    activeUiAgentLabel,
    effectiveDisplayUi,
    platformAccountTitle,
    platformLogoutBusy,
    showDebugMenus,
    isLeadAgentSelectable,
    selectLeadWorker,
    isLeadWorkerSelected,
    displayUiChecked,
    setDisplayUi,
    applyThemeChoice,
    themeLabel,
    cycleTheme,
    currentThemeIcon,
    selectMediaModelWithProvider,
    selectAgentModeModel,
    webSearchLlm,
    patchWebSearchLlm,
    selectWebSearchModel,
    selectMediaUnderstandingModel,
    getAgentModelWithProvider,
    selectAgentModelWithProvider,
    agentModeLlm,
    patchAgentModeLlm,
    mediaUnderstanding,
    patchMediaUnderstandingModel,
    computerPipelineLlm,
    patchComputerPipelineLlm,
    computerTier,
    pipelineTier,
    patchPipelineTier,
    pipelineTierIntensity,
    pipelineTierValue,
    selectPipelineTierModel,
    setPipelineTierIntensity,
    inheritedPipelineIntensity,
    inheritedPipelineLabel,
    computerPipelineVerifyValue,
    computerPipelineLocateValue,
    selectComputerPipelineLocate,
    selectComputerPipelineVerify,
    computerPipelineLocateVerifyValue,
    selectComputerPipelineLocateVerify,
    isModeAgent,
    toggleDebugMenus,
    logoutPlatformAccount,
    loginPlatformAccount,
    initFormFromStore,
  }
}
