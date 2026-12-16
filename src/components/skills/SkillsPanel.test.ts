// @vitest-environment happy-dom
//
// 设置页技能面板必须消费后端统一解析结果（/api/skills/effective）：
// 挂载后按 `effective` 展示启用状态，切换 agent 时重新拉取。
// 回归：曾只走 `agentDefaultSkillIds + agentToggles` 兜底，企业默认技能显示成未启用。
import { createApp, nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'
import type { EffectiveSkillIds, SkillDef } from '../../types/chat'

const apiState = vi.hoisted(() => ({
  skills: [] as SkillDef[],
  effectiveByAgent: {} as Record<string, EffectiveSkillIds>,
  getSettings: vi.fn(),
  updateUserSettings: vi.fn(),
  updatePlatformSettings: vi.fn(),
  updateDebugSessionSettings: vi.fn(),
  setApiKey: vi.fn(),
  clearApiKey: vi.fn(),
  testConnection: vi.fn(),
  listSkills: vi.fn(async () => apiState.skills),
  reloadSkillMeta: vi.fn(async () => apiState.skills),
  importSkillZip: vi.fn(),
  listAvailableOrgSkills: vi.fn(async () => []),
  getEffectiveSkillIds: vi.fn(async (agentId: string) => {
    return (
      apiState.effectiveByAgent[agentId] ?? {
        agentId,
        ids: [],
        missing: [],
        defaultEnabled: []
      }
    )
  }),
  listPlugins: vi.fn(async () => [])
}))

vi.mock('../../lib/api', () => apiState)
vi.mock('../../lib/theme', () => ({ applyTheme: vi.fn() }))
vi.mock('../../composables/useAgentUi', () => ({
  agentsCache: { value: [] },
  ensureAgentsCatalog: vi.fn(async () => undefined)
}))

import SkillsPanel from './SkillsPanel.vue'

const mountedApps: Array<ReturnType<typeof createApp>> = []

function orgSkill(): SkillDef {
  return {
    id: 'travel',
    name: 'travel',
    description: '差旅报销',
    tags: [],
    toolNames: [],
    scenario: '',
    builtin: false,
    provenance: 'org',
    defaultEnabled: true,
    mutable: false
  }
}

function mountPanel(): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(SkillsPanel)
  app.use(createPinia())
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

async function settle() {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve()
    await nextTick()
  }
}

function skillRow(host: HTMLElement): HTMLButtonElement | undefined {
  return [...host.querySelectorAll('button')].find(b =>
    (b.textContent ?? '').includes('travel')
  ) as HTMLButtonElement | undefined
}

beforeEach(() => {
  setActivePinia(createPinia())
  i18n.global.locale.value = 'zh-CN'
  apiState.skills = [orgSkill()]
  apiState.effectiveByAgent = {
    general: { agentId: 'general', ids: ['travel'], missing: [], defaultEnabled: ['travel'] }
  }
  vi.clearAllMocks()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('SkillsPanel 统一有效启用列表', () => {
  it('挂载后按后端 effective 结果把企业默认技能显示为已启用', async () => {
    const host = mountPanel()
    await settle()

    expect(apiState.reloadSkillMeta).toHaveBeenCalled()
    expect(apiState.getEffectiveSkillIds).toHaveBeenCalledWith('general')
    const row = skillRow(host)
    expect(row?.textContent).toContain('已启用')
    expect(row?.textContent).not.toContain('未启用')
  })

  it('切换 agent 标签会重新拉取该 agent 的 effective 结果', async () => {
    apiState.effectiveByAgent = {
      general: { agentId: 'general', ids: [], missing: [], defaultEnabled: ['travel'] },
      coder: { agentId: 'coder', ids: ['travel'], missing: [], defaultEnabled: ['travel'] }
    }
    const host = mountPanel()
    await settle()
    expect(skillRow(host)?.textContent).toContain('未启用')

    const coderTab = [...host.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '氛围编程'
    )
    expect(coderTab).toBeTruthy()
    coderTab!.dispatchEvent(new Event('click'))
    await settle()

    expect(apiState.getEffectiveSkillIds).toHaveBeenCalledWith('coder')
    expect(skillRow(host)?.textContent).toContain('已启用')
  })
})
