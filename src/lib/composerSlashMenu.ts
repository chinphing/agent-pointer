/**
 * Pure helpers for the composer `/` skill menu.
 *
 * A slash trigger is an active `/` right before the caret:
 * - the `/` is at index 0 or preceded by whitespace;
 * - no whitespace between the `/` and the caret;
 * - the text between them is the query (may be empty: just typed `/`).
 */

export interface SlashTrigger {
  /** Index of the `/` in the draft text. */
  start: number
  /** Caret index (exclusive end of the trigger). */
  end: number
  /** Text between `/` and the caret. */
  query: string
}

export interface SlashMenuSkill {
  id: string
  name?: string
  description?: string
  tags?: readonly string[]
  userInvocable?: boolean
  pluginId?: string
}

function isWhitespace(ch: string): boolean {
  return /\s/.test(ch)
}

export function detectSlashTrigger(text: string, caret: number): SlashTrigger | null {
  if (!Number.isFinite(caret) || caret < 0) return null
  const end = Math.min(Math.floor(caret), text.length)
  let start = -1
  for (let i = end - 1; i >= 0; i -= 1) {
    const ch = text[i]!
    if (ch === '/') {
      start = i
      break
    }
    if (isWhitespace(ch)) return null
  }
  if (start < 0) return null
  if (start > 0 && !isWhitespace(text[start - 1]!)) return null
  return { start, end, query: text.slice(start + 1, end) }
}

function matchRank(skill: SlashMenuSkill, query: string): number {
  if (!query) return 0
  const id = skill.id.toLowerCase()
  const name = (skill.name ?? '').toLowerCase()
  if (id === query || name === query) return 0
  if (id.startsWith(query) || name.startsWith(query)) return 1
  return 2
}

export function filterSlashSkills<T extends SlashMenuSkill>(
  skills: readonly T[],
  query: string
): T[] {
  const q = query.trim().toLowerCase()
  return skills
    .filter(skill => {
      if (skill.userInvocable === false) return false
      // 专家自带技能不在常规 `/` 技能菜单里单独出现。
      if (skill.pluginId) return false
      if (!q) return true
      const fields = [
        skill.id,
        skill.name ?? '',
        skill.description ?? '',
        ...(skill.tags ?? [])
      ]
      return fields.some(value => value.toLowerCase().includes(q))
    })
    .map((skill, index) => ({ skill, index, rank: matchRank(skill, q) }))
    .sort((a, b) => {
      if (a.rank !== b.rank) return a.rank - b.rank
      const byId = a.skill.id.localeCompare(b.skill.id)
      if (byId !== 0) return byId
      return a.index - b.index
    })
    .map(row => row.skill)
}

export function applySlashSelection(
  text: string,
  trigger: SlashTrigger,
  skillId: string
): { text: string; caret: number } {
  const before = text.slice(0, trigger.start)
  const after = text.slice(trigger.end)
  const inserted = `/${skillId} `
  return { text: before + inserted + after, caret: before.length + inserted.length }
}

/** Stable identity of a trigger: `start:end:query`. */
export function slashTriggerKey(trigger: SlashTrigger | null): string {
  return trigger ? `${trigger.start}:${trigger.end}:${trigger.query}` : ''
}

/**
 * Esc 压制状态：记住被 Esc 关闭的那个 `/...` 输入的 `/` 位置。
 *
 * 同一个 `/...` 输入继续打字（`/` 起点不变）时保持压制；输入被清空、出现空白、
 * 光标离开该 token（trigger 消失）或失焦再聚焦后重置。
 */
export interface SlashSuppression {
  /** 被压制的 trigger 的 `/` 下标。 */
  start: number
}

/** Esc 关闭菜单：以当前 trigger 的 `/` 位置建立压制状态。 */
export function suppressSlashTrigger(trigger: SlashTrigger): SlashSuppression {
  return { start: trigger.start }
}

/** 失焦 / 清空 / 程序化改文案时解除压制。 */
export function resetSlashSuppression(): null {
  return null
}

/**
 * 根据最新的 trigger 校正压制状态：
 * - trigger 消失（清空输入 / 输入空白 / 光标离开该 token）→ 解除；
 * - 同一个 `/` 起点（同一个 `/...` 输入继续打字或删字）→ 保持；
 * - 新起 `/`（起点变化）→ 解除。
 */
export function reconcileSlashSuppression(
  suppression: SlashSuppression | null,
  trigger: SlashTrigger | null
): SlashSuppression | null {
  if (!trigger) return null
  if (suppression && suppression.start === trigger.start) return suppression
  return null
}

/** 当前 trigger 是否仍处于 Esc 压制状态（菜单应保持关闭）。 */
export function isSlashMenuSuppressed(
  suppression: SlashSuppression | null,
  trigger: SlashTrigger | null
): boolean {
  return !!suppression && !!trigger && suppression.start === trigger.start
}

export function moveSlashMenuIndex(current: number, delta: number, count: number): number {
  if (count <= 0) return 0
  const base = current < 0 ? 0 : current
  return (((base + delta) % count) + count) % count
}

export function clampSlashMenuIndex(index: number, count: number): number {
  if (count <= 0) return 0
  if (index < 0) return 0
  return Math.min(index, count - 1)
}
