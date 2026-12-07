import type {
  ComputerPipelineLlmSettings,
  PerformanceModeLlmConfig,
  ModelRuntimeOverrides,
  PlatformProviderModelTemplate,
  PlatformProviderTemplate,
  PlatformSettings,
  ProviderConfig,
  TierPipelineLlm
} from '../types/chat'
import { parseThinkingIntensity, patchTierThinkingIntensity, thinkingPatchFromProviderModel, budgetForIntensity } from './thinkingIntensity'
import { normalizeModelId } from './modelCatalog'
import type { ThinkingIntensity } from './thinkingIntensity'

export type PlatformTierRef = {
  providerId: string
  model: string
  /** 平台档位显式下发的思考强度；缺省表示跟随服务商/模型参数。 */
  thinkingIntensity?: ThinkingIntensity
}

export function emptyTierConfig(): PerformanceModeLlmConfig {
  return { providerId: '', model: '' }
}

export function platformModelName(entry: string | PlatformProviderModelTemplate | unknown): string {
  if (typeof entry === 'string') return entry.trim()
  if (entry && typeof entry === 'object' && 'name' in entry) {
    return String((entry as PlatformProviderModelTemplate).name ?? '').trim()
  }
  return ''
}

export function platformModelNames(models: unknown): string[] {
  if (!Array.isArray(models)) return []
  const names: string[] = []
  const seen = new Set<string>()
  for (const entry of models) {
    const name = platformModelName(entry)
    if (!name || seen.has(name)) continue
    seen.add(name)
    names.push(name)
  }
  return names
}

function modelEntryOverrides(entry: unknown): ModelRuntimeOverrides {
  if (!entry || typeof entry !== 'object' || !('name' in entry)) return {}
  const raw = entry as PlatformProviderModelTemplate
  const over: ModelRuntimeOverrides = {}
  // 平台模型 id 是模型能力的唯一键，必须随目录一起落到 modelConfigs 里。
  const modelId = normalizeModelId(raw.modelId)
  if (modelId) over.modelId = modelId
  if (raw.reasoningInMessages !== undefined) over.reasoningInMessages = raw.reasoningInMessages
  if (raw.temperature !== undefined) over.temperature = raw.temperature
  if (raw.topP !== undefined) over.topP = raw.topP
  if (raw.maxTokens !== undefined) over.maxTokens = raw.maxTokens
  if (raw.contextBudgetTokens !== undefined) over.contextBudgetTokens = raw.contextBudgetTokens
  if (raw.enableThinking !== undefined) over.enableThinking = raw.enableThinking
  if (raw.thinkingBudget !== undefined) over.thinkingBudget = raw.thinkingBudget
  if (raw.reasoningEffort === 'high' || raw.reasoningEffort === 'max') {
    over.reasoningEffort = raw.reasoningEffort
  }
  const intensity = parseThinkingIntensity(raw.thinkingIntensity)
  if (intensity) over.thinkingIntensity = intensity
  if (raw.supportsVision !== undefined) over.supportsVision = raw.supportsVision
  if (raw.supportsAudio !== undefined) over.supportsAudio = raw.supportsAudio
  if (raw.canGenerateImage !== undefined) over.canGenerateImage = raw.canGenerateImage
  if (raw.canGenerateVideo !== undefined) over.canGenerateVideo = raw.canGenerateVideo
  return over
}

export function platformModelConfigs(
  models: unknown
): Record<string, ModelRuntimeOverrides> {
  if (!Array.isArray(models)) return {}
  const configs: Record<string, ModelRuntimeOverrides> = {}
  for (const entry of models) {
    const name = platformModelName(entry)
    if (!name) continue
    const over = modelEntryOverrides(entry)
    if (Object.keys(over).length) configs[name] = over
  }
  return configs
}

/** Merge per-model overrides. Platform capability flags win when set. */
export function mergePlatformModelConfigs(
  platform: Record<string, ModelRuntimeOverrides> | undefined,
  overlay: Record<string, ModelRuntimeOverrides> | undefined
): Record<string, ModelRuntimeOverrides> {
  const plat = platform ?? {}
  const over = overlay ?? {}
  const keys = new Set([...Object.keys(plat), ...Object.keys(over)])
  const out: Record<string, ModelRuntimeOverrides> = {}
  for (const key of keys) {
    const a = plat[key] ?? {}
    const b = over[key] ?? {}
    const merged: ModelRuntimeOverrides = { ...a, ...b }
    // 模型 id 与能力标记一样以平台目录为准：用户层盖不掉平台下发的 id。
    const modelId = normalizeModelId(a.modelId) || normalizeModelId(b.modelId)
    if (modelId) merged.modelId = modelId
    if (a.supportsVision !== undefined) merged.supportsVision = a.supportsVision
    if (a.supportsAudio !== undefined) merged.supportsAudio = a.supportsAudio
    if (a.canGenerateImage !== undefined) merged.canGenerateImage = a.canGenerateImage
    if (a.canGenerateVideo !== undefined) merged.canGenerateVideo = a.canGenerateVideo
    if (Object.keys(merged).length) out[key] = merged
  }
  return out
}

/** Accept both the array form from the API and a legacy id-keyed record. */
export function normalizePlatformProviderTemplates(
  raw?: PlatformSettings['platformProviders']
): ProviderConfig[] {
  if (!raw) return []
  const entries: Array<{ id: string; tpl: PlatformProviderTemplate }> = Array.isArray(raw)
    ? raw
        .map(tpl => ({ id: String(tpl.id ?? '').trim(), tpl }))
        .filter(item => item.id)
    : Object.entries(raw).map(([id, tpl]) => ({ id, tpl }))
  return entries.map(({ id, tpl }) => ({
    id,
    name: tpl.name ?? id,
    baseUrl: tpl.baseUrl ?? '',
    apiKey: '',
    models: platformModelNames(tpl.models),
    reasoningInMessages: tpl.reasoningInMessages,
    enableThinking: tpl.enableThinking,
    thinkingBudget: tpl.thinkingBudget,
    reasoningEffort:
      tpl.reasoningEffort === 'high' || tpl.reasoningEffort === 'max'
        ? tpl.reasoningEffort
        : undefined,
    thinkingIntensity: parseThinkingIntensity(tpl.thinkingIntensity) || undefined,
    temperature: tpl.temperature,
    topP: tpl.topP,
    maxTokens: tpl.maxTokens,
    contextBudgetTokens: tpl.contextBudgetTokens,
    modelConfigs: platformModelConfigs(tpl.models)
  }))
}

export function readTierModelRef(raw: unknown): PlatformTierRef | undefined {
  if (!raw || typeof raw !== 'object') return undefined
  const obj = raw as Record<string, unknown>
  const providerId = String(obj.providerId ?? obj.provider_id ?? '').trim()
  const model = String(obj.model ?? '').trim()
  if (!providerId || !model) return undefined
  const thinkingIntensity = parseThinkingIntensity(obj.thinkingIntensity)
  return thinkingIntensity ? { providerId, model, thinkingIntensity } : { providerId, model }
}

function tierDefaultsObject(tierDefaults: unknown): Record<string, unknown> | undefined {
  if (!tierDefaults || typeof tierDefaults !== 'object' || Array.isArray(tierDefaults)) {
    return undefined
  }
  return tierDefaults as Record<string, unknown>
}

function nestedMap(
  root: Record<string, unknown> | undefined,
  key: string
): Record<string, unknown> | undefined {
  const value = root?.[key]
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  return value as Record<string, unknown>
}

export function withInheritedThinking(
  ref: PlatformTierRef,
  providers: ProviderConfig[]
): PerformanceModeLlmConfig {
  const inherited = thinkingPatchFromProviderModel(providers, ref.providerId, ref.model)
  // 平台档位显式下发思考强度时以档位为准；未下发才跟随服务商/模型参数。
  return {
    providerId: ref.providerId,
    model: ref.model,
    ...inherited,
    ...(ref.thinkingIntensity ? patchTierThinkingIntensity(ref.thinkingIntensity) : {})
  }
}

export function platformAgentModeDefault(
  tierDefaults: unknown,
  agentId: string,
  mode: string
): PlatformTierRef | undefined {
  const modes = nestedMap(nestedMap(tierDefaultsObject(tierDefaults), 'agentModeLlm'), agentId)
  return readTierModelRef(modes?.[mode])
}

export function platformMediaUnderstandingDefault(
  tierDefaults: unknown,
  kind: string
): PlatformTierRef | undefined {
  const media = nestedMap(tierDefaultsObject(tierDefaults), 'mediaUnderstanding')
  return readTierModelRef(media?.[kind])
}

export function platformWebSearchDefault(tierDefaults: unknown): PlatformTierRef | undefined {
  return readTierModelRef(nestedMap(tierDefaultsObject(tierDefaults), 'webSearchLlm'))
}

export function platformMediaGenerationDefault(
  tierDefaults: unknown,
  kind: 'image' | 'video'
): PlatformTierRef | undefined {
  const generation = nestedMap(tierDefaultsObject(tierDefaults), 'mediaGeneration')
  return readTierModelRef(generation?.[kind])
}

/** Pipeline 阶段的 `thinkingIntensity` → 强度名；未下发返回 undefined。 */
function phaseThinkingIntensity(raw: unknown): ThinkingIntensity | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined
  return parseThinkingIntensity((raw as Record<string, unknown>).thinkingIntensity) || undefined
}

export function platformComputerPipelineDefault(
  tierDefaults: unknown
): ComputerPipelineLlmSettings {
  const pipeline = nestedMap(tierDefaultsObject(tierDefaults), 'computerPipelineLlm')
  const out: ComputerPipelineLlmSettings = {}
  const decision = readTierModelRef(pipeline?.decision)
  if (decision) {
    out.decision = decision.model
    out.decisionProviderId = decision.providerId
  }
  const position = readTierModelRef(pipeline?.position)
  if (position) {
    out.position = position.model
    out.positionProviderId = position.providerId
  }
  const verify = readTierModelRef(pipeline?.verify)
  if (verify) {
    out.verify = verify.model
    out.verifyProviderId = verify.providerId
  }
  const verifyIntensity = phaseThinkingIntensity(pipeline?.verify)
  if (verifyIntensity !== undefined) out.verifyThinkingIntensity = verifyIntensity
  // 定位模型可留空（跟随主模型），思考强度仍独立生效。
  const locate = readTierModelRef(pipeline?.locate)
  if (locate) {
    out.locate = locate.model
    out.locateProviderId = locate.providerId
  }
  const locateIntensity = phaseThinkingIntensity(pipeline?.locate)
  if (locateIntensity !== undefined) out.locateThinkingIntensity = locateIntensity
  // 定位校验：模型/强度都可独立，留空跟随定位。
  const locateVerify = readTierModelRef(pipeline?.locateVerify)
  if (locateVerify) {
    out.locateVerify = locateVerify.model
    out.locateVerifyProviderId = locateVerify.providerId
  }
  const locateVerifyIntensity = phaseThinkingIntensity(pipeline?.locateVerify)
  if (locateVerifyIntensity !== undefined) {
    out.locateVerifyThinkingIntensity = locateVerifyIntensity
  }
  return out
}

/**
 * 官网下发的**按档位**三槽位覆盖：`computerPipelineLlm.byTier[mode]`。
 *
 * 与全局槽位同一套嵌套 ref 形状。只返回该档位真正写过的字段 —— 没写的由
 * 调用方回退到全局值（和运行时的解析顺序一致）。
 */
export function platformComputerPipelineTierDefault(
  tierDefaults: unknown,
  mode: string
): TierPipelineLlm {
  const pipeline = nestedMap(tierDefaultsObject(tierDefaults), 'computerPipelineLlm')
  const byTier = nestedMap(pipeline, 'byTier')
  const tier = nestedMap(byTier, mode)
  const out: TierPipelineLlm = {}
  if (!tier) return out
  const locate = readTierModelRef(tier.locate)
  if (locate) {
    out.locate = locate.model
    out.locateProviderId = locate.providerId
  }
  const locateIntensity = phaseThinkingIntensity(tier.locate)
  if (locateIntensity !== undefined) out.locateThinkingIntensity = locateIntensity
  const locateVerify = readTierModelRef(tier.locateVerify)
  if (locateVerify) {
    out.locateVerify = locateVerify.model
    out.locateVerifyProviderId = locateVerify.providerId
  }
  const locateVerifyIntensity = phaseThinkingIntensity(tier.locateVerify)
  if (locateVerifyIntensity !== undefined) {
    out.locateVerifyThinkingIntensity = locateVerifyIntensity
  }
  const verify = readTierModelRef(tier.verify)
  if (verify) {
    out.verify = verify.model
    out.verifyProviderId = verify.providerId
  }
  const verifyIntensity = phaseThinkingIntensity(tier.verify)
  if (verifyIntensity !== undefined) out.verifyThinkingIntensity = verifyIntensity
  return out
}

export function isSameTierRef(
  config: { providerId?: string; model?: string },
  fallback?: PlatformTierRef
): boolean {
  if (!fallback) return false
  return (
    (config.providerId ?? '').trim() === fallback.providerId &&
    (config.model ?? '').trim() === fallback.model
  )
}
