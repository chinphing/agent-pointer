<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Cable, Check, ChevronRight, Paperclip, Search, Sparkles, UserRound, Zap } from 'lucide-vue-next'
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
  expertAvatarSrc,
  skillAvatarInitial,
  skillAvatarStyle
} from '../../lib/summonAvatars'
import {
  buildConnectorEntries,
  connectorNeedsAuth,
  connectorToggleAction,
  isConnectorConnected
} from '../../lib/connectorAddMenu'
import type { ConnectorView } from '../../types/connector'
import type { ConnectorAuthPhase } from '../../lib/connectorAddMenuAuth'

const props = defineProps<{
  skills: readonly SummonItem[]
  experts: readonly SummonItem[]
  connectors: readonly ConnectorView[]
  connectorsLoading?: boolean
  connectorBusyId?: string | null
  connectorAuthPending?: Readonly<Record<string, boolean>>
  connectorAuthPhase?: Readonly<Record<string, ConnectorAuthPhase>>
  usage: SummonUsage
  query: string
  selectedSkillIds: readonly string[]
  selectedExpertId: string | null
}>()

const emit = defineEmits<{
  uploadFile: []
  selectSkill: [id: string]
  selectExpert: [id: string]
  toggleConnector: [id: string]
  authorizeConnector: [id: string]
  openConnectors: []
}>()

const { t } = useI18n()

const menuRef = ref<HTMLDivElement | null>(null)
const leftPanelRef = ref<HTMLDivElement | null>(null)
const listRef = ref<HTMLDivElement | null>(null)
const searchInputRef = ref<HTMLInputElement | null>(null)
type AddMenuPanel = SummonItemKind | 'connector'
const kindFilter = ref<'all' | AddMenuPanel>('all')
/** 右侧面板内的搜索词；与输入框内容解耦，避免覆盖正在写的草稿。 */
const searchQuery = ref(props.query)
const searchEdited = ref(false)
const visibleCount = ref(SUMMON_PAGE_SIZE)
const recentCount = ref(SUMMON_PAGE_SIZE)
const maxHeight = ref<number | null>(null)
const leftPanelHeight = ref<number | null>(null)
const isDark = ref(
  typeof document !== 'undefined' && document.documentElement.classList.contains('dark')
)
const brokenAvatars = ref<Set<string>>(new Set())
const showAllOverride = ref(false)
let themeObserver: MutationObserver | null = null
let shellObserver: ResizeObserver | null = null
let leftPanelObserver: ResizeObserver | null = null

function syncTheme() {
  isDark.value = document.documentElement.classList.contains('dark')
}

function entryAvatarSrc(entry: SummonEntry): string | null {
  if (entry.kind !== 'expert' || brokenAvatars.value.has(entry.id)) return null
  return expertAvatarSrc(entry.id, entry.avatar)
}

function markAvatarBroken(entry: SummonEntry) {
  const next = new Set(brokenAvatars.value)
  next.add(entry.id)
  brokenAvatars.value = next
}

function updateMaxHeight() {
  const menu = menuRef.value
  const shell = menu?.closest('.composer-shell')
  if (!menu || !shell) return
  // 菜单向上展开，顶部可能被聊天区/视口的 overflow-hidden 裁掉；用所有裁剪祖先的
  // 顶边作为安全上界（例如 chat-topbar 的 40px），而不是只按视口顶边 0 计算。
  let topLimit = 0
  let parent = menu.parentElement
  while (parent) {
    const style = getComputedStyle(parent)
    if (style.overflow !== 'visible' || style.overflowY !== 'visible') {
      topLimit = Math.max(topLimit, parent.getBoundingClientRect().top)
    }
    parent = parent.parentElement
  }
  const topbar = menu.closest('.chat-main')?.querySelector('.chat-topbar')
  if (topbar) topLimit = Math.max(topLimit, topbar.getBoundingClientRect().bottom)
  const shellTop = shell.getBoundingClientRect().top
  maxHeight.value = Math.max(120, Math.floor(shellTop - topLimit - 16))
}

function syncLeftPanelHeight() {
  const el = leftPanelRef.value
  if (!el) return
  const height = el.getBoundingClientRect().height
  if (height > 0) leftPanelHeight.value = Math.round(height)
}

onMounted(() => {
  updateMaxHeight()
  syncLeftPanelHeight()
  syncTheme()
  window.addEventListener('resize', updateMaxHeight)
  const shell = menuRef.value?.closest('.composer-shell')
  if (shell && typeof ResizeObserver !== 'undefined') {
    shellObserver = new ResizeObserver(updateMaxHeight)
    shellObserver.observe(shell)
  }
  if (leftPanelRef.value && typeof ResizeObserver !== 'undefined') {
    leftPanelObserver = new ResizeObserver(syncLeftPanelHeight)
    leftPanelObserver.observe(leftPanelRef.value)
  }
  if (typeof MutationObserver !== 'undefined') {
    themeObserver = new MutationObserver(syncTheme)
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class']
    })
  }
})

onBeforeUnmount(() => {
  window.removeEventListener('resize', updateMaxHeight)
  themeObserver?.disconnect()
  themeObserver = null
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
const hasComposerQuery = computed(() => props.query.trim().length > 0)

watch(
  () => props.query,
  value => {
    if (!searchEdited.value && kindFilter.value === 'all') searchQuery.value = value
    showAllOverride.value = false
    visibleCount.value = SUMMON_PAGE_SIZE
    recentCount.value = SUMMON_PAGE_SIZE
    listRef.value?.scrollTo({ top: 0 })
  }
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
  // 从「搜索结果」进入具体分类时清空输入框带过来的搜索词，避免草稿把分类列表过滤空；
  // 用户在面板内主动输入过的搜索词则保留。
  if (kindFilter.value !== kind && !searchEdited.value) {
    searchQuery.value = ''
  }
  kindFilter.value = kind
  if (focusSearch) nextTick(() => searchInputRef.value?.focus())
}

function selectKind(kind: AddMenuPanel, focusSearch = false) {
  enterKind(kind, focusSearch)
}

function showSkills() {
  enterKind('skill', true)
}

function showExperts() {
  enterKind('expert', true)
}

function onSearchInput(event: Event) {
  searchQuery.value = (event.target as HTMLInputElement).value
  searchEdited.value = true
}

const showFlyout = computed(
  () => kindFilter.value !== 'all' || hasComposerQuery.value
)
/** 可搜索面板与左侧菜单等高：顶部/底部对齐，结果增减只滚动列表。 */
const FLYOUT_HEIGHT_PX = 480
const flyoutStyle = computed(() => {
  const baseHeight = leftPanelHeight.value ?? FLYOUT_HEIGHT_PX
  const height = Math.min(baseHeight, maxHeight.value ?? baseHeight)
  return { height: `${height}px` }
})
const searchPlaceholder = computed(() => {
  if (kindFilter.value === 'skill') return t('chat.addMenuSearchSkills')
  if (kindFilter.value === 'expert') return t('chat.addMenuSearchExperts')
  if (kindFilter.value === 'connector') return t('chat.addMenuSearchConnectors')
  return t('chat.addMenuSearchAll')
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
  if (isConnectorConnected(c)) return t('chat.addMenuConnectorConnected')
  if (connectorNeedsAuth(c)) return t('chat.addMenuConnectorNeedsAuth')
  return t('chat.addMenuConnectorDisconnected')
}

function isConnectorBusy(c: ConnectorView): boolean {
  return props.connectorBusyId === c.connectorId || isConnectorAuthorizing(c)
}

function onConnectorClick(c: ConnectorView) {
  if (isConnectorBusy(c)) return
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

function isSearchActive(): boolean {
  // 只有「搜索结果」面板使用输入框内容作为搜索词时，选中结果才清理输入框草稿。
  return (
    kindFilter.value === 'all' &&
    !searchEdited.value &&
    props.query.trim().length > 0 &&
    !showAllOverride.value &&
    queryEntries.value.length > 0
  )
}

function selectFirstVisible(): boolean {
  const entry = pagedEntries.value.visible[0]
  if (!entry) return false
  selectEntry(entry)
  return true
}

defineExpose({ showSkills, showExperts, showAll, isSearchActive, selectFirstVisible })
</script>

<template>
  <div
    ref="menuRef"
    class="composer-add-menu absolute bottom-full left-0 z-50 mb-2 flex items-end gap-2"
    role="menu"
    :aria-label="t('chat.composerAdd')"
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
      </div>

      <div v-if="!hasComposerQuery && recentEntries.length" class="flex min-h-0 flex-1 flex-col border-t border-border">
        <div
          class="composer-add-menu-recent min-h-0 max-h-64 flex-1 space-y-0.5 overflow-y-auto p-1.5"
          @scroll.passive="onRecentScroll"
        >
          <button
            v-for="entry in recentPaged.visible"
            :key="`recent-${entry.kind}-${entry.id}`"
            type="button"
            class="composer-dropdown-item gap-2 px-2 py-1.5 text-[13px]"
            :class="isSelected(entry) ? 'composer-dropdown-item-active' : ''"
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
            <span
              v-else
              class="flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-[10px] font-semibold leading-none"
              :style="skillAvatarStyle(entry.name, isDark)"
            >
              {{ skillAvatarInitial(entry.name) }}
            </span>
            <span class="min-w-0 flex-1 truncate font-medium">{{ entry.name }}</span>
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
      <div class="shrink-0 border-b border-border p-2">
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
              :src="connectorAvatarSrc(entry.connector.connectorId, entry.connector.avatar)"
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
          :class="isSelected(entry) ? 'composer-dropdown-item-active' : ''"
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
          <span
            v-else
            class="flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-[10px] font-semibold leading-none"
            :style="skillAvatarStyle(entry.name, isDark)"
          >
            {{ skillAvatarInitial(entry.name) }}
          </span>
          <span class="min-w-0 flex-1 truncate font-medium">{{ entry.name }}</span>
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
  width: 236px;
}
.composer-add-menu-flyout {
  width: min(280px, calc(100vw - 16rem));
}
</style>
