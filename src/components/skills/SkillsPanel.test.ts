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
  getOrgSkillInstallStatus: vi.fn(async (keys: string[]) =>
    keys.map(key => ({ key, installed: false }))
  ),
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
import { useSkillsStore } from '../../stores/skills'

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

/** 同时拿到 pinia store，用来模拟「可启用 → 已安装」的状态迁移。 */
function mountPanelWithStore(): { host: HTMLElement; store: ReturnType<typeof useSkillsStore> } {
  const host = document.createElement('div')
  document.body.append(host)
  const pinia = createPinia()
  const app = createApp(SkillsPanel)
  app.use(pinia)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return { host, store: useSkillsStore(pinia) }
}

/** 先按启动链路把技能加载进内存，再挂载面板（模拟已加载后的首次进入）。 */
async function mountPanelPreloaded(
  prepare: (store: ReturnType<typeof useSkillsStore>) => Promise<void>
): Promise<{ host: HTMLElement; store: ReturnType<typeof useSkillsStore> }> {
  const host = document.createElement('div')
  document.body.append(host)
  const pinia = createPinia()
  const store = useSkillsStore(pinia)
  await prepare(store)
  const app = createApp(SkillsPanel)
  app.use(pinia)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return { host, store }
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

describe('SkillsPanel 进入时复用内存技能列表', () => {
  it('store 已加载过：直接复用内存列表，不刷新目录也不重扫', async () => {
    const { host, store } = await mountPanelPreloaded(async s => {
      await s.load()
      await s.loadEffectiveIds('general')
    })
    await settle()

    expect(store.loaded).toBe(true)
    expect(apiState.refreshOrgCatalog).not.toHaveBeenCalled()
    expect(apiState.reloadSkillMeta).not.toHaveBeenCalled()
    // 只来自启动时的 store.load()，挂载不再触发全量拉取。
    expect(apiState.listSkills).toHaveBeenCalledTimes(1)
    expect(apiState.getEffectiveSkillIds).toHaveBeenCalledTimes(1)
    expect(skillRow(host)).toBeTruthy()
    expect(skillSwitch(host)?.getAttribute('aria-checked')).toBe('true')
  })

  it('已加载但当前 agent 没有 effective：只补拉 effective，不重扫', async () => {
    const { host } = await mountPanelPreloaded(async s => {
      await s.load()
    })
    await settle()

    expect(apiState.refreshOrgCatalog).not.toHaveBeenCalled()
    expect(apiState.reloadSkillMeta).not.toHaveBeenCalled()
    expect(apiState.listSkills).toHaveBeenCalledTimes(1)
    expect(apiState.getEffectiveSkillIds).toHaveBeenCalledWith('general')
    expect(skillSwitch(host)?.getAttribute('aria-checked')).toBe('true')
  })
})

describe('SkillsPanel 未加载过技能时的兜底刷新（loaded=false）', () => {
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
    // 企业页签 = 已安装 1 + 可启用 2；两类卡片合并进同一个列表，不再有独立分区标题/说明。
    expect(host.textContent ?? '').not.toContain('企业提供 · 可启用')
    expect(host.textContent ?? '').not.toContain('出现在下方列表')
    expect(skillRow(host)?.parentElement?.querySelector('[data-available-skill-card]')).toBeTruthy()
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
    expect(sfc).toContain('avatarSrc: skillAvatarSrc(skill.id, skill.avatar)')
  })

  it('没有头像的技能仍显示首字占位', async () => {
    const host = mountPanel()
    await settle()
    expect(skillRow(host)?.querySelector('img')).toBeNull()
  })

  it('企业「可启用」技能按 avatarUrl 走市场头像机制，无头像不发请求', async () => {
    // 本地没有同名技能（否则按去重规则可启用卡片会被跳过）。
    apiState.skills = []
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
    expect(sfc).toContain('avatarSrc: orgSkillAvatarSrc(item)')
  })
})

describe('SkillsPanel 统一滑块开关与稳定排序', () => {
  const sfc = readFileSync('src/components/skills/SkillsPanel.vue', 'utf8')

  function availableItem(slug: string, name: string): AvailableOrgSkill {
    return {
      id: `org:${slug}`,
      slug,
      name,
      description: `${name} 描述`,
      library: 'org',
      version: '1.0.0',
      sizeBytes: 2048,
      enabled: false,
      avatarUrl: ''
    }
  }

  function installedSkill(id: string, displayName: string): SkillDef {
    return { ...orgSkill(), id, name: id, displayName }
  }

  function availableSwitch(host: HTMLElement, id: string): HTMLButtonElement | null {
    return host.querySelector(`[data-available-skill-card="${id}"] button[role="switch"]`)
  }

  function cardLabels(host: HTMLElement): string[] {
    return [...host.querySelectorAll('[data-skill-card], [data-available-skill-card]')].map(card =>
      (card.querySelector('p')?.textContent ?? '').trim()
    )
  }

  it('可启用卡片用滑块开关，不再是文字「启用」按钮', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('alpha', 'Alpha Skill')])
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-available-skill-card="org:alpha"]')
    expect(card).toBeTruthy()
    const toggle = availableSwitch(host, 'org:alpha')
    expect(toggle).toBeTruthy()
    expect(toggle!.getAttribute('aria-checked')).toBe('false')
    expect(toggle!.getAttribute('aria-label')).toBe('Alpha Skill')
    // 卡片里只有一个控件：滑块；卡片文字里不再出现「启用 / 下载」按钮文案。
    expect([...card!.querySelectorAll('button')]).toHaveLength(1)
    expect((card!.textContent ?? '').trim()).not.toContain('启用')
    expect((card!.textContent ?? '').trim()).not.toContain('下载')
    // 页面只有一种开关控件：每张卡片一个 role=switch。
    expect(host.querySelectorAll('[role="switch"]')).toHaveLength(2)
    // 结构断言：文字按钮文案已从模板移除。
    expect(sfc).not.toContain("t('skills.enabled')")
    expect(sfc).not.toContain("t('skills.download')")
    expect(sfc).not.toContain("t('skills.downloading')")
  })

  it('可启用卡片的 aria-checked 反映 availableEnabled', async () => {
    apiState.skills = [orgSkill()]
    apiState.effectiveByAgent = {
      general: { agentId: 'general', ids: ['travel', 'org:alpha'], missing: [], defaultEnabled: ['travel'] }
    }
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('alpha', 'Alpha Skill')])
    const host = mountPanel()
    await settle()

    expect(availableSwitch(host, 'org:alpha')?.getAttribute('aria-checked')).toBe('true')
  })

  it('可启用项下载中：滑块禁用 + aria-busy，用旋转指示替代 knob', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('alpha', 'Alpha Skill')])
    const { host, store } = mountPanelWithStore()
    await settle()

    store.available = store.available.map(item =>
      item.id === 'org:alpha' ? { ...item, enabled: true } : item
    )
    store.downloading['org:alpha'] = true
    await settle()

    const toggle = availableSwitch(host, 'org:alpha')
    expect(toggle!.disabled).toBe(true)
    expect(toggle!.getAttribute('aria-busy')).toBe('true')
    expect(toggle!.getAttribute('aria-checked')).toBe('true')
    expect(toggle!.querySelector('.animate-spin')).toBeTruthy()
    expect(toggle!.querySelector('span')).toBeNull()
  })

  it('统一列表按可见名称排序（已安装与可启用混排）', async () => {
    apiState.skills = [installedSkill('zeta-local', 'Zeta Skill'), installedSkill('travel', 'Travel 差旅')]
    apiState.listAvailableOrgSkills.mockResolvedValue([
      availableItem('middle', 'Middle Skill'),
      availableItem('alpha', 'Alpha Skill')
    ])
    const host = mountPanel()
    await settle()

    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Middle Skill', 'Travel 差旅', 'Zeta Skill'])
  })

  it('可启用技能下载完成变为已安装后，在统一列表中的位置不变', async () => {
    apiState.skills = [installedSkill('travel', 'Travel 差旅')]
    apiState.listAvailableOrgSkills.mockResolvedValue([
      availableItem('middle', 'Middle Skill'),
      availableItem('alpha', 'Alpha Skill')
    ])
    const { host, store } = mountPanelWithStore()
    await settle()
    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Middle Skill', 'Travel 差旅'])

    // 模拟下载落盘：alpha 离开「可启用」清单，成为已安装技能（内部 id 与可见名称不同）。
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('middle', 'Middle Skill')])
    apiState.skills = [
      installedSkill('travel', 'Travel 差旅'),
      installedSkill('alpha-skill-name', 'Alpha Skill')
    ]
    await store.load()
    await settle()

    expect(host.querySelector('[data-available-skill-card="org:alpha"]')).toBeNull()
    expect(host.querySelector('[data-skill-card="alpha-skill-name"]')).toBeTruthy()
    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Middle Skill', 'Travel 差旅'])
  })

  it('available 里残留已落盘的同名条目时只渲染一张卡片，页签也不重复计数', async () => {
    apiState.skills = [installedSkill('travel', 'Travel 差旅')]
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('travel', 'Travel 差旅')])
    const host = mountPanel()
    await settle()

    expect(host.querySelectorAll('[data-skill-card="travel"]')).toHaveLength(1)
    expect(host.querySelector('[data-available-skill-card]')).toBeNull()
    expect(cardLabels(host)).toEqual(['Travel 差旅'])
    const allTab = [...host.querySelectorAll('button')].find(b =>
      (b.textContent ?? '').trim().startsWith('全部')
    )
    expect((allTab?.querySelector('span.tabular-nums')?.textContent ?? '').trim()).toBe('1')
  })

  it('按包目录名（source 末级目录）识别同一条目，不重复渲染', async () => {
    apiState.skills = [
      {
        ...installedSkill('travel-2026', 'Travel 差旅'),
        source: '/Users/me/.pointer/skills/travel'
      }
    ]
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('travel', 'Travel 差旅')])
    const host = mountPanel()
    await settle()

    expect(host.querySelector('[data-skill-card="travel-2026"]')).toBeTruthy()
    expect(host.querySelector('[data-available-skill-card]')).toBeNull()
    expect(cardLabels(host)).toEqual(['Travel 差旅'])
  })
})
