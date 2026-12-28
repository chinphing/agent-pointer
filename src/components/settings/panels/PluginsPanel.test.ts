// @vitest-environment happy-dom
//
// 已下载与未下载专家必须共用同一张卡片、同一个网格和同一个「召唤」动作。
//
// 曾经分成「企业提供」和「本地已安装」两段不同样式的卡片，员工看到同一个专家
// 下载前后长得不一样；现在合并为 unifiedCards 一张列表。
import { readFileSync } from 'node:fs'
import { createApp, nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../../i18n'
import type { OrgPluginView, PluginView } from '../../../types/plugin'

const apiState = vi.hoisted(() => ({
  plugins: [] as PluginView[],
  orgPlugins: [] as OrgPluginView[],
  recommendations: { skills: [] as string[], experts: [] as string[] },
  listPlugins: vi.fn(async () => apiState.plugins),
  listOrgPlugins: vi.fn(async () => apiState.orgPlugins),
  refreshOrgCatalog: vi.fn(async () => undefined),
  getOrgRecommendations: vi.fn(async () => apiState.recommendations),
  installOrgPlugin: vi.fn(),
  orgPluginAvatarPath: vi.fn(async () => null),
  previewOrgPlugin: vi.fn(),
  enablePlugin: vi.fn(),
  disablePlugin: vi.fn(),
  uninstallPlugin: vi.fn(),
  importPlugin: vi.fn(),
  importPluginZip: vi.fn(),
  probeExternalPlugins: vi.fn(async () => ({ total: 0, sources: [] })),
  importExternalPlugin: vi.fn(),
  setConversationSummons: vi.fn()
}))

vi.mock('../../../lib/api', () => apiState)
vi.mock('../../../lib/theme', () => ({ applyTheme: vi.fn() }))
vi.mock('../../../stores/skills', () => ({
  useSkillsStore: () => ({ load: vi.fn(async () => undefined) })
}))
vi.mock('../../../stores/chat', () => ({
  useChatStore: () => ({ newConversation: () => ({ id: 'conv-1' }), composerPrefill: null })
}))

import PluginsPanel from './PluginsPanel.vue'
import { usePluginsStore } from '../../../stores/plugins'
import { usePlatformAuthStore } from '../../../stores/platformAuth'

const sfc = readFileSync('src/components/settings/panels/PluginsPanel.vue', 'utf8')
/** 列表与推荐区共用的专家卡片模板：卡片级标记与按钮都在这里。 */
const expertCardSfc = readFileSync('src/components/settings/panels/ExpertCard.vue', 'utf8')

/** 取出某个标记之后、到下一个空行为止的一段，便于做局部断言。 */
function around(marker: string, lines = 8): string {
  const i = sfc.indexOf(marker)
  expect(i, `找不到标记：${marker}`).toBeGreaterThan(-1)
  return sfc.slice(i, i + 400).split('\n').slice(0, lines).join('\n')
}

describe('PluginsPanel 列表条件', () => {
  it('已下载与未下载专家合并成一张列表渲染', () => {
    expect(sfc).toContain('v-if="unifiedCards.length"')
    expect(sfc).toContain('v-for="card in unifiedCards"')
    expect(sfc).not.toContain('v-if="orgPlugins.length"')
  })

  it('列表不能被串成 v-else 链', () => {
    expect(sfc).not.toContain('v-else class="space-y-3"')
    expect(sfc).not.toContain('v-else-if="plugins.length === 0"')
  })

  it('空状态只在两边都空时才出现', () => {
    const empty = around('plugins.length === 0 && !orgPlugins.length')
    expect(empty).toContain('settings.plugins.empty')
  })

  it('已下载与未下载专家共用同一套卡片网格', () => {
    expect(sfc).toContain('card.kind === \'installed\'')
    expect(sfc).toContain('card.kind === \'org\'')
    expect(expertCardSfc).toContain(':data-plugin-card="!recommended && view.card.kind === \'installed\' ? view.card.plugin.pluginId : undefined"')
    expect(expertCardSfc).toContain(':data-org-plugin-card="!recommended && view.card.kind === \'org\' ? view.card.org.slug : undefined"')
    // 推荐区与列表共用同一张卡片组件
    expect(sfc).toContain('v-for="card in recommendedPool"')
    expect(sfc).toContain('v-for="card in unifiedCards"')
    expect(expertCardSfc).toContain(':data-recommended-plugin-card="recommended ? view.slug : undefined"')
  })
})

describe('PluginsPanel 专家插件动作文案', () => {
  it('未启用的专家插件按钮显示「召唤」，普通插件仍显示「启用」', () => {
    expect(sfc).toContain('detailPlugin.isExpert')
    expect(sfc).toContain("t('common.summon')")
    expect(sfc).toContain("t('common.enable')")
    // 已启用仍显示停用，不新增会话级状态。
    expect(sfc).toContain("t('common.disable')")
  })
})

describe('PluginsPanel 专家详情技能展示', () => {
  it('直接使用插件视图里的专家技能摘要，不再从常规技能目录反查', () => {
    expect(sfc).toContain('detailPluginSkills')
    expect(sfc).toContain('return p.skills ?? []')
    expect(sfc).toContain("t('settings.plugins.includedSkills')")
    expect(sfc).not.toContain('skill.pluginId === p.pluginId')
  })

  it('已安装与未下载专家详情里「包含技能」都排在示例问题下面', () => {
    const installedPrompts = sfc.indexOf('v-if="detailPlugin.isExpert && detailQuickPrompts.length"')
    const installedSkills = sfc.indexOf('v-if="detailPlugin.isExpert && detailPluginSkills.length"')
    expect(installedPrompts).toBeGreaterThan(0)
    expect(installedSkills).toBeGreaterThan(installedPrompts)

    const orgPrompts = sfc.indexOf('v-if="detailOrgQuickPrompts.length"')
    const orgSkills = sfc.indexOf('v-if="detailOrgSkills.length"')
    expect(orgPrompts).toBeGreaterThan(0)
    expect(orgSkills).toBeGreaterThan(orgPrompts)
  })

  it('专家详情的召唤按钮在头部右上角，不再放底部', () => {
    const installed = sfc.indexOf('v-if="detailPlugin"')
    const installedSummon = sfc.indexOf('@click="summonExpert(detailPlugin)"', installed)
    const installedClose = sfc.indexOf('@click="expandedId = \'\'"', installed)
    expect(installedSummon).toBeGreaterThan(installed)
    expect(installedSummon).toBeLessThan(installedClose)
    const installedFooter = sfc.indexOf('border-t border-border p-4', installed)
    expect(sfc.slice(installedFooter, installedFooter + 1000)).not.toContain('summonExpert(detailPlugin)')

    const org = sfc.indexOf('v-if="detailOrg"')
    const orgSummon = sfc.indexOf('@click="summonOrgExpert(detailOrg)"', org)
    const orgClose = sfc.indexOf('@click="expandedOrgSlug = \'\'"', org)
    expect(orgSummon).toBeGreaterThan(org)
    expect(orgSummon).toBeLessThan(orgClose)
    const orgModal = sfc.slice(org, sfc.indexOf('</Teleport>', org))
    expect(orgModal).not.toContain('border-t border-border p-4')
  })
})

describe('PluginsPanel 头像显示', () => {
  it('企业未安装插件按 avatarUrl 走市场头像机制，无头像不发请求', () => {
    expect(sfc).toContain(
      "import { expertAvatarSrc, orgPluginAvatarSrc, skillAvatarSrc } from '../../../lib/summonAvatars'"
    )
    expect(sfc).toContain('const orgAvatarSlugs = computed<Set<string>>')
    expect(sfc).toContain("if ((item.avatarUrl ?? '').trim()) out.add(item.slug)")
    expect(sfc).toContain('orgPluginAvatarPath(slug)')
    expect(sfc).toContain('orgAvatars.value = { ...orgAvatars.value, [slug]: path }')
    expect(sfc).toContain('void resolveOrgAvatar(item.slug)')
    expect(sfc).toContain('orgAvatarFor(card.org)')
    expect(expertCardSfc).toContain(':src="view.avatarSrc"')
    // 未下载专家不再固定首字占位，与已下载卡片一样用圆头像或 Sparkles。
    expect(sfc).not.toContain('<PanelGlyph :name="p.name" :seed="p.slug" size="md" />')
  })

  it('已安装插件继续用 expertAvatarSrc 读本地包内头像', () => {
    expect(sfc).toContain('expertAvatarSrc(card.plugin.pluginId, card.plugin.avatar)')
    expect(sfc).toContain('expertAvatarSrc(detailPlugin.pluginId, detailPlugin.avatar)')
  })

  it('专家详情「包含技能」从已安装技能解析包内头像，找不到时保持无图', () => {
    expect(sfc).toContain('function pluginSkillAvatarSrc(skill: PluginSkill): string | null')
    expect(sfc).toContain('skillAvatarSrc(local.id, local.avatar)')
    expect(sfc).toContain(':src="pluginSkillAvatarSrc(skill)"')
  })
})

describe('PluginsPanel 导入菜单稳定性', () => {
  it('触发按钮阻止冒泡，点击不会被全局 click 监听立即关掉', () => {
    expect(sfc).toContain('@click.stop="toggleImportMenu"')
  })

  it('打开瞬间的 scroll 事件不会立刻关闭菜单', () => {
    expect(sfc).toContain('importMenuOpenedAt')
    const start = sfc.indexOf('const onGlobalScroll')
    expect(start).toBeGreaterThan(-1)
    const body = sfc.slice(start, start + 200)
    expect(body).toContain('Date.now() - importMenuOpenedAt.value < 300')
  })

  it('菜单仍保留目录与 zip 两个导入选项', () => {
    expect(sfc).toContain('settings.plugins.importDir')
    expect(sfc).toContain('settings.plugins.importZip')
  })
})

describe('PluginsPanel 加载刷新与技能页同口径', () => {
  it('头部不再有手动刷新按钮', () => {
    expect(sfc).not.toContain('settings.plugins.refreshTitle')
    const headerStart = sfc.indexOf('<PanelHeader')
    const header = sfc.slice(headerStart, sfc.indexOf('</PanelHeader>', headerStart))
    expect(header).not.toContain('@click="refresh"')
  })

  it('打开面板时已加载则复用并静默刷新，首次加载才显示 loading', () => {
    const mountStart = sfc.indexOf('onMounted(')
    expect(mountStart).toBeGreaterThanOrEqual(0)
    const mount = sfc.slice(mountStart, sfc.indexOf('onUnmounted', mountStart))
    expect(mount).toContain('if (pluginsStore.loaded) void loadPanel(true)')
    expect(mount).toContain('else void loadPanel()')
    expect(mount).toContain('void probeExternal()')
    expect(sfc).toContain('if (!silent) loading.value = true')
    expect(sfc).toContain('v-if="loading && plugins.length === 0 && orgPlugins.length === 0"')
  })

  it('由 store 刷新目录并并行拉本地/企业列表', () => {
    expect(sfc).toContain('await pluginsStore.load({ refreshCatalog: true })')
    expect(sfc).not.toContain('refreshOrgCatalog')
    expect(sfc).not.toContain('listOrgPlugins')
  })

  it('refresh() 保留给安装 / 启用 / 停用等操作后的列表刷新', () => {
    expect(sfc).toContain('async function refresh()')
    expect(sfc).toContain('await pluginsStore.reload()')
  })
})

describe('PluginsPanel 企业专家只给召唤动作', () => {
  it('未下载专家卡片点击即召唤，自动下载安装，不再有单独导入按钮', () => {
    expect(expertCardSfc).toContain('@click.stop="emit(\'summon\')"')
    expect(sfc).toContain('else void summonOrgExpert(card.org)')
    expect(sfc).toContain('pluginsStore.install(p.slug)')
    expect(expertCardSfc).toContain("t('common.summon')")
    expect(sfc).not.toContain('installOrgPluginFromCatalog')
    expect(sfc).not.toContain("t('settings.plugins.import')\n")
  })

  it('加载中在按钮上反馈，卡片展示专家描述', () => {
    expect(expertCardSfc).toContain("view.busy ? t('common.loading') : t('common.summon')")
    expect(expertCardSfc).toContain('{{ view.description }}')
    expect(sfc).toContain("card.org.description || t('settings.plugins.noDesc')")
  })

  it('召唤按钮禁用时不用 opacity 表达，避免覆盖 opacity-0 隐藏态', () => {
    const summonButtonLines = expertCardSfc
      .split('\n')
      .filter(line => line.includes('opacity-0 pointer-events-none'))
    expect(summonButtonLines).toHaveLength(2)
    for (const line of summonButtonLines) {
      expect(line).not.toContain('disabled:opacity-50')
      expect(line).toContain('disabled:bg-primary/5 disabled:text-primary/40')
      expect(line).toContain('disabled:cursor-not-allowed')
    }
    // 当前召唤中的卡片仍靠 view.busy 显示按钮与加载态
    expect(expertCardSfc).toContain("view.busy ? 'opacity-100 pointer-events-auto' : ''")
  })

  it('未下载专家同样可点开详情，详情弹窗里也能直接召唤', () => {
    expect(sfc).toContain('openOrgDetail(card.org)')
    expect(sfc).toContain('v-if="detailOrg"')
    expect(sfc).toContain('summonOrgExpert(detailOrg)')
    // 菜单开关按卡片键计算（已安装用 pluginId，未下载用 org:<slug>；推荐区带分区前缀）
    expect(sfc).toContain('menuOpen: openMenuId.value === cardMenuKey(card, scope)')
    expect(sfc).toContain('const base = card.kind === \'installed\' ? card.plugin.pluginId : orgMenuKey(card.org)')
  })

  it('未下载专家详情优先用目录随附预览，旧目录才按需解析包内元数据', () => {
    expect(sfc).toContain('detailOrg.value.preview')
    expect(sfc).toContain('if (!org.preview) void ensureOrgPreview(org.slug)')
    expect(sfc).toContain('previewOrgPlugin(slug)')
    expect(sfc).toContain('detailOrgPreview')
    expect(sfc).toContain('detailOrgSkills.length')
    expect(sfc).toContain('detailOrgQuickPrompts.length')
    expect(sfc).toContain('summonOrgExpert(detailOrg, prompt)')
    expect(sfc).toContain('orgCardTags(card.org)')
  })
})

// ── 专家面板：分类芯片 / 推荐区 / 置顶（挂载行为测试）──

const mountedApps: Array<ReturnType<typeof createApp>> = []

function installedPlugin(pluginId: string, name: string, over: Partial<PluginView> = {}): PluginView {
  return {
    pluginId,
    name,
    version: '1.0.0',
    description: `${name}简介`,
    isUserLevel: true,
    status: 'enabled',
    isAuthorized: true,
    isEnabled: true,
    capabilities: ['skills'],
    isExpert: true,
    ...over
  }
}

function orgPlugin(slug: string, name: string, categoryId: string | null = null): OrgPluginView {
  return {
    slug,
    name,
    version: '1.0.0',
    sizeBytes: 2 * 1024 * 1024,
    activation: 'optional',
    installed: false,
    preview: {
      description: `${name}简介`,
      tags: [],
      quickPrompts: [],
      skills: [],
      isExpert: true,
      categoryId
    }
  }
}

function defaultPlugins(): PluginView[] {
  return [
    installedPlugin('workbuddy.equity-research', '股票研究专家'),
    installedPlugin('workbuddy.alice-financial-copilot', '金融副驾驶专家'),
    installedPlugin('workbuddy.fullstack-dev', '全栈开发专家'),
    installedPlugin('workbuddy.game-planner', '游戏策划专家'),
    // 非专家插件：不归入专家分类，只在「全部」里出现。
    installedPlugin('local-tool', '本地普通插件', { isExpert: false })
  ]
}

function defaultOrgPlugins(): OrgPluginView[] {
  return [
    orgPlugin('workbuddy.ui-designer', 'UI 设计师', '01-ProductDesign'),
    orgPlugin('workbuddy.content-writer', '内容写手', '06-ContentCreative')
  ]
}

/** 管理端配置的推荐位（有序；已安装与未下载专家混排）。 */
function defaultRecommendations(): { skills: string[]; experts: string[] } {
  return {
    skills: [],
    experts: [
      'workbuddy.equity-research',
      'workbuddy.ui-designer',
      'workbuddy.fullstack-dev',
      'workbuddy.content-writer',
      'workbuddy.game-planner'
    ]
  }
}

function mountPanelWithPinia(
  pinia: ReturnType<typeof createPinia> = createPinia()
): { host: HTMLElement; pinia: ReturnType<typeof createPinia> } {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(PluginsPanel)
  app.use(pinia)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return { host, pinia }
}

function mountPanel(): HTMLElement {
  return mountPanelWithPinia().host
}

async function settle() {
  for (let i = 0; i < 8; i += 1) {
    await Promise.resolve()
    await nextTick()
  }
}

function listCardIds(host: HTMLElement): string[] {
  return [...host.querySelectorAll('[data-plugin-card], [data-org-plugin-card]')].map(
    el => el.getAttribute('data-plugin-card') ?? el.getAttribute('data-org-plugin-card') ?? ''
  )
}

function recommendedIds(host: HTMLElement): string[] {
  return [...host.querySelectorAll('[data-recommended-plugin-card]')].map(
    el => el.getAttribute('data-recommended-plugin-card') ?? ''
  )
}

/** 打开卡片的三个点菜单（置顶 / 取消置顶只在菜单内，卡片外层没有图钉）。 */
async function openCardMenu(card: HTMLElement): Promise<HTMLElement> {
  const trigger = card.querySelector('.plugin-card-menu-trigger') as HTMLButtonElement | null
  expect(trigger, '找不到卡片菜单按钮').not.toBeNull()
  ;(trigger as HTMLButtonElement).click()
  await nextTick()
  const menu = card.querySelector('.plugin-card-menu-panel') as HTMLElement | null
  expect(menu, '菜单面板没打开').not.toBeNull()
  return menu as HTMLElement
}

function chipIds(host: HTMLElement): string[] {
  return [...host.querySelectorAll('[data-category-chip]')].map(
    el => el.getAttribute('data-category-chip') ?? ''
  )
}

function chipButton(host: HTMLElement, id: string): HTMLButtonElement {
  const el = host.querySelector(`[data-category-chip="${id}"]`)
  expect(el, `找不到分类芯片：${id}`).not.toBeNull()
  return el as HTMLButtonElement
}

beforeEach(() => {
  setActivePinia(createPinia())
  i18n.global.locale.value = 'zh-CN'
  localStorage.clear()
  apiState.plugins = defaultPlugins()
  apiState.orgPlugins = defaultOrgPlugins()
  apiState.recommendations = defaultRecommendations()
  vi.clearAllMocks()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('PluginsPanel 分类芯片替代状态页签', () => {
  it('不再渲染启用状态页签，分类芯片出现在原页签位置', async () => {
    const host = mountPanel()
    await settle()

    // 源码已移除状态页签逻辑
    expect(sfc).not.toContain('PanelTabs')
    expect(sfc).not.toContain('statusFilter')
    expect(sfc).not.toContain('statusTabs')
    expect(sfc).not.toContain('settings.plugins.tabEnabled')
    // 页面没有「已启用 / 已停用」页签
    const buttonTexts = [...host.querySelectorAll('button')].map(b => (b.textContent ?? '').trim())
    expect(buttonTexts).not.toContain('已启用')
    expect(buttonTexts).not.toContain('已停用')
    // 分类芯片行存在
    expect(host.querySelector('[data-expert-category-bar]')).not.toBeNull()
    expect(chipIds(host)[0]).toBe('all')
  })

  it('分类芯片：全部 + 有数量的专家分类按数量降序，计数基于未过滤的全部卡片', async () => {
    const host = mountPanel()
    await settle()

    const chips = [...host.querySelectorAll('[data-category-chip]')]
    // 5 已安装 + 2 未下载 = 7；非专家插件也计入「全部」
    expect(chips[0].textContent).toContain('7')
    // 金融投资有 2 个专家，排在第一
    expect(chips[1].getAttribute('data-category-chip')).toBe('08-FinanceInvestment')
    expect(chips[1].textContent).toContain('金融投资')
    expect(chips[1].textContent).toContain('2')
    // 只列出有数量的专家分类，非专家插件不产生分类
    expect(chipIds(host).sort()).toEqual(
      ['all', '01-ProductDesign', '02-Engineering', '03-GameSpatial', '06-ContentCreative', '08-FinanceInvestment'].sort()
    )
  })

  it('点击分类只显示该分类的专家；非专家插件与其它分类被过滤，切回全部恢复', async () => {
    const host = mountPanel()
    await settle()

    chipButton(host, '08-FinanceInvestment').click()
    await nextTick()

    expect(new Set(listCardIds(host))).toEqual(
      new Set(['workbuddy.equity-research', 'workbuddy.alice-financial-copilot'])
    )
    expect(listCardIds(host)).not.toContain('local-tool')
    // 选了分类后推荐区隐藏
    expect(host.querySelector('[data-recommended-experts]')).toBeNull()

    chipButton(host, 'all').click()
    await nextTick()
    expect(listCardIds(host)).toContain('local-tool')
    expect(listCardIds(host)).toContain('workbuddy.ui-designer')
    expect(host.querySelector('[data-recommended-experts]')).not.toBeNull()
  })

  it('已安装与未下载专家都按 categoryId 归类（缺省走 slug 兜底表）', async () => {
    apiState.plugins = [
      installedPlugin('workbuddy.custom-finance', '自定义金融专家', { categoryId: '08-FinanceInvestment' }),
      installedPlugin('workbuddy.data-expert', '数据专家', { categoryId: '04-DataAI' })
    ]
    apiState.orgPlugins = [orgPlugin('org.unlisted-expert', '目录数据专家', '04-DataAI')]
    const host = mountPanel()
    await settle()

    expect(chipIds(host)).toContain('04-DataAI')
    expect(chipIds(host)).toContain('08-FinanceInvestment')

    chipButton(host, '04-DataAI').click()
    await nextTick()
    expect(new Set(listCardIds(host))).toEqual(
      new Set(['workbuddy.data-expert', 'org.unlisted-expert'])
    )
  })

  it('选中的分类不再存在时回退「全部」', async () => {
    const { host, pinia } = mountPanelWithPinia()
    await settle()

    chipButton(host, '03-GameSpatial').click()
    await nextTick()
    expect(listCardIds(host)).toEqual(['workbuddy.game-planner'])

    // 数据刷新后该分类消失
    const store = usePluginsStore(pinia)
    store.plugins = store.plugins.filter(p => p.pluginId !== 'workbuddy.game-planner')
    await settle()

    expect(chipButton(host, 'all').getAttribute('aria-pressed')).toBe('true')
    expect(listCardIds(host).length).toBeGreaterThan(1)
  })
})

describe('PluginsPanel 分类溢出箭头', () => {
  it('分类能放下时不渲染右箭头；scrollWidth > clientWidth 才渲染，滚到最右隐藏', async () => {
    const host = mountPanel()
    await settle()

    const scroller = host.querySelector('[data-category-scroll]') as HTMLElement
    expect(scroller).not.toBeNull()
    // 没有溢出 → 不显示多余箭头，也没有遮罩
    expect(host.querySelector('[data-category-overflow]')).toBeNull()
    expect(host.querySelector('[data-category-overflow-mask]')).toBeNull()

    // 模拟容器溢出
    Object.defineProperty(scroller, 'scrollWidth', { value: 600, configurable: true })
    Object.defineProperty(scroller, 'clientWidth', { value: 200, configurable: true })
    window.dispatchEvent(new Event('resize'))
    await nextTick()

    const arrow = host.querySelector('[data-category-overflow]') as HTMLButtonElement
    expect(arrow).not.toBeNull()

    // 溢出时渲染遮罩：不拦截滚动/点击，且位于箭头按钮之下（DOM 顺序在箭头之前）
    const mask = host.querySelector('[data-category-overflow-mask]') as HTMLElement
    expect(mask).not.toBeNull()
    expect(mask.className).toContain('pointer-events-none')
    expect(mask.getAttribute('aria-hidden')).toBe('true')
    expect(
      mask.compareDocumentPosition(arrow) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()

    // 点箭头向右滚动
    const scrollBy = vi.fn()
    scroller.scrollBy = scrollBy as unknown as HTMLElement['scrollBy']
    arrow.click()
    expect(scrollBy).toHaveBeenCalled()
    expect((scrollBy.mock.calls[0][0] as { left: number }).left).toBeGreaterThan(0)

    // 滚到最右 → 箭头与遮罩一起消失
    Object.defineProperty(scroller, 'scrollLeft', { value: 400, configurable: true })
    scroller.dispatchEvent(new Event('scroll'))
    await nextTick()
    expect(host.querySelector('[data-category-overflow]')).toBeNull()
    expect(host.querySelector('[data-category-overflow-mask]')).toBeNull()
  })
})

describe('PluginsPanel 置顶', () => {
  it('卡片菜单里点置顶：置顶项排最前、写入 localStorage，再点取消置顶', async () => {
    const host = mountPanel()
    await settle()
    const target = 'workbuddy.game-planner'
    expect(listCardIds(host)[0]).not.toBe(target)

    // 外层没有图钉按钮，置顶项只在三个点菜单里
    const card = host.querySelector(`[data-plugin-card="${target}"]`) as HTMLElement
    expect(card.querySelector('[data-pin-button]')).toBeNull()
    const menu = await openCardMenu(card)
    const pinButton = menu.querySelector(`[data-pin-button="${target}"]`) as HTMLButtonElement
    expect(pinButton).not.toBeNull()
    pinButton.click()
    await nextTick()

    expect(listCardIds(host)[0]).toBe(target)
    expect(
      host.querySelector(`[data-plugin-card="${target}"]`)?.getAttribute('data-pinned')
    ).toBe('true')
    expect(JSON.parse(localStorage.getItem('pointer.pinned.experts.v1') ?? '[]')).toContain(target)

    // 取消置顶
    const pinnedCard = host.querySelector(`[data-plugin-card="${target}"]`) as HTMLElement
    const menuAgain = await openCardMenu(pinnedCard)
    ;(menuAgain.querySelector(`[data-pin-button="${target}"]`) as HTMLButtonElement).click()
    await nextTick()
    expect(listCardIds(host)[0]).not.toBe(target)
    expect(JSON.parse(localStorage.getItem('pointer.pinned.experts.v1') ?? '[]')).not.toContain(target)
  })

  it('挂载时读取已持久化的置顶集合，置顶卡排最前', async () => {
    localStorage.setItem('pointer.pinned.experts.v1', JSON.stringify(['workbuddy.content-writer']))
    const host = mountPanel()
    await settle()

    expect(listCardIds(host)[0]).toBe('workbuddy.content-writer')
    expect(
      host.querySelector('[data-org-plugin-card="workbuddy.content-writer"]')?.getAttribute('data-pinned')
    ).toBe('true')
  })

  it('卡片菜单里也能置顶 / 取消置顶', async () => {
    const host = mountPanel()
    await settle()
    const target = 'workbuddy.equity-research'

    ;(
      host.querySelector(`[data-plugin-card="${target}"] .plugin-card-menu-trigger`) as HTMLButtonElement
    ).click()
    await nextTick()
    const menu = host.querySelector(`[data-plugin-card="${target}"] .plugin-card-menu-panel`) as HTMLElement
    expect(menu).not.toBeNull()
    const pinItem = [...menu.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '置顶'
    ) as HTMLButtonElement
    expect(pinItem).toBeDefined()
    pinItem.click()
    await nextTick()

    expect(host.querySelector(`[data-plugin-card="${target}"]`)?.getAttribute('data-pinned')).toBe('true')
    expect(listCardIds(host)[0]).toBe(target)

    // 再打开菜单显示「取消置顶」
    ;(
      host.querySelector(`[data-plugin-card="${target}"] .plugin-card-menu-trigger`) as HTMLButtonElement
    ).click()
    await nextTick()
    const menuAgain = host.querySelector(`[data-plugin-card="${target}"] .plugin-card-menu-panel`) as HTMLElement
    expect([...menuAgain.querySelectorAll('button')].map(b => (b.textContent ?? '').trim())).toContain('取消置顶')
  })
})

describe('PluginsPanel 推荐专家区', () => {
  it('standalone 不请求推荐位接口，也不展示推荐区', async () => {
    const pinia = createPinia()
    usePlatformAuthStore(pinia).authMode = 'standalone'
    const { host } = mountPanelWithPinia(pinia)
    await settle()

    expect(apiState.getOrgRecommendations).not.toHaveBeenCalled()
    expect(apiState.listOrgPlugins).not.toHaveBeenCalled()
    expect(apiState.refreshOrgCatalog).not.toHaveBeenCalled()
    expect(host.querySelector('[data-recommended-experts]')).toBeNull()
  })

  it('按管理端配置顺序展示全部推荐专家，没有「换一批」', async () => {
    const host = mountPanel()
    await settle()

    expect(host.querySelector('[data-recommended-experts]')).not.toBeNull()
    expect(recommendedIds(host)).toEqual([
      'workbuddy.equity-research',
      'workbuddy.ui-designer',
      'workbuddy.fullstack-dev',
      'workbuddy.content-writer',
      'workbuddy.game-planner'
    ])
    expect(host.querySelector('[data-shuffle-recommended]')).toBeNull()
  })

  it('推荐区卡片同样可以置顶，点击可打开详情', async () => {
    const host = mountPanel()
    await settle()
    const target = 'workbuddy.game-planner'

    const card = host.querySelector(`[data-recommended-plugin-card="${target}"]`) as HTMLElement
    expect(card.querySelector('[data-pin-button]')).toBeNull()
    const menu = await openCardMenu(card)
    // 推荐区展开菜单不会连带展开列表里同一位专家的卡片菜单
    expect(host.querySelector(`[data-org-plugin-card="${target}"] .plugin-card-menu-panel`)).toBeNull()
    ;(menu.querySelector('[data-pin-button]') as HTMLButtonElement).click()
    await nextTick()
    expect(listCardIds(host)[0]).toBe(target)
    expect(
      host.querySelector(`[data-recommended-plugin-card="${target}"]`)?.getAttribute('data-pinned')
    ).toBe('true')

    ;(host.querySelector(`[data-recommended-plugin-card="${target}"]`) as HTMLElement).click()
    await settle()
    // 详情弹窗走 Teleport 到 body
    expect(document.body.querySelector('.fixed.inset-0')).not.toBeNull()
  })

  it('配置里未匹配到 / 重复的 slug 自动忽略，不显示「换一批」', async () => {
    apiState.plugins = [
      installedPlugin('workbuddy.equity-research', '股票研究专家'),
      installedPlugin('workbuddy.fullstack-dev', '全栈开发专家')
    ]
    apiState.orgPlugins = []
    apiState.recommendations = {
      skills: [],
      experts: [
        'workbuddy.fullstack-dev',
        'missing-expert',
        'workbuddy.equity-research',
        'workbuddy.fullstack-dev'
      ]
    }
    const host = mountPanel()
    await settle()

    expect(recommendedIds(host)).toEqual([
      'workbuddy.fullstack-dev',
      'workbuddy.equity-research'
    ])
    expect(host.querySelector('[data-shuffle-recommended]')).toBeNull()
  })

  it('没有任何推荐专家匹配时整段隐藏（含未配置推荐位）', async () => {
    apiState.plugins = [installedPlugin('local-tool', '本地普通插件', { isExpert: false })]
    apiState.orgPlugins = []
    const host = mountPanel()
    await settle()

    expect(host.querySelector('[data-recommended-experts]')).toBeNull()

    // 未配置推荐位：同样整段隐藏。
    apiState.plugins = defaultPlugins()
    apiState.orgPlugins = defaultOrgPlugins()
    apiState.recommendations = { skills: [], experts: [] }
    const host2 = mountPanel()
    await settle()
    expect(host2.querySelector('[data-recommended-experts]')).toBeNull()
  })

  it('有搜索关键词时推荐区隐藏，列表只按关键词过滤', async () => {
    const host = mountPanel()
    await settle()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    input.value = '金融'
    input.dispatchEvent(new Event('input'))
    await nextTick()

    expect(host.querySelector('[data-recommended-experts]')).toBeNull()
    expect(listCardIds(host).length).toBeGreaterThan(0)
    expect(listCardIds(host)).not.toContain('local-tool')
  })
})

describe('PluginsPanel 设计稿对齐', () => {
  it('推荐区不再有「换一批」按钮 / 图标', () => {
    expect(sfc).not.toContain('data-shuffle-recommended')
    expect(sfc).not.toContain('shuffleRecommended')
    expect(sfc).not.toContain('RefreshCw')
    expect(sfc).not.toContain('<Shuffle')
  })

  it('推荐卡与列表卡一致：有召唤按钮与三个点菜单，无「推荐」徽标与「查看」，外层无图钉', async () => {
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-recommended-plugin-card="workbuddy.ui-designer"]') as HTMLElement
    expect(card).toBeTruthy()
    // 不再有「推荐」徽标，也没有无效的「查看 →」入口
    expect(card.textContent ?? '').not.toContain('推荐')
    expect(card.textContent ?? '').not.toContain('查看')
    // 与列表卡一致：分类行 + 召唤 + 三个点菜单 + 两行描述 + 标签行
    expect(card.textContent ?? '').toContain('产品设计')
    expect(card.textContent ?? '').toContain('召唤')
    expect(card.querySelector('.plugin-card-menu-trigger')).toBeTruthy()
    expect(card.querySelector('.line-clamp-2')).toBeTruthy()
    expect(card.querySelectorAll('.bg-hover.rounded-md').length).toBeGreaterThan(0)
    // 卡片外层没有图钉，置顶项只在三个点菜单里
    expect(card.querySelector('[data-pin-button]')).toBeNull()
    const menu = await openCardMenu(card)
    expect(menu.querySelector('[data-pin-button]')).toBeTruthy()
    // 推荐卡不占用列表选择器
    expect(card.getAttribute('data-plugin-card')).toBeNull()
    expect(card.getAttribute('data-org-plugin-card')).toBeNull()
  })

  it('推荐卡点击卡片打开详情', async () => {
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-recommended-plugin-card="workbuddy.ui-designer"]') as HTMLElement
    card.click()
    await settle()
    expect(document.body.querySelector('.fixed.inset-0')).not.toBeNull()
  })

  it('推荐区与列表之间有分区标题：全部专家 + 置顶项排在最前', async () => {
    const host = mountPanel()
    await settle()

    const header = host.querySelector('[data-experts-list-header]') as HTMLElement
    expect(header).toBeTruthy()
    expect(header.textContent ?? '').toContain('全部专家')
    expect(header.textContent ?? '').toContain('置顶项排在最前')
    const recommended = host.querySelector('[data-recommended-experts]') as HTMLElement
    expect(
      recommended.compareDocumentPosition(header) & Node.DOCUMENT_POSITION_FOLLOWING
    ).toBeTruthy()
  })

  it('列表卡标题下方显示「分类 · 来源」：已安装用 pluginSource，未下载显示企业，不重复来源徽标', async () => {
    const host = mountPanel()
    await settle()

    const installed = host.querySelector('[data-plugin-card="workbuddy.equity-research"]') as HTMLElement
    expect(installed.textContent ?? '').toContain('金融投资')
    expect(installed.textContent ?? '').toContain('· 用户')
    // 来源只出现一次（不额外渲染原来源徽标）
    expect((installed.textContent ?? '').split('用户').length - 1).toBe(1)

    const org = host.querySelector('[data-org-plugin-card="workbuddy.ui-designer"]') as HTMLElement
    expect(org.textContent ?? '').toContain('产品设计')
    expect(org.textContent ?? '').toContain('· 企业')
    expect((org.textContent ?? '').split('企业').length - 1).toBe(1)
  })

  it('无分类的非专家插件保留原来源徽标逻辑', async () => {
    apiState.plugins = [
      installedPlugin('team-tool', '团队插件', {
        isExpert: false,
        isUserLevel: false,
        scope: 'workspace'
      })
    ]
    apiState.orgPlugins = []
    const host = mountPanel()
    await settle()

    const card = host.querySelector('[data-plugin-card="team-tool"]') as HTMLElement
    expect(card).toBeTruthy()
    expect(card.textContent ?? '').toContain('团队')
  })

  it('未下载企业专家菜单同样有「置顶 / 取消置顶」项', async () => {
    const host = mountPanel()
    await settle()
    const slug = 'workbuddy.ui-designer'

    ;(
      host.querySelector(`[data-org-plugin-card="${slug}"] .plugin-card-menu-trigger`) as HTMLButtonElement
    ).click()
    await nextTick()
    const menu = host.querySelector(`[data-org-plugin-card="${slug}"] .plugin-card-menu-panel`) as HTMLElement
    expect(menu).not.toBeNull()
    const pinItem = [...menu.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '置顶'
    ) as HTMLButtonElement
    expect(pinItem).toBeDefined()
    pinItem.click()
    await nextTick()

    expect(
      host.querySelector(`[data-org-plugin-card="${slug}"]`)?.getAttribute('data-pinned')
    ).toBe('true')
    expect(host.querySelector(`[data-org-plugin-card="${slug}"] .plugin-card-menu-panel`)).toBeNull()
  })
})
