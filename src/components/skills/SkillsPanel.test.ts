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
import type {
  AvailableOrgSkill,
  EffectiveSkillIds,
  SkillDef,
  SkillDetailContent
} from '../../types/chat'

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
  getSkillDetailContent: vi.fn(
    async (key: string): Promise<SkillDetailContent> => ({
      body: `# ${key} 正文\n\n- 步骤一`,
      path: `/skills/${key}/SKILL.md`
    })
  ),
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
import { usePlatformAuthStore } from '../../stores/platformAuth'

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

function mountPanel(pinia: ReturnType<typeof createPinia> = createPinia()): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(SkillsPanel)
  app.use(pinia)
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

/** 点击卡片打开技能详情弹窗，返回弹窗元素。 */
async function openCardDetail(card: HTMLElement): Promise<HTMLElement> {
  card.click()
  await settle()
  const dialog = document.body.querySelector('[data-skill-detail]') as HTMLElement | null
  expect(dialog, '点击卡片后没有打开详情弹窗').not.toBeNull()
  return dialog as HTMLElement
}

/** 打开卡片详情，在弹窗头部点置顶 / 取消置顶，然后关闭弹窗。 */
async function clickDetailPin(card: HTMLElement): Promise<void> {
  const dialog = await openCardDetail(card)
  const button = dialog.querySelector('[data-skill-detail-pin]') as HTMLButtonElement | null
  expect(button, '详情弹窗头部找不到置顶按钮').not.toBeNull()
  ;(button as HTMLButtonElement).click()
  await settle()
  ;(document.body.querySelector('[data-skill-detail-close]') as HTMLElement | null)?.click()
  await settle()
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

  it('standalone 挂载不刷新企业目录与推荐位', async () => {
    const pinia = createPinia()
    usePlatformAuthStore(pinia).authMode = 'standalone'
    const host = mountPanel(pinia)
    await settle()

    expect(apiState.refreshOrgCatalog).not.toHaveBeenCalled()
    expect(apiState.getOrgRecommendations).not.toHaveBeenCalled()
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
    // 卡片里只有滑块开关：置顶入口在详情弹窗头部，卡片上不再有菜单 / 图钉。
    expect([...card!.querySelectorAll('button')]).toHaveLength(1)
    expect(card!.querySelectorAll('button[role="switch"]')).toHaveLength(1)
    expect(card!.querySelector('.skill-card-menu-trigger')).toBeNull()
    expect(card!.querySelector('[data-pin-button]')).toBeNull()
    expect((card!.textContent ?? '').trim()).not.toContain('启用')
    expect((card!.textContent ?? '').trim()).not.toContain('下载')
    // 页面只有一种开关控件：每张卡片一个 role=switch。
    expect(host.querySelectorAll('[role="switch"]')).toHaveLength(2)
    // 结构断言：文字按钮文案已从模板移除；下载中状态用转圈旁的「下载中…」小徽标。
    expect(sfc).not.toContain("t('skills.enabled')")
    expect(sfc).not.toContain("t('skills.download')")
    expect(sfc).not.toContain("t('skills.downloading')")
    const cardSfc = readFileSync('src/components/skills/SkillCard.vue', 'utf8')
    expect(cardSfc).toContain("t('skills.downloading')")
    expect(cardSfc).toContain('data-skill-card-downloading')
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

  it('可启用项下载中：滑块禁用 + aria-busy，用旋转指示替代 knob，卡片显示「下载中…」', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('alpha', 'Alpha Skill')])
    const { host, store } = mountPanelWithStore()
    await settle()

    const card = host.querySelector('[data-available-skill-card="org:alpha"]') as HTMLElement
    expect(card.querySelector('[data-skill-card-downloading]')).toBeNull()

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

    // 转圈旁（标题行）显示「下载中…」文字状态。
    const badge = card.querySelector('[data-skill-card-downloading]') as HTMLElement
    expect(badge).toBeTruthy()
    expect((badge.textContent ?? '').trim()).toBe('下载中…')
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

  it('详情弹窗头部点置顶后置顶项排最前、写入 localStorage，再次点取消置顶', async () => {
    apiState.skills = [skillWithSlug('alpha', 'Alpha Skill'), skillWithSlug('zeta', 'Zeta Skill')]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()
    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Zeta Skill'])

    await clickDetailPin(host.querySelector('[data-skill-card="zeta"]') as HTMLElement)

    expect(cardLabels(host)).toEqual(['Zeta Skill', 'Alpha Skill'])
    expect(JSON.parse(localStorage.getItem('pointer.pinned.skills.v1') ?? '[]')).toEqual(['zeta'])
    const pinnedCard = host.querySelector('[data-skill-card="zeta"]') as HTMLElement
    expect(pinnedCard?.getAttribute('data-pinned')).toBe('true')
    expect(pinnedCard?.textContent ?? '').toContain('置顶')

    await clickDetailPin(pinnedCard)
    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Zeta Skill'])
    expect(JSON.parse(localStorage.getItem('pointer.pinned.skills.v1') ?? '[]')).toEqual([])
  })

  it('详情弹窗头部置顶按钮反映置顶状态：不关弹窗、高亮并切换文案，卡片标签同步', async () => {
    apiState.skills = [skillWithSlug('alpha', 'Alpha Skill'), skillWithSlug('zeta', 'Zeta Skill')]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const dialog = await openCardDetail(host.querySelector('[data-skill-card="zeta"]') as HTMLElement)
    const pin = dialog.querySelector('[data-skill-detail-pin]') as HTMLButtonElement
    expect(pin).toBeTruthy()
    expect(pin.getAttribute('aria-pressed')).toBe('false')
    expect(pin.getAttribute('aria-label')).toBe('置顶')
    expect(pin.className).not.toContain('text-[#1677FF]')

    pin.click()
    await settle()
    expect(document.body.querySelector('[data-skill-detail]')).toBeTruthy()
    expect(pin.getAttribute('aria-pressed')).toBe('true')
    expect(pin.getAttribute('aria-label')).toBe('取消置顶')
    expect(pin.className).toContain('text-[#1677FF]')
    expect(cardLabels(host)).toEqual(['Zeta Skill', 'Alpha Skill'])
    const pinnedCard = host.querySelector('[data-skill-card="zeta"]') as HTMLElement
    expect(pinnedCard?.getAttribute('data-pinned')).toBe('true')
    expect(pinnedCard?.textContent ?? '').toContain('置顶')

    pin.click()
    await settle()
    expect(pin.getAttribute('aria-pressed')).toBe('false')
    expect(pin.getAttribute('aria-label')).toBe('置顶')
    expect(cardLabels(host)).toEqual(['Alpha Skill', 'Zeta Skill'])
    expect(
      (host.querySelector('[data-skill-card="zeta"]') as HTMLElement).getAttribute('data-pinned')
    ).toBeNull()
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

    await clickDetailPin(host.querySelector('[data-available-skill-card="org:alpha"]') as HTMLElement)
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

  it('推荐卡与列表卡一致：有启用开关、无「推荐」徽标与「查看」按钮、外层无图钉', async () => {
    apiState.skills = recommendedSkillsFixture()
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-recommended-skill-card="docx"]') as HTMLElement
    expect(card).toBeTruthy()
    // 不再有「推荐」徽标，也没有无效的「查看 →」入口
    expect(card.textContent ?? '').not.toContain('推荐')
    expect(card.textContent ?? '').not.toContain('查看')
    // 与列表卡一致：只有滑块开关，没有三个点菜单 / 图钉
    expect(card.querySelector('button[role="switch"]')).toBeTruthy()
    expect([...card.querySelectorAll('button')]).toHaveLength(1)
    expect(card.querySelector('.skill-card-menu-trigger')).toBeNull()
    expect(card.querySelector('[data-pin-button]')).toBeNull()
    expect(card.getAttribute('data-skill-card')).toBeNull()

    // 结构断言：SkillCard.vue 不再有推荐卡专用分支与推荐文案
    expect(skillCardSfc).not.toContain("t('skills.recommendedBadge')")
    expect(skillCardSfc).not.toContain("t('skills.view')")
    expect(skillCardSfc).not.toContain('v-if="recommended"')
    expect(skillCardSfc).not.toContain('bg-[#FFF4E5]')
  })

  it('推荐卡点击卡片打开详情弹窗，开关仍走 onSwitchClick（启用 / 下载）', async () => {
    apiState.skills = recommendedSkillsFixture()
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const { host, store } = mountPanelWithStore()
    await settle()
    const toggleSpy = vi.spyOn(store, 'toggleForAgent').mockResolvedValue(undefined as never)

    const card = host.querySelector('[data-recommended-skill-card="docx"]') as HTMLElement
    const sw = card.querySelector('button[role="switch"]') as HTMLButtonElement
    expect(sw).toBeTruthy()

    card.dispatchEvent(new Event('click'))
    await settle()
    expect(toggleSpy).not.toHaveBeenCalled()
    expect(document.body.querySelector('[data-skill-detail]')).toBeTruthy()
    expect(apiState.getSkillDetailContent).toHaveBeenCalledWith('docx')
    ;(document.body.querySelector('[data-skill-detail-close]') as HTMLElement).click()
    await settle()
    expect(document.body.querySelector('[data-skill-detail]')).toBeNull()

    sw.dispatchEvent(new Event('click'))
    await settle()
    expect(toggleSpy).toHaveBeenCalledTimes(1)
    expect(toggleSpy).toHaveBeenCalledWith('general', 'docx')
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

  it('卡片上没有任何置顶入口：置顶按钮只在详情弹窗头部', async () => {
    apiState.skills = recommendedSkillsFixture()
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-skill-card="docx"]') as HTMLElement
    expect(card.querySelector('[data-pin-button]')).toBeNull()
    expect(card.querySelector('.skill-card-menu-trigger')).toBeNull()
    expect(card.querySelector('button[role="switch"]')).toBeTruthy()
    expect([...card.querySelectorAll('button')]).toHaveLength(1)

    const dialog = await openCardDetail(card)
    const pin = dialog.querySelector('[data-skill-detail-pin]') as HTMLElement
    expect(pin).toBeTruthy()
    expect(pin.className).not.toContain('absolute')
  })
})

describe('SkillsPanel 技能详情弹窗', () => {
  const dialogSfc = readFileSync('src/components/skills/SkillDetailDialog.vue', 'utf8')

  function availableItem(slug: string, name: string): AvailableOrgSkill {
    return {
      id: `org:${slug}`,
      slug,
      name,
      description: `${name} 描述`,
      library: 'org',
      version: '1.2.3',
      sizeBytes: 2048,
      enabled: false,
      avatarUrl: ''
    }
  }

  function detailEl(): HTMLElement | null {
    return document.body.querySelector('[data-skill-detail]')
  }

  it('已安装卡片点击打开详情：来源 / 状态 / 分类与标签 / 正文 markdown / 元信息', async () => {
    apiState.skills = [
      {
        ...orgSkill(),
        id: 'travel',
        name: 'travel',
        displayName: '差旅助手',
        tags: ['报销', '出差'],
        categories: ['productivity']
      }
    ]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const host = mountPanel()
    await settle()

    ;(host.querySelector('[data-skill-card="travel"]') as HTMLElement).click()
    await settle()

    const dialog = detailEl()
    expect(dialog).toBeTruthy()
    expect(dialog!.querySelector('[data-skill-detail-title]')?.textContent?.trim()).toBe('差旅助手')
    expect(dialog!.querySelector('[data-skill-detail-source]')?.textContent?.trim()).toBe('企业')
    expect(dialog!.querySelector('[data-skill-detail-status]')?.textContent?.trim()).toBe('已启用')

    // 正文：SKILL.md 走 parseMarkdown 渲染成 h1 + li
    const content = dialog!.querySelector('[data-skill-detail-content]')
    expect(content?.querySelector('h1')?.textContent).toContain('travel 正文')
    expect(content?.querySelector('li')?.textContent).toContain('步骤一')

    const tags = dialog!.querySelector('[data-skill-detail-tags]')?.textContent ?? ''
    expect(tags).toContain('报销')
    expect(tags).toContain('出差')

    const meta = dialog!.querySelector('[data-skill-detail-meta]')?.textContent ?? ''
    expect(meta).toContain('travel')
    expect(meta).toContain('/skills/travel/SKILL.md')

    // 结构断言：弹窗 Teleport 到 body，正文走 parseMarkdown
    expect(dialogSfc).toContain('<Teleport to="body">')
    expect(dialogSfc).toContain('parseMarkdown(body.value)')
  })

  it('可启用卡片点击打开详情：企业提供 / 版本 / 大小 / 完整描述，不显示技能内容也不读正文', async () => {
    apiState.skills = []
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('alpha', 'Alpha Skill')])
    const host = mountPanel()
    await settle()

    ;(host.querySelector('[data-available-skill-card="org:alpha"]') as HTMLElement).click()
    await settle()

    expect(apiState.getSkillDetailContent).not.toHaveBeenCalled()
    const dialog = detailEl()
    expect(dialog).toBeTruthy()
    expect(dialog!.querySelector('[data-skill-detail-title]')?.textContent?.trim()).toBe('Alpha Skill')
    expect(dialog!.querySelector('[data-skill-detail-source]')?.textContent?.trim()).toBe('企业提供')
    expect(dialog!.querySelector('[data-skill-detail-version]')?.textContent?.trim()).toBe('v1.2.3')
    expect(dialog!.querySelector('[data-skill-detail-size]')?.textContent?.trim()).toBe('2 KB')
    expect(dialog!.querySelector('[data-skill-detail-status]')?.textContent?.trim()).toBe('未启用')
    expect(dialog!.querySelector('[data-skill-detail-description]')?.textContent?.trim()).toBe(
      'Alpha Skill 描述'
    )
    expect(dialog!.querySelector('[data-skill-detail-content-section]')).toBeNull()
    expect(dialog!.querySelector('[data-skill-detail-content]')).toBeNull()
    expect(dialog!.querySelector('[data-skill-detail-content-empty]')).toBeNull()
    const text = dialog!.textContent ?? ''
    expect(text).not.toContain('启用后可查看技能内容')
    expect(text).not.toContain('技能内容')
    const meta = dialog!.querySelector('[data-skill-detail-meta]')?.textContent ?? ''
    expect(meta).toContain('alpha')
    expect(meta).toContain('企业提供')
    expect(meta).not.toContain('SKILL.md')
  })

  it('可启用卡片详情完整展示长描述（不截断、保留换行），无「启用后可查看」占位', async () => {
    const longDescription = `${'很长的描述'.repeat(30)}\n第二段说明`
    apiState.skills = []
    apiState.listAvailableOrgSkills.mockResolvedValue([
      { ...availableItem('beta', 'Beta Skill'), description: longDescription }
    ])
    const host = mountPanel()
    await settle()

    ;(host.querySelector('[data-available-skill-card="org:beta"]') as HTMLElement).click()
    await settle()

    const dialog = detailEl()!
    expect(dialog).toBeTruthy()
    const description = dialog.querySelector('[data-skill-detail-description]')
    expect(description?.textContent?.trim()).toBe(longDescription)
    expect(description?.className).toContain('whitespace-pre-line')
    expect(description?.className).not.toContain('truncate')
    expect(dialog.querySelector('[data-skill-detail-content-section]')).toBeNull()
    expect(dialog.querySelector('[data-skill-detail-content-empty]')).toBeNull()
    expect(dialog.textContent ?? '').not.toContain('启用后可查看技能内容')
    expect(apiState.getSkillDetailContent).not.toHaveBeenCalled()
  })

  it('正文读取失败显示错误态', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    apiState.getSkillDetailContent.mockRejectedValueOnce(new Error('boom'))
    const host = mountPanel()
    await settle()

    ;(host.querySelector('[data-skill-card="travel"]') as HTMLElement).click()
    await settle()

    const dialog = detailEl()!
    expect(dialog.querySelector('[data-skill-detail-content]')).toBeNull()
    expect(dialog.querySelector('[data-skill-detail-content-error]')?.textContent?.trim()).toBe(
      '技能内容读取失败'
    )
  })

  it('点击整卡打开详情弹窗，不触发启用切换；卡片上没有菜单入口', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const { host, store } = mountPanelWithStore()
    await settle()
    const toggleSpy = vi.spyOn(store, 'toggleForAgent').mockResolvedValue(undefined as never)

    const card = host.querySelector('[data-skill-card="travel"]') as HTMLElement
    expect(card.querySelector('.skill-card-menu-trigger')).toBeNull()
    expect(card.querySelector('[data-detail-button]')).toBeNull()
    card.click()
    await settle()

    expect(detailEl()).toBeTruthy()
    expect(toggleSpy).not.toHaveBeenCalled()
  })

  it('弹窗里的启用按钮走 switch 逻辑；点遮罩关闭弹窗', async () => {
    apiState.skills = [orgSkill()]
    apiState.listAvailableOrgSkills.mockResolvedValueOnce([])
    const { host, store } = mountPanelWithStore()
    await settle()
    const toggleSpy = vi.spyOn(store, 'toggleForAgent').mockResolvedValue(undefined as never)

    ;(host.querySelector('[data-skill-card="travel"]') as HTMLElement).click()
    await settle()

    ;(document.body.querySelector('[data-skill-detail-toggle]') as HTMLElement).click()
    await settle()
    expect(toggleSpy).toHaveBeenCalledTimes(1)
    expect(toggleSpy).toHaveBeenCalledWith('general', 'travel')

    ;(document.body.querySelector('[data-skill-detail-overlay]') as HTMLElement).click()
    await settle()
    expect(detailEl()).toBeNull()
  })

  it('可启用技能启用后落盘成已安装卡片，弹窗按 pinId 切到已安装卡片并重读正文', async () => {
    apiState.skills = []
    apiState.listAvailableOrgSkills.mockResolvedValue([availableItem('alpha', 'Alpha Skill')])
    const { host, store } = mountPanelWithStore()
    await settle()

    ;(host.querySelector('[data-available-skill-card="org:alpha"]') as HTMLElement).click()
    await settle()
    expect(detailEl()?.querySelector('[data-skill-detail-title]')?.textContent?.trim()).toBe(
      'Alpha Skill'
    )
    // 可启用卡片不读正文，也不显示技能内容区块。
    expect(apiState.getSkillDetailContent).not.toHaveBeenCalled()
    expect(detailEl()!.querySelector('[data-skill-detail-content-section]')).toBeNull()

    // 下载落盘：可启用条目消失、已安装技能出现（id 与 slug 不同）。
    apiState.listAvailableOrgSkills.mockResolvedValue([])
    apiState.skills = [
      { ...orgSkill(), id: 'alpha-pkg-id', name: 'alpha', displayName: 'Alpha Skill' }
    ]
    await store.load()
    await settle()

    expect(detailEl()).toBeTruthy()
    expect(apiState.getSkillDetailContent).toHaveBeenLastCalledWith('alpha-pkg-id')
    expect(detailEl()!.querySelector('[data-skill-detail-content]')?.textContent).toContain(
      'alpha-pkg-id 正文'
    )
    expect(detailEl()!.querySelector('[data-skill-detail-meta]')?.textContent ?? '').toContain(
      'alpha-pkg-id'
    )
  })

  it('双端 API 绑定：RuntimeApi / web / tauri 都暴露 getSkillDetailContent', () => {
    const apiTs = readFileSync('src/lib/api.ts', 'utf8')
    const webTs = readFileSync('src/lib/web.ts', 'utf8')
    const tauriTs = readFileSync('src/lib/tauri.ts', 'utf8')
    expect(apiTs).toContain('getSkillDetailContent(key: string)')
    expect(apiTs).toContain('export const getSkillDetailContent = api.getSkillDetailContent')
    expect(webTs).toContain("'/api/skills/detail'")
    expect(tauriTs).toContain(
      "invoke<import('../types/chat').SkillDetailContent>('skill_detail_content', { key })"
    )
  })
})
