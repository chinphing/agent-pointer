import { describe, expect, it } from 'vitest'
import {
  applySlashSelection,
  clampSlashMenuIndex,
  detectSlashTrigger,
  filterSlashSkills,
  isSlashMenuSuppressed,
  moveSlashMenuIndex,
  reconcileSlashSuppression,
  resetSlashSuppression,
  slashTriggerKey,
  suppressSlashTrigger,
  type SlashMenuSkill,
  type SlashSuppression
} from './composerSlashMenu'

describe('detectSlashTrigger', () => {
  it('detects a bare slash at the start', () => {
    expect(detectSlashTrigger('/', 1)).toEqual({ start: 0, end: 1, query: '' })
  })

  it('detects a query right after the slash', () => {
    expect(detectSlashTrigger('/sk', 3)).toEqual({ start: 0, end: 3, query: 'sk' })
  })

  it('detects a slash after whitespace', () => {
    expect(detectSlashTrigger('hello /sk', 9)).toEqual({ start: 6, end: 9, query: 'sk' })
  })

  it('rejects a slash inside a word', () => {
    expect(detectSlashTrigger('foo/bar', 7)).toBeNull()
  })

  it('rejects when whitespace sits between slash and caret', () => {
    expect(detectSlashTrigger('/foo bar', 8)).toBeNull()
  })

  it('rejects when there is no slash', () => {
    expect(detectSlashTrigger('hello', 5)).toBeNull()
  })

  it('uses the caret, not the end of the text', () => {
    expect(detectSlashTrigger('/foo bar', 4)).toEqual({ start: 0, end: 4, query: 'foo' })
  })

  it('ignores a slash after a newline trigger text', () => {
    expect(detectSlashTrigger('line1\n/x', 8)).toEqual({ start: 6, end: 8, query: 'x' })
  })
})

const skills: SlashMenuSkill[] = [
  { id: 'zeta', name: 'Zeta Skill', description: 'alpha helper', tags: ['beta'] },
  { id: 'alpha', name: 'Alpha', description: 'first', tags: ['tools'] },
  { id: 'hidden', name: 'Hidden', description: 'alpha hidden', userInvocable: false },
  { id: 'plugin-skill', name: 'Plugin Skill', description: 'from plugin', pluginId: 'p1' }
]

describe('filterSlashSkills', () => {
  it('returns all user-invocable regular skills for an empty query', () => {
    const ids = filterSlashSkills(skills, '').map(s => s.id)
    expect(ids).toEqual(['alpha', 'zeta'])
  })

  it('excludes expert-bundled plugin skills', () => {
    expect(filterSlashSkills(skills, 'plugin')).toEqual([])
  })

  it('filters out non-invocable skills even when they match', () => {
    expect(filterSlashSkills(skills, 'alpha').map(s => s.id)).toEqual(['alpha', 'zeta'])
  })

  it('matches id, name, description and tags case-insensitively', () => {
    expect(filterSlashSkills(skills, 'ZETA').map(s => s.id)).toEqual(['zeta'])
    expect(filterSlashSkills(skills, 'HELPER').map(s => s.id)).toEqual(['zeta'])
    expect(filterSlashSkills(skills, 'TOOLS').map(s => s.id)).toEqual(['alpha'])
  })

  it('prefers exact / prefix matches', () => {
    expect(filterSlashSkills(skills, 'alpha').map(s => s.id)[0]).toBe('alpha')
  })

  it('returns an empty list when nothing matches', () => {
    expect(filterSlashSkills(skills, 'nope')).toEqual([])
  })
})

describe('applySlashSelection', () => {
  it('replaces the trigger with /skillId and puts the caret after the space', () => {
    const trigger = detectSlashTrigger('/al', 3)!
    const result = applySlashSelection('/al', trigger, 'alpha')
    expect(result).toEqual({ text: '/alpha ', caret: 7 })
  })

  it('keeps text after the caret and rewrites only the trigger', () => {
    const text = 'hi /ze rest'
    const trigger = detectSlashTrigger(text, 6)!
    const result = applySlashSelection(text, trigger, 'zeta')
    expect(result).toEqual({ text: 'hi /zeta  rest', caret: 9 })
  })
})

describe('menu index helpers', () => {
  it('wraps around in both directions', () => {
    expect(moveSlashMenuIndex(0, -1, 3)).toBe(2)
    expect(moveSlashMenuIndex(2, 1, 3)).toBe(0)
    expect(moveSlashMenuIndex(0, 1, 0)).toBe(0)
  })

  it('clamps into the available range', () => {
    expect(clampSlashMenuIndex(5, 3)).toBe(2)
    expect(clampSlashMenuIndex(-1, 3)).toBe(0)
    expect(clampSlashMenuIndex(1, 0)).toBe(0)
  })
})

describe('Esc suppression (slashTriggerKey + reconcileSlashSuppression)', () => {
  it('keys a trigger by start, end and query', () => {
    expect(slashTriggerKey(null)).toBe('')
    expect(slashTriggerKey({ start: 0, end: 3, query: 'al' })).toBe('0:3:al')
  })

  it('keeps suppressing the same /... token while the user keeps typing', () => {
    const trigger = detectSlashTrigger('/al', 3)!
    let suppression: SlashSuppression | null = suppressSlashTrigger(trigger)
    // 继续打字：同一个 `/` 起点，query 变长，仍然压制。
    const typed = detectSlashTrigger('/alph', 5)!
    suppression = reconcileSlashSuppression(suppression, typed)
    expect(isSlashMenuSuppressed(suppression, typed)).toBe(true)
    // 删字也仍属同一个 token。
    const deleted = detectSlashTrigger('/a', 2)!
    suppression = reconcileSlashSuppression(suppression, deleted)
    expect(isSlashMenuSuppressed(suppression, deleted)).toBe(true)
  })

  it('re-enables for a new slash after whitespace', () => {
    const trigger = detectSlashTrigger('/al', 3)!
    const suppression = suppressSlashTrigger(trigger)
    const fresh = detectSlashTrigger('/al /', 5)!
    expect(fresh.start).toBe(4)
    const next = reconcileSlashSuppression(suppression, fresh)
    expect(next).toBeNull()
    expect(isSlashMenuSuppressed(next, fresh)).toBe(false)
  })

  it('clears suppression when the trigger disappears (input cleared / whitespace / caret left the token)', () => {
    const trigger = detectSlashTrigger('/al', 3)!
    const suppression = suppressSlashTrigger(trigger)
    expect(reconcileSlashSuppression(suppression, detectSlashTrigger('', 0))).toBeNull()
    expect(reconcileSlashSuppression(suppression, detectSlashTrigger('/al ', 4))).toBeNull()
    // 清空后重新输入 `/` 是新起点（或从空状态出发）→ 菜单恢复。
    const fresh = detectSlashTrigger('/', 1)!
    expect(reconcileSlashSuppression(null, fresh)).toBeNull()
    expect(isSlashMenuSuppressed(null, fresh)).toBe(false)
  })

  it('blur / focus resets suppression via resetSlashSuppression', () => {
    const trigger = detectSlashTrigger('/al', 3)!
    const suppression = suppressSlashTrigger(trigger)
    expect(isSlashMenuSuppressed(suppression, trigger)).toBe(true)
    const cleared = resetSlashSuppression()
    expect(cleared).toBeNull()
    expect(isSlashMenuSuppressed(cleared, trigger)).toBe(false)
  })

  it('does not treat a null trigger as suppressed', () => {
    const suppression = suppressSlashTrigger({ start: 0, end: 3, query: 'al' })
    expect(isSlashMenuSuppressed(suppression, null)).toBe(false)
    expect(isSlashMenuSuppressed(null, null)).toBe(false)
  })
})
