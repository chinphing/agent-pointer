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
  recommendations: { skills: [] as string[], experts: [] as string[] },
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
  getOrgRecommendations: vi.fn(async () => apiState.recommendations),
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
  localStorage.clear()
  apiState.skills = [orgSkill()]
  apiState.recommendations = { skills: [], experts: [] }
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

  it('智能体标签为纯文字分段（通用/编码/电脑），不带图标并保留选中态', async () => {
    const host = mountPanel()
    await settle()

    const tabs = () =>
      [...host.querySelectorAll('button')].filter(b =>
        ['通用', '编码', '电脑'].includes((b.textContent ?? '').trim())
      )
    expect(tabs().map(b => (b.textContent ?? '').trim())).toEqual(['通用', '编码', '电脑'])
    expect(tabs().map(b => b.querySelector('svg'))).toEqual([null, null, null])
    expect(tabs().map(b => b.getAttribute('aria-pressed'))).toEqual(['true', 'false', 'false'])

    tabs()[1].dispatchEvent(new Event('click'))
    await settle()
    expect(tabs().map(b => b.getAttribute('aria-pressed'))).toEqual(['false', 'true', 'false'])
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

  function categoryChipCount(host: HTMLElement, id: string): string {
    const chip = host.querySelector(`[data-category-chip="${id}"]`)
    return (chip?.querySelector('span.tabular-nums')?.textContent ?? '').trim()
  }

  it('企业可启用技能计入「全部」分类芯片，两类卡片合并进同一列表', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([
      availableOrgSkill('alpha'),
      availableOrgSkill('beta')
    ])
    const host = mountPanel()
    await settle()

    expect(categoryChipCount(host, 'all')).toBe('3')
    // 来源页签已移除：不再有 用户 / 系统 / 企业 / 外部 页签。
    const tabTexts = [...host.querySelectorAll('button')].map(b => (b.textContent ?? '').trim())
    expect(tabTexts).not.toContain('企业')
    expect(tabTexts).not.toContain('用户')
    expect(tabTexts).not.toContain('系统')
    expect(tabTexts).not.toContain('外部')
    // 两类卡片合并进同一个列表，不再有独立分区标题/说明。
    expect(host.textContent ?? '').not.toContain('企业提供 · 可启用')
    expect(host.textContent ?? '').not.toContain('出现在下方列表')
    expect(skillRow(host)?.parentElement?.querySelector('[data-available-skill-card]')).toBeTruthy()
  })

  it('分类芯片来自技能实际分类：全部在前，其余按数量降序且只显示有数量的分类', async () => {
    apiState.skills = [
      { ...orgSkill(), id: 'docx', name: 'docx', categories: ['collaboration', 'content-creation'] },
      { ...orgSkill(), id: 'stock', name: 'stock-analysis', categories: ['investment-finance'] },
      { ...orgSkill(), id: 'wechat', name: 'wechat-write', categories: ['content-creation'] }
    ]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const chipIds = [...host.querySelectorAll('[data-category-chip]')].map(el =>
      el.getAttribute('data-category-chip')
    )
    expect(chipIds).toEqual(['all', 'content-creation', 'collaboration', 'investment-finance'])
    expect(categoryChipCount(host, 'all')).toBe('3')
    expect(categoryChipCount(host, 'content-creation')).toBe('2')
    expect(categoryChipCount(host, 'investment-finance')).toBe('1')
    // 未知分类（例如 '效率'）不生成芯片。
    expect(chipIds).not.toContain('效率')
  })

  it('点击分类芯片只显示该分类的卡片；选中的分类消失后回退「全部」', async () => {
    apiState.skills = [
      { ...orgSkill(), id: 'docx', name: 'docx', categories: ['content-creation'] },
      { ...orgSkill(), id: 'stock', name: 'stock-analysis', categories: ['investment-finance'] }
    ]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const { host, store } = mountPanelWithStore()
    await settle()

    const financeChip = host.querySelector('[data-category-chip="investment-finance"]') as HTMLElement
    financeChip.dispatchEvent(new Event('click'))
    await settle()

    expect(host.querySelector('[data-skill-card="docx"]')).toBeNull()
    expect(host.querySelector('[data-skill-card="stock"]')).toBeTruthy()

    // 该分类下的技能被移除后，选中的分类回退「全部」。
    store.skills = store.skills.filter(skill => skill.id !== 'stock')
    await settle()

    expect(host.querySelector('[data-skill-card="docx"]')).toBeTruthy()
    expect(
      host.querySelector('[data-category-chip="all"]')?.getAttribute('aria-pressed')
    ).toBe('true')
  })

  it('启用筛选（全部 / 已启用 / 未启用）与分类、搜索叠加过滤', async () => {
    apiState.skills = [
      { ...orgSkill(), id: 'docx', name: 'docx', categories: ['content-creation'] },
      { ...orgSkill(), id: 'stock', name: 'stock-analysis', categories: ['investment-finance'] }
    ]
    apiState.effectiveByAgent = {
      general: { agentId: 'general', ids: ['docx'], missing: [], defaultEnabled: [] }
    }
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const filterButton = (id: string) =>
      host.querySelector(`[data-enabled-filter="${id}"]`) as HTMLElement

    filterButton('enabled').dispatchEvent(new Event('click'))
    await settle()
    expect(host.querySelector('[data-skill-card="docx"]')).toBeTruthy()
    expect(host.querySelector('[data-skill-card="stock"]')).toBeNull()

    filterButton('disabled').dispatchEvent(new Event('click'))
    await settle()
    expect(host.querySelector('[data-skill-card="docx"]')).toBeNull()
    expect(host.querySelector('[data-skill-card="stock"]')).toBeTruthy()

    // 叠加分类：未启用 + investment-finance → stock 保留；切到 content-creation → 空。
    ;(host.querySelector('[data-category-chip="content-creation"]') as HTMLElement).dispatchEvent(
      new Event('click')
    )
    await settle()
    expect(host.querySelector('[data-skill-card="stock"]')).toBeNull()
    expect(host.querySelector('[data-skill-card="docx"]')).toBeNull()
    expect(host.textContent ?? '').toContain('没有匹配的技能')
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
    // 卡片里只有两个控件：滑块 + 图钉；卡片文字里不再出现「启用 / 下载」按钮文案。
    expect([...card!.querySelectorAll('button')]).toHaveLength(2)
    expect(card!.querySelectorAll('button[role="switch"]')).toHaveLength(1)
    expect(card!.querySelector('[data-pin-button]')).toBeTruthy()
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
    const allChip = host.querySelector('[data-category-chip="all"]')
    expect((allChip?.querySelector('span.tabular-nums')?.textContent ?? '').trim()).toBe('1')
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

describe('SkillsPanel 推荐技能区', () => {
  function recommendedCardIds(host: HTMLElement): string[] {
    return [...host.querySelectorAll('[data-recommended-skill-card]')].map(el =>
      el.getAttribute('data-recommended-skill-card') ?? ''
    )
  }

  function skillWithSlug(slug: string, displayName: string): SkillDef {
    return { ...orgSkill(), id: slug, name: slug, displayName }
  }

  it('推荐区按管理端配置顺序展示全部推荐卡，没有「换一批」，列表卡片选择器不重复', async () => {
    apiState.skills = [
      skillWithSlug('docx', 'Word 文档'),
      skillWithSlug('deep-research', '深度研究'),
      skillWithSlug('frontend-design', '前端设计'),
      skillWithSlug('deai-promax', '去 AI 味'),
      skillWithSlug('travel', '差旅报销')
    ]
    apiState.recommendations = {
      skills: ['frontend-design', 'deep-research', 'docx', 'deai-promax'],
      experts: []
    }
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    // 按配置顺序展示配置的每一项（不再分批、不循环切换）。
    expect(recommendedCardIds(host)).toEqual([
      'frontend-design',
      'deep-research',
      'docx',
      'deai-promax'
    ])
    expect(host.querySelector('[data-shuffle-recommended]')).toBeNull()
    // 推荐卡不占用列表的 data-skill-card 选择器。
    expect(host.querySelectorAll('[data-skill-card="docx"]')).toHaveLength(1)
  })

  it('配置里未匹配到 / 重复的 slug 自动忽略，不显示「换一批」', async () => {
    apiState.skills = [
      skillWithSlug('docx', 'Word 文档'),
      skillWithSlug('deep-research', '深度研究')
    ]
    apiState.recommendations = {
      skills: ['docx', 'missing-skill', 'deep-research', 'docx'],
      experts: []
    }
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    expect(recommendedCardIds(host)).toEqual(['docx', 'deep-research'])
    expect(host.querySelector('[data-shuffle-recommended]')).toBeNull()
  })

  it('无匹配推荐技能时整段隐藏；有搜索 / 分类 / 启用筛选时也隐藏', async () => {
    apiState.skills = [skillWithSlug('docx', 'Word 文档'), orgSkill()]
    apiState.recommendations = { skills: ['docx'], experts: [] }
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    expect(host.querySelector('[data-recommended-skills]')).toBeTruthy()

    ;(host.querySelector('[data-enabled-filter="enabled"]') as HTMLElement).dispatchEvent(
      new Event('click')
    )
    await settle()
    expect(host.querySelector('[data-recommended-skills]')).toBeNull()

    ;(host.querySelector('[data-enabled-filter="all"]') as HTMLElement).dispatchEvent(
      new Event('click')
    )
    await settle()
    expect(host.querySelector('[data-recommended-skills]')).toBeTruthy()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    input.value = 'doc'
    input.dispatchEvent(new Event('input'))
    await settle()
    expect(host.querySelector('[data-recommended-skills]')).toBeNull()

    input.value = ''
    input.dispatchEvent(new Event('input'))
    await settle()

    ;(host.querySelector('[data-category-chip="all"]') as HTMLElement).dispatchEvent(new Event('click'))
    await settle()
    expect(host.querySelector('[data-recommended-skills]')).toBeTruthy()

    ;(host.querySelector('[data-category-chip="content-creation"]') as HTMLElement).dispatchEvent(
      new Event('click')
    )
    await settle()
    expect(host.querySelector('[data-recommended-skills]')).toBeNull()
  })

  it('没有任何推荐技能匹配时整段隐藏（含未配置推荐位）', async () => {
    apiState.skills = [orgSkill()]
    apiState.recommendations = { skills: ['docx'], experts: [] }
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    expect(host.querySelector('[data-recommended-skills]')).toBeNull()

    // 未配置推荐位：同样整段隐藏。
    apiState.recommendations = { skills: [], experts: [] }
    const host2 = mountPanel()
    await settle()
    expect(host2.querySelector('[data-recommended-skills]')).toBeNull()
  })
})

describe('SkillsPanel 置顶', () => {
  function skillWithSlug(slug: string, displayName: string): SkillDef {
    return { ...orgSkill(), id: slug, name: slug, displayName }
  }

  function cardLabels(host: HTMLElement): string[] {
    return [...host.querySelectorAll('[data-skill-card]')].map(card =>
      (card.querySelector('p')?.textContent ?? '').trim()
    )
  }

  it('点击图钉后置顶项排最前、写入 localStorage，再次点击取消置顶', async () => {
    apiState.skills = [skillWithSlug('alpha', 'Alpha Skill'), skillWithSlug('zeta', 'Zeta Skill')]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()
    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Zeta Skill'])

    const pin = host.querySelector('[data-pin-button="zeta"]') as HTMLElement
    expect(pin).toBeTruthy()
    pin.dispatchEvent(new Event('click'))
    await settle()

    expect(cardLabels(host)).toEqual(['Zeta Skill', 'Alpha Skill'])
    expect(JSON.parse(localStorage.getItem('pointer.pinned.skills.v1') ?? '[]')).toEqual(['zeta'])
    const pinnedCard = host.querySelector('[data-skill-card="zeta"]')
    expect(pinnedCard?.getAttribute('data-pinned')).toBe('true')
    expect(pinnedCard?.textContent ?? '').toContain('置顶')

    ;(host.querySelector('[data-pin-button="zeta"]') as HTMLElement).dispatchEvent(new Event('click'))
    await settle()
    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Zeta Skill'])
    expect(JSON.parse(localStorage.getItem('pointer.pinned.skills.v1') ?? '[]')).toEqual([])
  })

  it('挂载时读取已持久化的置顶集合，置顶卡排在最前', async () => {
    localStorage.setItem('pointer.pinned.skills.v1', JSON.stringify(['zeta']))
    apiState.skills = [skillWithSlug('alpha', 'Alpha Skill'), skillWithSlug('zeta', 'Zeta Skill')]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    expect(cardLabels(host)).toEqual(['Zeta Skill', 'Alpha Skill'])
  })

  it('置顶键对「可启用」与「已安装」一致（slug），切换状态后仍保持置顶', async () => {
    apiState.skills = []
    apiState.listAvailableOrgSkills.mockResolvedValue([
      {
        id: 'org:alpha',
        slug: 'alpha',
        name: 'Alpha Skill',
        description: 'Alpha 描述',
        library: 'org',
        version: '1.0.0',
        sizeBytes: 2048,
        enabled: false,
        avatarUrl: ''
      }
    ])
    const { host, store } = mountPanelWithStore()
    await settle()

    ;(host.querySelector('[data-pin-button="alpha"]') as HTMLElement).dispatchEvent(new Event('click'))
    await settle()
    expect(JSON.parse(localStorage.getItem('pointer.pinned.skills.v1') ?? '[]')).toEqual(['alpha'])

    // 下载落盘：可启用条目变成已安装技能（内部 id 与 slug 不同），置顶仍按 slug 生效。
    apiState.listAvailableOrgSkills.mockResolvedValue([])
    apiState.skills = [{ ...skillWithSlug('alpha', 'Alpha Skill'), id: 'alpha-pkg-id', name: 'alpha' }]
    await store.load()
    await settle()

    const card = host.querySelector('[data-skill-card="alpha-pkg-id"]')
    expect(card?.getAttribute('data-pinned')).toBe('true')
  })
})

describe('SkillsPanel 设计稿对齐', () => {
  const skillCardSfc = readFileSync('src/components/skills/SkillCard.vue', 'utf8')

  function skillWithSlug(slug: string, displayName: string, categories?: string[]): SkillDef {
    return { ...orgSkill(), id: slug, name: slug, displayName, ...(categories ? { categories } : {}) }
  }

  function recommendedSkillsFixture(): SkillDef[] {
    // 推荐位由管理端配置下发：夹具同时把这三项配成推荐。
    apiState.recommendations = {
      skills: ['docx', 'deep-research', 'frontend-design'],
      experts: []
    }
    return [
      skillWithSlug('docx', 'Word 文档', ['content-creation']),
      skillWithSlug('deep-research', '深度研究'),
      skillWithSlug('frontend-design', '前端设计')
    ]
  }

  it('推荐卡：橙色「推荐」徽标、两行描述、底部分类 + 「查看 →」、右上角图钉、无 switch', async () => {
    apiState.skills = recommendedSkillsFixture()
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-recommended-skill-card="docx"]') as HTMLElement
    expect(card).toBeTruthy()
    expect(card.textContent ?? '').toContain('推荐')
    expect(card.textContent ?? '').toContain('查看')
    expect(card.textContent ?? '').toContain('内容创作')
    expect(card.querySelector('.line-clamp-2')).toBeTruthy()
    expect(card.querySelector('[role="switch"]')).toBeNull()
    expect(card.getAttribute('data-skill-card')).toBeNull()
    expect(card.querySelector('[data-pin-button="docx"]')).toBeTruthy()

    // 无分类的推荐卡省略分类名
    const noCategory = host.querySelector('[data-recommended-skill-card="deep-research"]') as HTMLElement
    expect(noCategory.textContent ?? '').not.toContain('内容创作')

    // 横向结构：头像左侧 + 单一右侧文字块（标题/描述/分类 + 查看都在同一列）
    expect(card.className).toContain('items-start')
    const textBlock = card.querySelector('.min-w-0.flex-1') as HTMLElement
    expect(textBlock).toBeTruthy()
    expect(textBlock.textContent ?? '').toContain('Word 文档')
    expect(textBlock.textContent ?? '').toContain('推荐')
    expect(textBlock.textContent ?? '').toContain('内容创作')
    expect(textBlock.querySelector('.line-clamp-2')).toBeTruthy()
    expect(textBlock.textContent ?? '').toContain('查看')
    // 头像在文字块左侧
    const avatar = textBlock.previousElementSibling as HTMLElement
    expect(avatar).toBeTruthy()
    expect(avatar.className).toContain('[&>*]:rounded-full')

    // 颜色与设计稿一致：橙色徽标 + 灰色「查看 →」
    const badge = [...textBlock.querySelectorAll('span')].find(
      s => (s.textContent ?? '').trim() === '推荐'
    ) as HTMLElement
    expect(badge.className).toContain('bg-[#FFF4E5]')
    expect(badge.className).toContain('text-[#B45309]')
    const view = [...textBlock.querySelectorAll('button')].find(b =>
      (b.textContent ?? '').includes('查看')
    ) as HTMLElement
    expect(view.className).toContain('text-[#6B6B76]')
    expect(view.className).not.toContain('#1677FF')
    // 描述颜色与字号
    const desc = textBlock.querySelector('.line-clamp-2') as HTMLElement
    expect(desc.className).toContain('text-[#6B6B76]')
    expect(desc.className).toContain('text-[11.5px]')
    // 图钉右上角
    const pin = card.querySelector('[data-pin-button="docx"]') as HTMLElement
    expect(pin.className).toContain('right-3')
    expect(pin.className).toContain('top-3')

    // 结构断言：推荐卡不复用列表卡的 switch，橙色徽标与查看入口在 SkillCard.vue 中
    expect(skillCardSfc).toContain("t('skills.recommendedBadge')")
    expect(skillCardSfc).toContain("t('skills.view')")
    expect(skillCardSfc).toContain('v-if="recommended"')
    expect(skillCardSfc).toContain('bg-[#FFF4E5]')
    expect(skillCardSfc).toContain('text-[#B45309]')
  })

  it('推荐卡点击卡片或「查看 →」都走 onSwitchClick（启用 / 下载）', async () => {
    apiState.skills = recommendedSkillsFixture()
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const { host, store } = mountPanelWithStore()
    await settle()
    const toggleSpy = vi.spyOn(store, 'toggleForAgent').mockResolvedValue(undefined as never)

    const card = host.querySelector('[data-recommended-skill-card="docx"]') as HTMLElement
    const view = [...card.querySelectorAll('button')].find(b =>
      (b.textContent ?? '').includes('查看')
    ) as HTMLButtonElement
    expect(view).toBeTruthy()

    card.dispatchEvent(new Event('click'))
    await settle()
    expect(toggleSpy).toHaveBeenCalledTimes(1)
    expect(toggleSpy).toHaveBeenCalledWith('general', 'docx')

    view.dispatchEvent(new Event('click'))
    await settle()
    expect(toggleSpy).toHaveBeenCalledTimes(2)
  })

  it('推荐区与列表之间有分区标题：全部技能 + 置顶项排在最前', async () => {
    apiState.skills = recommendedSkillsFixture()
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const header = host.querySelector('[data-skills-list-header]') as HTMLElement
    expect(header).toBeTruthy()
    expect(header.textContent ?? '').toContain('全部技能')
    expect(header.textContent ?? '').toContain('置顶项排在最前')

    const recommended = host.querySelector('[data-recommended-skills]') as HTMLElement
    expect(
      recommended.compareDocumentPosition(header) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })

  it('列表卡图钉与 switch 同一行（图钉在 switch 左侧），不再绝对定位右上角', async () => {
    apiState.skills = recommendedSkillsFixture()
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-skill-card="docx"]') as HTMLElement
    const pin = card.querySelector('[data-pin-button="docx"]') as HTMLElement
    const sw = card.querySelector('button[role="switch"]') as HTMLElement
    expect(pin.className).not.toContain('absolute')
    expect(pin.parentElement).toBe(sw.parentElement)
    const siblings = [...(pin.parentElement?.children ?? [])]
    expect(siblings.indexOf(pin)).toBeLessThan(siblings.indexOf(sw))
  })
})
