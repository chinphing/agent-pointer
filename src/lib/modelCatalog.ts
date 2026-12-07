import type { ProviderConfig } from '../types/chat'

/**
 * 模型目录：`modelId` 是唯一键，模型名只用来展示。
 *
 * 后端（`pointer-core::models::ModelIndex`）在目录里给每个模型分配 id：
 * 平台下发的显式 `modelId` 优先，缺失时用 `sha256(providerId + "\0" + model)`
 * 派生。**前端不派生 id** —— 派生规则是后端的唯一权威，这里只认显式
 * `modelConfigs[model].modelId`，缺失就按「这个模型没有 id」处理，继续用
 * 服务商 + 模型名展示和落库。
 */

/** 32 位小写 hex；与后端 `normalize_model_id` 同一规则。 */
const MODEL_ID_RE = /^[0-9a-f]{32}$/

/** 归一化模型 id；形态不对一律当作「没下发」。 */
export function normalizeModelId(raw: unknown): string {
  if (typeof raw !== 'string') return ''
  const id = raw.trim().toLowerCase()
  return MODEL_ID_RE.test(id) ? id : ''
}

export interface ModelCatalogEntry {
  modelId: string
  providerId: string
  providerName: string
  model: string
}

export interface ModelCatalog {
  /** 有显式 id 的模型（目录里没有 id 的模型不在其中）。 */
  entries: ModelCatalogEntry[]
  byId: Map<string, ModelCatalogEntry>
  /** `(providerId, model)` → 显式 id；目录里没有显式 id 时返回空串。 */
  idFor(providerId: string, model: string): string
  /** 只按模型名找：同名模型只登记了一处时才算命中。 */
  byName(model: string): ModelCatalogEntry | undefined
}

/** 一条模型引用（老形状 / 新形状都算）。 */
export interface ModelRefLike {
  modelId?: string
  providerId?: string
  model?: string
}

/** 解析后的引用：`modelId` 为空串表示「目录里没有显式 id」。 */
export interface ResolvedModelRef {
  modelId: string
  providerId: string
  model: string
}

/** 下拉框选择结果（写盘前的形状）。 */
export interface ModelSelection {
  providerId: string
  model: string
  /** 显式 id；空串 = 目录里没有 id，退回老形状。 */
  modelId: string
}

const KEY_SEP = '\u0000'

/**
 * 从服务商目录建索引：`models` 与 `modelConfigs` 两个来源都算「登记过」，
 * 与后端 `ModelIndex::from_providers` 同口径。
 */
export function buildModelCatalog(
  providers: readonly ProviderConfig[] | undefined | null
): ModelCatalog {
  const entries: ModelCatalogEntry[] = []
  const byId = new Map<string, ModelCatalogEntry>()
  const idByKey = new Map<string, string>()
  const byName = new Map<string, ModelCatalogEntry[]>()

  for (const provider of providers ?? []) {
    const providerId = String(provider?.id ?? '').trim()
    if (!providerId) continue
    const names = new Set<string>()
    for (const name of provider.models ?? []) {
      const n = String(name ?? '').trim()
      if (n) names.add(n)
    }
    for (const name of Object.keys(provider.modelConfigs ?? {})) {
      const n = String(name ?? '').trim()
      if (n) names.add(n)
    }
    for (const model of names) {
      const modelId = normalizeModelId(provider.modelConfigs?.[model]?.modelId)
      if (!modelId) continue
      const entry: ModelCatalogEntry = {
        modelId,
        providerId,
        providerName: String(provider.name ?? '').trim() || providerId,
        model
      }
      entries.push(entry)
      if (!byId.has(modelId)) byId.set(modelId, entry)
      idByKey.set(`${providerId}${KEY_SEP}${model}`, modelId)
      const list = byName.get(model) ?? []
      list.push(entry)
      byName.set(model, list)
    }
  }

  return {
    entries,
    byId,
    idFor(providerId: string, model: string): string {
      return idByKey.get(`${String(providerId ?? '').trim()}${KEY_SEP}${String(model ?? '').trim()}`) ?? ''
    },
    byName(model: string): ModelCatalogEntry | undefined {
      const list = byName.get(String(model ?? '').trim()) ?? []
      return list.length === 1 ? list[0] : undefined
    }
  }
}

/** 引用归一化：`{modelId}` / `{providerId, model}` / 裸字符串 都读。 */
export function coerceModelRef(raw: unknown): ModelRefLike | null {
  if (typeof raw === 'string') {
    const model = raw.trim()
    return model ? { model } : null
  }
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const obj = raw as Record<string, unknown>
  const modelId = normalizeModelId(obj.modelId ?? obj.model_id)
  const providerId = String(obj.providerId ?? obj.provider_id ?? '').trim()
  const model = String(obj.model ?? '').trim()
  if (!modelId && !model) return null
  const out: ModelRefLike = {}
  if (modelId) out.modelId = modelId
  if (providerId) out.providerId = providerId
  if (model) out.model = model
  return out
}

/**
 * 把一条引用解析成 `{modelId, providerId, model}`。
 *
 * 顺序固定：
 * 1. 有 id 且目录里查得到 → 用目录记录（id 是权威键）；
 * 2. 有 id 但目录里查不到 → 保留 id，老形状还在就用它兜底（不丢配置）；
 * 3. 无 id、`(provider, model)` 齐全 → 目录里有显式 id 就补上；
 * 4. 无 id、只有模型名 → 目录里唯一同名记录可反查服务商，否则挂到当前服务商。
 */
export function resolveModelRef(
  raw: unknown,
  catalog: ModelCatalog,
  fallbackProviderId = ''
): ResolvedModelRef | null {
  const ref = coerceModelRef(raw)
  if (!ref) return null
  if (ref.modelId) {
    const entry = catalog.byId.get(ref.modelId)
    if (entry) {
      return { modelId: entry.modelId, providerId: entry.providerId, model: entry.model }
    }
    return {
      modelId: ref.modelId,
      providerId: (ref.providerId ?? '').trim(),
      model: (ref.model ?? '').trim()
    }
  }
  const model = (ref.model ?? '').trim()
  if (!model) return null
  const providerId = (ref.providerId ?? '').trim()
  if (providerId) {
    return { modelId: catalog.idFor(providerId, model), providerId, model }
  }
  const entry = catalog.byName(model)
  if (entry) {
    return { modelId: entry.modelId, providerId: entry.providerId, model: entry.model }
  }
  return { modelId: '', providerId: fallbackProviderId.trim(), model }
}

/** 档位/管道槽位（`modelId` 与老形状三键并列）→ 解析后的引用。 */
export function resolveModelRefSlots(
  catalog: ModelCatalog,
  modelId: string | undefined,
  providerId: string | undefined,
  model: string | undefined,
  fallbackProviderId = ''
): ResolvedModelRef | null {
  return resolveModelRef({ modelId, providerId, model }, catalog, fallbackProviderId)
}

/** 下拉框 value：`providerId:model`；解析不出名字时返回空串。 */
export function modelRefValue(ref: ModelRefLike | null | undefined): string {
  const providerId = String(ref?.providerId ?? '').trim()
  const model = String(ref?.model ?? '').trim()
  return providerId && model ? `${providerId}:${model}` : ''
}

/** 下拉框选择 → 落库形状（有显式 id 就带上）。 */
export function modelSelection(
  providerId: string,
  model: string,
  catalog: ModelCatalog
): ModelSelection | null {
  const pid = String(providerId ?? '').trim()
  const name = String(model ?? '').trim()
  if (!pid || !name) return null
  return { providerId: pid, model: name, modelId: catalog.idFor(pid, name) }
}

/**
 * 引用落盘：有显式 id 只留 `modelId`，否则退回 `{providerId, model}`。
 *
 * 与后端「双读单写」一致：写 id 的引用不再回写服务商 + 名字。
 */
export function storedModelRef(
  selection: ModelSelection | ModelRefLike | null | undefined
): ModelRefLike | null {
  if (!selection) return null
  const modelId = normalizeModelId(selection.modelId)
  if (modelId) return { modelId }
  const providerId = String(selection.providerId ?? '').trim()
  const model = String(selection.model ?? '').trim()
  if (!model) return null
  return providerId ? { providerId, model } : { model }
}

/**
 * 有显式 id 的引用不再携带服务商 + 名字（写盘前收敛成单键）。
 *
 * 思考参数等其它字段原样保留；老形状（没有 id）原样返回。
 */
export function compactModelRef<T extends ModelRefLike & Record<string, unknown>>(ref: T): T {
  if (!normalizeModelId(ref.modelId)) return ref
  const out: Record<string, unknown> = { ...ref }
  delete out.providerId
  delete out.model
  delete out.provider_id
  return out as T
}
