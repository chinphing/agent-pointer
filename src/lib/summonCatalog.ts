/**
 * Pure helpers for the composer "+" add menu (skills / experts summoning).
 *
 * - Catalog mapping: skills from `SkillDef[]`, experts from expert plugins
 *   (regardless of global `isEnabled`).
 * - Filtering uses the composer text as a token query.
 * - Sorting: last-used timestamp desc, then name asc.
 * - Pagination: fixed page size (10), visible count grows on scroll.
 * - Usage timestamps live in localStorage (per kind + id).
 */

import type { AvailableOrgSkill, SessionSummons, SkillDef } from '../types/chat'
import type { OrgPluginView, PluginTag, PluginView } from '../types/plugin'

export type SummonItemKind = 'skill' | 'expert'

export interface SummonItem {
  id: string
  name: string
  description?: string
  tags?: readonly string[]
  /** 本地技能/专家头像路径，或平台头像解析后的本地缓存路径。 */
  avatar?: string
  /** 平台目录头像地址；为空时不发起头像请求，回退首字占位。 */
  avatarUrl?: string
  /** 技能所属插件 id（用于后续按插件取头像/图标）。 */
  pluginId?: string
  /** 专家示例问题。 */
  quickPrompts?: readonly PluginTag[]
  /** 专家召唤时默认填入输入框的示例。 */
  defaultInitPrompt?: PluginTag | null
  /** 平台目录里尚未启用的条目：选中后需要先启用/下载。 */
  needsEnable?: boolean
  /** 正在启用/下载（菜单里显示 loading 并禁止重复点击）。 */
  pending?: boolean
  /** 平台专家（未安装插件）的 slug，用于安装后回查。 */
  orgSlug?: string
}

export interface SummonEntry extends SummonItem {
  kind: SummonItemKind
  lastUsed: number
}

export interface SummonUsage {
  skill: Record<string, number>
  expert: Record<string, number>
}

export interface SummonUsageStorage {
  getItem(key: string): string | null
  setItem(key: string, value: string): void
}

export const SUMMON_PAGE_SIZE = 10
export const SUMMON_USAGE_STORAGE_KEY = 'pointer.composer.summonUsage.v1'
/** 技能 + 专家合计最多保留的最近使用条数（只看时间戳，不分类型）。 */
export const SUMMON_USAGE_LIMIT = 20

function emptyUsage(): SummonUsage {
  return { skill: {}, expert: {} }
}

/**
 * 把技能与专家的时间戳合并后按时间降序截断，只保留最新 `limit` 条，再拆回两个 map。
 * 时间戳相同时按 kind、id 升序排序，保证结果稳定。
 */
export function truncateSummonUsage(
  usage: SummonUsage,
  limit: number = SUMMON_USAGE_LIMIT
): SummonUsage {
  const max = Math.max(0, Math.floor(limit))
  const entries: Array<{ kind: SummonItemKind; id: string; ts: number }> = []
  for (const [id, ts] of Object.entries(usage.skill)) entries.push({ kind: 'skill', id, ts })
  for (const [id, ts] of Object.entries(usage.expert)) entries.push({ kind: 'expert', id, ts })
  entries.sort((a, b) => {
    if (b.ts !== a.ts) return b.ts - a.ts
    if (a.kind !== b.kind) return a.kind < b.kind ? -1 : 1
    return a.id < b.id ? -1 : a.id > b.id ? 1 : 0
  })
  const out = emptyUsage()
  for (const entry of entries.slice(0, max)) {
    out[entry.kind][entry.id] = entry.ts
  }
  return out
}

function defaultStorage(): SummonUsageStorage | null {
  try {
    if (typeof localStorage === 'undefined') return null
    return localStorage
  } catch {
    return null
  }
}

function sanitizeTimestampMap(value: unknown): Record<string, number> {
  const out: Record<string, number> = {}
  if (!value || typeof value !== 'object') return out
  for (const [key, ts] of Object.entries(value as Record<string, unknown>)) {
    if (typeof ts === 'number' && Number.isFinite(ts)) out[key] = ts
  }
  return out
}

export function readSummonUsage(storage: SummonUsageStorage | null = defaultStorage()): SummonUsage {
  if (!storage) return emptyUsage()
  try {
    const raw = storage.getItem(SUMMON_USAGE_STORAGE_KEY)
    if (!raw) return emptyUsage()
    const parsed = JSON.parse(raw) as Partial<SummonUsage> | null
    return truncateSummonUsage({
      skill: sanitizeTimestampMap(parsed?.skill),
      expert: sanitizeTimestampMap(parsed?.expert)
    })
  } catch {
    return emptyUsage()
  }
}

export function recordSummonUsage(
  kind: SummonItemKind,
  id: string,
  at: number = Date.now(),
  storage: SummonUsageStorage | null = defaultStorage()
): SummonUsage {
  const current = readSummonUsage(storage)
  const key = id.trim()
  if (!key) return current
  const next: SummonUsage = truncateSummonUsage({
    skill: current.skill,
    expert: current.expert,
    [kind]: { ...current[kind], [key]: at }
  })
  if (storage) {
    try {
      storage.setItem(SUMMON_USAGE_STORAGE_KEY, JSON.stringify(next))
    } catch {
      // Storage full / disabled — in-memory usage still applies for this session.
    }
  }
  return next
}

export function filterSummonItems<T extends SummonItem>(
  items: readonly T[],
  query: string
): T[] {
  const tokens = query.toLowerCase().split(/\s+/).filter(Boolean)
  if (tokens.length === 0) return [...items]
  return items.filter(item => {
    const haystack = [item.id, item.name, item.description ?? '', ...(item.tags ?? [])]
      .join(' ')
      .toLowerCase()
    return tokens.every(token => haystack.includes(token))
  })
}

export function sortSummonItemsByRecent<T extends SummonItem>(
  items: readonly T[],
  usage: Record<string, number> | undefined
): T[] {
  const at = (id: string) => usage?.[id] ?? 0
  return [...items].sort((a, b) => {
    const diff = at(b.id) - at(a.id)
    if (diff !== 0) return diff
    return a.name.localeCompare(b.name)
  })
}

/** Build one mixed list of skills + experts, each carrying its last-used timestamp. */
export function buildSummonEntries(
  skills: readonly SummonItem[],
  experts: readonly SummonItem[],
  usage: SummonUsage
): SummonEntry[] {
  return [
    ...skills.map(item => ({
      ...item,
      kind: 'skill' as const,
      lastUsed: usage.skill[item.id] ?? 0
    })),
    ...experts.map(item => ({
      ...item,
      kind: 'expert' as const,
      lastUsed: usage.expert[item.id] ?? 0
    }))
  ]
}

/** Mixed skills + experts sorted by last-used desc, then name asc. */
export function sortSummonEntriesByRecent(entries: readonly SummonEntry[]): SummonEntry[] {
  return [...entries].sort((a, b) => {
    const diff = b.lastUsed - a.lastUsed
    if (diff !== 0) return diff
    return a.name.localeCompare(b.name)
  })
}

export interface SummonPage<T> {
  visible: T[]
  hasMore: boolean
}

export function paginateSummonItems<T>(
  items: readonly T[],
  visibleCount: number
): SummonPage<T> {
  const limit = Math.max(0, Math.floor(visibleCount))
  return { visible: items.slice(0, limit), hasMore: items.length > limit }
}

export function nextSummonVisibleCount(
  current: number,
  pageSize: number = SUMMON_PAGE_SIZE
): number {
  const safe = Number.isFinite(current) ? Math.max(0, Math.floor(current)) : 0
  return safe + Math.max(1, Math.floor(pageSize))
}

export function summonSkillsFromCatalog(
  skills: readonly SkillDef[],
  available: readonly AvailableOrgSkill[] = []
): SummonItem[] {
  // 专家自带技能随专家召唤加载，不并入常规技能目录。
  const local = skills
    .filter(skill => !skill.pluginId)
    .map(skill => ({
      id: skill.id,
      name: skill.displayName?.trim() || skill.name || skill.id,
      description: skill.description,
      tags: skill.tags,
      ...(skill.avatar ? { avatar: skill.avatar } : {})
    }))
  const seen = new Set(local.map(item => item.id))
  const localSlugs = new Set(
    skills
      .map(skill => (skill.source ?? '').replace(/\\/g, '/').split('/').filter(Boolean).pop())
      .filter((slug): slug is string => !!slug)
  )
  // 平台目录里还没下载的技能也直接进加号菜单；选中时再触发启用/下载。
  const remote = available
    .filter(item => !seen.has(item.id) && !localSlugs.has(item.slug))
    .map(item => ({
      id: item.id,
      name: item.name || item.id,
      description: item.description,
      needsEnable: true,
      orgSlug: item.slug,
      ...((item.avatarUrl ?? '').trim() ? { avatarUrl: item.avatarUrl } : {})
    }))
  return [...local, ...remote]
}

/** 平台目录里还没安装的企业专家插件：选中时先安装，再召唤。 */
export function summonExpertsFromOrgPlugins(
  plugins: readonly OrgPluginView[],
  pendingSlugs: ReadonlySet<string> = new Set()
): SummonItem[] {
  return plugins
    .filter(plugin => !plugin.installed)
    .map(plugin => {
      const id = (plugin.pluginId ?? '').trim() || plugin.slug
      return {
        id,
        name: plugin.name || plugin.slug,
        description: plugin.description ?? '',
        needsEnable: true,
        pending: pendingSlugs.has(plugin.slug),
        orgSlug: plugin.slug,
        ...((plugin.avatarUrl ?? '').trim() ? { avatarUrl: plugin.avatarUrl } : {})
      }
    })
}

/** Expert plugins appear even when not globally enabled (`isEnabled` ignored). */
export function summonExpertsFromPlugins(plugins: readonly PluginView[]): SummonItem[] {
  return plugins
    .filter(plugin => plugin.isExpert === true)
    .map(plugin => ({
      id: plugin.pluginId,
      name: plugin.name || plugin.pluginId,
      description: plugin.description,
      avatar: plugin.avatar ?? undefined,
      quickPrompts: plugin.quickPrompts,
      defaultInitPrompt: plugin.defaultInitPrompt ?? null
    }))
}

export interface SummonSelection {
  expertId: string | null
  skillIds: string[]
}

export function normalizeSummonSelection(input: {
  expertId?: string | null
  skillIds?: readonly string[] | null
}): SummonSelection {
  const expert = (input.expertId ?? '').trim()
  const ids = (input.skillIds ?? [])
    .map(id => (typeof id === 'string' ? id.trim() : ''))
    .filter(Boolean)
  const unique = [...new Set(ids)].sort()
  return { expertId: expert ? expert : null, skillIds: unique }
}

export function toSessionSummons(selection: {
  expertId?: string | null
  skillIds?: readonly string[] | null
}): SessionSummons {
  const normalized = normalizeSummonSelection(selection)
  return { expertId: normalized.expertId, skillIds: normalized.skillIds }
}

export function fromSessionSummons(summons: SessionSummons | null | undefined): SummonSelection {
  return normalizeSummonSelection({
    expertId: summons?.expertId ?? null,
    skillIds: summons?.skillIds ?? []
  })
}

/** 从 `{zh, en}` 本地化文本中按当前语言取值，缺失时回退另一语言。 */
export function localizedPrompt(
  prompt: { zh?: string | null; en?: string | null } | null | undefined,
  locale: string
): string {
  if (!prompt) return ''
  const isEn = locale.toLowerCase().startsWith('en')
  const primary = (isEn ? prompt.en : prompt.zh) ?? ''
  const fallback = (isEn ? prompt.zh : prompt.en) ?? ''
  return (primary || fallback || '').trim()
}
