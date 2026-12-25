// @vitest-environment happy-dom
//
// 设置页技能面板必须消费后端统一解析结果（/api/skills/effective）：
// 挂载后按 `effective` 展示启用状态，切换 agent 时重新拉取。
// 回归：曾只走 `agentDefaultSkillIds + agentToggles` 兜底，企业默认技能显示成未启用。
import { readFileSync } from 'node:fs'
import { createApp, nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'
import type { AvailableOrgSkill, EffectiveSkillIds, SkillDef } from '../../types/chat'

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
  refreshOrgCatalog: vi.fn(async () => undefined),
  importSkillZip: vi.fn(),
  listAvailableOrgSkills: vi.fn(async (): Promise<AvailableOrgSkill[]> => []),
  skillOrgAvatarPath: vi.fn(async () => null),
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

function pluginSkill(): SkillDef {
  return {
    ...orgSkill(),
    id: 'expert-skill',
    name: 'expert-skill',
    description: '专家自带技能',
    provenance: 'external',
    pluginId: 'expert-1'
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

function skillRow(host: HTMLElement): HTMLElement | null {
  return host.querySelector('[data-skill-card="travel"]')
}

function skillSwitch(host: HTMLElement): HTMLButtonElement | null {
  return skillRow(host)?.querySelector('button[role="switch"]') ?? null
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
    expect(skillSwitch(host)?.getAttribute('aria-checked')).toBe('true')
  })

  it('切换 agent 标签会重新拉取该 agent 的 effective 结果', async () => {
    apiState.effectiveByAgent = {
      general: { agentId: 'general', ids: [], missing: [], defaultEnabled: ['travel'] },
      coder: { agentId: 'coder', ids: ['travel'], missing: [], defaultEnabled: ['travel'] }
    }
    const host = mountPanel()
    await settle()
    expect(skillSwitch(host)?.getAttribute('aria-checked')).toBe('false')

    const coderTab = [...host.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '编码'
    )
    expect(coderTab).toBeTruthy()
    coderTab!.dispatchEvent(new Event('click'))
    await settle()

    expect(apiState.getEffectiveSkillIds).toHaveBeenCalledWith('coder')
    expect(skillSwitch(host)?.getAttribute('aria-checked')).toBe('true')
  })

  it('专家自带技能不进入常规技能列表，也不显示「专家」来源页签', async () => {
    apiState.skills = [orgSkill(), pluginSkill()]
    const host = mountPanel()
    await settle()

    expect(skillRow(host)).toBeTruthy()
    expect(host.querySelector('[data-skill-card="expert-skill"]')).toBeNull()
    const tabTexts = [...host.querySelectorAll('button')].map(b => (b.textContent ?? '').trim())
    expect(tabTexts).not.toContain('专家')
  })

  it('智能体标签显示 Pointer 自带头像图标且文字不变', async () => {
    const host = mountPanel()
    await settle()

    const tabs = [...host.querySelectorAll('button')].filter(b =>
      ['通用', '编码', '电脑'].includes((b.textContent ?? '').trim())
    )
    expect(tabs.map(b => (b.textContent ?? '').trim())).toEqual(['通用', '编码', '电脑'])
    expect(tabs.map(b => b.querySelector('svg')?.getAttribute('class') ?? '')).toEqual([
      expect.stringContaining('lucide-bot'),
      expect.stringContaining('lucide-code'),
      expect.stringContaining('lucide-monitor')
    ])
  })
})

describe('SkillsPanel 打开时刷新企业目录元数据', () => {
  it('挂载时先刷新企业目录元数据，再拉本地技能列表', async () => {
    const host = mountPanel()
    await settle()

    expect(apiState.refreshOrgCatalog).toHaveBeenCalledTimes(1)
    expect(apiState.reloadSkillMeta).toHaveBeenCalled()
    const orgOrder = apiState.refreshOrgCatalog.mock.invocationCallOrder[0]
    const listOrder = apiState.reloadSkillMeta.mock.invocationCallOrder[0]
    expect(orgOrder).toBeLessThan(listOrder)
    expect(skillSwitch(host)?.getAttribute('aria-checked')).toBe('true')
  })

  it('元数据刷新失败不阻断本地技能列表', async () => {
    apiState.refreshOrgCatalog.mockRejectedValueOnce(new Error('network down'))
    const host = mountPanel()
    await settle()

    expect(apiState.refreshOrgCatalog).toHaveBeenCalledTimes(1)
    expect(apiState.reloadSkillMeta).toHaveBeenCalled()
    expect(skillSwitch(host)?.getAttribute('aria-checked')).toBe('true')
  })
})

describe('SkillsPanel 导入入口结构', () => {
  // macOS Tauri 的 WKWebView 下 display:none 的 file input 调 .click() 可能不弹选择器：
  // 改用 label 包裹透明覆盖的 input，由原生点击链路打开文件选择器。
  const sfc = readFileSync('src/components/skills/SkillsPanel.vue', 'utf8')

  it('用 label 包裹覆盖式 file input，而不是 hidden input + click()', () => {
    expect(sfc).not.toContain('class="hidden"')
    expect(sfc).not.toContain('fileInput?.click()')
    expect(sfc).toContain('<label')
    expect(sfc).toContain('absolute inset-0 h-full w-full cursor-pointer opacity-0')
    expect(sfc).toContain('type="file"')
    expect(sfc).toContain('accept=".zip,application/zip"')
    expect(sfc).toContain('@change="onImportFile"')
  })

  it('导入中仍保持禁用状态', () => {
    expect(sfc).toContain(':disabled="importing"')
  })
})

describe('SkillsPanel 来源页签计数', () => {
  function availableOrgSkill(slug: string): AvailableOrgSkill {
    return {
      id: `org:${slug}`,
      slug,
      name: slug,
      description: `${slug} 描述`,
      library: 'org',
      version: '1.0.0',
      sizeBytes: 2048,
      enabled: false,
      avatarUrl: ''
    }
  }

  function tabCount(host: HTMLElement, label: string): string {
    const tab = [...host.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim().startsWith(label)
    )
    return (tab?.querySelector('span.tabular-nums')?.textContent ?? '').trim()
  }

  it('企业可启用技能计入「全部」与「企业」，不计入其他来源', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([
      availableOrgSkill('alpha'),
      availableOrgSkill('beta')
    ])
    const host = mountPanel()
    await settle()

    expect(tabCount(host, '全部')).toBe('3')
    expect(tabCount(host, '企业')).toBe('3')
    expect(tabCount(host, '用户')).toBe('0')
    expect(tabCount(host, '系统')).toBe('0')
    expect(tabCount(host, '外部')).toBe('0')
    // 企业页签 = 已安装 1 + 可启用 2；分区标题标明「可启用」并单独给出已启用数。
    expect(host.textContent ?? '').toContain('企业提供 · 可启用')
    expect(host.textContent ?? '').toContain('已启用 1')
    expect(host.textContent ?? '').toContain('出现在下方列表')
  })

  it('企业可启用技能卡片不显示安装包体积', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([availableOrgSkill('alpha')])
    const host = mountPanel()
    await settle()

    const desc = [...host.querySelectorAll('p')].find(p =>
      (p.textContent ?? '').includes('alpha 描述')
    )
    const card = desc?.closest('[data-available-skill-card]')
    expect(card).toBeTruthy()
    expect(card!.className).toContain('rounded-xl')
    expect(card!.textContent ?? '').not.toMatch(/\d+(\.\d+)?\s*(KB|MB)/)
  })
})

describe('SkillsPanel 头像显示', () => {
  const sfc = readFileSync('src/components/skills/SkillsPanel.vue', 'utf8')

  it('已安装技能卡片把包内头像交给 PanelGlyph', async () => {
    apiState.skills = [{ ...orgSkill(), avatar: '/tmp/skills/travel/avatars/travel.png' }]
    const host = mountPanel()
    await settle()

    const img = skillRow(host)?.querySelector('img')
    expect(img?.getAttribute('src')).toBe('/api/skills/travel/avatar')
    expect(sfc).toContain(':src="skillAvatarSrc(skill.id, skill.avatar)"')
  })

  it('没有头像的技能仍显示首字占位', async () => {
    const host = mountPanel()
    await settle()
    expect(skillRow(host)?.querySelector('img')).toBeNull()
  })

  it('企业「可启用」技能按 avatarUrl 走市场头像机制，无头像不发请求', async () => {
    apiState.listAvailableOrgSkills.mockResolvedValue([
      {
        id: 'org:travel',
        slug: 'travel',
        name: 'travel',
        description: '差旅报销',
        library: 'org',
        version: '1.0.0',
        sizeBytes: 1024,
        enabled: false,
        avatarUrl: '/auth/partner/skills/travel/1.0.0/avatar'
      },
      {
        id: 'org:plain',
        slug: 'plain',
        name: 'plain',
        description: '没有头像',
        library: 'org',
        version: '1.0.0',
        sizeBytes: 1024,
        enabled: false,
        avatarUrl: ''
      }
    ])
    const host = mountPanel()
    await settle()

    // 带 avatarUrl 的条目在 Web 端走本地路由；无头像条目不渲染 img。
    const imgs = [...host.querySelectorAll('img')].map(img => img.getAttribute('src'))
    expect(imgs).toContain('/api/skills/available/travel/avatar')
    expect(host.querySelectorAll('img')).toHaveLength(1)
    // 结构性断言：只在 avatarUrl 非空时解析 / 渲染。
    expect(sfc).toContain('const orgAvatarSlugs = computed<Set<string>>')
    expect(sfc).toContain("if ((item.avatarUrl ?? '').trim()) out.add(item.slug)")
    expect(sfc).toContain('skillOrgAvatarPath(slug)')
    expect(sfc).toContain('orgAvatars.value = { ...orgAvatars.value, [slug]: path }')
    expect(sfc).toContain(':src="orgSkillAvatarSrc(item)"')
  })
})
