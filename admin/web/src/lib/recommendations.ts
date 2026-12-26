/**
 * 管理端「推荐位」配置的纯逻辑：技能 ↔ `skills`，插件（专家）↔ `experts`。
 *
 * 载荷字段名与后端 `PUT /api/admin/recommendations` 及客户端目录对齐；
 * 数组顺序就是客户端展示顺序。这里只做不可变变换，方便单测与失败回滚。
 */
export type RecommendationColumn = 'skills' | 'experts'

export interface RecommendationConfig {
  skills: string[]
  experts: string[]
}

export function emptyRecommendations(): RecommendationConfig {
  return { skills: [], experts: [] }
}

/** 去空、去重，保持原顺序。脏数据（非字符串 / null）直接丢弃。 */
function cleanList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return []
  const out: string[] = []
  for (const v of raw) {
    if (typeof v !== 'string') continue
    const s = v.trim()
    if (!s || out.includes(s)) continue
    out.push(s)
  }
  return out
}

/** 把接口返回（可能是 null / 缺字段 / 脏数据）归一成可用配置。 */
export function normalizeRecommendations(raw: unknown): RecommendationConfig {
  const obj = (raw && typeof raw === 'object' ? raw : {}) as Record<string, unknown>
  return { skills: cleanList(obj.skills), experts: cleanList(obj.experts) }
}

/** 资源 kind → 推荐配置字段；只有技能与插件可推荐。 */
export function recommendationColumn(kind: string): RecommendationColumn | null {
  if (kind === 'skill') return 'skills'
  if (kind === 'plugin') return 'experts'
  return null
}

export function isRecommendable(kind: string): boolean {
  return recommendationColumn(kind) !== null
}

function withList(
  config: RecommendationConfig,
  col: RecommendationColumn,
  list: string[]
): RecommendationConfig {
  return col === 'skills'
    ? { skills: list, experts: [...config.experts] }
    : { skills: [...config.skills], experts: list }
}

/** 某一 kind 的推荐 slug 顺序（拷贝，调用方改不到原状态）。 */
export function recommendationList(
  config: RecommendationConfig,
  kind: string
): string[] {
  const col = recommendationColumn(kind)
  return col ? [...config[col]] : []
}

/** 已推荐返回 1 起的序号；未推荐返回 0。 */
export function recommendIndex(
  config: RecommendationConfig,
  kind: string,
  slug: string
): number {
  const col = recommendationColumn(kind)
  if (!col || !slug) return 0
  return config[col].indexOf(slug) + 1
}

/** 追加到末尾（已存在或不可推荐时原样返回）。 */
export function addRecommendation(
  config: RecommendationConfig,
  kind: string,
  slug: string
): RecommendationConfig {
  const col = recommendationColumn(kind)
  if (!col || !slug || config[col].includes(slug)) return config
  return withList(config, col, [...config[col], slug])
}

export function removeRecommendation(
  config: RecommendationConfig,
  kind: string,
  slug: string
): RecommendationConfig {
  const col = recommendationColumn(kind)
  if (!col) return config
  const list = config[col]
  if (!list.includes(slug)) return config
  return withList(config, col, list.filter((s) => s !== slug))
}

/** 与相邻项交换位置；越界或不在列表里时原样返回。 */
export function moveRecommendation(
  config: RecommendationConfig,
  kind: string,
  slug: string,
  delta: number
): RecommendationConfig {
  const col = recommendationColumn(kind)
  if (!col) return config
  const list = [...config[col]]
  const i = list.indexOf(slug)
  const j = i + delta
  if (i < 0 || j < 0 || j >= list.length) return config
  ;[list[i], list[j]] = [list[j], list[i]]
  return withList(config, col, list)
}
