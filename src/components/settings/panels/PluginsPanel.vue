<script setup lang="ts">
import { useI18n } from 'vue-i18n'

const { t, locale } = useI18n()

const emit = defineEmits<{ (e: 'summoned'): void }>()

import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { storeToRefs } from 'pinia'
import { Plus, Trash2, Upload, FolderOpen, Download, ChevronDown, ChevronRight, FileArchive, Sparkles, X, MoreHorizontal, Loader2, Pin } from 'lucide-vue-next'
import PanelHeader from '../PanelHeader.vue'
import PanelGlyph from '../PanelGlyph.vue'
import PanelSearch from '../PanelSearch.vue'
import { isTauriRuntime } from '../../../lib/runtime'
import { expertCategoryFor, expertCategoryLabel } from '../../../lib/catalogCategories'
import { usePinnedExperts } from '../../../lib/pinned'
import { expertAvatarSrc, orgPluginAvatarSrc } from '../../../lib/summonAvatars'
import { localizedPrompt } from '../../../lib/summonCatalog'
import { showScrollbarWhileScrolling } from '../../../lib/autoHideScrollbar'
import { useSkillsStore } from '../../../stores/skills'
import { usePluginsStore } from '../../../stores/plugins'
import { useOrgRecommendationsStore } from '../../../stores/orgRecommendations'
import { useChatStore } from '../../../stores/chat'
import {
  orgPluginAvatarPath,
  previewOrgPlugin,
  enablePlugin,
  disablePlugin,
  uninstallPlugin,
  importPlugin,
  importPluginZip,
  probeExternalPlugins,
  importExternalPlugin,
  setConversationSummons
} from '../../../lib/api'
import type { PluginView, PluginTag, OrgPluginView, OrgPluginPreview, ExternalPluginsProbeResult, ImportReport } from '../../../types/plugin'

const pluginsStore = usePluginsStore()
const {
  plugins,
  orgPlugins: orgCatalogPlugins,
  availableOrgPlugins: orgPlugins,
  installing: orgInstalling
} = storeToRefs(pluginsStore)
const loading = ref(false)
const busyId = ref('')
const message = ref('')
const sourcePath = ref('')
const showImport = ref(false)
const importing = ref(false)
const external = ref<ExternalPluginsProbeResult | null>(null)
const probingExternal = ref(false)
const skillsStore = useSkillsStore()
const orgRecommendations = useOrgRecommendationsStore()
const chat = useChatStore()
const zipInput = ref<HTMLInputElement | null>(null)
/** 当前展开详情的插件 id（空 = 全部收起）。 */
const expandedId = ref('')
/** 当前展开详情的未下载企业专家 slug（与已安装详情共用同一套弹窗样式）。 */
const expandedOrgSlug = ref('')
/** 未下载企业专家的详情预览缓存（slug → 从包内 manifest / SKILL.md 解析的元数据）。 */
const orgPreviews = ref<Record<string, OrgPluginPreview>>({})
const orgPreviewLoading = ref('')
const orgPreviewErrors = ref<Record<string, string>>({})
const openMenuId = ref('')
const q = ref('')
/** 分类筛选：`all` 或专家分类 id（替代原启用状态页签）。 */
const selectedCategory = ref<string>('all')
const pinned = usePinnedExperts()

function toggleDetails(id: string) {
  openMenuId.value = ''
  expandedOrgSlug.value = ''
  expandedId.value = id
}

function openOrgDetail(org: OrgPluginView) {
  openMenuId.value = ''
  expandedId.value = ''
  expandedOrgSlug.value = org.slug
  // 目录已带 preview 时直接展示；只有旧目录缓存（没有 preview）才按需下载整包解析。
  if (!org.preview) void ensureOrgPreview(org.slug)
}

/** 按需拉取未下载企业插件的详情预览（带缓存；失败不阻断基础信息展示）。 */
async function ensureOrgPreview(slug: string) {
  const fromCatalog = orgCatalogPlugins.value.find(p => p.slug === slug)?.preview
  if (orgPreviews.value[slug] || fromCatalog || orgPreviewLoading.value === slug) return
  orgPreviewLoading.value = slug
  orgPreviewErrors.value = { ...orgPreviewErrors.value, [slug]: '' }
  try {
    const preview = await previewOrgPlugin(slug)
    orgPreviews.value = { ...orgPreviews.value, [slug]: preview }
  } catch (err: unknown) {
    orgPreviewErrors.value = {
      ...orgPreviewErrors.value,
      [slug]: err instanceof Error ? err.message : String(err)
    }
  } finally {
    if (orgPreviewLoading.value === slug) orgPreviewLoading.value = ''
  }
}

function toggleCardMenu(id: string) {
  openMenuId.value = openMenuId.value === id ? '' : id
}

function orgMenuKey(org: OrgPluginView) {
  return `org:${org.slug}`
}

/** 会话级召唤：新建会话、写入 expertId，并关闭设置回到对话。 */
async function summonExpert(p: PluginView, promptOverride?: string) {
  if (busyId.value) return
  busyId.value = p.pluginId
  message.value = ''
  try {
    const conv = chat.newConversation()
    await setConversationSummons(conv.id, { expertId: p.pluginId, skillIds: [] })
    let prompt = (promptOverride ?? localizedPrompt(p.defaultInitPrompt, locale.value)).trim()
    if (!prompt) prompt = localizedPrompt(p.quickPrompts?.[0], locale.value)
    if (prompt) chat.composerPrefill = prompt
    expandedId.value = ''
    expandedOrgSlug.value = ''
    openMenuId.value = ''
    emit('summoned')
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  } finally {
    busyId.value = ''
  }
}

const detailPlugin = computed(
  () => plugins.value.find(p => p.pluginId === expandedId.value) ?? null
)
const detailPluginOrg = computed(() => {
  const p = detailPlugin.value
  if (!p) return undefined
  return orgCatalogPlugins.value.find(o => o.slug === p.pluginId || o.pluginId === p.pluginId)
})
const detailOrg = computed(() => {
  if (!expandedOrgSlug.value) return null
  return (
    orgCatalogPlugins.value.find(p => p.slug === expandedOrgSlug.value) ??
    orgPlugins.value.find(p => p.slug === expandedOrgSlug.value) ??
    null
  )
})
const detailOrgPreview = computed(() =>
  detailOrg.value
    ? detailOrg.value.preview ?? orgPreviews.value[detailOrg.value.slug] ?? null
    : null
)
const detailOrgQuickPrompts = computed(() =>
  (detailOrgPreview.value?.quickPrompts ?? [])
    .map(item => localizedPrompt(item, locale.value))
    .filter(Boolean)
)
const detailOrgSkills = computed(() =>
  detailOrgPreview.value?.isExpert ? detailOrgPreview.value.skills ?? [] : []
)
const detailQuickPrompts = computed(() => {
  const p = detailPlugin.value
  if (!p) return []
  return (p.quickPrompts ?? [])
    .map(item => localizedPrompt(item, locale.value))
    .filter(Boolean)
})
const detailPluginSkills = computed(() => {
  const p = detailPlugin.value
  if (!p || !p.isExpert) return []
  return p.skills ?? []
})


const STATUS_LABEL = computed(() => ({
  discovered: t('settings.plugins.statusDiscovered'),
  rejected: t('settings.plugins.statusRejected'),
  enabled: t('settings.plugins.statusEnabled'),
  disabled: t('settings.plugins.statusDisabled'),
  needs_reauth: t('settings.plugins.statusNeedsReauth'),
  degraded: t('settings.plugins.statusDegraded')
}))

type PluginCard =
  | { kind: 'installed'; key: string; plugin: PluginView; org?: OrgPluginView }
  | { kind: 'org'; key: string; org: OrgPluginView }

/** 卡片标识：已安装用 pluginId，未下载用企业目录 slug（同一专家下载前后保持一致）。 */
function cardSlug(card: PluginCard): string {
  return card.kind === 'installed' ? card.plugin.pluginId : card.org.slug
}

/** 卡片展示名：目录里有同一条目时与未下载卡片保持同一口径。 */
function cardName(card: PluginCard): string {
  return card.kind === 'installed' ? card.org?.name || card.plugin.name : card.org.name
}

/** 专家分类：已安装专家用插件 categoryId（缺失退回目录预览），未下载专家用 slug + 目录预览；非专家插件不归入专家分类。 */
function cardCategory(card: PluginCard): string | null {
  if (card.kind === 'installed') {
    if (!card.plugin.isExpert) return null
    return expertCategoryFor(card.plugin.pluginId, card.plugin.categoryId ?? card.org?.preview?.categoryId)
  }
  return expertCategoryFor(card.org.slug, card.org.preview?.categoryId)
}

/** 卡片分类展示名（无分类返回空串）。 */
function cardCategoryLabel(card: PluginCard): string {
  const id = cardCategory(card)
  return id ? expertCategoryLabel(id) : ''
}

/** 卡片来源展示名：已安装用插件来源（用户 / 团队 / 内置），未下载企业条目显示「企业」。 */
function cardSourceLabel(card: PluginCard): string {
  return card.kind === 'installed' ? pluginSource(card.plugin) : t('settings.plugins.sourceOrg')
}

/** 置顶只对专家开放（未下载的企业条目都是专家）。 */
function canPinCard(card: PluginCard): boolean {
  return card.kind === 'org' || !!card.plugin.isExpert
}

function isCardPinned(card: PluginCard): boolean {
  return pinned.isPinned(cardSlug(card))
}

function toggleCardPin(card: PluginCard) {
  pinned.togglePin(cardSlug(card))
}

function pinLabel(card: PluginCard): string {
  return isCardPinned(card) ? t('settings.plugins.unpin') : t('settings.plugins.pin')
}

/** 全部卡片（未按搜索 / 分类过滤）：分类计数与推荐区都基于它。 */
const allCards = computed<PluginCard[]>(() => {
  const installed: PluginCard[] = plugins.value.map(p => ({
    kind: 'installed',
    key: p.pluginId,
    plugin: p,
    // 已下载的包可能还是旧版本；目录里有同一条目时，名称/简介与未下载卡片保持同一口径。
    org: orgCatalogPlugins.value.find(o => o.slug === p.pluginId || o.pluginId === p.pluginId)
  }))
  const org: PluginCard[] = orgPlugins.value.map(p => ({
    kind: 'org',
    key: `org:${p.slug}`,
    org: p
  }))
  return [...installed, ...org]
})

const keyword = computed(() => q.value.trim().toLowerCase())

/** 只按关键词过滤（不再按启用状态过滤：专家没有启用/停用，只有已下载 / 未下载）。 */
function matchesKeyword(card: PluginCard): boolean {
  const k = keyword.value
  if (!k) return true
  const text =
    card.kind === 'installed'
      ? `${card.org?.name || card.plugin.name} ${card.org?.description || card.plugin.description} ${card.plugin.pluginId}`
      : `${card.org.name} ${card.org.description ?? ''} ${card.org.slug}`
  return text.toLowerCase().includes(k)
}

function matchesCategory(card: PluginCard): boolean {
  if (selectedCategory.value === 'all') return true
  return cardCategory(card) === selectedCategory.value
}

/** 分类芯片：全部 + 有数量的专家分类（按数量降序）。 */
const categoryChips = computed(() => {
  const counts = new Map<string, number>()
  for (const card of allCards.value) {
    const id = cardCategory(card)
    if (id) counts.set(id, (counts.get(id) ?? 0) + 1)
  }
  const rest = [...counts.entries()]
    .map(([id, count]) => ({ id, label: expertCategoryLabel(id), count }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label, 'zh-CN'))
  return [{ id: 'all', label: t('settings.plugins.categoryAll'), count: allCards.value.length }, ...rest]
})

// 选中分类不再存在（数据刷新 / 专家被删）时回退「全部」。
watch(
  categoryChips,
  chips => {
    if (selectedCategory.value === 'all') return
    if (!chips.some(chip => chip.id === selectedCategory.value)) selectedCategory.value = 'all'
  },
  { immediate: true }
)

/** 分类芯片横向滚动容器：右侧箭头只在分类溢出且未滚到最右时渲染。 */
const categoryScrollRef = ref<HTMLElement | null>(null)
const categoryOverflow = ref(false)
let categoryResizeObserver: ResizeObserver | null = null

function updateCategoryOverflow() {
  const el = categoryScrollRef.value
  if (!el) {
    categoryOverflow.value = false
    return
  }
  const maxScroll = el.scrollWidth - el.clientWidth
  categoryOverflow.value = maxScroll > 1 && el.scrollLeft < maxScroll - 1
}

function scrollCategoriesRight() {
  const el = categoryScrollRef.value
  if (!el) return
  el.scrollBy({ left: Math.max(120, Math.floor(el.clientWidth * 0.6)), behavior: 'smooth' })
}

watch(categoryScrollRef, el => {
  categoryResizeObserver?.disconnect()
  categoryResizeObserver = null
  if (el && typeof ResizeObserver !== 'undefined') {
    categoryResizeObserver = new ResizeObserver(() => updateCategoryOverflow())
    categoryResizeObserver.observe(el)
  }
  void nextTick(updateCategoryOverflow)
})

// 分类数量变化（数据刷新）后重新计算是否需要右箭头。
watch(categoryChips, () => void nextTick(updateCategoryOverflow))

/** 已安装专家与企业未下载专家共用一张列表、同一套卡片样式：置顶优先，其次按名称混排。 */
const unifiedCards = computed<PluginCard[]>(() =>
  allCards.value
    .filter(card => matchesKeyword(card) && matchesCategory(card))
    .sort((a, b) => {
      const aPinned = isCardPinned(a)
      const bPinned = isCardPinned(b)
      if (aPinned !== bPinned) return aPinned ? -1 : 1
      return cardName(a).localeCompare(cardName(b), 'zh-CN')
    })
)

/** 卡片可用于匹配推荐配置的标识：卡片 slug（已安装 pluginId / 未下载 org.slug），
 *  再兼容企业目录 slug 与 pluginId（同一专家下载前后标识可能不同）。 */
function recommendationKeys(card: PluginCard): string[] {
  const keys = new Set<string>([cardSlug(card)])
  if (card.kind === 'installed') {
    if (card.org?.slug) keys.add(card.org.slug)
    if (card.org?.pluginId) keys.add(card.org.pluginId)
  } else {
    if (card.org.pluginId) keys.add(card.org.pluginId)
  }
  return [...keys].filter(Boolean)
}

/** 推荐池：按管理端配置顺序匹配已安装 + 未下载专家（配置几项就展示几项）。 */
const recommendedPool = computed<PluginCard[]>(() => {
  const bySlug = new Map<string, PluginCard>()
  for (const card of allCards.value) {
    for (const key of recommendationKeys(card)) {
      if (!bySlug.has(key)) bySlug.set(key, card)
    }
  }
  const seen = new Set<PluginCard>()
  const out: PluginCard[] = []
  for (const slug of orgRecommendations.experts) {
    const card = bySlug.get(slug)
    if (card && !seen.has(card)) {
      seen.add(card)
      out.push(card)
    }
  }
  return out
})

/** 推荐区只在「无搜索、分类=全部」且池非空时展示。 */
const showRecommended = computed(
  () => !keyword.value && selectedCategory.value === 'all' && recommendedPool.value.length > 0
)

function onPluginCardClick(card: PluginCard) {
  if (card.kind === 'installed') toggleDetails(card.plugin.pluginId)
  else openOrgDetail(card.org)
}

function pluginSource(p: PluginView): string {
  if (p.isUserLevel) return t('settings.plugins.sourceUser')
  if (p.scope === 'server') return t('settings.plugins.sourceServer')
  return t('settings.plugins.sourceWorkspace')
}

function pluginSourceClass(p: PluginView): string {
  if (p.isUserLevel) return 'bg-hover text-muted'
  if (p.scope === 'server') return 'bg-hover text-muted'
  return 'bg-primary/10 text-primary'
}

function pluginPath(p: PluginView): string {
  if (p.scope === 'server') return `server-plugins/${p.pluginId}`
  if (p.isUserLevel) return `~/.pointer/plugins/${p.pluginId}`
  return `.pointer/plugins/${p.pluginId}`
}

/** 能力标签用产品文案，不直接暴露 manifest 字段名。 */
function capabilityLabel(cap: string): string {
  if (cap === 'skills') return t('settings.plugins.capSkills')
  if (cap === 'agents') return t('settings.plugins.capAgents')
  if (cap === 'rules') return t('settings.plugins.capRules')
  if (cap === 'hooks') return t('settings.plugins.capHooks')
  const mcp = /^mcp_servers\((\d+)\)$/.exec(cap)
  if (mcp) return t('settings.plugins.capMcp', { count: Number(mcp[1]) })
  const tools = /^tools\((\d+)\)$/.exec(cap)
  if (tools) return t('settings.plugins.capTools', { count: Number(tools[1]) })
  return cap
}

function expertTagLabel(tag: PluginTag): string {
  const isZh = locale.value.toLowerCase().startsWith('zh')
  return (isZh ? tag.zh || tag.en : tag.en || tag.zh).trim()
}

/** 卡片优先展示专家领域标签；老包没有领域标签时退回能力标签。 */
function cardTags(p: PluginView): string[] {
  const tags = (p.tags ?? []).map(expertTagLabel).filter(Boolean)
  if (tags.length) return tags
  return p.capabilities.map(capabilityLabel)
}

/** 未下载企业专家：目录预览或按需拉回的预览里同样优先展示领域标签。 */
function orgCardTags(org: OrgPluginView): string[] {
  const tags = org.preview?.tags ?? orgPreviews.value[org.slug]?.tags ?? []
  return tags.map(expertTagLabel).filter(Boolean)
}

/** 卡片简介：目录里有同一条目时与未下载卡片同一口径。 */
function cardDescription(card: PluginCard): string {
  return card.kind === 'installed'
    ? card.org?.description || card.plugin.description || t('settings.plugins.noDesc')
    : card.org.description || t('settings.plugins.noDesc')
}

const isDesktop = isTauriRuntime()

/** Desktop import menu: folder + zip. */
const importMenuOpen = ref(false)
const importTriggerRef = ref<HTMLButtonElement | null>(null)
/** 菜单打开时刻：打开瞬间的布局/滚动事件不能把菜单立刻关掉。 */
const importMenuOpenedAt = ref(0)

/** 滚动时关闭菜单（fixed 菜单不跟随滚动，避免漂移/遮挡感）。 */
const onGlobalScroll = () => {
  if (Date.now() - importMenuOpenedAt.value < 300) return
  importMenuOpen.value = false
}

onMounted(() => {
  if (pluginsStore.loaded) void loadPanel(true)
  else void loadPanel()
  void probeExternal()
  document.addEventListener('click', onGlobalClick)
  document.addEventListener('keydown', onGlobalKeydown)
  document.addEventListener('scroll', onGlobalScroll, true)
  // 窗口尺寸变化时重新计算分类是否溢出。
  window.addEventListener('resize', updateCategoryOverflow)
})

onUnmounted(() => {
  document.removeEventListener('click', onGlobalClick)
  document.removeEventListener('keydown', onGlobalKeydown)
  document.removeEventListener('scroll', onGlobalScroll, true)
  window.removeEventListener('resize', updateCategoryOverflow)
  categoryResizeObserver?.disconnect()
  categoryResizeObserver = null
})

function toggleImportMenu() {
  importMenuOpen.value = !importMenuOpen.value
  if (importMenuOpen.value) importMenuOpenedAt.value = Date.now()
}

function closeImportMenu() {
  importMenuOpen.value = false
}

function onGlobalClick(event: MouseEvent) {
  const target = event.target as Element
  if (importMenuOpen.value && !target.closest('.plugin-import-trigger, .plugin-import-panel')) {
    importMenuOpen.value = false
  }
  if (openMenuId.value && !target.closest('.plugin-card-menu-trigger, .plugin-card-menu-panel')) {
    openMenuId.value = ''
  }
}

function onGlobalKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    importMenuOpen.value = false
    openMenuId.value = ''
  }
}

/** 菜单尺寸：宽度自适应内容（w-max），估算高度与防右溢出上限（px）。 */
const IMPORT_MENU_WIDTH = 160
const IMPORT_MENU_HEIGHT = 80

const importMenuStyle = computed(() => {
  const rect = importTriggerRef.value?.getBoundingClientRect()
  if (!rect) return {}
  const gap = 8
  const viewH = window.innerHeight
  const viewW = window.innerWidth
  // 下方空间不足时向上弹出，避免菜单被推出屏幕
  const showBelow = viewH - rect.bottom >= IMPORT_MENU_HEIGHT + gap
  const left = Math.max(gap, Math.min(rect.left, viewW - IMPORT_MENU_WIDTH - gap))
  return showBelow
    ? { top: `${rect.bottom + gap}px`, left: `${left}px` }
    : { bottom: `${viewH - rect.top + gap}px`, left: `${left}px` }
})

/** 打开面板：已加载过则直接复用内存列表，后台静默刷新目录与列表；首次加载才显示 loading。 */
async function loadPanel(silent = false) {
  if (!silent) loading.value = true
  try {
    await pluginsStore.load({ refreshCatalog: true })
  } finally {
    // 目录刷新后再读推荐位（读本地缓存，不联网）。
    void orgRecommendations.load(true)
    if (!silent) loading.value = false
  }
}

async function refresh() {
  loading.value = true
  try {
    await pluginsStore.reload()
  } finally {
    loading.value = false
  }
}

/** 企业未安装插件头像的本地缓存路径（桌面端按需解析；slug → 本地路径）。 */
const orgAvatars = ref<Record<string, string>>({})
/** 正在解析头像的 slug（避免重复请求）。 */
const orgAvatarPending = new Set<string>()
/** 目录里带 avatarUrl 的企业插件：没有头像的条目不发起头像请求，直接回退首字占位。 */
const orgAvatarSlugs = computed<Set<string>>(() => {
  const out = new Set<string>()
  for (const item of orgPlugins.value) {
    if ((item.avatarUrl ?? '').trim()) out.add(item.slug)
  }
  return out
})

/** 桌面端解析企业插件头像：核心层带 Bearer 拉取并缓存，返回本地路径；失败 / 404 不记负缓存。 */
async function resolveOrgAvatar(slug: string) {
  if (isTauriRuntime() === false || !orgAvatarSlugs.value.has(slug) || orgAvatars.value[slug]) return
  if (orgAvatarPending.has(slug)) return
  orgAvatarPending.add(slug)
  try {
    const path = await orgPluginAvatarPath(slug)
    if (path) orgAvatars.value = { ...orgAvatars.value, [slug]: path }
  } catch {
    // 失败回退首字占位；下次打开面板再试。
  } finally {
    orgAvatarPending.delete(slug)
  }
}

/** 企业未安装插件头像地址：目录没头像 → null；桌面端用已解析的本地缓存路径，Web 走本地路由。 */
function orgAvatarFor(p: OrgPluginView): string | null {
  if (!(p.avatarUrl ?? '').trim()) return null
  return orgPluginAvatarSrc(p.slug, orgAvatars.value[p.slug])
}

// 企业插件列表刷新后，为带 avatarUrl 的条目按需解析头像。
watch(
  orgPlugins,
  items => {
    orgAvatars.value = {}
    for (const item of items) void resolveOrgAvatar(item.slug)
  },
  { immediate: true }
)

/** 企业目录专家：点击即召唤；未安装时自动下载安装（按钮显示加载中），完成后直接发起召唤。 */
async function summonOrgExpert(p: OrgPluginView, promptOverride?: string) {
  if (orgInstalling.value) return
  message.value = ''
  try {
    const installed = await pluginsStore.install(p.slug)
    if (!installed) {
      message.value = t('settings.plugins.installFailed', { name: p.name })
      return
    }
    await summonExpert(installed, promptOverride)
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  }
}

/** 探测本机 Claude / Codex 插件来源（新装后主动提示可导入项）。 */
async function probeExternal() {
  probingExternal.value = true
  try {
    external.value = await probeExternalPlugins()
  } catch {
    external.value = null
  } finally {
    probingExternal.value = false
  }
}

async function toggle(p: PluginView) {
  busyId.value = p.pluginId
  message.value = ''
  try {
    if (p.isEnabled) {
      await disablePlugin(p.pluginId)
    } else if (p.status === 'rejected') {
      message.value = t('settings.plugins.verifyFail', { name: p.name })
    } else {
      // needs_reauth / discovered / disabled → 授权并启用
      await enablePlugin(p.pluginId)
    }
    await refresh()
    // 插件启用/禁用会增删技能注册 → 同步技能面板
    await skillsStore.load({ rescan: true }).catch(() => {})
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  } finally {
    busyId.value = ''
  }
}

async function onUninstall(p: PluginView) {
  const ok = window.confirm(t('settings.plugins.uninstallConfirm', { name: p.name }))
  if (!ok) return
  busyId.value = p.pluginId
  message.value = ''
  try {
    await uninstallPlugin(p.pluginId)
    await refresh()
    await skillsStore.load({ rescan: true }).catch(() => {})
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  } finally {
    busyId.value = ''
  }
}

/** 选目录并自动导入：桌面端弹出目录选择器，选中顶层目录后按顺序自动导入全部插件候选。 */
async function pickAndImport() {
  if (!isDesktop) {
    showImport.value = !showImport.value
    return
  }
  try {
    const { open } = await import('@tauri-apps/plugin-dialog')
    const selected = await open({ directory: true, title: t('settings.plugins.pickDirTitle') })
    if (typeof selected === 'string' && selected) {
      await doImport(selected)
    }
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  }
}

/** 桌面端：选择 zip 文件导入（一个 zip 可含单个或多个插件）。 */
async function pickZipAndImport() {
  if (!isDesktop) return
  try {
    const { open } = await import('@tauri-apps/plugin-dialog')
    const selected = await open({
      multiple: false,
      filters: [{ name: t('settings.plugins.zipFilter'), extensions: ['zip'] }],
      title: t('settings.plugins.pickZipTitle')
    })
    if (typeof selected === 'string' && selected) {
      await doImport(selected)
    }
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  }
}

async function onImport() {
  const source = sourcePath.value.trim()
  if (!source) return
  await doImport(source)
}

/** Web 端：隐藏 file input 选择 zip → 上传导入。 */
async function onPickZipFile() {
  zipInput.value?.click()
}

async function onZipFileChange(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file) return
  await doImportZip(file)
}

async function doImportZip(file: File) {
  importing.value = true
  message.value = ''
  try {
    const reports = await importPluginZip(file)
    if (reports.length === 0) {
      message.value = t('settings.plugins.noMetaInFile', { name: file.name })
      return
    }
    const lines = reports.map(formatReportLine)
    message.value = t('settings.plugins.imported', { count: reports.length, lines: lines.join('\n') })
    showImport.value = false
    await refresh()
    await skillsStore.load({ rescan: true }).catch(() => {})
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  } finally {
    importing.value = false
  }
}

function formatReportLine(r: ImportReport): string {
  const converted = r.converted.join('、')
  const skipped = r.skipped.length ? t('settings.plugins.skipped', { items: r.skipped.join('、') }) : ''
  const unmapped = r.unmapped.length ? t('settings.plugins.unmapped', { count: r.unmapped.length }) : ''
  return `「${r.pluginName}」（${r.pluginId}）：${converted}${skipped}${unmapped}`
}

/** Batch import: Pointer → Codex → Claude order. */
async function doImport(source: string) {
  importing.value = true
  message.value = ''
  try {
    const reports = await importPlugin(source)
    if (reports.length === 0) {
      message.value = t('settings.plugins.noMetaInSource', { source })
      return
    }
    const lines = reports.map(formatReportLine)
    message.value = t('settings.plugins.imported', { count: reports.length, lines: lines.join('\n') })
    sourcePath.value = ''
    showImport.value = false
    await refresh()
    await skillsStore.load({ rescan: true }).catch(() => {})
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  } finally {
    importing.value = false
  }
}

/** 一键导入外部探测到的插件来源。 */
async function onImportExternal(sourceId: string) {
  busyId.value = sourceId
  message.value = ''
  try {
    const report = await importExternalPlugin(sourceId)
    message.value = t('settings.plugins.importedOne', { name: report.pluginName, id: report.pluginId, converted: report.converted.join('、') })
    await refresh()
    await probeExternal()
  } catch (err: unknown) {
    message.value = err instanceof Error ? err.message : String(err)
  } finally {
    busyId.value = ''
  }
}

async function dismissExternal() {
  external.value = null
}
</script>

<template>
  <div class="space-y-5">
    <PanelHeader :title="t('settings.plugins.title')" :subtitle="t('settings.plugins.subtitle')">
      <PanelSearch v-model="q" :placeholder="t('settings.plugins.searchPlaceholder')" />
      <button
        v-if="isDesktop"
        ref="importTriggerRef"
        type="button"
        class="plugin-import-trigger inline-flex h-9 shrink-0 items-center gap-1.5 rounded-[10px] bg-[#1677FF] px-3.5 text-[13px] font-medium text-white hover:opacity-90 cursor-pointer transition-opacity disabled:opacity-50"
        :disabled="importing"
        :aria-expanded="importMenuOpen"
        aria-haspopup="menu"
        @click.stop="toggleImportMenu"
      >
        <Plus class="h-4 w-4" aria-hidden="true" />
        {{ t('settings.plugins.importPlugin') }}
        <ChevronDown
          class="h-3.5 w-3.5 transition-transform"
          :class="importMenuOpen ? 'rotate-180' : ''"
          aria-hidden="true"
        />
      </button>
      <button
        v-else
        type="button"
        class="inline-flex h-9 shrink-0 items-center gap-1.5 rounded-[10px] bg-[#1677FF] px-3.5 text-[13px] font-medium text-white hover:opacity-90 cursor-pointer transition-opacity disabled:opacity-50"
        :disabled="importing"
        @click="pickAndImport"
      >
        <Plus class="h-4 w-4" aria-hidden="true" />
        {{ t('settings.plugins.importPlugin') }}
      </button>
      <Teleport to="body">
        <div
          v-if="importMenuOpen && isDesktop"
          class="plugin-import-panel fixed z-[310] w-max min-w-36 rounded-xl border border-border bg-card p-1 shadow-xl"
          :style="importMenuStyle"
          role="menu"
          :aria-label="t('settings.plugins.importPlugin')"
        >
          <button
            type="button"
            role="menuitem"
            class="w-full flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-[13px] text-foreground hover:bg-hover transition-colors cursor-pointer disabled:opacity-50"
            :disabled="importing"
            @click="closeImportMenu(); pickAndImport()"
          >
            <FolderOpen class="h-4 w-4 shrink-0 text-muted" aria-hidden="true" />
            {{ t('settings.plugins.importDir') }}
          </button>
          <button
            type="button"
            role="menuitem"
            class="w-full flex items-center gap-2 rounded-lg px-2 py-1.5 text-left text-[13px] text-foreground hover:bg-hover transition-colors cursor-pointer disabled:opacity-50"
            :disabled="importing"
            @click="closeImportMenu(); pickZipAndImport()"
          >
            <FileArchive class="h-4 w-4 shrink-0 text-muted" aria-hidden="true" />
            {{ t('settings.plugins.importZip') }}
          </button>
        </div>
      </Teleport>
    </PanelHeader>

    <div v-if="message" class="rounded-xl border border-border bg-accent-muted/50 px-3 py-2 text-sm text-foreground whitespace-pre-line">
      {{ message }}
    </div>

    <!-- 外部插件探测横幅（新装后主动提示） -->
    <div
      v-if="external && external.total > 0"
      class="rounded-2xl border border-border bg-accent-muted/30 p-4"
    >
      <div class="flex items-start justify-between gap-3">
        <div class="flex items-center gap-2">
          <Download class="h-4 w-4 text-accent" aria-hidden="true" />
          <p class="text-sm font-medium text-foreground">
            {{ t('settings.plugins.externalBanner', { count: external.total }) }}
          </p>
        </div>
        <button
          type="button"
          class="text-xs text-muted hover:text-foreground cursor-pointer"
          @click="dismissExternal"
        >
          {{ t('settings.plugins.ignore') }}
        </button>
      </div>
      <div class="mt-3 space-y-2">
        <div
          v-for="src in external.sources"
          :key="src.id"
          class="flex items-center justify-between gap-3 rounded-xl border border-border bg-card px-3 py-2"
        >
          <div class="min-w-0">
            <p class="truncate text-sm text-foreground">{{ src.pluginName }} <span class="text-muted">v{{ src.pluginVersion }}</span></p>
            <p class="truncate text-xs text-muted">{{ src.path }}</p>
            <p v-if="src.description" class="truncate text-xs text-muted">{{ src.description }}</p>
          </div>
          <button
            type="button"
            class="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-lg bg-accent px-3 text-xs font-medium text-accent-foreground hover:opacity-90 cursor-pointer transition-opacity disabled:opacity-50"
            :disabled="busyId === src.id"
            @click="onImportExternal(src.id)"
          >
            <Download class="h-3.5 w-3.5" aria-hidden="true" />
            {{ busyId === src.id ? t('settings.plugins.importing') : t('settings.plugins.import') }}
          </button>
        </div>
      </div>
    </div>
    <div v-else-if="probingExternal" class="text-xs text-muted">{{ t('settings.plugins.probing') }}</div>

    <!-- Web 端路径/zip 导入降级 -->
    <div v-if="showImport && !isDesktop" class="rounded-2xl border border-border panel p-5">
      <p class="mb-2 text-xs font-medium uppercase tracking-wide text-muted">{{ t('settings.plugins.importWebTitle') }}</p>
      <div class="flex flex-col gap-2 sm:flex-row">
        <input
          v-model="sourcePath"
          type="text"
          :placeholder="t('settings.plugins.pathPlaceholder')"
          class="h-9 flex-1 rounded-lg border border-border bg-card px-3 text-sm text-foreground outline-none focus:border-accent"
          @keyup.enter="onImport"
        />
        <button
          type="button"
          class="h-9 shrink-0 rounded-lg bg-accent px-4 text-sm font-medium text-accent-foreground hover:opacity-90 cursor-pointer transition-opacity disabled:opacity-50"
          :disabled="importing || !sourcePath.trim()"
          @click="onImport"
        >
          <span class="inline-flex items-center gap-1.5">
            <Upload class="h-3.5 w-3.5" aria-hidden="true" />
            {{ importing ? t('settings.plugins.importing') : t('settings.plugins.import') }}
          </span>
        </button>
        <button
          type="button"
          class="h-9 shrink-0 rounded-lg border border-border bg-card px-4 text-sm text-foreground hover:bg-hover cursor-pointer transition-opacity disabled:opacity-50"
          :disabled="importing"
          @click="onPickZipFile"
        >
          <span class="inline-flex items-center gap-1.5">
            <Upload class="h-3.5 w-3.5 text-accent" aria-hidden="true" />
            {{ importing ? t('settings.plugins.importing') : t('settings.plugins.uploadZip') }}
          </span>
        </button>
        <input ref="zipInput" type="file" accept=".zip,application/zip" class="hidden" @change="onZipFileChange" />
      </div>
    </div>

    <!-- 分类芯片（替代原状态页签）：全部 + 有数量的专家分类，横向滚动。 -->
    <div v-if="allCards.length" class="relative flex items-center gap-2" data-expert-category-bar>
      <div
        ref="categoryScrollRef"
        class="scrollbar-hide flex min-w-0 flex-1 items-center gap-2 overflow-x-auto"
        :class="categoryOverflow ? 'pr-9' : ''"
        data-category-scroll
        @scroll.passive="updateCategoryOverflow"
      >
        <button
          v-for="chip in categoryChips"
          :key="chip.id"
          type="button"
          class="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full px-3 text-[12.5px] font-medium transition-colors cursor-pointer"
          :class="selectedCategory === chip.id
            ? 'bg-[#1677FF] text-white'
            : 'bg-[hsl(var(--code-bg))] text-muted hover:text-foreground'"
          :aria-pressed="selectedCategory === chip.id"
          :data-category-chip="chip.id"
          @click="selectedCategory = chip.id"
        >
          <span>{{ chip.label }}</span>
          <span class="tabular-nums text-[11.5px] opacity-70">{{ chip.count }}</span>
        </button>
      </div>
      <!-- 右侧渐隐遮罩：盖住箭头后方透出的分类芯片（纯背景覆盖箭头 32px 区域，再向左渐隐），不拦截滚动/点击。 -->
      <div
        v-if="categoryOverflow"
        class="pointer-events-none absolute inset-y-0 right-0 w-16 bg-gradient-to-l from-background via-background to-transparent"
        aria-hidden="true"
        data-category-overflow-mask
      ></div>
      <button
        v-if="categoryOverflow"
        type="button"
        class="absolute right-0 top-0 z-10 inline-flex h-8 w-8 items-center justify-center rounded-full bg-[hsl(var(--code-bg))] text-muted shadow-sm transition-colors hover:text-foreground cursor-pointer"
        data-category-overflow
        :aria-label="t('settings.plugins.moreCategories')"
        :title="t('settings.plugins.moreCategories')"
        @click="scrollCategoriesRight"
      >
        <ChevronRight class="h-4 w-4 translate-x-1" aria-hidden="true" />
      </button>
    </div>

    <!-- 推荐专家：仅无搜索 / 分类=全部时展示；按管理端配置顺序展示全部推荐卡。 -->
    <div v-if="showRecommended" class="space-y-3" data-recommended-experts>
      <div class="flex items-center justify-between gap-3">
        <h3 class="text-[13px] font-semibold text-foreground">{{ t('settings.plugins.recommendedTitle') }}</h3>
      </div>
      <div class="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
        <div
          v-for="card in recommendedPool"
          :key="`recommended:${card.key}`"
          :data-recommended-plugin-card="cardSlug(card)"
          :data-pinned="isCardPinned(card) ? 'true' : undefined"
          class="group relative flex cursor-pointer items-start gap-3 rounded-2xl border bg-card p-4 transition-colors hover:bg-hover/20"
          :class="isCardPinned(card) ? 'border-[#1677FF]/40 bg-[#F5F9FF]' : 'border-border'"
          @click="onPluginCardClick(card)"
        >
          <template v-if="card.kind === 'installed'">
              <img
                v-if="expertAvatarSrc(card.plugin.pluginId, card.plugin.avatar)"
                :src="expertAvatarSrc(card.plugin.pluginId, card.plugin.avatar)!"
                alt=""
                class="h-9 w-9 shrink-0 rounded-full object-cover"
                draggable="false"
                aria-hidden="true"
              />
              <span
                v-else
                class="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
                aria-hidden="true"
              >
                <Sparkles class="h-4 w-4" />
              </span>
            </template>
            <template v-else>
              <img
                v-if="orgAvatarFor(card.org)"
                :src="orgAvatarFor(card.org)!"
                alt=""
                class="h-9 w-9 shrink-0 rounded-full object-cover"
                draggable="false"
                aria-hidden="true"
              />
              <span
                v-else
                class="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
                aria-hidden="true"
              >
                <Sparkles class="h-4 w-4" />
              </span>
            </template>
          <div class="min-w-0 flex-1">
            <div class="flex min-w-0 items-center justify-between gap-2 pr-6">
              <h4 class="truncate text-[15px] font-semibold leading-5 text-foreground">{{ cardName(card) }}</h4>
              <span
                class="inline-flex h-[18px] shrink-0 items-center rounded-[9px] bg-[#FFF4E5] px-1.5 text-[10px] font-medium text-[#B45309]"
              >
                {{ t('settings.plugins.recommendedBadge') }}
              </span>
            </div>
            <p
              v-if="cardCategoryLabel(card)"
              class="mt-0.5 truncate text-[11.5px] leading-4 text-[#1677FF]"
            >
              {{ cardCategoryLabel(card) }}
            </p>
            <p class="mt-1.5 line-clamp-2 text-[11.5px] leading-4 text-[#6B6B76]">
              {{ cardDescription(card) }}
            </p>
            <div class="mt-1.5 flex items-center justify-end">
              <button
                type="button"
                class="inline-flex shrink-0 items-center gap-0.5 text-[11px] font-medium text-[#6B6B76] cursor-pointer transition-opacity hover:opacity-80"
                @click.stop="onPluginCardClick(card)"
              >
                {{ t('settings.plugins.view') }} →
              </button>
            </div>
          </div>
          <button
            v-if="canPinCard(card)"
            type="button"
            class="absolute right-3 top-3 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-lg transition-colors cursor-pointer"
            :class="isCardPinned(card)
              ? 'text-[#1677FF] opacity-100'
              : 'text-muted opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-hover hover:text-foreground'"
            :aria-label="pinLabel(card)"
            :aria-pressed="isCardPinned(card)"
            :title="pinLabel(card)"
            :data-pin-button="cardSlug(card)"
            @click.stop="toggleCardPin(card)"
          >
            <Pin class="h-4 w-4" :class="isCardPinned(card) ? 'fill-current' : ''" aria-hidden="true" />
          </button>
        </div>
      </div>
    </div>

    <!-- 列表分区标题：左侧「全部专家」，右侧置顶排序说明 -->
    <div
      v-if="allCards.length"
      class="flex items-center justify-between gap-3"
      data-experts-list-header
    >
      <h3 class="text-[13px] font-semibold text-foreground">{{ t('settings.plugins.allTitle') }}</h3>
      <span class="text-[12px] text-muted">{{ t('settings.plugins.pinnedFirst') }}</span>
    </div>

    <div
      v-if="loading && plugins.length === 0 && orgPlugins.length === 0"
      class="py-8 text-center text-sm text-muted"
    >
      {{ t('settings.automation.loading') }}
    </div>

    <div
      v-if="plugins.length === 0 && !orgPlugins.length"
      class="rounded-2xl border border-dashed border-border py-10 text-center text-sm text-muted"
    >
      {{ t('settings.plugins.empty') }} <code class="rounded bg-[hsl(var(--code-bg))] px-1.5 py-0.5 text-xs">~/.pointer/plugins</code>。
    </div>

    <!-- 已下载与未下载专家共用同一张卡片、同一套网格和同一个「召唤」动作：
         未下载卡片点击召唤后自动下载安装，完成后直接进入对话。 -->
    <div v-if="unifiedCards.length" class="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
      <div
        v-for="card in unifiedCards"
        :key="card.key"
        :data-plugin-card="card.kind === 'installed' ? card.plugin.pluginId : undefined"
        :data-org-plugin-card="card.kind === 'org' ? card.org.slug : undefined"
        :data-pinned="isCardPinned(card) ? 'true' : undefined"
        class="group relative flex cursor-pointer flex-col rounded-2xl border bg-card p-4 transition-colors hover:bg-hover/20"
        :class="
          (card.kind === 'installed' ? expandedId === card.plugin.pluginId : expandedOrgSlug === card.org.slug)
            ? 'border-primary/40'
            : isCardPinned(card)
              ? 'border-[#1677FF]/40 bg-[#F5F9FF]'
              : 'border-border'
        "
        @click="onPluginCardClick(card)"
      >
        <div class="flex items-center gap-3">
          <template v-if="card.kind === 'installed'">
            <img
              v-if="expertAvatarSrc(card.plugin.pluginId, card.plugin.avatar)"
              :src="expertAvatarSrc(card.plugin.pluginId, card.plugin.avatar)!"
              alt=""
              class="h-9 w-9 shrink-0 rounded-full object-cover"
              draggable="false"
              aria-hidden="true"
            />
            <span
              v-else
              class="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
              aria-hidden="true"
            >
              <Sparkles class="h-4 w-4" />
            </span>
          </template>
          <template v-else>
            <img
              v-if="orgAvatarFor(card.org)"
              :src="orgAvatarFor(card.org)!"
              alt=""
              class="h-9 w-9 shrink-0 rounded-full object-cover"
              draggable="false"
              aria-hidden="true"
            />
            <span
              v-else
              class="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
              aria-hidden="true"
            >
              <Sparkles class="h-4 w-4" />
            </span>
          </template>
          <div class="min-w-0 flex-1">
            <div class="flex min-w-0 items-center gap-1.5">
              <h4 class="truncate text-[15px] font-semibold leading-5 text-foreground">
                {{ card.kind === 'installed' ? card.org?.name || card.plugin.name : card.org.name }}
              </h4>
              <span
                v-if="isCardPinned(card)"
                class="inline-flex shrink-0 items-center rounded-md bg-[#E8F1FF] px-1.5 py-0.5 text-[10px] font-medium leading-3 text-[#1677FF]"
              >
                {{ t('settings.plugins.pinnedTag') }}
              </span>
            </div>
            <p v-if="cardCategoryLabel(card)" class="mt-1 truncate text-[11.5px] leading-4">
              <span class="text-[#1677FF]">{{ cardCategoryLabel(card) }}</span>
              <span class="text-muted"> · {{ cardSourceLabel(card) }}</span>
            </p>
            <template v-else-if="card.kind === 'installed'">
              <span
                v-if="!card.plugin.isUserLevel"
                class="mt-1 inline-flex rounded px-1 py-0.5 text-[10px] font-medium"
                :class="pluginSourceClass(card.plugin)"
              >
                {{ pluginSource(card.plugin) }}
              </span>
            </template>
          </div>
          <div class="flex shrink-0 items-center gap-1">
            <template v-if="card.kind === 'installed'">
              <button
                v-if="card.plugin.isExpert"
                type="button"
                class="inline-flex h-7 shrink-0 items-center gap-1 rounded-lg bg-primary/10 px-2.5 text-[11.5px] font-medium text-primary opacity-0 pointer-events-none transition-[opacity,background-color] hover:bg-primary/15 group-hover:opacity-100 group-hover:pointer-events-auto group-focus-within:opacity-100 group-focus-within:pointer-events-auto focus-visible:opacity-100 focus-visible:pointer-events-auto cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
                :disabled="busyId === card.plugin.pluginId || card.plugin.status === 'rejected' || card.plugin.scope === 'server'"
                @click.stop="summonExpert(card.plugin)"
              >
                {{ t('common.summon') }}
              </button>
              <button
                v-if="canPinCard(card)"
                type="button"
                class="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md transition-colors cursor-pointer"
                :class="isCardPinned(card)
                  ? 'text-[#1677FF] opacity-100'
                  : 'text-muted opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-hover hover:text-foreground'"
                :aria-label="pinLabel(card)"
                :aria-pressed="isCardPinned(card)"
                :title="pinLabel(card)"
                :data-pin-button="cardSlug(card)"
                @click.stop="toggleCardPin(card)"
              >
                <Pin class="h-3.5 w-3.5" :class="isCardPinned(card) ? 'fill-current' : ''" aria-hidden="true" />
              </button>
              <button
                type="button"
                class="plugin-card-menu-trigger inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-foreground cursor-pointer"
                :aria-expanded="openMenuId === card.plugin.pluginId"
                :aria-label="t('common.more')"
                :title="t('common.more')"
                @click.stop="toggleCardMenu(card.plugin.pluginId)"
              >
                <MoreHorizontal class="h-4 w-4" aria-hidden="true" />
              </button>
            </template>
            <template v-else>
              <button
                type="button"
                class="inline-flex h-7 shrink-0 items-center gap-1 rounded-lg bg-primary/10 px-2.5 text-[11.5px] font-medium text-primary opacity-0 pointer-events-none transition-[opacity,background-color] hover:bg-primary/15 group-hover:opacity-100 group-hover:pointer-events-auto group-focus-within:opacity-100 group-focus-within:pointer-events-auto focus-visible:opacity-100 focus-visible:pointer-events-auto cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
                :class="orgInstalling === card.org.slug ? 'opacity-100 pointer-events-auto' : ''"
                :disabled="!!orgInstalling"
                @click.stop="summonOrgExpert(card.org)"
              >
                <Loader2
                  v-if="orgInstalling === card.org.slug"
                  class="h-3 w-3 animate-spin"
                  aria-hidden="true"
                />
                {{ orgInstalling === card.org.slug ? t('common.loading') : t('common.summon') }}
              </button>
              <button
                v-if="canPinCard(card)"
                type="button"
                class="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md transition-colors cursor-pointer"
                :class="isCardPinned(card)
                  ? 'text-[#1677FF] opacity-100'
                  : 'text-muted opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-hover hover:text-foreground'"
                :aria-label="pinLabel(card)"
                :aria-pressed="isCardPinned(card)"
                :title="pinLabel(card)"
                :data-pin-button="cardSlug(card)"
                @click.stop="toggleCardPin(card)"
              >
                <Pin class="h-3.5 w-3.5" :class="isCardPinned(card) ? 'fill-current' : ''" aria-hidden="true" />
              </button>
              <button
                type="button"
                class="plugin-card-menu-trigger inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-foreground cursor-pointer"
                :aria-expanded="openMenuId === orgMenuKey(card.org)"
                :aria-label="t('common.more')"
                :title="t('common.more')"
                @click.stop="toggleCardMenu(orgMenuKey(card.org))"
              >
                <MoreHorizontal class="h-4 w-4" aria-hidden="true" />
              </button>
            </template>
          </div>
        </div>

        <div
          v-if="card.kind === 'installed' && openMenuId === card.plugin.pluginId"
          class="plugin-card-menu-panel absolute right-3 top-11 z-30 w-36 rounded-xl border border-border bg-card p-1 shadow-xl"
          @click.stop
        >
          <button
            type="button"
            class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
            @click="toggleDetails(card.plugin.pluginId)"
          >
            {{ t('settings.plugins.details') }}
          </button>
          <button
            v-if="canPinCard(card)"
            type="button"
            class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
            @click="toggleCardPin(card); openMenuId = ''"
          >
            {{ pinLabel(card) }}
          </button>
          <button
            v-if="!card.plugin.isExpert"
            type="button"
            class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
            @click="toggle(card.plugin); openMenuId = ''"
          >
            {{ card.plugin.isEnabled ? t('common.disable') : t('common.enable') }}
          </button>
          <button
            type="button"
            class="flex w-full items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-left text-xs text-danger transition-colors hover:bg-danger/10 cursor-pointer disabled:opacity-50"
            :disabled="busyId === card.plugin.pluginId || card.plugin.scope === 'server'"
            @click="onUninstall(card.plugin); openMenuId = ''"
          >
            {{ t('settings.plugins.uninstall') }}
          </button>
        </div>

        <div
          v-if="card.kind === 'org' && openMenuId === orgMenuKey(card.org)"
          class="plugin-card-menu-panel absolute right-3 top-11 z-30 w-36 rounded-xl border border-border bg-card p-1 shadow-xl"
          @click.stop
        >
          <button
            type="button"
            class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
            @click="openOrgDetail(card.org)"
          >
            {{ t('settings.plugins.details') }}
          </button>
          <button
            v-if="canPinCard(card)"
            type="button"
            class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
            @click="toggleCardPin(card); openMenuId = ''"
          >
            {{ pinLabel(card) }}
          </button>
        </div>

        <p class="mt-2.5 line-clamp-2 min-h-[36px] text-[12.5px] leading-[18px] text-muted">
          {{
            card.kind === 'installed'
              ? card.org?.description || card.plugin.description || t('settings.plugins.noDesc')
              : card.org.description || t('settings.plugins.noDesc')
          }}
        </p>
        <div class="mt-2 flex min-h-[22px] flex-wrap gap-1.5">
          <template v-if="card.kind === 'installed'">
            <span
              v-for="tag in cardTags(card.plugin)"
              :key="tag"
              class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted"
            >
              {{ tag }}
            </span>
            <span v-if="!cardTags(card.plugin).length" class="text-[10.5px] text-muted">
              {{ t('settings.plugins.noCapabilities') }}
            </span>
          </template>
          <template v-else>
            <template v-if="orgCardTags(card.org).length">
              <span
                v-for="tag in orgCardTags(card.org)"
                :key="tag"
                class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted"
              >
                {{ tag }}
              </span>
            </template>
            <template v-else>
              <span class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted">
                v{{ card.org.version }}
              </span>
              <span class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted">
                {{ (card.org.sizeBytes / 1024 / 1024).toFixed(1) }} MB
              </span>
            </template>
          </template>
        </div>
      </div>
    </div>

    <div
      v-if="!unifiedCards.length && (plugins.length || orgPlugins.length)"
      class="py-10 text-center text-sm text-muted"
    >
      {{ t('settings.plugins.noMatch') }}
    </div>

    <Teleport to="body">
      <div
        v-if="detailPlugin"
        class="fixed inset-0 z-[80] flex items-center justify-center bg-black/50 p-4"
        @click.self="expandedId = ''"
      >
        <div class="max-h-[82vh] w-full max-w-[520px] overflow-y-auto rounded-2xl border border-border bg-card shadow-2xl">
          <div class="flex items-start gap-4 p-6 pb-4">
            <img
              v-if="expertAvatarSrc(detailPlugin.pluginId, detailPlugin.avatar)"
              :src="expertAvatarSrc(detailPlugin.pluginId, detailPlugin.avatar)!"
              alt=""
              class="h-14 w-14 shrink-0 rounded-full object-cover"
              draggable="false"
              aria-hidden="true"
            />
            <span
              v-else
              class="flex h-14 w-14 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
              aria-hidden="true"
            >
              <Sparkles class="h-6 w-6" />
            </span>
            <div class="min-w-0 flex-1">
              <h3 class="truncate text-[18px] font-semibold leading-6 text-foreground">{{ detailPluginOrg?.name || detailPlugin.name }}</h3>
              <div class="mt-1.5 flex flex-wrap items-center gap-2 text-[11.5px] text-muted">
                <span
                  v-if="!detailPlugin.isUserLevel"
                  class="inline-flex rounded px-1.5 py-0.5 text-[10.5px] font-medium"
                  :class="pluginSourceClass(detailPlugin)"
                >
                  {{ pluginSource(detailPlugin) }}
                </span>
                <span class="tabular-nums">v{{ detailPlugin.version }}</span>
                <span
                  v-if="!detailPlugin.isExpert"
                  class="rounded-full px-2 py-0.5 font-medium"
                  :class="detailPlugin.isEnabled ? 'bg-accent-muted text-accent' : 'bg-hover text-muted'"
                >
                  {{ STATUS_LABEL[detailPlugin.status] ?? detailPlugin.status }}
                </span>
              </div>
            </div>
            <div class="flex shrink-0 items-center gap-1.5">
              <button
                v-if="detailPlugin.isExpert"
                type="button"
                class="inline-flex h-8 items-center rounded-lg bg-foreground px-3 text-[12px] font-medium text-background transition-opacity hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
                :disabled="busyId === detailPlugin.pluginId || detailPlugin.status === 'rejected' || detailPlugin.scope === 'server'"
                @click="summonExpert(detailPlugin)"
              >
                {{
                  detailPlugin.status === 'rejected' || detailPlugin.scope === 'server'
                    ? t('settings.plugins.cannotEnable')
                    : t('common.summon')
                }}
              </button>
              <button
                type="button"
                class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-muted transition-colors hover:bg-hover hover:text-foreground cursor-pointer"
                :aria-label="t('common.close')"
                @click="expandedId = ''"
              >
                <X class="h-4 w-4" aria-hidden="true" />
              </button>
            </div>
          </div>

          <div class="px-6">
            <p class="text-[13px] leading-5 text-muted">
              {{ detailPluginOrg?.description || detailPlugin.description || t('settings.plugins.noDesc') }}
            </p>
            <div class="mt-3 flex flex-wrap gap-1.5">
              <span
                v-for="tag in cardTags(detailPlugin)"
                :key="tag"
                class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted"
              >
                {{ tag }}
              </span>
            </div>

            <div v-if="detailPlugin.isExpert && detailQuickPrompts.length" class="mt-4">
              <div class="text-[12px] font-medium text-foreground">{{ t('settings.plugins.tryAsking') }}</div>
              <div class="mt-2 space-y-1.5">
                <button
                  v-for="(prompt, idx) in detailQuickPrompts"
                  :key="idx"
                  type="button"
                  class="flex w-full items-center justify-between gap-2 rounded-xl bg-hover/60 px-3 py-2 text-left text-[12.5px] leading-5 text-foreground transition-colors hover:bg-hover cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
                  :disabled="busyId === detailPlugin.pluginId || detailPlugin.status === 'rejected' || detailPlugin.scope === 'server'"
                  @click="summonExpert(detailPlugin, prompt)"
                >
                  <span class="min-w-0 flex-1">{{ prompt }}</span>
                  <ChevronRight class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
                </button>
              </div>
            </div>

            <div v-if="detailPlugin.isExpert && detailPluginSkills.length" class="mt-4">
              <div class="flex items-center gap-1.5 text-[12px] font-medium text-foreground">
                <span>{{ t('settings.plugins.includedSkills') }}</span>
                <span class="text-[11px] font-normal tabular-nums text-muted">{{ detailPluginSkills.length }}</span>
              </div>
              <div class="auto-hide-scrollbar mt-2 max-h-[220px] space-y-1.5 overflow-y-auto pr-1" @scroll.passive="showScrollbarWhileScrolling">
                <div
                  v-for="skill in detailPluginSkills"
                  :key="skill.id"
                  class="flex items-center gap-2.5 rounded-xl bg-hover/50 px-3 py-2"
                >
                  <PanelGlyph :name="skill.name || skill.id" :seed="skill.id" size="sm" />
                  <div class="min-w-0 flex-1">
                    <div class="truncate text-[12.5px] font-medium leading-4 text-foreground">{{ skill.name || skill.id }}</div>
                    <p v-if="skill.description" class="mt-0.5 truncate text-[11px] leading-4 text-muted">
                      {{ skill.description }}
                    </p>
                  </div>
                </div>
              </div>
            </div>

            <div class="mt-4 rounded-xl border border-border bg-[hsl(var(--code-bg))]/40 p-3 text-[11px] text-muted">
              <div class="flex flex-wrap items-center gap-2">
                <span class="font-mono">{{ detailPlugin.pluginId }}</span>
                <span v-if="!detailPlugin.isUserLevel" class="rounded-full bg-[hsl(var(--code-bg))] px-2 py-0.5">
                  {{ detailPlugin.scope === 'server' ? t('settings.plugins.serverScope') : t('workspace.title') }}
                </span>
              </div>
              <p v-if="detailPlugin.statusReason" class="mt-2 text-danger">{{ detailPlugin.statusReason }}</p>
              <p class="mt-2">
                {{ t('settings.plugins.location') }}
                <code class="rounded bg-[hsl(var(--code-bg))] px-1 py-0.5">{{ pluginPath(detailPlugin) }}</code>
                · {{ detailPlugin.isAuthorized ? t('settings.plugins.authYes') : t('settings.plugins.authNo') }}
              </p>
            </div>
          </div>

          <div class="mt-4 flex items-center justify-end gap-2 border-t border-border p-4">
            <button
              type="button"
              class="inline-flex h-9 items-center gap-1.5 rounded-lg border border-border bg-card px-3 text-xs text-foreground hover:bg-danger/10 hover:text-danger cursor-pointer transition-colors disabled:opacity-50"
              :disabled="busyId === detailPlugin.pluginId || detailPlugin.scope === 'server'"
              @click="onUninstall(detailPlugin)"
            >
              <Trash2 class="h-3.5 w-3.5" aria-hidden="true" />
              {{ t('settings.plugins.uninstall') }}
            </button>
            <button
              v-if="!detailPlugin.isExpert"
              type="button"
              class="inline-flex h-9 items-center rounded-lg bg-foreground px-4 text-[13px] font-medium text-background transition-opacity hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
              :disabled="busyId === detailPlugin.pluginId || detailPlugin.status === 'rejected' || detailPlugin.scope === 'server'"
              @click="toggle(detailPlugin)"
            >
              {{ detailPlugin.isEnabled ? t('common.disable') : t('common.enable') }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <Teleport to="body">
      <div
        v-if="detailOrg"
        class="fixed inset-0 z-[80] flex items-center justify-center bg-black/50 p-4"
        @click.self="expandedOrgSlug = ''"
      >
        <div class="max-h-[82vh] w-full max-w-[520px] overflow-y-auto rounded-2xl border border-border bg-card shadow-2xl">
          <div class="flex items-start gap-4 p-6 pb-4">
            <img
              v-if="orgAvatarFor(detailOrg)"
              :src="orgAvatarFor(detailOrg)!"
              alt=""
              class="h-14 w-14 shrink-0 rounded-full object-cover"
              draggable="false"
              aria-hidden="true"
            />
            <span
              v-else
              class="flex h-14 w-14 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
              aria-hidden="true"
            >
              <Sparkles class="h-6 w-6" />
            </span>
            <div class="min-w-0 flex-1">
              <h3 class="truncate text-[18px] font-semibold leading-6 text-foreground">{{ detailOrg.name }}</h3>
              <div class="mt-1.5 flex flex-wrap items-center gap-2 text-[11.5px] text-muted">
                <span class="tabular-nums">v{{ detailOrg.version }}</span>
                <span>{{ (detailOrg.sizeBytes / 1024 / 1024).toFixed(1) }} MB</span>
              </div>
            </div>
            <div class="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                class="inline-flex h-8 items-center gap-1.5 rounded-lg bg-foreground px-3 text-[12px] font-medium text-background transition-opacity hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
                :disabled="!!orgInstalling"
                @click="summonOrgExpert(detailOrg)"
              >
                <Loader2
                  v-if="orgInstalling === detailOrg.slug"
                  class="h-3.5 w-3.5 animate-spin"
                  aria-hidden="true"
                />
                {{ orgInstalling === detailOrg.slug ? t('common.loading') : t('common.summon') }}
              </button>
              <button
                type="button"
                class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-muted transition-colors hover:bg-hover hover:text-foreground cursor-pointer"
                :aria-label="t('common.close')"
                @click="expandedOrgSlug = ''"
              >
                <X class="h-4 w-4" aria-hidden="true" />
              </button>
            </div>
          </div>

          <div class="px-6">
            <p class="text-[13px] leading-5 text-muted">
              {{ detailOrgPreview?.description || detailOrg.description || t('settings.plugins.noDesc') }}
            </p>
            <div v-if="(detailOrgPreview?.tags ?? []).length" class="mt-3 flex flex-wrap gap-1.5">
              <span
                v-for="tag in (detailOrgPreview?.tags ?? []).map(expertTagLabel).filter(Boolean)"
                :key="tag"
                class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted"
              >
                {{ tag }}
              </span>
            </div>
            <div
              v-if="orgPreviewLoading === detailOrg.slug"
              class="mt-4 flex items-center gap-2 text-[12px] text-muted"
            >
              <Loader2 class="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
              <span>{{ t('common.loading') }}</span>
            </div>
            <p
              v-else-if="orgPreviewErrors[detailOrg.slug]"
              class="mt-4 text-[12px] text-danger"
            >
              {{ t('settings.plugins.detailLoadFailed') }}
            </p>

            <div v-if="detailOrgQuickPrompts.length" class="mt-4">
              <div class="text-[12px] font-medium text-foreground">{{ t('settings.plugins.tryAsking') }}</div>
              <div class="mt-2 space-y-1.5">
                <button
                  v-for="(prompt, idx) in detailOrgQuickPrompts"
                  :key="idx"
                  type="button"
                  class="flex w-full items-center justify-between gap-2 rounded-xl bg-hover/60 px-3 py-2 text-left text-[12.5px] leading-5 text-foreground transition-colors hover:bg-hover cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
                  :disabled="!!orgInstalling"
                  @click="summonOrgExpert(detailOrg, prompt)"
                >
                  <span class="min-w-0 flex-1">{{ prompt }}</span>
                  <ChevronRight class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
                </button>
              </div>
            </div>

            <div v-if="detailOrgSkills.length" class="mt-4">
              <div class="flex items-center gap-1.5 text-[12px] font-medium text-foreground">
                <span>{{ t('settings.plugins.includedSkills') }}</span>
                <span class="text-[11px] font-normal tabular-nums text-muted">{{ detailOrgSkills.length }}</span>
              </div>
              <div class="auto-hide-scrollbar mt-2 max-h-[220px] space-y-1.5 overflow-y-auto pr-1" @scroll.passive="showScrollbarWhileScrolling">
                <div
                  v-for="skill in detailOrgSkills"
                  :key="skill.id"
                  class="flex items-center gap-2.5 rounded-xl bg-hover/50 px-3 py-2"
                >
                  <PanelGlyph :name="skill.name || skill.id" :seed="skill.id" size="sm" />
                  <div class="min-w-0 flex-1">
                    <div class="truncate text-[12.5px] font-medium leading-4 text-foreground">{{ skill.name || skill.id }}</div>
                    <p v-if="skill.description" class="mt-0.5 truncate text-[11px] leading-4 text-muted">
                      {{ skill.description }}
                    </p>
                  </div>
                </div>
              </div>
            </div>

            <div class="mt-4 rounded-xl border border-border bg-[hsl(var(--code-bg))]/40 p-3 text-[11px] text-muted">
              <div class="flex flex-wrap items-center gap-2">
                <span class="font-mono">{{ detailOrg.slug }}</span>
              </div>
            </div>
          </div>
        </div>
      </div>
    </Teleport>
  </div>
</template>
