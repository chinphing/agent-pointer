import { describe, expect, it } from 'vitest'
import {
  applySlashSelection,
  clampSlashMenuIndex,
  detectSlashTrigger,
  filterSlashSkills,
  moveSlashMenuIndex,
  type SlashMenuSkill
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
