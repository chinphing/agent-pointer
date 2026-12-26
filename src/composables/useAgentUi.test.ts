// @vitest-environment node
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { AgentDef } from '../types/chat'

const listAgents = vi.hoisted(() => vi.fn())

vi.mock('../lib/api', () => ({ listAgents }))
vi.mock('../stores/settings', () => ({ useSettingsStore: vi.fn() }))

function agent(partial: Partial<AgentDef> & Pick<AgentDef, 'id'>): AgentDef {
  return {
    name: partial.id,
    description: '',
    role: 'worker',
    profile: 'general',
    defaultSkillIds: [],
    accessPolicy: { allowTools: [], denyTools: [], allowSkills: [], denySkills: [] },
    builtin: false,
    enabled: true,
    toolNames: [],
    resourceFiles: [],
    ...partial
  } as AgentDef
}

async function loadModule() {
  vi.resetModules()
  return import('./useAgentUi')
}

beforeEach(() => {
  listAgents.mockReset()
})

describe('agents catalog refresh', () => {
  it('ensureAgentsCatalog caches the first fetch', async () => {
    const { ensureAgentsCatalog, agentsCache } = await loadModule()
    listAgents.mockResolvedValue([agent({ id: 'general' })])
    await ensureAgentsCatalog()
    await ensureAgentsCatalog()
    expect(listAgents).toHaveBeenCalledTimes(1)
    expect(agentsCache.value.map(a => a.id)).toEqual(['general'])
  })

  it('refreshAgentsCatalog re-fetches and exposes expert baseAgentId', async () => {
    const { ensureAgentsCatalog, refreshAgentsCatalog, agentsCache } = await loadModule()
    listAgents.mockResolvedValueOnce([agent({ id: 'general' })])
    await ensureAgentsCatalog()
    listAgents.mockResolvedValueOnce([
      agent({ id: 'general' }),
      agent({ id: 'expert-3d', pluginId: 'com.example.expert', baseAgentId: 'computer' })
    ])

    const list = await refreshAgentsCatalog()

    expect(listAgents).toHaveBeenCalledTimes(2)
    expect(list.find(a => a.id === 'expert-3d')?.baseAgentId).toBe('computer')
    expect(agentsCache.value.find(a => a.id === 'expert-3d')?.baseAgentId).toBe('computer')
  })

  it('shares one in-flight request across concurrent refresh callers', async () => {
    const { refreshAgentsCatalog } = await loadModule()
    let resolveFetch!: (value: AgentDef[]) => void
    listAgents.mockReturnValue(
      new Promise<AgentDef[]>(resolve => {
        resolveFetch = resolve
      })
    )

    const first = refreshAgentsCatalog()
    const second = refreshAgentsCatalog()
    await Promise.resolve()

    expect(listAgents).toHaveBeenCalledTimes(1)
    resolveFetch([agent({ id: 'general' })])
    await expect(first).resolves.toHaveLength(1)
    await expect(second).resolves.toHaveLength(1)
  })

  it('keeps retry possible after a failed refresh', async () => {
    const { ensureAgentsCatalog, refreshAgentsCatalog } = await loadModule()
    listAgents.mockRejectedValueOnce(new Error('boom'))
    await expect(refreshAgentsCatalog()).rejects.toThrow('boom')

    listAgents.mockResolvedValueOnce([agent({ id: 'general' })])
    await expect(ensureAgentsCatalog()).resolves.toHaveLength(1)
    expect(listAgents).toHaveBeenCalledTimes(2)
  })
})

describe('uiForMessageAgent', () => {
  const settings = { leadAgentId: 'general', agentUiOverrides: {} } as never

  it('uses agentName as composerLabel for expert messages and keeps other fields', async () => {
    const { uiForMessageAgent } = await loadModule()
    const agents = [
      agent({
        id: 'general',
        profile: 'general',
        ui: { composerLabel: '通用助手', showSubAgentTrace: true }
      })
    ]

    const ui = uiForMessageAgent('general', '三维造物师', settings, agents)

    expect(ui.composerLabel).toBe('三维造物师')
    expect(ui.avatar).toBe('general')
    expect(ui.showSubAgentTrace).toBe(true)
  })

  it('ignores blank agentName and falls back to the resolved agent label', async () => {
    const { uiForMessageAgent } = await loadModule()
    const agents = [agent({ id: 'coder', profile: 'coder' })]

    const withoutName = uiForMessageAgent('coder', undefined, settings, agents)
    const blankName = uiForMessageAgent('coder', '   ', settings, agents)

    expect(blankName.composerLabel).toBe(withoutName.composerLabel)
    expect(withoutName.composerLabel.trim().length).toBeGreaterThan(0)
  })

  it('still prefers agentName when the agentId is not in the catalog', async () => {
    const { uiForMessageAgent } = await loadModule()
    const ui = uiForMessageAgent('missing-agent', '三维造物师', settings, [])
    expect(ui.composerLabel).toBe('三维造物师')
  })
})
