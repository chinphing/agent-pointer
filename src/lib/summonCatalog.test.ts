import { describe, expect, it } from 'vitest'
import {
  SUMMON_PAGE_SIZE,
  SUMMON_USAGE_LIMIT,
  SUMMON_USAGE_STORAGE_KEY,
  buildSummonEntries,
  filterSummonItems,
  fromSessionSummons,
  nextSummonVisibleCount,
  normalizeSummonSelection,
  paginateSummonItems,
  readSummonUsage,
  recordSummonUsage,
  sortSummonEntriesByRecent,
  sortSummonItemsByRecent,
  summonExpertsFromOrgPlugins,
  summonExpertsFromPlugins,
  summonSkillsFromCatalog,
  toSessionSummons,
  type SummonItem,
  type SummonUsageStorage
} from './summonCatalog'
import type { OrgPluginView, PluginView } from '../types/plugin'
import type { AvailableOrgSkill, SkillDef } from '../types/chat'

function memoryStorage(initial: Record<string, string> = {}): SummonUsageStorage {
  const data = new Map(Object.entries(initial))
  return {
    getItem: key => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value)
    }
  }
}

function plugin(partial: Partial<PluginView> & { pluginId: string; name: string }): PluginView {
  return {
    version: '1.0.0',
    description: '',
    isUserLevel: true,
    status: 'disabled',
    isAuthorized: true,
    isEnabled: false,
    capabilities: [],
    ...partial
  }
}

function skill(partial: Partial<SkillDef> & { id: string; name: string }): SkillDef {
  return {
    description: '',
    tags: [],
    toolNames: [],
    scenario: '',
    builtin: false,
    ...partial
  }
}

const items: SummonItem[] = [
  { id: 'beta', name: 'Beta', description: 'second skill', tags: ['write'] },
  { id: 'alpha', name: 'Alpha', description: 'first skill', tags: ['read'] },
  { id: 'gamma', name: 'Gamma', description: 'third helper', tags: ['read', 'write'] }
]

describe('filterSummonItems', () => {
  it('returns everything for an empty or whitespace query', () => {
    expect(filterSummonItems(items, '').map(i => i.id)).toEqual(['beta', 'alpha', 'gamma'])
    expect(filterSummonItems(items, '   ').map(i => i.id)).toEqual(['beta', 'alpha', 'gamma'])
  })

  it('matches id, name, description and tags case-insensitively', () => {
    expect(filterSummonItems(items, 'ALPHA').map(i => i.id)).toEqual(['alpha'])
    expect(filterSummonItems(items, 'second').map(i => i.id)).toEqual(['beta'])
    expect(filterSummonItems(items, 'READ').map(i => i.id)).toEqual(['alpha', 'gamma'])
  })

  it('requires every whitespace-separated token to match', () => {
    expect(filterSummonItems(items, 'gamma read').map(i => i.id)).toEqual(['gamma'])
    expect(filterSummonItems(items, 'gamma first')).toEqual([])
  })

  it('returns an empty list when nothing matches', () => {
    expect(filterSummonItems(items, 'nope')).toEqual([])
  })
})

describe('sortSummonItemsByRecent', () => {
  it('orders by last-used timestamp descending', () => {
    const usage = { gamma: 300, alpha: 100 }
    expect(sortSummonItemsByRecent(items, usage).map(i => i.id)).toEqual([
      'gamma',
      'alpha',
      'beta'
    ])
  })

  it('puts never-used items after used ones, sorted by name', () => {
    const usage = { gamma: 100 }
    expect(sortSummonItemsByRecent(items, usage).map(i => i.id)).toEqual([
      'gamma',
      'alpha',
      'beta'
    ])
  })

  it('falls back to name order when no usage exists', () => {
    expect(sortSummonItemsByRecent(items, undefined).map(i => i.id)).toEqual([
      'alpha',
      'beta',
      'gamma'
    ])
  })

  it('does not mutate the input array', () => {
    const source = [...items]
    sortSummonItemsByRecent(source, { alpha: 5 })
    expect(source.map(i => i.id)).toEqual(['beta', 'alpha', 'gamma'])
  })
})

describe('buildSummonEntries / sortSummonEntriesByRecent', () => {
  it('merges skills and experts into one list sorted by last used', () => {
    const entries = buildSummonEntries(
      [
        { id: 'skill-a', name: 'Skill A' },
        { id: 'skill-b', name: 'Skill B' }
      ],
      [
        { id: 'expert-a', name: 'Expert A' },
        { id: 'expert-b', name: 'Expert B' }
      ],
      { skill: { 'skill-a': 100 }, expert: { 'expert-b': 300 } }
    )
    expect(sortSummonEntriesByRecent(entries).map(e => `${e.kind}:${e.id}`)).toEqual([
      'expert:expert-b',
      'skill:skill-a',
      'expert:expert-a',
      'skill:skill-b'
    ])
  })
})

describe('pagination', () => {
  const many = Array.from({ length: 25 }, (_, index) => ({
    id: `item-${index}`,
    name: `Item ${index}`
  }))

  it('slices to the visible count and reports hasMore', () => {
    const first = paginateSummonItems(many, SUMMON_PAGE_SIZE)
    expect(first.visible).toHaveLength(10)
    expect(first.hasMore).toBe(true)

    const third = paginateSummonItems(many, 30)
    expect(third.visible).toHaveLength(25)
    expect(third.hasMore).toBe(false)
  })

  it('clamps negative counts to zero', () => {
    expect(paginateSummonItems(many, -5)).toEqual({ visible: [], hasMore: true })
  })

  it('advances the visible count by a page', () => {
    expect(nextSummonVisibleCount(10)).toBe(20)
    expect(nextSummonVisibleCount(10, 5)).toBe(15)
    expect(nextSummonVisibleCount(Number.NaN)).toBe(SUMMON_PAGE_SIZE)
  })
})

describe('usage storage', () => {
  it('records per-kind timestamps and reads them back', () => {
    const storage = memoryStorage()
    recordSummonUsage('skill', 'alpha', 1000, storage)
    recordSummonUsage('skill', 'beta', 2000, storage)
    recordSummonUsage('expert', 'alpha', 3000, storage)
    const usage = readSummonUsage(storage)
    expect(usage.skill).toEqual({ alpha: 1000, beta: 2000 })
    expect(usage.expert).toEqual({ alpha: 3000 })
    expect(JSON.parse(storage.getItem(SUMMON_USAGE_STORAGE_KEY) || '{}')).toEqual(usage)
  })

  it('ignores corrupt payloads', () => {
    const storage = memoryStorage({ [SUMMON_USAGE_STORAGE_KEY]: 'not json' })
    expect(readSummonUsage(storage)).toEqual({ skill: {}, expert: {} })
    const weird = memoryStorage({
      [SUMMON_USAGE_STORAGE_KEY]: JSON.stringify({ skill: { a: 'x', b: 2 } })
    })
    expect(readSummonUsage(weird).skill).toEqual({ b: 2 })
  })

  it('returns in-memory usage without storage and reads empty back', () => {
    expect(readSummonUsage(null)).toEqual({ skill: {}, expert: {} })
    expect(recordSummonUsage('skill', 'alpha', 1, null)).toEqual({
      skill: { alpha: 1 },
      expert: {}
    })
  })

  it('evicts the oldest entry across kinds once 20 are stored', () => {
    const storage = memoryStorage()
    // 10 skills (ts 1..10) + 10 experts (ts 100..109) = 20 entries, nothing evicted yet.
    for (let i = 0; i < 10; i += 1) recordSummonUsage('skill', `s${i}`, i + 1, storage)
    for (let i = 0; i < 10; i += 1) recordSummonUsage('expert', `e${i}`, 100 + i, storage)
    const full = readSummonUsage(storage)
    expect(Object.keys(full.skill)).toHaveLength(10)
    expect(Object.keys(full.expert)).toHaveLength(10)

    // 21st entry (newest) pushes out the oldest overall: skill s0 @ ts 1.
    const next = recordSummonUsage('expert', 'newest', 500, storage)
    expect(Object.keys(next.skill)).toHaveLength(9)
    expect(next.skill.s0).toBeUndefined()
    expect(Object.keys(next.expert)).toHaveLength(11)
    expect(next.expert.newest).toBe(500)
    expect(Object.keys(next.skill).length + Object.keys(next.expert).length).toBe(
      SUMMON_USAGE_LIMIT
    )
    expect(JSON.parse(storage.getItem(SUMMON_USAGE_STORAGE_KEY) || '{}')).toEqual(next)
  })

  it('truncates oversized historical payloads on read', () => {
    const skill: Record<string, number> = {}
    const expert: Record<string, number> = {}
    for (let i = 0; i < 15; i += 1) skill[`s${i}`] = 1000 + i
    for (let i = 0; i < 15; i += 1) expert[`e${i}`] = 2000 + i
    const storage = memoryStorage({
      [SUMMON_USAGE_STORAGE_KEY]: JSON.stringify({ skill, expert })
    })
    const usage = readSummonUsage(storage)
    expect(Object.keys(usage.skill).length + Object.keys(usage.expert).length).toBe(
      SUMMON_USAGE_LIMIT
    )
    // Newest 20 overall: the 10 oldest skills (s0..s9) are dropped, all experts kept.
    expect(Object.keys(usage.skill).sort()).toEqual(
      Array.from({ length: 5 }, (_, i) => `s${i + 10}`).sort()
    )
    expect(Object.keys(usage.expert)).toHaveLength(15)
  })
})

describe('catalog mapping', () => {
  it('maps regular skills with id fallback and excludes expert-bundled skills', () => {
    const mapped = summonSkillsFromCatalog([
      skill({ id: 's1', name: 'Skill One', description: 'desc', tags: ['t'] }),
      skill({ id: 's2', name: '' }),
      skill({ id: 'expert-skill', name: 'Expert Skill', pluginId: 'expert-1' })
    ])
    expect(mapped).toEqual([
      { id: 's1', name: 'Skill One', description: 'desc', tags: ['t'] },
      { id: 's2', name: 's2', description: '', tags: [] }
    ])
  })

  it('prefers displayName over slug name for local platform skills', () => {
    const mapped = summonSkillsFromCatalog([
      skill({ id: 'teaching-design-toolkit', name: 'teaching-design-toolkit', displayName: '备课教案与教学设计' })
    ])
    expect(mapped[0]).toMatchObject({
      id: 'teaching-design-toolkit',
      name: '备课教案与教学设计'
    })
  })

  it('lists expert plugins regardless of isEnabled', () => {
    const mapped = summonExpertsFromPlugins([
      plugin({ pluginId: 'e1', name: 'Expert One', isExpert: true, isEnabled: false }),
      plugin({ pluginId: 'e2', name: 'Enabled Expert', isExpert: true, isEnabled: true }),
      plugin({ pluginId: 'p1', name: 'Normal Plugin', isExpert: false, isEnabled: true })
    ])
    expect(mapped.map(i => i.id)).toEqual(['e1', 'e2'])
    expect(mapped[0]).toMatchObject({ id: 'e1', name: 'Expert One' })
  })

  it('carries local and platform avatar metadata for the add menu', () => {
    const mapped = summonSkillsFromCatalog(
      [skill({ id: 's1', name: 'Local', avatar: '/tmp/s1.png' })],
      [
        {
          id: 's2',
          slug: 's2',
          name: 'Platform',
          description: '',
          library: 'org',
          version: '1.0.0',
          sizeBytes: 1,
          enabled: false,
          avatarUrl: 'https://cdn.example/s2.png'
        }
      ]
    )
    expect(mapped[0].avatar).toBe('/tmp/s1.png')
    expect(mapped[1]).toMatchObject({
      orgSlug: 's2',
      avatarUrl: 'https://cdn.example/s2.png'
    })
  })

  it('merges available platform skills and skips ids already installed locally', () => {
    const available: AvailableOrgSkill[] = [
      {
        id: 'local',
        slug: 'local',
        name: 'Local Copy',
        description: '',
        library: 'org',
        version: '1.0.0',
        sizeBytes: 1,
        enabled: false
      },
      {
        id: 'platform',
        slug: 'platform',
        name: 'Platform Skill',
        description: 'from catalog',
        library: 'org',
        version: '1.0.0',
        sizeBytes: 1,
        enabled: false
      }
    ]
    const mapped = summonSkillsFromCatalog([skill({ id: 'local', name: 'Local' })], available)
    expect(mapped.map(item => item.id)).toEqual(['local', 'platform'])
    expect(mapped[0].needsEnable).toBeUndefined()
    expect(mapped[1]).toMatchObject({
      id: 'platform',
      name: 'Platform Skill',
      description: 'from catalog',
      needsEnable: true
    })
  })

  it('maps uninstalled org experts with pending state and slug', () => {
    const orgPlugins: OrgPluginView[] = [
      {
        slug: 'e1',
        name: 'Expert One',
        pluginId: 'e1-plugin',
        description: 'expert desc',
        version: '1.0.0',
        sizeBytes: 1,
        activation: 'optional',
        installed: false,
        avatarUrl: ''
      },
      {
        slug: 'e2',
        name: 'Installed Expert',
        pluginId: 'e2-plugin',
        description: '',
        version: '1.0.0',
        sizeBytes: 1,
        activation: 'optional',
        installed: true,
        avatarUrl: ''
      }
    ]
    const mapped = summonExpertsFromOrgPlugins(orgPlugins, new Set(['e1']))
    expect(mapped).toEqual([
      {
        id: 'e1-plugin',
        name: 'Expert One',
        description: 'expert desc',
        needsEnable: true,
        pending: true,
        orgSlug: 'e1'
      }
    ])
  })
})

describe('summons normalization', () => {
  it('trims, dedupes and sorts skill ids and drops blank expert ids', () => {
    expect(
      normalizeSummonSelection({
        expertId: '  ',
        skillIds: [' b ', 'a', 'b', '']
      })
    ).toEqual({ expertId: null, skillIds: ['a', 'b'] })
  })

  it('round-trips through the API shape', () => {
    const payload = toSessionSummons({ expertId: 'e1', skillIds: ['b', 'a', 'a'] })
    expect(payload).toEqual({ expertId: 'e1', skillIds: ['a', 'b'] })
    expect(fromSessionSummons(payload)).toEqual({ expertId: 'e1', skillIds: ['a', 'b'] })
    expect(fromSessionSummons(null)).toEqual({ expertId: null, skillIds: [] })
  })
})
