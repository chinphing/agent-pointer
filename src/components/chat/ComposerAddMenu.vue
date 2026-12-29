<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch, type Component } from 'vue'
import { useI18n } from 'vue-i18n'
import { Cable, Check, ChevronRight, Loader2, Paperclip, Search, Sparkles, UserRound, Zap } from 'lucide-vue-next'
import PanelGlyph from '../settings/PanelGlyph.vue'
import {
  SUMMON_PAGE_SIZE,
  buildSummonEntries,
  filterSummonItems,
  nextSummonVisibleCount,
  paginateSummonItems,
  sortSummonEntriesByRecent,
  type SummonEntry,
  type SummonItem,
  type SummonItemKind,
  type SummonUsage
} from '../../lib/summonCatalog'
import {
  connectorAvatarSrc,
  connectorMarketAvatarSrc,
  expertAvatarSrc,
  orgPluginAvatarSrc,
  skillAvatarSrc,
  skillOrgAvatarSrc
} from '../../lib/summonAvatars'
import { connectorMarketAvatarPath } from '../../lib/api'
import { isTauriRuntime } from '../../lib/runtime'
import {
  buildConnectorEntries,
  connectorNeedsAuth,
  connectorToggleAction,
  isConnectorConnected,
  isMarketOnlyConnector
} from '../../lib/connectorAddMenu'
import type { ConnectorView } from '../../types/connector'
import type { ConnectorAuthPhase } from '../../lib/connectorAddMenuAuth'
import type { PerformanceMode } from '../../types/chat'
import {
  addMenuAnchorStyle,
  addMenuMaxHeight,
  addMenuSpaces,
  chooseMenuDirection,
  preferredMenuDirection,
  type MenuDirection,
  type MenuPlacement
} from '../../lib/composerAddMenuLayout'

interface AddMenuAgentOption {
  id: string
  label: string
  icon: Component
}

interface AddMenuModeOption {
  value: PerformanceMode
  label: string
  icon: Component
}

const props = withDefaults(
  defineProps<{
    skills: readonly SummonItem[]
    experts: readonly SummonItem[]
    connectors: readonly ConnectorView[]
    /** 是否显示「连接器」入口；默认 true。定时任务等只需要技能/专家的场景可关闭。 */
    showConnectors?: boolean
    connectorsLoading?: boolean
    connectorBusyId?: string | null
    connectorAuthPending?: Readonly<Record<string, boolean>>
    connectorAuthPhase?: Readonly<Record<string, ConnectorAuthPhase>>
    usage: SummonUsage
    selectedSkillIds: readonly string[]
    selectedExpertId: string | null
    /** 移动端左侧菜单的「执行智能体」可选项；桌面端底部已有独立选择器。 */
    agentOptions?: readonly AddMenuAgentOption[]
    selectedAgentId?: string
    /** 移动端左侧菜单的「模式」可选项。 */
    modeOptions?: readonly AddMenuModeOption[]
    selectedMode?: PerformanceMode
    /** 菜单所属的 shell 元素；非聊天容器（如设置面板）可传入自己的容器。默认向上找 `.composer-shell`。 */
    containerRef?: HTMLElement | null
    /** 未传 `containerRef` 时用于查找 shell 的 CSS 选择器。 */
    shellSelector?: string
    /**
     * 与工具栏其他下拉一致：`footer`（会话底部）朝上加号按钮上方展开，
     * `inline`（欢迎页、定时任务等内嵌输入框）朝下加号按钮下方展开。
     */
    placement?: MenuPlacement
  }>(),
  { shellSelector: '.composer-shell', showConnectors: true, placement: 'footer' }
)

const emit = defineEmits<{
  uploadFile: []
  selectSkill: [id: string]
  selectExpert: [id: string]
  toggleConnector: [id: string]
  authorizeConnector: [id: string]
  installConnector: [id: string]
  openConnectors: []
  selectAgent: [id: string]
  selectMode: [mode: PerformanceMode]
}>()

const { t } = useI18n()
const isDesktop = isTauriRuntime()

const menuRef = ref<HTMLDivElement | null>(null)
const leftPanelRef = ref<HTMLDivElement | null>(null)
const listRef = ref<HTMLDivElement | null>(null)
const searchInputRef = ref<HTMLInputElement | null>(null)
type AddMenuPanel = SummonItemKind | 'connector' | 'agent' | 'mode'
const kindFilter = ref<'all' | AddMenuPanel>('all')
/** 面板内搜索框的搜索词；只由面板搜索框维护，与聊天输入框完全解耦。 */
const searchQuery = ref('')
const visibleCount = ref(SUMMON_PAGE_SIZE)
const recentCount = ref(SUMMON_PAGE_SIZE)
const maxHeight = ref<number | null>(null)
/** 锚定在加号按钮上的内联定位；找不到可见的加号按钮时为 null，回退到 shell 边缘。 */
const anchorStyle = ref<{ left: string; top?: string; bottom?: string } | null>(null)
/** 解析后的实际展开方向：按上下可用空间自适应（默认朝下）。 */
const resolvedDirection = ref<MenuDirection>('down')
const leftPanelHeight = ref<number | null>(null)
const brokenAvatars = ref<Set<string>>(new Set())
/** 市场未安装连接器的头像本地缓存路径（桌面端按需解析；slug → 本地路径）。 */
const marketAvatars = ref<Record<string, string>>({})
/** 正在解析头像的 slug（避免重复请求）。 */
const marketAvatarPending = new Set<string>()
const showAllOverride = ref(false)
let shellObserver: ResizeObserver | null = null
let leftPanelObserver: ResizeObserver | null = null

/** 桌面端解析市场头像：核心层带 Bearer 拉取并缓存，返回本地路径；失败不记负缓存。 */
async function resolveMarketAvatar(slug: string) {
  if (!isDesktop || marketAvatars.value[slug]) return
  if (marketAvatarPending.has(slug)) return
  marketAvatarPending.add(slug)
  try {
    const path = await connectorMarketAvatarPath(slug)
    if (path) marketAvatars.value = { ...marketAvatars.value, [slug]: path }
  } catch {
    // 失败回退首字占位；下次打开菜单再试。
  } finally {
    marketAvatarPending.delete(slug)
  }
}

/** 连接器行头像：市场未安装项走市场头像路由，已安装项沿用连接器头像路由。 */
function connectorAvatarFor(c: ConnectorView): string | null {
  if (isMarketOnlyConnector(c)) {
    return connectorMarketAvatarSrc(c.connectorId, marketAvatars.value[c.connectorId])
  }
  return connectorAvatarSrc(c.connectorId, c.avatar)
}

watch(
  () => props.connectors,
  connectors => {
    for (const c of connectors) {
      if (isMarketOnlyConnector(c)) void resolveMarketAvatar(c.connectorId)
    }
  },
  { immediate: true }
)

function entryAvatarSrc(entry: SummonEntry): string | null {
  if (brokenAvatars.value.has(entry.id)) return null
  if (entry.orgSlug) {
    if (!(entry.avatarUrl ?? '').trim()) return null
    return entry.kind === 'expert'
      ? orgPluginAvatarSrc(entry.orgSlug, entry.avatar)
      : skillOrgAvatarSrc(entry.orgSlug, entry.avatar)
  }
  if (entry.kind === 'expert') return expertAvatarSrc(entry.id, entry.avatar)
  return skillAvatarSrc(entry.id, entry.avatar)
}

function markAvatarBroken(entry: SummonEntry) {
  const next = new Set(brokenAvatars.value)
  next.add(entry.id)
  brokenAvatars.value = next
}

/** 菜单所属的 shell：优先用调用方传入的容器，否则按选择器向上找。 */
function resolveShell(): HTMLElement | null {
  if (props.containerRef) return props.containerRef
  const selector = props.shellSelector || '.composer-shell'
  return (menuRef.value?.closest(selector) as HTMLElement | null) ?? null
}

/**
 * shell 内可见的加号按钮：菜单根节点也带 `data-composer-add-root`（用于外部点击判断），
 * 因此限定到 `button`，并按宽高 > 0 跳过隐藏的那一个（移动端 / 桌面端各一个）。
 */
function resolveAnchor(shell: HTMLElement): HTMLElement | null {
  const buttons = shell.querySelectorAll<HTMLElement>('button[data-composer-add-root]')
  for (const button of buttons) {
    const rect = button.getBoundingClientRect()
    if (rect.width > 0 && rect.height > 0) return button
  }
  return null
}

function updateMaxHeight() {
  const menu = menuRef.value
  const shell = resolveShell()
  if (!menu || !shell) return
  const shellRect = shell.getBoundingClientRect()
  const anchor = resolveAnchor(shell)
  const anchorRect = anchor ? anchor.getBoundingClientRect() : null
  // 菜单锚定在加号按钮上：顶部可能被聊天区/视口的 overflow-hidden 裁掉（如 chat-topbar 的 40px），
  // 底部可能被裁剪祖先 / 视口底边裁掉（如设置面板底边）。用所有裁剪祖先的边作为安全界。
  let topLimit = 0
  let bottomLimit = typeof window !== 'undefined' ? window.innerHeight : Number.POSITIVE_INFINITY
  let parent = menu.parentElement
  while (parent) {
    const style = getComputedStyle(parent)
    if (style.overflow !== 'visible' || style.overflowY !== 'visible') {
      const rect = parent.getBoundingClientRect()
      topLimit = Math.max(topLimit, rect.top)
      bottomLimit = Math.min(bottomLimit, rect.bottom)
    }
    parent = parent.parentElement
  }
  const topbar = menu.closest('.chat-main')?.querySelector('.chat-topbar')
  if (topbar) topLimit = Math.max(topLimit, topbar.getBoundingClientRect().bottom)

  if (!anchorRect) {
    // 找不到可见加号：回退到挂在 shell 边缘（按偏好方向），按 shell 边计算可用高度。
    const direction = preferredMenuDirection(props.placement)
    const spaces = addMenuSpaces(shellRect, { topLimit, bottomLimit })
    resolvedDirection.value = direction
    anchorStyle.value = null
    maxHeight.value = addMenuMaxHeight(
      direction === 'down' ? spaces.belowSpace : spaces.aboveSpace
    )
    return
  }

  // 加号上方 / 下方的可用空间：已扣掉与加号的间距和 16px 边缘留白，
  // 与 maxHeight 同口径（“放得下”判断不再与 maxHeight 差 16px）。
  const { aboveSpace, belowSpace } = addMenuSpaces(anchorRect, { topLimit, bottomLimit })
  // 期望高度取菜单内容实际高度：菜单实测高度可能被上一轮 maxHeight 压小，因此与左菜单
  // 实测高度取较大值，避免压小后误判方向；都量不到时兜底 180。
  const measured = menu.getBoundingClientRect().height
  const desiredHeight = Math.max(measured, leftPanelHeight.value ?? 0) || 180
  const direction = chooseMenuDirection(desiredHeight, aboveSpace, belowSpace)
  const nextAnchorStyle = addMenuAnchorStyle(direction, shellRect, anchorRect)
  resolvedDirection.value = direction
  // 值不变时不写回，避免与 ResizeObserver / leftPanelHeight 监听互相触发。
  if (
    !anchorStyle.value ||
    anchorStyle.value.left !== nextAnchorStyle.left ||
    anchorStyle.value.top !== nextAnchorStyle.top ||
    anchorStyle.value.bottom !== nextAnchorStyle.bottom
  ) {
    anchorStyle.value = nextAnchorStyle
  }
  maxHeight.value = addMenuMaxHeight(direction === 'down' ? belowSpace : aboveSpace)
}

function syncLeftPanelHeight() {
  const el = leftPanelRef.value
  if (!el) return
  const height = el.getBoundingClientRect().height
  if (height > 0) leftPanelHeight.value = Math.round(height)
}

// 左菜单高度变化（如列表内容变化）会影响期望高度，从而可能改变展开方向。
watch(leftPanelHeight, () => updateMaxHeight())

onMounted(() => {
  updateMaxHeight()
  syncLeftPanelHeight()
  window.addEventListener('resize', updateMaxHeight)
  // 菜单打开期间滚动父容器（聊天列表 / 设置面板）会改变加号的可用空间，需要实时重算方向与位置。
  window.addEventListener('scroll', updateMaxHeight, { capture: true, passive: true })
  window.visualViewport?.addEventListener('resize', updateMaxHeight)
  const shell = resolveShell()
  if (shell && typeof ResizeObserver !== 'undefined') {
    shellObserver = new ResizeObserver(updateMaxHeight)
    shellObserver.observe(shell)
  }
  if (leftPanelRef.value && typeof ResizeObserver !== 'undefined') {
    leftPanelObserver = new ResizeObserver(syncLeftPanelHeight)
    leftPanelObserver.observe(leftPanelRef.value)
  }
})

onBeforeUnmount(() => {
  window.removeEventListener('resize', updateMaxHeight)
  window.removeEventListener('scroll', updateMaxHeight, { capture: true })
  window.visualViewport?.removeEventListener('resize', updateMaxHeight)
  shellObserver?.disconnect()
  shellObserver = null
  leftPanelObserver?.disconnect()
  leftPanelObserver = null
})

const allEntries = computed(() =>
  buildSummonEntries(props.skills, props.experts, props.usage)
)
const scopedEntries = computed(() => {
  if (kindFilter.value === 'connector') return []
  if (kindFilter.value === 'agent' || kindFilter.value === 'mode') return []
  if (kindFilter.value === 'all') return allEntries.value
  return allEntries.value.filter(entry => entry.kind === kindFilter.value)
})
const connectorEntries = computed(() => buildConnectorEntries(props.connectors))
const filteredConnectors = computed(() =>
  filterSummonItems(connectorEntries.value, searchQuery.value)
)
const pagedConnectors = computed(() =>
  paginateSummonItems(filteredConnectors.value, visibleCount.value)
)
const hasConnectorQuery = computed(() => searchQuery.value.trim().length > 0)
const queryEntries = computed(() =>
  sortSummonEntriesByRecent(filterSummonItems(scopedEntries.value, searchQuery.value))
)
const queryHasNoMatch = computed(
  () => searchQuery.value.trim().length > 0 && queryEntries.value.length === 0
)
const filteredEntries = computed(() =>
  showAllOverride.value && queryHasNoMatch.value
    ? sortSummonEntriesByRecent(scopedEntries.value)
    : queryEntries.value
)
const pagedEntries = computed(() =>
  paginateSummonItems(filteredEntries.value, visibleCount.value)
)
const recentEntries = computed(() =>
  sortSummonEntriesByRecent(allEntries.value.filter(entry => entry.lastUsed > 0))
)
const recentPaged = computed(() =>
  paginateSummonItems(recentEntries.value, recentCount.value)
)
watch(searchQuery, () => {
  showAllOverride.value = false
  visibleCount.value = SUMMON_PAGE_SIZE
  listRef.value?.scrollTo({ top: 0 })
})

watch(kindFilter, () => {
  showAllOverride.value = false
  visibleCount.value = SUMMON_PAGE_SIZE
  listRef.value?.scrollTo({ top: 0 })
})

const activeHasMore = computed(() =>
  kindFilter.value === 'connector'
    ? pagedConnectors.value.hasMore
    : pagedEntries.value.hasMore
)

function loadMore() {
  if (activeHasMore.value) {
    visibleCount.value = nextSummonVisibleCount(visibleCount.value)
  }
}

function onListScroll() {
  const el = listRef.value
  if (!el) return
  if (el.scrollTop + el.clientHeight < el.scrollHeight - 24) return
  if (!activeHasMore.value) return
  loadMore()
}

function loadMoreRecent() {
  if (recentPaged.value.hasMore) {
    recentCount.value = nextSummonVisibleCount(recentCount.value)
  }
}

function onRecentScroll(e: Event) {
  const el = e.target as HTMLElement | null
  if (!el) return
  if (el.scrollTop + el.clientHeight < el.scrollHeight - 24) return
  if (!recentPaged.value.hasMore) return
  loadMoreRecent()
}

function enterKind(kind: AddMenuPanel, focusSearch: boolean) {
  // 各板块搜索相互独立：切换到另一个板块时清空上一个板块的搜索词。
  if (kindFilter.value !== kind) {
    searchQuery.value = ''
  }
  kindFilter.value = kind
  if (focusSearch) nextTick(() => searchInputRef.value?.focus())
}

function selectKind(kind: AddMenuPanel, focusSearch = false) {
  enterKind(kind, focusSearch)
}

/** 悬停「上传文件」时退出当前板块：清空选中态与面板搜索词，flyout 随之关闭。 */
function resetKind() {
  searchQuery.value = ''
  kindFilter.value = 'all'
}

function showSkills() {
  enterKind('skill', true)
}

function showExperts() {
  enterKind('expert', true)
}

function onSearchInput(event: Event) {
  searchQuery.value = (event.target as HTMLInputElement).value
}

const showFlyout = computed(() => kindFilter.value !== 'all')
const agentChoices = computed(() => props.agentOptions ?? [])
const modeChoices = computed(() => props.modeOptions ?? [])
/** 左侧「执行智能体 / 模式」入口图标跟随当前选中项。 */
const agentRowIcon = computed(
  () => agentChoices.value.find(option => option.id === props.selectedAgentId)?.icon ?? Sparkles
)
const modeRowIcon = computed(
  () => modeChoices.value.find(option => option.value === props.selectedMode)?.icon ?? Zap
)
/** 仅移动端出现的单选面板（执行智能体 / 模式），无搜索框、按内容自适应高度。 */
const isChoiceFlyout = computed(() => kindFilter.value === 'agent' || kindFilter.value === 'mode')
/** 可搜索面板与左侧菜单等高：顶部/底部对齐，结果增减只滚动列表。 */
const FLYOUT_HEIGHT_PX = 480
const flyoutStyle = computed(() => {
  if (isChoiceFlyout.value) {
    return maxHeight.value ? { maxHeight: `${maxHeight.value}px` } : undefined
  }
  const baseHeight = leftPanelHeight.value ?? FLYOUT_HEIGHT_PX
  const height = Math.min(baseHeight, maxHeight.value ?? baseHeight)
  return { height: `${height}px` }
})
/** 根节点对齐与回退定位：跟随解析后的方向（down 朝下 / up 朝上）。 */
const menuPlacementClass = computed(() => {
  const down = resolvedDirection.value === 'down'
  if (anchorStyle.value) return down ? 'items-start' : 'items-end'
  return down ? 'items-start top-full left-0 mt-1' : 'items-end bottom-full left-0 mb-2'
})
const searchPlaceholder = computed(() => {
  if (kindFilter.value === 'skill') return t('chat.addMenuSearchSkills')
  if (kindFilter.value === 'expert') return t('chat.addMenuSearchExperts')
  if (kindFilter.value === 'connector') return t('chat.addMenuSearchConnectors')
  return t('chat.addMenuSearchSkills')
})

function kindLabel(entry: SummonEntry): string {
  return entry.kind === 'expert' ? t('chat.addMenuExpertTag') : t('chat.addMenuSkillTag')
}

function lastUsedLabel(entry: SummonEntry): string {
  const ts = entry.lastUsed
  if (!ts) return t('chat.addMenuNeverUsed')
  const diff = Math.max(0, Date.now() - ts)
  if (diff < 60_000) return t('chat.addMenuJustNow')
  const minutes = Math.floor(diff / 60_000)
  if (minutes < 60) return t('chat.addMenuMinutesAgo', { n: minutes })
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return t('chat.addMenuHoursAgo', { n: hours })
  return t('chat.addMenuDaysAgo', { n: Math.floor(hours / 24) })
}

function isSelected(entry: SummonEntry): boolean {
  return entry.kind === 'expert'
    ? props.selectedExpertId === entry.id
    : props.selectedSkillIds.includes(entry.id)
}

function selectEntry(entry: SummonEntry) {
  if (entry.pending) return
  if (entry.kind === 'expert') emit('selectExpert', entry.id)
  else emit('selectSkill', entry.id)
}

function isConnectorAuthorizing(c: ConnectorView): boolean {
  return props.connectorAuthPending?.[c.connectorId] === true
}

function connectorStatusLabel(c: ConnectorView): string {
  if (isConnectorAuthorizing(c)) {
    return props.connectorAuthPhase?.[c.connectorId] === 'installing'
      ? t('chat.addMenuConnectorInstalling')
      : t('chat.addMenuConnectorAuthorizing')
  }
  if (isMarketOnlyConnector(c)) return t('chat.addMenuConnectorNotInstalled')
  if (isConnectorConnected(c)) return t('chat.addMenuConnectorConnected')
  if (connectorNeedsAuth(c)) return t('chat.addMenuConnectorNeedsAuth')
  return t('chat.addMenuConnectorDisconnected')
}

function isConnectorBusy(c: ConnectorView): boolean {
  return props.connectorBusyId === c.connectorId || isConnectorAuthorizing(c)
}

function onConnectorClick(c: ConnectorView) {
  if (isConnectorBusy(c)) return
  if (isMarketOnlyConnector(c)) {
    emit('installConnector', c.connectorId)
    return
  }
  if (connectorToggleAction(c) === 'authorize') {
    emit('authorizeConnector', c.connectorId)
    return
  }
  emit('toggleConnector', c.connectorId)
}

function showAll() {
  showAllOverride.value = true
  visibleCount.value = SUMMON_PAGE_SIZE
  listRef.value?.scrollTo({ top: 0 })
}

function selectFirstVisible(): boolean {
  const entry = pagedEntries.value.visible[0]
  if (!entry) return false
  selectEntry(entry)
  return true
}

defineExpose({ showSkills, showExperts, showAll, selectFirstVisible })
</script>

<template>
  <div
    ref="menuRef"
    class="composer-add-menu absolute z-50 flex gap-2"
    :class="menuPlacementClass"
    :style="anchorStyle ?? undefined"
    role="menu"
    :aria-label="t('chat.composerAdd')"
    @mouseleave="resetKind"
  >
    <div
      ref="leftPanelRef"
      class="composer-add-menu-left flex shrink-0 flex-col overflow-hidden rounded-2xl border border-border bg-[hsl(var(--card-elevated))] shadow-lg"
      :style="maxHeight ? { maxHeight: `${maxHeight}px` } : undefined"
    >
      <div class="shrink-0 space-y-0.5 p-1.5">
        <button
          type="button"
          class="composer-dropdown-item gap-2.5 px-3 py-2.5 text-[13px] font-medium"
          role="menuitem"
          @mouseenter="resetKind"
          @click="emit('uploadFile')"
        >
          <Paperclip class="h-4 w-4 shrink-0 text-muted" />
          <span class="whitespace-nowrap">{{ t('chat.addMenuUploadFile') }}</span>
        </button>
        <button
          type="button"
          class="composer-dropdown-item gap-2.5 px-3 py-2.5 text-[13px] font-medium"
          :class="kindFilter === 'skill' ? 'composer-dropdown-item-active' : ''"
          role="menuitem"
          @mouseenter="selectKind('skill')"
          @click="selectKind('skill', true)"
        >
          <Zap class="h-4 w-4 shrink-0 text-muted" />
          <span class="flex-1 whitespace-nowrap">{{ t('chat.addMenuSkills') }}</span>
          <ChevronRight class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
        </button>
        <button
          type="button"
          class="composer-dropdown-item gap-2.5 px-3 py-2.5 text-[13px] font-medium"
          :class="kindFilter === 'expert' ? 'composer-dropdown-item-active' : ''"
          role="menuitem"
          @mouseenter="selectKind('expert')"
          @click="selectKind('expert', true)"
        >
          <UserRound class="h-4 w-4 shrink-0 text-muted" />
          <span class="flex-1 whitespace-nowrap">{{ t('chat.addMenuExperts') }}</span>
          <ChevronRight class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
        </button>
        <button
          v-if="showConnectors"
          type="button"
          class="composer-dropdown-item gap-2.5 px-3 py-2.5 text-[13px] font-medium"
          :class="kindFilter === 'connector' ? 'composer-dropdown-item-active' : ''"
          role="menuitem"
          @mouseenter="selectKind('connector')"
          @click="selectKind('connector', true)"
        >
          <Cable class="h-4 w-4 shrink-0 text-muted" />
          <span class="flex-1 whitespace-nowrap">{{ t('chat.addMenuConnectors') }}</span>
          <ChevronRight class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
        </button>
        <!-- 移动端底部工具栏隐藏了智能体/档位按钮，这里补上入口；桌面端不显示。 -->
        <div
          v-if="agentChoices.length || modeChoices.length"
          class="mt-0.5 space-y-0.5 border-t border-border pt-0.5 md:hidden"
        >
          <button
            type="button"
            class="composer-dropdown-item gap-2.5 px-3 py-2.5 text-[13px] font-medium"
            :class="kindFilter === 'agent' ? 'composer-dropdown-item-active' : ''"
            role="menuitem"
            @click="selectKind('agent')"
          >
            <component :is="agentRowIcon" class="h-4 w-4 shrink-0 text-muted" />
            <span class="flex-1 whitespace-nowrap">{{ t('chat.executionAgent') }}</span>
            <ChevronRight class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
          </button>
          <button
            type="button"
            class="composer-dropdown-item gap-2.5 px-3 py-2.5 text-[13px] font-medium"
            :class="kindFilter === 'mode' ? 'composer-dropdown-item-active' : ''"
            role="menuitem"
            @click="selectKind('mode')"
          >
            <component :is="modeRowIcon" class="h-4 w-4 shrink-0 text-muted" />
            <span class="flex-1 whitespace-nowrap">{{ t('chat.mode') }}</span>
            <ChevronRight class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
          </button>
        </div>
      </div>

      <div v-if="recentEntries.length" class="flex min-h-0 flex-1 flex-col border-t border-border">
        <div
          class="composer-add-menu-recent min-h-0 max-h-64 flex-1 space-y-0.5 overflow-y-auto p-1.5"
          @mouseenter="resetKind"
          @scroll.passive="onRecentScroll"
        >
          <button
            v-for="entry in recentPaged.visible"
            :key="`recent-${entry.kind}-${entry.id}`"
            type="button"
            class="composer-dropdown-item gap-2 px-2 py-1.5 text-[13px]"
            :class="[
              isSelected(entry) ? 'composer-dropdown-item-active' : '',
              entry.pending ? 'cursor-wait opacity-60' : ''
            ]"
            :disabled="entry.pending"
            :role="entry.kind === 'expert' ? 'menuitemradio' : 'menuitemcheckbox'"
            :aria-checked="isSelected(entry)"
            :title="entry.description || entry.name"
            @click="selectEntry(entry)"
          >
            <template v-if="entry.kind === 'expert'">
              <img
                v-if="entryAvatarSrc(entry)"
                :src="entryAvatarSrc(entry)!"
                alt=""
                class="h-5 w-5 shrink-0 rounded-full object-cover"
                draggable="false"
                @error="markAvatarBroken(entry)"
              />
              <span
                v-else
                class="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
              >
                <Sparkles class="h-3 w-3" />
              </span>
            </template>
            <PanelGlyph
              v-else
              :name="entry.name"
              :seed="entry.id"
              size="xs"
              :src="entryAvatarSrc(entry)"
            />
            <span class="min-w-0 flex-1 truncate font-medium">{{ entry.name }}</span>
            <span
              v-if="entry.pending"
              class="flex shrink-0 items-center gap-1 whitespace-nowrap text-[10.5px] text-muted"
            >
              <Loader2 class="h-3 w-3 animate-spin" aria-hidden="true" />
              {{ t('chat.addMenuDownloading') }}
            </span>
            <span class="shrink-0 whitespace-nowrap text-[10.5px] text-muted">
              {{ kindLabel(entry) }} · {{ lastUsedLabel(entry) }}
            </span>
            <Check v-if="isSelected(entry)" class="h-3.5 w-3.5 shrink-0 text-muted" />
          </button>

          <button
            v-if="recentPaged.hasMore"
            type="button"
            class="composer-dropdown-item justify-center py-2 text-[13px] text-muted"
            role="menuitem"
            @click="loadMoreRecent"
          >
            {{ t('chat.addMenuLoadMore') }}
          </button>
        </div>
      </div>
    </div>

    <div
      v-if="showFlyout"
      class="composer-add-menu-flyout flex min-h-0 flex-col overflow-hidden rounded-2xl border border-border bg-[hsl(var(--card-elevated))] shadow-lg"
      :style="flyoutStyle"
    >
      <div v-if="!isChoiceFlyout" class="shrink-0 border-b border-border p-2">
        <div
          class="flex items-center gap-2 rounded-lg border border-border bg-[hsl(var(--code-bg))] px-2.5 py-1.5 transition-colors focus-within:border-accent/50"
        >
          <Search class="h-3.5 w-3.5 shrink-0 text-muted" aria-hidden="true" />
          <input
            ref="searchInputRef"
            :value="searchQuery"
            type="text"
            class="min-w-0 flex-1 bg-transparent text-[12px] text-foreground outline-none placeholder:text-muted"
            :placeholder="searchPlaceholder"
            :aria-label="searchPlaceholder"
            autocomplete="off"
            spellcheck="false"
            @input="onSearchInput"
            @keydown.enter.prevent="selectFirstVisible"
          />
        </div>
      </div>

      <template v-if="kindFilter === 'connector'">
        <div
          ref="listRef"
          class="composer-add-menu-list relative min-h-0 flex-1 space-y-0.5 overflow-y-auto p-1.5"
          @scroll.passive="onListScroll"
        >
          <button
            v-for="entry in pagedConnectors.visible"
            :key="`connector-${entry.id}`"
            type="button"
            class="composer-dropdown-item gap-2.5 px-2.5 py-2 text-[13px]"
            :class="isConnectorConnected(entry.connector) ? 'composer-dropdown-item-active' : ''"
            role="menuitemcheckbox"
            :aria-checked="entry.connector.enabled"
            :disabled="isConnectorBusy(entry.connector)"
            :title="entry.description || entry.name"
            @click="onConnectorClick(entry.connector)"
          >
            <PanelGlyph
              :name="entry.name"
              :seed="entry.connector.connectorId"
              size="xs"
              :src="connectorAvatarFor(entry.connector)"
            />
            <span class="min-w-0 flex-1 truncate font-medium">{{ entry.name }}</span>
            <span class="shrink-0 whitespace-nowrap text-[10.5px] text-muted">
              {{ connectorStatusLabel(entry.connector) }}
            </span>
            <Check v-if="entry.connector.enabled" class="h-3.5 w-3.5 shrink-0 text-muted" />
          </button>

          <div
            v-if="filteredConnectors.length === 0"
            class="px-2 py-2 text-[11px] text-muted"
          >
            {{
              connectorsLoading
                ? t('chat.addMenuConnectorsLoading')
                : hasConnectorQuery
                  ? t('chat.addMenuNoConnectors')
                  : t('chat.addMenuNoConnectorsEmpty')
            }}
          </div>

          <button
            v-if="pagedConnectors.hasMore"
            type="button"
            class="composer-dropdown-item justify-center py-2 text-[13px] text-muted"
            role="menuitem"
            @click="loadMore"
          >
            {{ t('chat.addMenuLoadMore') }}
          </button>
        </div>

        <div class="shrink-0 border-t border-border p-1.5">
          <button
            type="button"
            class="composer-dropdown-item gap-2.5 px-2.5 py-2 text-[13px]"
            role="menuitem"
            @click="emit('openConnectors')"
          >
            <Cable class="h-4 w-4 shrink-0 text-muted" />
            <span class="min-w-0 flex-1 truncate font-medium">{{ t('chat.addMenuManageConnectors') }}</span>
          </button>
        </div>
      </template>

      <template v-else-if="kindFilter === 'agent'">
        <div class="composer-add-menu-list min-h-0 space-y-0.5 overflow-y-auto p-1.5">
          <button
            v-for="option in agentChoices"
            :key="`agent-${option.id}`"
            type="button"
            class="composer-dropdown-item gap-2.5 px-2.5 py-2 text-[13px]"
            :class="option.id === selectedAgentId ? 'composer-dropdown-item-active' : ''"
            role="menuitemradio"
            :aria-checked="option.id === selectedAgentId"
            @click="emit('selectAgent', option.id)"
          >
            <component :is="option.icon" class="h-3.5 w-3.5 shrink-0" />
            <span class="min-w-0 flex-1 truncate font-medium">{{ option.label }}</span>
            <Check v-if="option.id === selectedAgentId" class="h-3.5 w-3.5 shrink-0 text-muted" />
          </button>
        </div>
      </template>

      <template v-else-if="kindFilter === 'mode'">
        <div class="composer-add-menu-list min-h-0 space-y-0.5 overflow-y-auto p-1.5">
          <button
            v-for="option in modeChoices"
            :key="`mode-${option.value}`"
            type="button"
            class="composer-dropdown-item gap-2.5 px-2.5 py-2 text-[13px]"
            :class="option.value === selectedMode ? 'composer-dropdown-item-active' : ''"
            role="menuitemradio"
            :aria-checked="option.value === selectedMode"
            @click="emit('selectMode', option.value)"
          >
            <component :is="option.icon" class="h-3.5 w-3.5 shrink-0" />
            <span class="min-w-0 flex-1 truncate font-medium">{{ option.label }}</span>
            <Check v-if="option.value === selectedMode" class="h-3.5 w-3.5 shrink-0 text-muted" />
          </button>
        </div>
      </template>

      <div
        v-else
        ref="listRef"
        class="composer-add-menu-list relative min-h-0 flex-1 space-y-0.5 overflow-y-auto p-1.5"
        @scroll.passive="onListScroll"
      >
        <button
          v-for="entry in pagedEntries.visible"
          :key="`${entry.kind}-${entry.id}`"
          type="button"
          class="composer-dropdown-item gap-2.5 px-2.5 py-2 text-[13px]"
          :class="[
            isSelected(entry) ? 'composer-dropdown-item-active' : '',
            entry.pending ? 'cursor-wait opacity-60' : ''
          ]"
          :disabled="entry.pending"
          :role="entry.kind === 'expert' ? 'menuitemradio' : 'menuitemcheckbox'"
          :aria-checked="isSelected(entry)"
          :title="entry.description || entry.name"
          @click="selectEntry(entry)"
        >
          <template v-if="entry.kind === 'expert'">
            <img
              v-if="entryAvatarSrc(entry)"
              :src="entryAvatarSrc(entry)!"
              alt=""
              class="h-5 w-5 shrink-0 rounded-full object-cover"
              draggable="false"
              @error="markAvatarBroken(entry)"
            />
            <span
              v-else
              class="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
            >
              <Sparkles class="h-3 w-3" />
            </span>
          </template>
          <PanelGlyph
            v-else
            :name="entry.name"
            :seed="entry.id"
            size="xs"
            :src="entryAvatarSrc(entry)"
          />
          <span class="min-w-0 flex-1 truncate font-medium">{{ entry.name }}</span>
          <span
            v-if="entry.pending"
            class="flex shrink-0 items-center gap-1 whitespace-nowrap text-[10.5px] text-muted"
          >
            <Loader2 class="h-3 w-3 animate-spin" aria-hidden="true" />
            {{ t('chat.addMenuDownloading') }}
          </span>
          <Check v-if="isSelected(entry)" class="h-3.5 w-3.5 shrink-0 text-muted" />
        </button>

        <div
          v-if="filteredEntries.length === 0"
          class="flex flex-wrap items-center justify-between gap-2 px-2 py-2 text-[11px] text-muted"
        >
          <span>
            {{
              kindFilter === 'expert'
                ? t('chat.addMenuNoExperts')
                : kindFilter === 'skill'
                  ? t('chat.addMenuNoSkills')
                  : t('chat.addMenuNoMatch')
            }}
          </span>
          <button
            v-if="queryHasNoMatch && !showAllOverride"
            type="button"
            class="rounded px-1.5 py-0.5 text-[11px] font-medium text-primary hover:bg-primary/10 cursor-pointer"
            @click="showAll"
          >
            {{ t('chat.addMenuShowAll') }}
          </button>
        </div>

        <button
          v-if="pagedEntries.hasMore"
          type="button"
          class="composer-dropdown-item justify-center py-2 text-[13px] text-muted"
          role="menuitem"
          @click="loadMore"
        >
          {{ t('chat.addMenuLoadMore') }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.composer-add-menu {
  left: 0.5rem;
}
.composer-add-menu-left {
  width: 196px;
}
.composer-add-menu-flyout {
  width: min(280px, calc(100vw - 13.5rem));
}
</style>
