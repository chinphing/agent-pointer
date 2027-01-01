<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import type { ComponentPublicInstance } from 'vue'
import { useI18n } from 'vue-i18n'
import { useVirtualizer } from '@tanstack/vue-virtual'
import { convertFileSrc } from '@tauri-apps/api/core'
import {
  ArrowDown,
  ArrowUp,
  Copy,
  ExternalLink,
  File,
  FileDiff,
  FolderOpen,
  GitBranch,
  Loader2,
  Monitor,
  PanelRightClose,
  Plus,
  RefreshCw,
  Search,
  SquareTerminal,
  Trash2,
  X
} from 'lucide-vue-next'
import {
  deleteWorkspacePath,
  getTurnFileDiff,
  getWorkspaceGitDiff,
  getWorkspaceGitStatus,
  listWorkspaceDirectory,
  getSandboxDesktop,
  openPathWithDefaultApp,
  readWorkspaceFile,
  revealInFinder,
  searchWorkspaceEntries
} from '../../lib/api'
import type { DiffLine } from '../chat/DiffView.vue'
import type { GitChange, WorkspaceEntry, WorkspaceFilePreview as WorkspaceFilePreviewData } from '../../lib/api'
import { isTauriRuntime } from '../../lib/runtime'
import { lastTurnFileChanges } from '../../lib/lastTurnFileChanges'
import { writeClipboardText } from '../../lib/clipboardText'
import { nextPollDelayMs } from '../../lib/pollBackoff'
import { useChatStore } from '../../stores/chat'
import { useConsoleStore } from '../../stores/console'
import { useWorkspacePanelStore, type WorkspaceFileRequest } from '../../stores/workspacePanel'
import { workspaceRelativeDisplayPath, type FileChangeSummary } from '../../lib/toolCallDisplay'
import {
  clampContextMenuPosition,
  clampWorkspacePanelWidth,
  readWorkspacePanelWidth,
  resolveWorkspaceMarkdownReference,
  workspaceAbsolutePath,
  WORKSPACE_REVIEW_SPLIT_MIN_WIDTH
} from '../../lib/workspacePanel'
import { openExternalUrl } from '../../lib/openExternalUrl'
import {
  visibleIframeOffsetWidth,
  WORKSPACE_IFRAME_FREEZE_WIDTH_VAR
} from '../../lib/workspaceHtmlPreview'
import {
  isWorkspacePrimaryView,
  workspaceActiveAfterClose,
  workspacePreviewTabId,
  workspaceRailActiveView,
  workspaceTabIdsToClose,
  type PersistedWorkspaceDocTab,
  type WorkspacePrimaryView,
  type WorkspaceTabCloseAction
} from '../../lib/workspaceTabs'
import {
  findWorkspaceTreeNode,
  mergeWorkspaceTreePreserveState,
  workspacePathAncestorDirs
} from '../../lib/workspaceTree'
import DiffView from '../chat/DiffView.vue'
import WorkspaceFilePreview from './WorkspaceFilePreview.vue'
import WorkspaceRail from './WorkspaceRail.vue'
import WorkspaceTreeNode from './WorkspaceTreeNode.vue'
import { workspaceFileIconClass } from '../../lib/workspaceFileIcon'
import type { WorkspaceTreeNodeModel } from './WorkspaceTreeNode.vue'

const TerminalPanel = defineAsyncComponent(() => import('./TerminalPanel.vue'))
const SandboxDesktopPanel = defineAsyncComponent(() => import('./SandboxDesktopPanel.vue'))

const props = withDefaults(defineProps<{
  workspaceRoot: string
  /** Active conversation id — keys the persisted doc tabs / active view. */
  conversationId?: string
  /** Panel body expanded; when false only the activity rail is rendered. */
  open?: boolean
}>(), { open: true })
const emit = defineEmits<{
  (e: 'close'): void
  (e: 'initialize-git'): void
  (e: 'install-git'): void
}>()

type TreeNode = WorkspaceTreeNodeModel
type BasePreviewTab = {
  id: string
  path: string
  title: string
  loading: boolean
  error: string
  sizeBytes?: number
}
type FilePreviewTab = BasePreviewTab & {
  kind: 'file'
  preview: WorkspaceFilePreviewData | null
  /** 待定位的 1-based 行区间（`pointer-file://…/x.ts#L42-L50`）。 */
  targetLine?: number
  targetEndLine?: number
  /** 每次行号请求自增，让已打开的 tab 也能再次触发滚动（同一行连点两次）。 */
  lineSeq?: number
}
type DiffPreviewTab = BasePreviewTab & {
  kind: 'diff'
  change: GitChange
  mode: string
  diffLines: DiffLine[]
  diffStats: { adds: number; dels: number }
}
type TurnDiffPreviewTab = BasePreviewTab & {
  kind: 'turn-diff'
  conversationId: string
  turnId: string
  diffLines: DiffLine[]
  diffStats: { adds: number; dels: number }
  baselineMissing: boolean
  /** True when this turn created the file (empty baseline → content). */
  created: boolean
}
type PreviewTab = FilePreviewTab | DiffPreviewTab | TurnDiffPreviewTab
type PrimaryView = 'terminal' | 'files' | 'changes' | 'desktop'
type ContextMenuState =
  | { kind: 'tree'; node: TreeNode; left: number; top: number }
  | { kind: 'change'; change: GitChange; left: number; top: number }
  | { kind: 'tab'; tabId: string; left: number; top: number }

const workspacePanelStore = useWorkspacePanelStore()
const { t } = useI18n()
const chat = useChatStore()
const consoleStore = useConsoleStore()

/** 当前工作区+会话下的终端会话 tab（含已退出、留给用户看输出/重启的；与 TerminalPanel 的 workspaceTabs 口径一致）。 */
const workspaceConsoleTabs = computed(() =>
  consoleStore.tabs.filter(
    tab =>
      tab.workspaceRoot === props.workspaceRoot &&
      tab.conversationId === (props.conversationId ?? '')
  )
)
/** 角标数字 = 还活着的终端会话数；shell 已退出的 tab 不再计数。 */
const terminalCount = computed(() => workspaceConsoleTabs.value.filter(tab => !tab.exited).length)
const WIDTH_STORAGE_KEY = 'pointer.workspacePanel.width'
/** Activity rail width incl. its right margin (floating capsule, collapsed or expanded). */
const RAIL_WIDTH = 40
const CHANGES_REFRESH_TTL_MS = 1_500
/** 后台刷新失败时的退避上限：1.5s → 3s → 6s → 12s → 24s → 30s。 */
const CHANGES_REFRESH_MAX_TTL_MS = 30_000
/** 根目录分批渲染：首屏只渲染前 N 个根节点，滚动接近底部时增量加载，
 *  避免根目录条目多时一次性渲染大量组件卡顿（逐层加载）。 */
const ROOT_RENDER_INITIAL = 200
const ROOT_RENDER_STEP = 200
const ROOT_RENDER_SCROLL_THRESHOLD_PX = 240
const activeView = ref<PrimaryView | string>('files')
/** View tabs shown in the header tab strip; `files` is pinned first, others open on demand. */
const viewTabs = ref<WorkspacePrimaryView[]>(['files'])
const tabStrip = ref<HTMLElement | null>(null)
const previewTabs = ref<PreviewTab[]>([])
type ChangeSegment = 'turn' | 'unstaged' | 'staged'
const changeSegment = ref<ChangeSegment>('turn')
const roots = ref<TreeNode[]>([])
/** 根目录分批渲染：当前渲染的根节点数量（首屏 ROOT_RENDER_INITIAL，滚动增量）。 */
const visibleRootCount = ref(ROOT_RENDER_INITIAL)
const visibleRoots = computed(() => roots.value.slice(0, visibleRootCount.value))
const rootRenderMoreVisible = computed(() => visibleRootCount.value < roots.value.length)
const changes = ref<GitChange[]>([])
const loadingFiles = ref(false)
const loadingChanges = ref(false)
const workspaceTransitioning = ref(false)
const error = ref('')
const refreshWarning = ref('')
const gitError = ref<import('../../lib/api').GitErrorInfo | null>(null)
const panelWidth = ref(readWorkspacePanelWidth(typeof localStorage === 'undefined' ? null : localStorage.getItem(WIDTH_STORAGE_KEY)))
const resizing = ref(false)
/** 全屏时 macOS 底部（Dock/系统区域）会遮挡面板底部；右侧边栏整体留底，保证终端最后一行可见。 */
const FULLSCREEN_BOTTOM_PAD_PX = 20
const isFullscreen = ref(false)
let unlistenFullscreenResize: (() => void) | undefined
const contextMenu = ref<ContextMenuState | null>(null)
/** Pending delete after context-menu action (Tauri has no usable window.confirm). */
const pendingDelete = ref<{ path: string; name: string; kind: TreeNode['kind'] } | null>(null)
const deletingPath = ref(false)
const isDesktop = isTauriRuntime()
const panelRoot = ref<HTMLElement | null>(null)
const filesScroller = ref<HTMLElement | null>(null)
/** True while the pointer is over the workspace panel (used so ⌘F follows the view under the cursor). */
const pointerOverPanel = ref(false)
const treeSearchOpen = ref(false)
const treeSearchQuery = ref('')
const treeSearchInput = ref<HTMLInputElement | null>(null)
const treeSearchMatches = ref<WorkspaceEntry[]>([])
const treeSearchIndex = ref(0)
const treeSearchLoading = ref(false)
const treeSearchActivePath = ref('')
let treeSearchSeq = 0
let treeSearchDebounce: ReturnType<typeof setTimeout> | null = null
let resizeStartX = 0
let resizeStartWidth = 0
let resizeClientX = 0
let resizeRaf = 0
let resizeSavedBodyCursor = ''
const iframeFreezeWidthPx = ref<number | null>(null)

const IMAGE_EXTS = new Set(['jpg', 'jpeg', 'png', 'gif', 'webp', 'svg', 'bmp', 'ico'])

function isMediaFile(path: string): 'image' | 'pdf' | null {
  const ext = path.split('.').pop()?.toLowerCase() || ''
  if (IMAGE_EXTS.has(ext)) return 'image'
  if (ext === 'pdf') return 'pdf'
  return null
}

const hasWorkspace = computed(() => !!props.workspaceRoot.trim())
const workspaceName = computed(() => props.workspaceRoot.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || props.workspaceRoot)
const panelStyle = computed(() => ({
  width: `${props.open ? panelWidth.value : RAIL_WIDTH}px`,
  ...(iframeFreezeWidthPx.value != null
    ? { [WORKSPACE_IFRAME_FREEZE_WIDTH_VAR]: `${iframeFreezeWidthPx.value}px` }
    : {}),
  ...(isFullscreen.value ? { paddingBottom: `${FULLSCREEN_BOTTOM_PAD_PX}px` } : {})
}))
const activePreviewTab = computed(() => previewTabs.value.find(item => item.id === activeView.value) ?? null)
const railActiveView = computed<WorkspacePrimaryView>(() =>
  workspaceRailActiveView(activeView.value, previewTabs.value)
)
/** Messages of the conversation this panel is bound to (turn changes only apply then). */
const currentConversationMessages = computed(() => {
  const current = chat.current
  if (!current || !props.workspaceRoot.trim()) return null
  if (props.conversationId && current.id !== props.conversationId) return null
  return current.messages
})
const turnChanges = computed(() => {
  const messages = currentConversationMessages.value
  if (!messages) return null
  return lastTurnFileChanges(messages)
})
const turnChangeFiles = computed<FileChangeSummary[]>(() => turnChanges.value?.files ?? [])
/** Porcelain v2 status is `XY` — `MM` files have both staged and unstaged edits. */
function changeHasStaged(change: GitChange): boolean {
  const x = change.status[0] ?? '.'
  return x !== '.' && x !== '?'
}
function changeHasUnstaged(change: GitChange): boolean {
  if (change.status.startsWith('??') || change.status.startsWith('u')) return true
  const y = change.status[1] ?? '.'
  return y !== '.'
}
const unstagedChanges = computed(() => changes.value.filter(changeHasUnstaged))
const stagedChanges = computed(() => changes.value.filter(changeHasStaged))

/** 变更审阅：左侧文件列表的一行（当前分段的文件按顺序拼成一条连续 Diff 流）。 */
type ReviewEntry = {
  key: string
  path: string
  title: string
  badge: string
  adds: number
  dels: number
  file: FileChangeSummary | null
  change: GitChange | null
}
type ReviewDiffState = {
  loading: boolean
  loaded: boolean
  error: string
  diffLines: DiffLine[]
  diffStats: { adds: number; dels: number }
}
/** 滚动联动：文件头进入容器顶部这一带就算「当前文件」。 */
const REVIEW_SPY_OFFSET_PX = 48
/** 虚拟滚动的行高估算：文件列表固定 28px；Diff 块按首屏估算，挂载后按真实高度测量。 */
const REVIEW_ROW_HEIGHT_PX = 28
const REVIEW_BLOCK_ESTIMATE_PX = 280
const reviewDiffCache = reactive<Record<string, ReviewDiffState>>({})
const activeReviewKey = ref('')
/** 本轮改动条目的缓存 key（与 reviewEntries 的 key 一致）。 */
function turnReviewKey(turnId: string, path: string): string {
  return `turn:${turnId}:${path}`
}
/**
 * 本轮改动只反映这一轮相对轮前基线的实际差异：文件被撤回/还原后实时 diff 归零，
 * 不再算作本轮改动（计数、列表、汇总统计一起消失）。
 */
const visibleTurnFiles = computed<FileChangeSummary[]>(() => {
  const turn = turnChanges.value
  if (!turn) return []
  return turnChangeFiles.value.filter((file) => {
    const state = reviewDiffCache[turnReviewKey(turn.turnId, file.path)]
    if (!state?.loaded || state.error) return true
    return state.diffStats.adds > 0 || state.diffStats.dels > 0
  })
})
const reviewList = ref<HTMLDivElement | null>(null)
const reviewStream = ref<HTMLDivElement | null>(null)
const isWideReview = computed(() => panelWidth.value >= WORKSPACE_REVIEW_SPLIT_MIN_WIDTH)
/** 宽面板且有可审阅内容时才分栏（分段条 + 汇总 + 列表收进左列，右侧 Diff 卡片到顶）；空态 / git 错误仍是单列。 */
const isReviewSplit = computed(() =>
  isWideReview.value && reviewEntries.value.length > 0 && !(gitError.value && changeSegment.value !== 'turn')
)

/** 当前分段标识：切分段 / 换轮次时重置滚动与懒加载窗口。 */
const reviewSegmentKey = computed(() => {
  if (changeSegment.value === 'turn') {
    const current = turnChanges.value
    const conversationId = props.conversationId ?? chat.current?.id ?? ''
    return current && conversationId ? `turn:${conversationId}:${current.turnId}` : 'turn:'
  }
  return `git:${changeSegment.value}`
})

const reviewEntries = computed<ReviewEntry[]>(() => {
  if (changeSegment.value === 'turn') {
    const turn = turnChanges.value
    if (!turn) return []
    return visibleTurnFiles.value.map(file => ({
      key: turnReviewKey(turn.turnId, file.path),
      path: file.path,
      title: file.relPath || file.path,
      badge: file.kind === 'write' ? 'A' : 'M',
      adds: file.adds,
      dels: file.dels,
      file,
      change: null
    }))
  }
  const list = changeSegment.value === 'staged' ? stagedChanges.value : unstagedChanges.value
  return list.map(change => ({
    key: `${changeSegment.value}:${change.path}`,
    path: change.path,
    title: change.path,
    badge: statusLabel(change),
    adds: 0,
    dels: 0,
    file: null,
    change
  }))
})

/**
 * 变更审阅虚拟滚动：文件上百个时只渲染视口附近的列表行与 Diff 块。
 * 左侧列表行高固定 28px；右侧 Diff 块高度不定，先按估算占位，挂载后测量真实高度。
 */
const reviewListVirtualizer = useVirtualizer<HTMLDivElement, HTMLButtonElement>(computed(() => ({
  count: isWideReview.value ? reviewEntries.value.length : 0,
  getScrollElement: () => reviewList.value,
  estimateSize: () => REVIEW_ROW_HEIGHT_PX,
  getItemKey: index => reviewEntries.value[index]?.key ?? index,
  overscan: 6
})))

const reviewStreamVirtualizer = useVirtualizer<HTMLDivElement, HTMLDivElement>(computed(() => ({
  count: reviewEntries.value.length,
  getScrollElement: () => reviewStream.value,
  estimateSize: () => REVIEW_BLOCK_ESTIMATE_PX,
  getItemKey: index => reviewEntries.value[index]?.key ?? index,
  overscan: 2
})))

const reviewListItems = computed(() => reviewListVirtualizer.value.getVirtualItems())
const reviewStreamItems = computed(() => reviewStreamVirtualizer.value.getVirtualItems())
const reviewListRows = computed(() => reviewListItems.value.flatMap(item => {
  const entry = reviewEntries.value[item.index]
  return entry ? [{ item, entry }] : []
}))
const reviewStreamRows = computed(() => reviewStreamItems.value.flatMap(item => {
  const entry = reviewEntries.value[item.index]
  return entry ? [{ item, entry }] : []
}))

function setReviewBlockElement(node: Element | ComponentPublicInstance | null) {
  reviewStreamVirtualizer.value.measureElement(node instanceof HTMLDivElement ? node : null)
}

/** 拆出目录与文件名：窄列表/窄浮层里先省略目录，保住文件名本身不被截断。 */
function splitDisplayPath(path: string): { dir: string; name: string } {
  const normalized = path.replace(/\\/g, '/')
  const index = normalized.lastIndexOf('/')
  if (index < 0) return { dir: '', name: normalized }
  return { dir: normalized.slice(0, index), name: normalized.slice(index + 1) }
}

/** 配合 `.path-truncate-start`（direction: rtl）使用：前置 LRM，避免开头的点号（如 `.venv-token`）被 bidi 重排到行尾。 */
function ltrTail(text: string): string {
  return `\u200E${text}`
}

/** 行内 +/− 统计：Diff 加载完后一律用实时 diffStats；本轮改动加载前先显示记录里的 adds/dels。 */
function reviewEntryStats(entry: ReviewEntry): { adds: number; dels: number; known: boolean } {
  const state = reviewDiffCache[entry.key]
  if (state?.loaded && !state.error) {
    return { adds: state.diffStats.adds, dels: state.diffStats.dels, known: true }
  }
  if (entry.file) return { adds: entry.adds, dels: entry.dels, known: true }
  return { adds: 0, dels: 0, known: false }
}

function clearReviewDiffs() {
  for (const key of Object.keys(reviewDiffCache)) delete reviewDiffCache[key]
  activeReviewKey.value = ''
}

/** 作废本轮改动的 diff 缓存（工作区被外部改动后重新校验）。 */
function clearTurnReviewDiffs() {
  for (const key of Object.keys(reviewDiffCache)) {
    if (key.startsWith('turn:')) delete reviewDiffCache[key]
  }
}

/** 重新拉本轮改动：撤回/还原后的文件会因实时 diff 归零从列表和计数里消失。 */
function refreshTurnReviewDiffs() {
  clearTurnReviewDiffs()
  if (activeView.value !== 'changes' || changeSegment.value !== 'turn') return
  void nextTick(ensureVisibleReviewDiffs)
}

function reviewDiffOf(key: string): ReviewDiffState | undefined {
  return reviewDiffCache[key]
}

function ensureReviewDiff(entry: Pick<ReviewEntry, 'key' | 'path' | 'file' | 'change'>) {
  if (reviewDiffCache[entry.key]) return
  const state: ReviewDiffState = reactive<ReviewDiffState>({
    loading: true,
    loaded: false,
    error: '',
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  })
  reviewDiffCache[entry.key] = state
  const workspaceRoot = props.workspaceRoot
  const isCurrent = () => reviewDiffCache[entry.key] === state
  const finish = () => {
    if (!isCurrent()) return
    state.loading = false
    state.loaded = true
  }
  if (entry.file) {
    const turn = turnChanges.value
    const conversationId = props.conversationId ?? chat.current?.id ?? ''
    if (!turn || !conversationId) {
      finish()
      return
    }
    void getTurnFileDiff(conversationId, turn.turnId, workspaceRoot, entry.path)
      .then((result) => {
        if (!isCurrent()) return
        state.diffLines = (result.diffLines ?? []) as DiffLine[]
        state.diffStats = { adds: result.diffStats?.adds ?? 0, dels: result.diffStats?.dels ?? 0 }
        if (result.baselineMissing) state.error = t('workspace.snapshotMissing')
      })
      .catch((err) => {
        if (!isCurrent()) return
        state.error = err instanceof Error ? err.message : String(err)
      })
      .finally(finish)
    return
  }
  const change = entry.change
  if (!change) {
    finish()
    return
  }
  void getWorkspaceGitDiff(workspaceRoot, entry.path, change.status, props.conversationId)
    .then((result) => {
      if (!isCurrent()) return
      state.diffLines = (result.diffLines ?? []) as DiffLine[]
      state.diffStats = { adds: result.diffStats?.adds ?? 0, dels: result.diffStats?.dels ?? 0 }
    })
    .catch((err) => {
      if (!isCurrent()) return
      state.error = err instanceof Error ? err.message : String(err)
    })
    .finally(finish)
}

/** 本轮改动要整轮校验：全部文件的实时 diff 都拿到，计数和列表才可信。 */
function ensureAllTurnDiffs() {
  const turn = turnChanges.value
  if (!turn) return
  for (const file of turnChangeFiles.value) {
    ensureReviewDiff({
      key: turnReviewKey(turn.turnId, file.path),
      path: file.path,
      file,
      change: null
    })
  }
}

/** 只给渲染窗口里的文件（含 overscan）拉 Diff：文件再多也不会一次性请求全部。 */
function ensureVisibleReviewDiffs() {
  if (activeView.value !== 'changes') return
  if (changeSegment.value === 'turn') {
    ensureAllTurnDiffs()
    return
  }
  const entries = reviewEntries.value
  for (const item of reviewStreamItems.value) {
    const entry = entries[item.index]
    if (entry) ensureReviewDiff(entry)
  }
}

/** 左侧列表点击：右侧连续流滚到对应文件（虚拟列表未挂载的项也能定位）。 */
function scrollToReviewFile(entry: ReviewEntry) {
  const index = reviewEntries.value.findIndex(item => item.key === entry.key)
  if (index < 0) return
  activeReviewKey.value = entry.key
  ensureReviewDiff(entry)
  reviewStreamVirtualizer.value.scrollToIndex(index, { align: 'start', behavior: 'smooth' })
}

/** 滚动联动：高亮当前在视口顶部的文件。 */
function updateActiveReviewKey() {
  const items = reviewStreamItems.value
  if (!items.length) return
  const offset = (reviewStreamVirtualizer.value.scrollOffset ?? 0) + REVIEW_SPY_OFFSET_PX
  let active = items[0]
  for (const item of items) {
    if (item.start <= offset) active = item
    else break
  }
  const entry = reviewEntries.value[active.index]
  if (entry) activeReviewKey.value = entry.key
}

/** 「在标签中打开」：沿用原来的单文件 Diff 标签入口。 */
function openReviewEntryInTab(entry: ReviewEntry) {
  if (entry.file) {
    openTurnChange(entry.file)
    return
  }
  if (entry.change) selectChange(entry.change)
}

/** Row kept highlighted while its context menu is open (hover alone disappears under the overlay). */
const contextSelectedTreePath = computed(() =>
  contextMenu.value?.kind === 'tree' ? contextMenu.value.node.path : ''
)
const contextSelectedChangeKey = computed(() => {
  if (contextMenu.value?.kind !== 'change') return ''
  const change = contextMenu.value.change
  return `${change.staged ? '1' : '0'}:${change.path}`
})
const contextSelectedTabId = computed(() =>
  contextMenu.value?.kind === 'tab' ? contextMenu.value.tabId : ''
)

function changeRowKey(change: GitChange): string {
  return `${change.staged ? '1' : '0'}:${change.path}`
}

/** Drop stale async results when the user switches workspace / tabs quickly. */
let rootLoadSeq = 0
let changesLoadSeq = 0
/** 上次 git 状态签名（status:path），用来发现工作区在别处被改（含本地撤回）。 */
let lastChangesSignature = ''
let changesRefreshInFlight: Promise<void> | null = null
let changesRefreshStartedAt = 0
let changesRefreshQueued = false
/** 当前生效的后台刷新间隔：成功后立刻回到 1.5s，失败按退避增长。 */
let changesRefreshTtlMs = CHANGES_REFRESH_TTL_MS

/**
 * Load the file tree.
 * `silent` keeps the previous tree visible (stale-while-revalidate) so clicks stay snappy.
 */
const sandboxDesktop = ref<{
  url: string
  wsUrl: string | null
  password: string | null
} | null>(null)
const desktopAvailable = computed(() => !!sandboxDesktop.value)

/**
 * 收起态是否显示右侧悬浮胶囊（文件图标）。
 * 展开按钮本来就回到上次视图（默认 files），所以仅在它给不了一步直达时才值得显示：
 * 有变更 / 终端 / 桌面入口，或上次停在非 files 视图（这时点文件图标可一步回文件树）。
 */
const showCollapsedRail = computed(() =>
  changes.value.length > 0 || terminalCount.value > 0 || desktopAvailable.value || activeView.value !== 'files'
)

/**
 * 面板的重挂计数（拿它当 `:key`）。
 *
 * `SandboxDesktopPanel` 只在 `props.wsUrl` **变化**时才重连（容器重建会换随机端口）。
 * websockify 断流 / 服务重启这类场景端口不变，光刷新端点的话点「重连」画面毫无反应——
 * 计数 +1 让 Vue 换一个面板实例，走 `onMounted` → `connect()` 重新建 RFB 连接。
 */
const desktopSessionKey = ref(0)

/**
 * 容器是 agent 第一次跑工具时才创建的，面板打开那一刻通常还没有——所以不能只在
 * onMounted 查一次（那样得关掉面板再打开才看得到按钮）。这里挂一个自适应轮询：
 * 没有端点时 3 秒一次（等容器起来），有了以后 30 秒一次（发现容器被回收就撤掉按钮）。
 */
let desktopPollTimer: ReturnType<typeof setTimeout> | null = null
const DESKTOP_POLL_MISSING_MS = 3000
const DESKTOP_POLL_PRESENT_MS = 30_000
/** 请求失败时的退避上限：3s → 6s → 12s → 24s → 30s。 */
const DESKTOP_POLL_FAILED_MAX_MS = 30_000
/**
 * 当前「还没端点」时的轮询间隔。容器没起来不算失败（仍按 3s 等），只有请求本身
 * 失败才退避——后端卡住时别继续按固定节奏死循环重试。
 */
let desktopPollMissingMs = DESKTOP_POLL_MISSING_MS

function stopDesktopPoll() {
  if (desktopPollTimer != null) {
    clearTimeout(desktopPollTimer)
    desktopPollTimer = null
  }
}

/** 递归 setTimeout：每次按当前状态重新定间隔（没有 3 秒，有了 30 秒）。 */
function scheduleDesktopPoll() {
  stopDesktopPoll()
  const delay = sandboxDesktop.value ? DESKTOP_POLL_PRESENT_MS : desktopPollMissingMs
  desktopPollTimer = setTimeout(async () => {
    desktopPollTimer = null
    const ok = await refreshDesktopAvailability()
    desktopPollMissingMs = nextPollDelayMs(desktopPollMissingMs, ok, {
      baseMs: DESKTOP_POLL_MISSING_MS,
      maxMs: DESKTOP_POLL_FAILED_MAX_MS
    })
    scheduleDesktopPoll()
  }, delay)
}

/** 刷新一次桌面端点。返回 `false` 表示请求失败（不是「容器还没起来」）。 */
async function refreshDesktopAvailability(): Promise<boolean> {
  let ok = true
  try {
    sandboxDesktop.value = await getSandboxDesktop(props.workspaceRoot, props.conversationId)
  } catch {
    sandboxDesktop.value = null
    ok = false
  }
  // 之前停在接管页但容器没了：退回文件，别留一个连不上的黑屏。
  if (!sandboxDesktop.value && activeView.value === 'desktop') {
    activeView.value = 'files'
  }
  return ok
}

/** 切到接管页；端点还没拿到就先刷新一次。 */
async function activateDesktopView() {
  if (!sandboxDesktop.value) await refreshDesktopAvailability()
  if (!sandboxDesktop.value) return
  if (!props.open) workspacePanelStore.setOpen(true)
  activatePrimaryView('desktop')
}

/**
 * 面板里的「重连」：先重新解析端点，再强制重挂面板。
 *
 * 顺序不能反——先拿到最新 URL 再挂载，新实例 `onMounted` 里的 `connect()` 用的就是新地址，
 * 不会先拿旧端口连一次、再被 `wsUrl` 的 watch 掐掉重连。端点没变时刷新是空操作，
 * 真正让连接重来的是 key 变化触发的重挂。
 */
async function reconnectDesktop(): Promise<void> {
  await refreshDesktopAvailability()
  desktopSessionKey.value++
}

async function loadRoot(options?: { silent?: boolean }) {
  const silent = options?.silent === true
  const seq = ++rootLoadSeq
  const workspaceRoot = props.workspaceRoot
  if (!hasWorkspace.value) {
    roots.value = []
    workspaceTransitioning.value = false
    return
  }
  if (!silent) {
    roots.value = []
    loadingFiles.value = true
    error.value = ''
  }
  try {
    const entries = (await listWorkspaceDirectory(workspaceRoot, undefined, props.conversationId)).map(entry => ({ ...entry }))
    if (seq !== rootLoadSeq || props.workspaceRoot !== workspaceRoot) return
    if (silent) {
      roots.value = mergeWorkspaceTreePreserveState(roots.value, entries)
    } else {
      roots.value = entries.map(entry => ({ ...entry }))
      // 根目录重新加载（切换工作区/首次）后重置分批渲染。
      visibleRootCount.value = ROOT_RENDER_INITIAL
    }
    refreshWarning.value = ''
  } catch (err) {
    if (seq !== rootLoadSeq || props.workspaceRoot !== workspaceRoot) return
    const message = err instanceof Error ? err.message : String(err)
    if (silent) {
      console.warn('[WorkspacePanel] background file tree failed', message)
      refreshWarning.value = t('workspace.refreshFailed')
    } else {
      error.value = message
      roots.value = []
    }
  } finally {
    // Always clear transitioning for this seq — silent failures used to leave
    // 「加载工作区…」 stuck forever (headless 500 when conversationId was missing).
    if (seq === rootLoadSeq) {
      workspaceTransitioning.value = false
      if (!silent) loadingFiles.value = false
    }
  }
}

async function toggleDirectory(node: TreeNode) {
  if (node.kind !== 'directory') return
  node.expanded = !node.expanded
  if (!node.expanded || node.children) return
  node.loading = true
  error.value = ''
  try {
    node.children = (await listWorkspaceDirectory(props.workspaceRoot, node.path, props.conversationId)).map(entry => ({ ...entry }))
  } catch (err) {
    node.expanded = false
    error.value = err instanceof Error ? err.message : String(err)
  } finally {
    node.loading = false
  }
}

/** 根目录分批渲染：滚动接近底部时增量渲染下一批根节点。 */
function onFilesScroll() {
  const scroller = filesScroller.value
  if (!scroller) return
  if (scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - ROOT_RENDER_SCROLL_THRESHOLD_PX) {
    if (visibleRootCount.value < roots.value.length) {
      visibleRootCount.value = Math.min(roots.value.length, visibleRootCount.value + ROOT_RENDER_STEP)
    }
  }
}

/**
 * Load git status for the Changes tab and the header badge.
 * `silent` keeps the previous badge count visible and avoids flipping the
 * Changes-tab loading UI (used for background refresh while on Files).
 *
 * Returns `false` only when the request itself failed (drives the background
 * backoff); `null` means the result was stale and must not change the cadence.
 */
async function loadChanges(options?: { silent?: boolean }): Promise<boolean | null> {
  const silent = options?.silent === true
  const seq = ++changesLoadSeq
  const workspaceRoot = props.workspaceRoot
  const conversationId = props.conversationId ?? ''
  if (!hasWorkspace.value) {
    changes.value = []
    workspacePanelStore.setGitBranch(workspaceRoot, conversationId, '')
    gitError.value = null
    return true
  }
  if (!silent) {
    changes.value = []
    loadingChanges.value = true
    error.value = ''
    gitError.value = null
  }
  try {
    const result = await getWorkspaceGitStatus(workspaceRoot, props.conversationId)
    if (seq !== changesLoadSeq || props.workspaceRoot !== workspaceRoot) return null
    changes.value = result.changes
    const signature = result.changes.map(change => `${change.status}:${change.path}`).join('|')
    if (signature !== lastChangesSignature) {
      lastChangesSignature = signature
      // 工作区在别处被改（含本地撤回/还原）：重新校验本轮改动，避免旧 diff 挂在列表上。
      if (!chat.generating) refreshTurnReviewDiffs()
    }
    workspacePanelStore.setGitBranch(workspaceRoot, conversationId, result.branch?.trim() ?? '')
    gitError.value = result.error ?? null
    refreshWarning.value = ''
    return true
  } catch (err) {
    if (seq !== changesLoadSeq || props.workspaceRoot !== workspaceRoot) return null
    const message = err instanceof Error ? err.message : String(err)
    if (silent) {
      console.warn('[WorkspacePanel] background git status failed', message)
      refreshWarning.value = t('workspace.gitRefreshFailed')
    } else {
      changes.value = []
      workspacePanelStore.setGitBranch(workspaceRoot, conversationId, '')
      error.value = message
    }
    return false
  } finally {
    if (!silent && seq === changesLoadSeq) loadingChanges.value = false
  }
}

/** Keep the Changes badge current without overlapping or rapid duplicate git-status requests. */
function refreshChangesBadge(options?: { force?: boolean }) {
  const force = options?.force === true
  const now = Date.now()
  if (changesRefreshInFlight) {
    changesRefreshQueued = changesRefreshQueued || force
    return changesRefreshInFlight
  }
  if (!force && now - changesRefreshStartedAt < changesRefreshTtlMs) return Promise.resolve()

  changesRefreshStartedAt = now
  changesRefreshInFlight = loadChanges({ silent: true })
    .then((ok) => {
      // 只有请求真的失败才退避；成功后立刻回到 1.5s，正常刷新节奏不变。
      if (ok == null) return
      changesRefreshTtlMs = nextPollDelayMs(changesRefreshTtlMs, ok, {
        baseMs: CHANGES_REFRESH_TTL_MS,
        maxMs: CHANGES_REFRESH_MAX_TTL_MS
      })
    })
    .finally(() => {
      changesRefreshInFlight = null
      if (!changesRefreshQueued) return
      changesRefreshQueued = false
      void refreshChangesBadge({ force: true })
    })
  return changesRefreshInFlight
}

/** Switch primary nav immediately; do not reload the file tree (keeps scroll + expanded folders). */
function ensureViewTab(view: WorkspacePrimaryView) {
  if (!viewTabs.value.includes(view)) viewTabs.value = [...viewTabs.value, view]
}

function removeViewTab(view: WorkspacePrimaryView) {
  if (view === 'files') return
  if (viewTabs.value.includes(view)) viewTabs.value = viewTabs.value.filter(item => item !== view)
}

/** Close a view tab (changes / terminal / desktop); the active one hands focus to its neighbour. */
function closeViewTab(view: WorkspacePrimaryView) {
  if (view === 'files') return
  const index = viewTabs.value.indexOf(view)
  if (index < 0) return
  removeViewTab(view)
  // 关「调试终端」视图 tab = 关终端：连同该工作区+会话的终端会话一起关掉，
  // 否则会话留在后台活着，收起态胶囊上的终端数字/图标永远消不掉。
  if (view === 'terminal') {
    for (const tab of workspaceConsoleTabs.value) void consoleStore.close(tab.id)
  }
  if (activeView.value === view) {
    const neighbor = viewTabs.value[index - 1] ?? viewTabs.value[index] ?? 'files'
    activatePrimaryView(neighbor)
  }
}

function activatePrimaryView(nextView: PrimaryView) {
  ensureViewTab(nextView)
  const switching = activeView.value !== nextView
  activeView.value = nextView
  if (nextView === 'files') {
    refreshChangesBadge()
    void nextTick(() => {
      filesScroller.value?.focus({ preventScroll: true })
    })
    return
  }
  if (nextView === 'changes') {
    // Force-refresh only when entering Changes from another tab.
    if (switching) {
      changeSegment.value = visibleTurnFiles.value.length
        ? 'turn'
        : gitError.value
          ? 'unstaged'
          : unstagedChanges.value.length
            ? 'unstaged'
            : stagedChanges.value.length ? 'staged' : 'turn'
      void refreshChangesBadge({ force: true })
    }
    return
  }
}

/** Open a fixed view (from the rail / launcher / shortcut); expands the panel if collapsed. */
function openPrimaryView(view: WorkspacePrimaryView) {
  if (view === 'desktop' && !desktopAvailable.value) return
  if (!props.open) workspacePanelStore.setOpen(true)
  if (view === 'desktop') {
    void activateDesktopView()
    return
  }
  activatePrimaryView(view)
}

/** Icon + label of a header view tab (Cursor-style tab). */
function viewTabMeta(view: WorkspacePrimaryView) {
  switch (view) {
    case 'changes':
      return { icon: GitBranch, label: t('workspace.changesTab') }
    case 'terminal':
      return { icon: SquareTerminal, label: t('workspace.debugTerminal') }
    case 'desktop':
      return { icon: Monitor, label: t('workspace.desktopTab') }
    default:
      return { icon: File, label: workspaceName.value || t('workspace.title') }
  }
}

/** Rail click: active icon collapses the panel, any other icon expands to that view. */
function onRailSelect(view: WorkspacePrimaryView) {
  if (view === 'desktop' && !desktopAvailable.value) return
  if (props.open && activeView.value === view) {
    emit('close')
    return
  }
  openPrimaryView(view)
}

function openTurnChange(file: FileChangeSummary) {
  const current = turnChanges.value
  const conversationId = props.conversationId ?? chat.current?.id ?? ''
  if (!current || !conversationId) return
  openTurnDiff(conversationId, current.turnId, file.path)
}

/** Window/tab regained focus — silent badge refresh (respects 1.5s TTL). */
function onWorkspaceFocusRefresh() {
  if (!hasWorkspace.value) return
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return
  refreshChangesBadge()
  refreshTurnReviewDiffs()
}

function onDocumentVisibilityRefresh() {
  if (document.visibilityState !== 'visible') return
  onWorkspaceFocusRefresh()
}

function reloadPreviewTab(tabItem: PreviewTab) {
  if (tabItem.kind === 'file') void loadFileTab(tabItem)
  else if (tabItem.kind === 'turn-diff') void loadTurnDiffTab(tabItem)
  else void loadDiffTab(tabItem)
}

async function loadFileTab(tabItem: FilePreviewTab) {
  tabItem.loading = true
  tabItem.error = ''
  try {
    const mediaKind = isMediaFile(tabItem.path)
    if (mediaKind && isDesktop) {
      const absPath = workspaceAbsolutePath(props.workspaceRoot, tabItem.path)
      tabItem.preview = { path: absPath, sizeBytes: tabItem.sizeBytes ?? 0, truncated: false, binary: false }
      tabItem.loading = false
      return
    }
    tabItem.preview = await readWorkspaceFile(props.workspaceRoot, tabItem.path, props.conversationId)
  } catch (err) {
    tabItem.preview = null
    tabItem.error = err instanceof Error ? err.message : String(err)
  } finally {
    tabItem.loading = false
  }
}

async function loadDiffTab(tabItem: DiffPreviewTab) {
  tabItem.loading = true
  tabItem.error = ''
  try {
    const result = await getWorkspaceGitDiff(
      props.workspaceRoot,
      tabItem.path,
      tabItem.change.status,
      props.conversationId
    )
    tabItem.mode = result.mode ?? ''
    tabItem.diffLines = (result.diffLines ?? []) as DiffLine[]
    tabItem.diffStats = {
      adds: result.diffStats?.adds ?? 0,
      dels: result.diffStats?.dels ?? 0
    }
  } catch (err) {
    tabItem.diffLines = []
    tabItem.diffStats = { adds: 0, dels: 0 }
    tabItem.error = err instanceof Error ? err.message : String(err)
  } finally {
    tabItem.loading = false
  }
}

async function loadTurnDiffTab(tabItem: TurnDiffPreviewTab) {
  tabItem.loading = true
  tabItem.error = ''
  try {
    const result = await getTurnFileDiff(
      tabItem.conversationId,
      tabItem.turnId,
      props.workspaceRoot,
      tabItem.path
    )
    tabItem.diffLines = (result.diffLines ?? []) as DiffLine[]
    tabItem.diffStats = {
      adds: result.diffStats?.adds ?? 0,
      dels: result.diffStats?.dels ?? 0
    }
    tabItem.baselineMissing = Boolean(result.baselineMissing)
    tabItem.created = Boolean(result.created)
    // 后端给的相对路径优先（`~/...` 契约根与绝对路径在浏览器里对不上）。
    if (result.relPath?.trim()) {
      tabItem.title = result.relPath.trim().split(/[\\/]/).pop() || tabItem.title
    }
    if (result.baselineMissing) {
      tabItem.error = t('workspace.snapshotMissing')
    }
  } catch (err) {
    tabItem.diffLines = []
    tabItem.diffStats = { adds: 0, dels: 0 }
    tabItem.error = err instanceof Error ? err.message : String(err)
  } finally {
    tabItem.loading = false
  }
}

function openTurnDiff(conversationId: string, turnId: string, path: string) {
  if (!props.workspaceRoot.trim()) {
    error.value = t('workspace.selectWorkspaceFirst')
    return
  }
  const id = workspacePreviewTabId('turn-diff', path, turnId)
  const existing = previewTabs.value.find(item => item.id === id)
  if (existing) {
    activeView.value = id
    return
  }
  const relative = workspaceRelativeDisplayPath(path, props.workspaceRoot)
  const tabItem: TurnDiffPreviewTab = {
    id,
    kind: 'turn-diff',
    path,
    title: relative.split(/[\\/]/).pop() || relative,
    loading: false,
    error: '',
    conversationId,
    turnId,
    diffLines: [],
    diffStats: { adds: 0, dels: 0 },
    baselineMissing: false,
    created: false
  }
  previewTabs.value.push(tabItem)
  const reactiveTab = previewTabs.value[previewTabs.value.length - 1] as TurnDiffPreviewTab
  activeView.value = id
  void loadTurnDiffTab(reactiveTab)
}

/** Explicit toolbar refresh — shows loading; still non-blocking for the click handler. */
function refreshActiveTab() {
  if (activeView.value === 'terminal') {
    return
  }
  if (activeView.value === 'files') {
    void loadRoot()
    void refreshChangesBadge({ force: true })
  } else if (activeView.value === 'changes') {
    // 审阅流里的 Diff 走独立缓存：手动刷新时一起作废重拉。
    clearReviewDiffs()
    activeReviewKey.value = reviewEntries.value[0]?.key ?? ''
    void loadChanges()
    void nextTick(ensureVisibleReviewDiffs)
  } else if (activePreviewTab.value) {
    const previewTab = activePreviewTab.value
    if (previewTab.kind === 'file') {
      void loadFileTab(previewTab)
    } else if (previewTab.kind === 'diff') {
      void loadDiffTab(previewTab)
    } else {
      void loadTurnDiffTab(previewTab)
    }
  }
}

/** Refresh file tree and change badge after a completed workspace mutation. */
function refreshWorkspaceAfterMutation() {
  void loadRoot({ silent: true })
  void refreshChangesBadge({ force: true })
  refreshTurnReviewDiffs()
}

function selectFile(node: Pick<TreeNode, 'kind' | 'name' | 'path'> & { sizeBytes?: number }) {
  if (node.kind !== 'file') return
  const id = workspacePreviewTabId('file', node.path)
  const existing = previewTabs.value.find(item => item.id === id)
  if (existing) {
    // Already open: just focus. Reload only via the toolbar refresh button.
    activeView.value = id
    return
  }
  const tabItem: FilePreviewTab = {
    id,
    kind: 'file',
    path: node.path,
    title: node.name,
    loading: false,
    error: '',
    preview: null,
    sizeBytes: node.sizeBytes
  }
  previewTabs.value.push(tabItem)
  const reactiveTab = previewTabs.value[previewTabs.value.length - 1] as FilePreviewTab
  activeView.value = id
  void loadFileTab(reactiveTab)
}

async function openWorkspaceReference(
  path: string,
  target?: { line?: number; endLine?: number }
) {
  const id = workspacePreviewTabId('file', path)
  const existing = previewTabs.value.find(item => item.id === id)
  if (existing) {
    activeView.value = id
    // 已打开的 tab 也要吃下行号：递增 lineSeq 才能让同一行连点两次也重新滚动。
    if (existing.kind === 'file' && target?.line) {
      existing.targetLine = target.line
      existing.targetEndLine = target.endLine
      existing.lineSeq = (existing.lineSeq ?? 0) + 1
    }
    return
  }

  try {
    // Probe first so missing Markdown targets do not leave an empty tab.
    const preview = await readWorkspaceFile(props.workspaceRoot, path, props.conversationId)
    const mediaKind = isMediaFile(path)
    const tabItem: FilePreviewTab = {
      id,
      kind: 'file',
      path,
      title: path.split('/').pop() || path,
      loading: false,
      error: '',
      preview: mediaKind && isDesktop
        ? {
            path: workspaceAbsolutePath(props.workspaceRoot, path),
            sizeBytes: preview.sizeBytes,
            truncated: false,
            binary: false
          }
        : preview,
      sizeBytes: preview.sizeBytes,
      ...(target?.line ? { targetLine: target.line, targetEndLine: target.endLine, lineSeq: 1 } : {})
    }
    previewTabs.value.push(tabItem)
    activeView.value = id
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err)
    console.warn('[WorkspacePanel] Markdown reference target is unavailable', { path, message })
  }
}

async function openMarkdownReference(href: string) {
  const sourceTab = activePreviewTab.value
  const sourcePath = sourceTab?.kind === 'file' ? sourceTab.path : undefined
  if (!sourcePath) {
    console.warn('[WorkspacePanel] Markdown reference has no active source file', href)
    return
  }

  const reference = resolveWorkspaceMarkdownReference(props.workspaceRoot, sourcePath, href)
  try {
    error.value = ''
    if (reference.kind === 'external') {
      await openExternalUrl(reference.url)
      return
    }
    if (reference.kind === 'workspace') {
      await openWorkspaceReference(reference.path)
      return
    }
    if (reference.kind === 'local') {
      if (!isDesktop) throw new Error(t('workspace.webCannotOpenOutside'))
      await openPathWithDefaultApp(reference.path)
      return
    }
    throw new Error(t('workspace.unsupportedLink', { label: reference.label }))
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err)
    console.warn('[WorkspacePanel] Failed to open Markdown reference', { href, message })
  }
}

function selectChange(change: GitChange) {
  const id = workspacePreviewTabId('diff', change.path)
  const existing = previewTabs.value.find(item => item.id === id)
  if (existing) {
    activeView.value = id
    return
  }
  const tabItem: DiffPreviewTab = {
    id,
    kind: 'diff',
    path: change.path,
    title: change.path.split('/').pop() || change.path,
    loading: false,
    error: '',
    change,
    mode: '',
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  }
  previewTabs.value.push(tabItem)
  const reactiveTab = previewTabs.value[previewTabs.value.length - 1] as DiffPreviewTab
  activeView.value = id
  void loadDiffTab(reactiveTab)
}

function activatePreviewTab(tabId: string) {
  // Switching tabs must not reload — keep cached preview until explicit refresh.
  activeView.value = tabId
}

function closePreviewTabs(targetId: string, action: WorkspaceTabCloseAction = 'close') {
  const ids = previewTabs.value.map(item => item.id)
  const closingIds = workspaceTabIdsToClose(ids, targetId, action)
  const target = previewTabs.value.find(item => item.id === targetId)
  const defaultView: PrimaryView = 'terminal'
  const fallback: PrimaryView = target?.kind === 'diff' || target?.kind === 'turn-diff' ? 'changes' : defaultView
  activeView.value = workspaceActiveAfterClose(ids, activeView.value, closingIds, targetId, fallback)
  previewTabs.value = previewTabs.value.filter(item => !closingIds.includes(item.id))
}

function statusLabel(change: GitChange) {
  return `${change.staged ? 'S' : ''}${change.status}`
}

function beginResize(event: MouseEvent) {
  if (event.button !== 0) return
  event.preventDefault()
  resizing.value = true
  resizeStartX = event.clientX
  resizeClientX = event.clientX
  resizeStartWidth = panelWidth.value
  const freezeWidth = visibleIframeOffsetWidth(panelRoot.value)
  iframeFreezeWidthPx.value = freezeWidth
  if (freezeWidth != null) {
    console.info('[WorkspacePanel] Freeze preview iframe during panel resize', freezeWidth)
  }
  resizeSavedBodyCursor = document.body.style.cursor
  document.body.style.cursor = 'col-resize'
  window.addEventListener('mousemove', resizePanel)
  window.addEventListener('mouseup', finishResize)
  window.addEventListener('blur', finishResize)
}

function applyPendingResizeWidth() {
  panelWidth.value = clampWorkspacePanelWidth(resizeStartWidth + resizeStartX - resizeClientX)
}

function resizePanel(event: MouseEvent) {
  resizeClientX = event.clientX
  if (resizeRaf) return
  resizeRaf = requestAnimationFrame(() => {
    resizeRaf = 0
    applyPendingResizeWidth()
  })
}

function finishResize() {
  if (!resizing.value) return
  resizing.value = false
  if (resizeRaf) {
    cancelAnimationFrame(resizeRaf)
    resizeRaf = 0
  }
  applyPendingResizeWidth()
  iframeFreezeWidthPx.value = null
  document.body.style.cursor = resizeSavedBodyCursor
  localStorage.setItem(WIDTH_STORAGE_KEY, String(panelWidth.value))
  window.removeEventListener('mousemove', resizePanel)
  window.removeEventListener('mouseup', finishResize)
  window.removeEventListener('blur', finishResize)
}

function handleViewportResize() {
  panelWidth.value = clampWorkspacePanelWidth(panelWidth.value)
}

function menuPosition(event: MouseEvent, menuHeight: number) {
  window.getSelection()?.removeAllRanges()
  return clampContextMenuPosition(event.clientX, event.clientY, window.innerWidth, window.innerHeight, 208, menuHeight)
}

function openTreeContextMenu(event: MouseEvent, node: TreeNode) {
  // Extra room for the destructive Delete row + separator.
  contextMenu.value = { kind: 'tree', node, ...menuPosition(event, isDesktop ? 290 : 234) }
}

function openChangeContextMenu(event: MouseEvent, change: GitChange) {
  contextMenu.value = { kind: 'change', change, ...menuPosition(event, isDesktop ? 206 : 174) }
}

function openTabContextMenu(event: MouseEvent, tabId: string) {
  contextMenu.value = { kind: 'tab', tabId, ...menuPosition(event, isDesktop ? 282 : 250) }
}

function closeContextMenu() {
  contextMenu.value = null
}

async function runPathAction(path: string, action: 'copy-absolute' | 'copy-relative' | 'reveal') {
  const absolutePath = workspaceAbsolutePath(props.workspaceRoot, path)
  if (action === 'reveal') {
    await revealInFinder(absolutePath, props.conversationId, props.workspaceRoot)
    return
  }
  // 复制失败不抛给菜单的 catch：那里显示的是工作区错误，和剪贴板无关。
  if (!(await writeClipboardText(action === 'copy-absolute' ? absolutePath : path))) {
    chat.showUiToast(t('common.copyFailed'), 'error')
  }
}

async function runTreeContextAction(
  action: 'preview' | 'open-system' | 'copy-absolute' | 'copy-relative' | 'reveal' | 'refresh' | 'delete'
) {
  const menu = contextMenu.value
  closeContextMenu()
  if (menu?.kind !== 'tree') return
  const node = menu.node
  try {
    if (action === 'preview') {
      if (node.kind === 'directory') await toggleDirectory(node)
      else await selectFile(node)
    } else if (action === 'open-system') {
      await openPathWithDefaultApp(workspaceAbsolutePath(props.workspaceRoot, node.path))
    } else if (action === 'refresh') await loadRoot()
    else if (action === 'delete') {
      pendingDelete.value = { path: node.path, name: node.name, kind: node.kind }
    } else await runPathAction(node.path, action)
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  }
}

function previewTabMatchesDeletedPath(
  tabPath: string,
  deletedPath: string,
  deletedKind: TreeNode['kind']
): boolean {
  if (tabPath === deletedPath) return true
  if (deletedKind !== 'directory') return false
  return tabPath === deletedPath || tabPath.startsWith(`${deletedPath}/`)
}

function closeTabsForDeletedPath(deletedPath: string, deletedKind: TreeNode['kind']) {
  const closing = previewTabs.value.filter(tab =>
    previewTabMatchesDeletedPath(tab.path, deletedPath, deletedKind)
  )
  if (closing.length === 0) return
  const closingIds = new Set(closing.map(tab => tab.id))
  const ids = previewTabs.value.map(item => item.id)
  const fallback: PrimaryView = closing.some(tab => tab.kind === 'diff' || tab.kind === 'turn-diff')
    ? 'changes'
    : 'files'
  const primaryClosedId = closing[0]!.id
  activeView.value = workspaceActiveAfterClose(
    ids,
    activeView.value,
    [...closingIds],
    primaryClosedId,
    fallback
  )
  previewTabs.value = previewTabs.value.filter(item => !closingIds.has(item.id))
}

/** Remove a deleted entry in place so expanded folders stay open. */
function removeNodeFromTree(nodes: TreeNode[], path: string): boolean {
  const index = nodes.findIndex(node => node.path === path)
  if (index >= 0) {
    nodes.splice(index, 1)
    return true
  }
  for (const node of nodes) {
    if (node.children && removeNodeFromTree(node.children, path)) return true
  }
  return false
}

async function confirmPendingDelete() {
  const target = pendingDelete.value
  if (!target || deletingPath.value) return
  deletingPath.value = true
  error.value = ''
  try {
    await deleteWorkspacePath(props.workspaceRoot, target.path, props.conversationId)
    console.info('[WorkspacePanel] deleted workspace path', target.path)
    closeTabsForDeletedPath(target.path, target.kind)
    if (!removeNodeFromTree(roots.value, target.path)) {
      await loadRoot({ silent: true })
    }
    pendingDelete.value = null
    void refreshChangesBadge({ force: true })
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err)
    console.warn('[WorkspacePanel] delete workspace path failed', message)
    error.value = message
  } finally {
    deletingPath.value = false
  }
}

async function runChangeContextAction(action: 'diff' | 'preview' | 'copy-absolute' | 'copy-relative' | 'reveal') {
  const menu = contextMenu.value
  closeContextMenu()
  if (menu?.kind !== 'change') return
  try {
    if (action === 'diff') await selectChange(menu.change)
    else if (action === 'preview') {
      await selectFile({ kind: 'file', name: menu.change.path.split('/').pop() || menu.change.path, path: menu.change.path })
    } else await runPathAction(menu.change.path, action)
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  }
}

async function runTabContextAction(action: WorkspaceTabCloseAction | 'copy-absolute' | 'copy-relative' | 'reveal' | 'refresh') {
  const menu = contextMenu.value
  closeContextMenu()
  if (menu?.kind !== 'tab') return
  const tabItem = previewTabs.value.find(item => item.id === menu.tabId)
  if (!tabItem) return
  try {
    if (action === 'close' || action === 'close-others' || action === 'close-right' || action === 'close-all') {
      closePreviewTabs(tabItem.id, action)
    } else if (action === 'refresh') {
      await reloadPreviewTab(tabItem)
    } else await runPathAction(tabItem.path, action)
  } catch (err) {
    error.value = err instanceof Error ? err.message : String(err)
  }
}

function handleDocumentKeydown(event: KeyboardEvent) {
  if (event.key !== 'Escape') return
  if (pendingDelete.value) {
    if (!deletingPath.value) pendingDelete.value = null
    return
  }
  if (launcherOpen.value) {
    closeLauncher()
    return
  }
  if (treeSearchOpen.value) {
    closeTreeSearch()
    return
  }
  closeContextMenu()
}

const treeSearchMatchCountLabel = computed(() => {
  if (!treeSearchQuery.value.trim()) return '0/0'
  if (!treeSearchMatches.value.length) return '0/0'
  return `${treeSearchIndex.value + 1}/${treeSearchMatches.value.length}`
})

function openTreeSearch() {
  treeSearchOpen.value = true
  void nextTick(() => {
    treeSearchInput.value?.focus()
    treeSearchInput.value?.select()
  })
}

function closeTreeSearch() {
  treeSearchOpen.value = false
  treeSearchQuery.value = ''
  treeSearchMatches.value = []
  treeSearchIndex.value = 0
  treeSearchActivePath.value = ''
  treeSearchLoading.value = false
  if (treeSearchDebounce != null) {
    clearTimeout(treeSearchDebounce)
    treeSearchDebounce = null
  }
}

async function ensureTreePathVisible(relativePath: string): Promise<TreeNode | null> {
  const normalized = relativePath.replace(/\\/g, '/')
  if (!roots.value.length) await loadRoot({ silent: true })
  // 分批渲染下确保命中路径的根节点已渲染（搜索定位需要节点在 DOM 中）。
  const first = normalized.split('/')[0]
  if (first) {
    const rootIndex = roots.value.findIndex(node => node.path === first)
    if (rootIndex >= 0) {
      visibleRootCount.value = Math.max(visibleRootCount.value, rootIndex + 1)
    }
  }
  for (const dir of workspacePathAncestorDirs(normalized)) {
    let node = findWorkspaceTreeNode(roots.value, dir)
    if (!node) {
      // Parent missing from current tree (e.g. filtered); reload root once.
      await loadRoot({ silent: true })
      node = findWorkspaceTreeNode(roots.value, dir)
    }
    if (!node || node.kind !== 'directory') return null
    if (!node.expanded) node.expanded = true
    if (!node.children) {
      node.loading = true
      try {
        node.children = (
          await listWorkspaceDirectory(props.workspaceRoot, node.path, props.conversationId)
        ).map(entry => ({ ...entry }))
      } catch (err) {
        node.expanded = false
        console.warn('[WorkspacePanel] expand for search failed', err)
        return null
      } finally {
        node.loading = false
      }
    }
  }
  return findWorkspaceTreeNode(roots.value, normalized)
}

async function focusTreeSearchMatch(index: number) {
  const match = treeSearchMatches.value[index]
  if (!match) return
  treeSearchIndex.value = index
  treeSearchActivePath.value = match.path
  await ensureTreePathVisible(match.path)
  await nextTick()
  const scroller = filesScroller.value
  if (!scroller) return
  const row = scroller.querySelector(
    `[data-workspace-tree-path="${CSS.escape(match.path)}"]`
  ) as HTMLElement | null
  row?.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

async function runTreeSearch(query: string) {
  const q = query.trim()
  const seq = ++treeSearchSeq
  if (!q || !hasWorkspace.value) {
    treeSearchMatches.value = []
    treeSearchIndex.value = 0
    treeSearchActivePath.value = ''
    treeSearchLoading.value = false
    return
  }
  treeSearchLoading.value = true
  try {
    const hits = await searchWorkspaceEntries(props.workspaceRoot, q, 80, props.conversationId)
    if (seq !== treeSearchSeq) return
    treeSearchMatches.value = hits
    treeSearchIndex.value = 0
    if (hits.length) await focusTreeSearchMatch(0)
    else treeSearchActivePath.value = ''
  } catch (err) {
    if (seq !== treeSearchSeq) return
    console.warn('[WorkspacePanel] tree search failed', err)
    treeSearchMatches.value = []
    treeSearchActivePath.value = ''
  } finally {
    if (seq === treeSearchSeq) treeSearchLoading.value = false
  }
}

function scheduleTreeSearch(query: string) {
  if (treeSearchDebounce != null) clearTimeout(treeSearchDebounce)
  treeSearchDebounce = setTimeout(() => {
    treeSearchDebounce = null
    void runTreeSearch(query)
  }, 200)
}

function stepTreeSearchMatch(direction: 1 | -1) {
  const count = treeSearchMatches.value.length
  if (!count) return
  const next = (treeSearchIndex.value + direction + count) % count
  void focusTreeSearchMatch(next)
}

function onTreeSearchKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    event.preventDefault()
    event.stopPropagation()
    closeTreeSearch()
  } else if (event.key === 'Enter') {
    event.preventDefault()
    stepTreeSearchMatch(event.shiftKey ? -1 : 1)
  }
}

// ---- ＋ launcher (search files + jump to fixed views) ----
const launcherOpen = ref(false)
const launcherQuery = ref('')
const launcherInput = ref<HTMLInputElement | null>(null)
const launcherResults = ref<WorkspaceEntry[]>([])
const launcherLoading = ref(false)
let launcherSeq = 0
let launcherDebounce: ReturnType<typeof setTimeout> | null = null

function openLauncher() {
  launcherOpen.value = true
  launcherQuery.value = ''
  launcherResults.value = []
  void nextTick(() => {
    launcherInput.value?.focus()
    launcherInput.value?.select()
  })
}

function closeLauncher() {
  launcherOpen.value = false
  launcherQuery.value = ''
  launcherResults.value = []
  launcherLoading.value = false
  if (launcherDebounce != null) {
    clearTimeout(launcherDebounce)
    launcherDebounce = null
  }
}

function toggleLauncher() {
  if (launcherOpen.value) closeLauncher()
  else openLauncher()
}

function openLauncherWithSearch() {
  if (!props.open) workspacePanelStore.setOpen(true)
  openLauncher()
}

async function runLauncherSearch(query: string) {
  const q = query.trim()
  const seq = ++launcherSeq
  if (!q || !hasWorkspace.value) {
    launcherResults.value = []
    launcherLoading.value = false
    return
  }
  launcherLoading.value = true
  try {
    const hits = await searchWorkspaceEntries(props.workspaceRoot, q, 30, props.conversationId)
    if (seq !== launcherSeq) return
    launcherResults.value = hits
  } catch (err) {
    if (seq !== launcherSeq) return
    console.warn('[WorkspacePanel] launcher search failed', err)
    launcherResults.value = []
  } finally {
    if (seq === launcherSeq) launcherLoading.value = false
  }
}

function selectLauncherEntry(entry: WorkspaceEntry) {
  closeLauncher()
  if (entry.kind === 'file') {
    selectFile(entry)
    return
  }
  openPrimaryView('files')
  void ensureTreePathVisible(entry.path)
}

function runLauncherAction(action: 'files' | 'changes' | 'terminal' | 'desktop' | 'turn-changes') {
  closeLauncher()
  if (action === 'turn-changes') {
    changeSegment.value = 'turn'
    openPrimaryView('changes')
    return
  }
  openPrimaryView(action)
}

/** Global workspace shortcuts: ⌘⇧B toggle, ⌘P launcher, ⌘E changes, ⌘J terminal, ⌘W close doc tab. */
function onGlobalWorkspaceShortcut(event: KeyboardEvent) {
  if (event.defaultPrevented || event.altKey) return
  if (!event.metaKey && !event.ctrlKey) return
  const key = event.key.toLocaleLowerCase()
  if (key === 'b' && event.shiftKey) {
    event.preventDefault()
    event.stopPropagation()
    workspacePanelStore.toggleOpen()
    return
  }
  if (event.shiftKey) return
  if (key === 'p') {
    event.preventDefault()
    event.stopPropagation()
    openLauncherWithSearch()
    return
  }
  if (key === 'e') {
    event.preventDefault()
    event.stopPropagation()
    openPrimaryView(changes.value.length ? 'changes' : 'files')
    return
  }
  if (key === 'j') {
    event.preventDefault()
    event.stopPropagation()
    openPrimaryView('terminal')
    return
  }
  if (key === 'w') {
    if (!props.open) return
    const active = activeView.value
    if (!isWorkspacePrimaryView(active) && previewTabs.value.some(tab => tab.id === active)) {
      event.preventDefault()
      event.stopPropagation()
      closePreviewTabs(active, 'close')
    }
  }
}

function isWorkspaceFilesFindTarget(event: KeyboardEvent): boolean {
  if (activeView.value !== 'files' || !hasWorkspace.value) return false
  const panel = panelRoot.value
  if (!panel) return false

  const active = document.activeElement instanceof Element ? document.activeElement : null
  const target = event.target instanceof Element ? event.target : null
  // File preview owns ⌘F while a preview tab is active / focused.
  if (target?.closest('[data-workspace-file-preview]') || active?.closest('[data-workspace-file-preview]')) {
    return false
  }

  // Prefer the pane under the cursor so ⌘F works while browsing files even if
  // the chat composer still holds keyboard focus.
  if (pointerOverPanel.value) return true
  if (active && panel.contains(active)) return true
  if (target && panel.contains(target)) return true
  return false
}

function onGlobalTreeFindShortcut(event: KeyboardEvent) {
  if (event.key.toLocaleLowerCase() !== 'f' || (!event.metaKey && !event.ctrlKey)) return
  if (event.defaultPrevented || !isWorkspaceFilesFindTarget(event)) return
  event.preventDefault()
  event.stopPropagation()
  event.stopImmediatePropagation()
  openTreeSearch()
}

const normalizedWorkspaceRoot = computed(() => props.workspaceRoot.trim().replace(/[\\/]+$/, ''))
const normalizedConversationId = computed(() => props.conversationId?.trim() ?? '')
let loadedWorkspaceRoot = ''
let loadedConversationId = ''

/** Lightweight doc-tab snapshot persisted per conversation (content reloads on restore). */
function snapshotPreviewTabs(): PersistedWorkspaceDocTab[] {
  return previewTabs.value.map((tab) => {
    if (tab.kind === 'file') {
      return { id: tab.id, kind: 'file', path: tab.path, title: tab.title }
    }
    if (tab.kind === 'diff') {
      return { id: tab.id, kind: 'diff', path: tab.path, title: tab.title, change: { ...tab.change } }
    }
    return {
      id: tab.id,
      kind: 'turn-diff',
      path: tab.path,
      title: tab.title,
      conversationId: tab.conversationId,
      turnId: tab.turnId
    }
  })
}

function persistConversationTabs(conversationId: string) {
  const id = conversationId.trim()
  if (!id) return
  workspacePanelStore.saveConversationTabs(id, {
    activeView: activeView.value,
    viewTabs: [...viewTabs.value],
    docTabs: snapshotPreviewTabs()
  })
}

function restoreConversationTabs(conversationId: string) {
  const state = workspacePanelStore.readConversationTabs(conversationId)
  if (!state) {
    previewTabs.value = []
    viewTabs.value = ['files']
    activeView.value = 'files'
    return
  }
  const restored: PreviewTab[] = []
  for (const saved of state.docTabs) {
    if (saved.kind === 'file') {
      restored.push({
        id: saved.id,
        kind: 'file',
        path: saved.path,
        title: saved.title,
        loading: false,
        error: '',
        preview: null
      })
    } else if (saved.kind === 'diff' && saved.change) {
      restored.push({
        id: saved.id,
        kind: 'diff',
        path: saved.path,
        title: saved.title,
        loading: false,
        error: '',
        change: {
          path: saved.change.path,
          status: saved.change.status,
          staged: saved.change.staged,
          ...(saved.change.originalPath ? { originalPath: saved.change.originalPath } : {})
        },
        mode: '',
        diffLines: [],
        diffStats: { adds: 0, dels: 0 }
      })
    } else if (saved.kind === 'turn-diff' && saved.turnId && saved.conversationId) {
      restored.push({
        id: saved.id,
        kind: 'turn-diff',
        path: saved.path,
        title: saved.title,
        loading: false,
        error: '',
        conversationId: saved.conversationId,
        turnId: saved.turnId,
        diffLines: [],
        diffStats: { adds: 0, dels: 0 },
        baselineMissing: false,
        created: false
      })
    }
  }
  previewTabs.value = restored
  viewTabs.value = state.viewTabs?.length ? [...state.viewTabs] : ['files']
  const wanted = state.activeView
  const validTab = restored.some(tab => tab.id === wanted)
  const validPrimary = isWorkspacePrimaryView(wanted) && (wanted !== 'desktop' || desktopAvailable.value)
  activeView.value = validTab || validPrimary ? wanted : 'files'
  if (isWorkspacePrimaryView(activeView.value)) ensureViewTab(activeView.value)
  for (const tab of previewTabs.value) reloadPreviewTab(tab)
}

function resetWorkspaceSurface(nextRoot: string, nextConversationId: string) {
  const previousRoot = loadedWorkspaceRoot
  const previousConversationId = loadedConversationId
  if (previousConversationId) persistConversationTabs(previousConversationId)
  loadedWorkspaceRoot = nextRoot
  loadedConversationId = nextConversationId
  previewTabs.value = []
  viewTabs.value = ['files']
  roots.value = []
  changes.value = []
  clearReviewDiffs()
  lastChangesSignature = ''
  workspacePanelStore.setGitBranch(previousRoot, previousConversationId, '')
  workspacePanelStore.setGitBranch(nextRoot, nextConversationId, '')
  workspaceTransitioning.value = Boolean(nextRoot)
  gitError.value = null
  error.value = ''
  refreshWarning.value = ''
  activeView.value = 'files'
  closeTreeSearch()
  closeContextMenu()
  closeLauncher()
  // 换工作区 = 换后端状态：退避清零，新工作区仍按正常节奏刷新。
  changesRefreshTtlMs = CHANGES_REFRESH_TTL_MS
  desktopPollMissingMs = DESKTOP_POLL_MISSING_MS
  // Invalidate in-flight loads from the previous workspace.
  rootLoadSeq++
  changesLoadSeq++
  if (nextConversationId) restoreConversationTabs(nextConversationId)
  void loadRoot({ silent: true })
  void refreshChangesBadge({ force: true })
}

function onConversationChanged(nextConversationId: string) {
  const previousId = loadedConversationId
  if (previousId) persistConversationTabs(previousId)
  loadedConversationId = nextConversationId
  previewTabs.value = []
  viewTabs.value = ['files']
  activeView.value = 'files'
  clearReviewDiffs()
  lastChangesSignature = ''
  closeContextMenu()
  closeLauncher()
  restoreConversationTabs(nextConversationId)
  // Hydration can open the panel with workspaceRoot before conversationId.
  // Headless/docker rejects workspace APIs without conversationId — reload once id arrives.
  if (hasWorkspace.value && nextConversationId && !previousId) {
    void loadRoot({ silent: roots.value.length > 0 })
    void refreshChangesBadge({ force: true })
  }
}

watch(
  [normalizedWorkspaceRoot, normalizedConversationId],
  ([nextRoot, nextConversationId], previous) => {
    const previousRoot = previous?.[0] ?? ''
    const previousConversationId = previous?.[1] ?? ''
    // Conversation hydration can briefly expose an empty root while refreshing.
    // Do not destroy the user's open tabs and diff state for that transient value.
    if (!nextRoot && previousRoot && loadedWorkspaceRoot) return

    const rootChanged = nextRoot !== loadedWorkspaceRoot
    if (rootChanged) {
      resetWorkspaceSurface(nextRoot, nextConversationId)
      return
    }

    // Same workspace: ignore a transient empty conversation id during switch.
    if (!nextConversationId && previousConversationId && loadedConversationId) return
    if (nextConversationId === loadedConversationId) return
    onConversationChanged(nextConversationId)
  },
  { immediate: true }
)

watch(
  () => chat.generating,
  (generating, wasGenerating) => {
    if (!wasGenerating || generating || !hasWorkspace.value) return
    const current = chat.current
    if (current?.id !== props.conversationId || !lastTurnFileChanges(current?.messages)) return
    refreshWorkspaceAfterMutation()
  }
)

watch(
  () => workspacePanelStore.pendingTurnDiff,
  (request) => {
    if (!request) return
    const pending = workspacePanelStore.consumePendingTurnDiff()
    if (!pending) return
    void openTurnDiff(pending.conversationId, pending.turnId, pending.path)
  }
)

// 对话区改动摘要的「查看本轮改动」入口：打开变更视图并落在本轮改动段。
watch(
  () => workspacePanelStore.pendingTurnChanges,
  (request) => {
    if (!request) return
    const pending = workspacePanelStore.consumePendingTurnChanges()
    if (!pending) return
    changeSegment.value = 'turn'
    openPrimaryView('changes')
  }
)

/** 聊天区 `pointer-file://` 链接：定位到该工作区文件（切会话后丢弃过期请求）。 */
function applyPendingWorkspaceFile(request: WorkspaceFileRequest | null) {
  if (!request) return
  const currentId = props.conversationId ?? chat.current?.id ?? ''
  if (request.conversationId && currentId && request.conversationId !== currentId) {
    console.warn('[WorkspacePanel] ignore workspace file request from another conversation', request)
    return
  }
  void openWorkspaceReference(request.path, { line: request.line, endLine: request.endLine })
}

watch(
  () => workspacePanelStore.pendingWorkspaceFile,
  (request) => {
    if (!request) return
    applyPendingWorkspaceFile(workspacePanelStore.consumePendingWorkspaceFile())
  }
)

watch(treeSearchQuery, query => {
  if (!treeSearchOpen.value) return
  scheduleTreeSearch(query)
})

watch(activeView, view => {
  if (view !== 'files' && treeSearchOpen.value) closeTreeSearch()
})

// 行号高亮常驻在正在看的那个文件上：切走 tab 就把它的定位请求清掉，回来不再亮。
// tab 用 v-show 常驻不卸载，所以清的是 tab 上的 targetLine，预览侧 watch 到后清高亮。
watch(activeView, (view, previous) => {
  const left = previewTabs.value.find(tab => tab.id === previous)
  if (!left || left.kind !== 'file' || left.id === view) return
  left.targetLine = undefined
  left.targetEndLine = undefined
})

// 变更审阅：切分段 / 换轮次 / 进入变更视图时，回到流顶部并重置高亮。
watch(
  [changeSegment, reviewSegmentKey, activeView],
  ([, , view]) => {
    if (view !== 'changes') return
    refreshTurnReviewDiffs()
    activeReviewKey.value = reviewEntries.value[0]?.key ?? ''
    void nextTick(() => {
      reviewStreamVirtualizer.value.scrollToOffset(0)
      ensureVisibleReviewDiffs()
    })
  },
  { immediate: true }
)

// 渲染窗口变化（滚动 / 列表增删）：给窗口内文件补拉 Diff，并同步左侧高亮。
watch(reviewStreamItems, () => {
  ensureVisibleReviewDiffs()
  updateActiveReviewKey()
})

// 文件列表变化（轮询刷新 / 本轮新改动）：保持高亮有效并补拉窗口内文件。
watch(
  () => reviewEntries.value.map(entry => entry.key).join('|'),
  () => {
    if (activeView.value !== 'changes') return
    if (!reviewEntries.value.some(entry => entry.key === activeReviewKey.value)) {
      activeReviewKey.value = reviewEntries.value[0]?.key ?? ''
    }
    void nextTick(ensureVisibleReviewDiffs)
  }
)

// Persist the active view + doc tabs per conversation whenever the tab set changes.
watch(
  [() => previewTabs.value.map(tab => tab.id).join('|'), activeView],
  () => {
    if (!loadedConversationId) return
    persistConversationTabs(loadedConversationId)
  }
)

// Keep the active tab visible when the strip overflows horizontally.
watch(activeView, async () => {
  await nextTick()
  const active = tabStrip.value?.querySelector('.workspace-tab.is-active')
  active?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' })
})

watch(launcherQuery, query => {
  if (!launcherOpen.value) return
  if (launcherDebounce != null) clearTimeout(launcherDebounce)
  launcherDebounce = setTimeout(() => {
    launcherDebounce = null
    void runLauncherSearch(query)
  }, 500)
})

// A rail icon disappears when its condition is gone → leave that view for Files.
watch(
  () => changes.value.length,
  (next, previous) => {
    if (previous > 0 && next === 0) {
      if (activeView.value === 'changes') activeView.value = 'files'
      removeViewTab('changes')
    }
  }
)
// 终端 tab 全部关掉 → 收起调试终端视图 tab。
// 用「所有终端 tab 数」而不是角标数：shell 自己退出（exited）时 tab 还留着看输出，视图不能跟着被摘掉。
watch(
  () => workspaceConsoleTabs.value.length,
  (next, previous) => {
    if (previous > 0 && next === 0) {
      if (activeView.value === 'terminal') activeView.value = 'files'
      removeViewTab('terminal')
    }
  }
)
watch(desktopAvailable, (available, wasAvailable) => {
  if (wasAvailable && !available) {
    if (activeView.value === 'desktop') activeView.value = 'files'
    removeViewTab('desktop')
  }
})

async function refreshFullscreenState() {
  if (!isTauriRuntime()) return
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    isFullscreen.value = await getCurrentWindow().isFullscreen()
  } catch (err) {
    console.warn('[WorkspacePanel] fullscreen state check failed', err)
  }
}

function watchFullscreenState() {
  if (!isTauriRuntime()) return
  void refreshFullscreenState()
  void import('@tauri-apps/api/window')
    .then(({ getCurrentWindow }) => getCurrentWindow().onResized(() => { void refreshFullscreenState() }))
    .then(unlisten => { unlistenFullscreenResize = unlisten })
    .catch(err => console.warn('[WorkspacePanel] fullscreen resize listener failed', err))
}

onMounted(() => {
  void refreshDesktopAvailability()
  scheduleDesktopPoll()
  watchFullscreenState()
  window.addEventListener('resize', handleViewportResize)
  window.addEventListener('scroll', closeContextMenu, true)
  document.addEventListener('keydown', handleDocumentKeydown)
  window.addEventListener('keydown', onGlobalTreeFindShortcut, true)
  window.addEventListener('keydown', onGlobalWorkspaceShortcut, true)
  window.addEventListener('focus', onWorkspaceFocusRefresh)
  document.addEventListener('visibilitychange', onDocumentVisibilityRefresh)
  const pending = workspacePanelStore.consumePendingTurnDiff()
  if (pending) void openTurnDiff(pending.conversationId, pending.turnId, pending.path)
  applyPendingWorkspaceFile(workspacePanelStore.consumePendingWorkspaceFile())
})

onBeforeUnmount(() => {
  if (loadedConversationId) persistConversationTabs(loadedConversationId)
  stopDesktopPoll()
  finishResize()
  unlistenFullscreenResize?.()
  window.removeEventListener('resize', handleViewportResize)
  window.removeEventListener('scroll', closeContextMenu, true)
  document.removeEventListener('keydown', handleDocumentKeydown)
  window.removeEventListener('keydown', onGlobalTreeFindShortcut, true)
  window.removeEventListener('keydown', onGlobalWorkspaceShortcut, true)
  window.removeEventListener('focus', onWorkspaceFocusRefresh)
  document.removeEventListener('visibilitychange', onDocumentVisibilityRefresh)
  if (treeSearchDebounce != null) clearTimeout(treeSearchDebounce)
  if (launcherDebounce != null) clearTimeout(launcherDebounce)
})
</script>

<template>
  <aside
    ref="panelRoot"
    class="workspace-panel flex shrink-0 min-h-0 overflow-hidden border-l border-border shell-chat"
    data-workspace-panel
    :class="[
      resizing && 'is-resizing',
      // 收起态悬浮胶囊不占顶栏（项目行）的位置：脱离文档流，从顶栏下方开始。
      !open ? 'is-collapsed absolute right-0 top-10 bottom-0 z-30 pointer-events-none' : 'relative',
      open && 'max-lg:absolute max-lg:inset-y-0 max-lg:right-0 max-lg:z-40 max-lg:shadow-xl'
    ]"
    :style="panelStyle"
  >
    <div
      v-if="open"
      class="workspace-panel-body flex flex-1 min-w-0 min-h-0 flex-col"
      @pointerenter="pointerOverPanel = true"
      @pointerleave="pointerOverPanel = false"
    >
      <div class="workspace-resize-handle" :title="t('workspace.resizeWidth')" @mousedown="beginResize" />

      <header class="workspace-header relative">
        <div ref="tabStrip" class="workspace-tab-strip">
          <button
            v-for="view in viewTabs"
            :key="view"
            type="button"
            class="workspace-tab workspace-view-tab"
            :class="activeView === view && 'is-active'"
            :title="view === 'files' ? workspaceRoot : viewTabMeta(view).label"
            :aria-pressed="activeView === view"
            @click="openPrimaryView(view)"
          >
            <component :is="viewTabMeta(view).icon" class="w-3.5 h-3.5 shrink-0" />
            <span class="truncate max-w-24">{{ viewTabMeta(view).label }}</span>
            <span v-if="view === 'changes' && changes.length" class="workspace-view-tab-badge">{{ changes.length }}</span>
            <X v-if="view !== 'files'" class="tab-close w-3 h-3 shrink-0" @click.stop="closeViewTab(view)" />
          </button>
          <button
            v-for="previewTab in previewTabs"
            :key="previewTab.id"
            type="button"
            class="workspace-tab workspace-preview-tab"
            :class="[
              activeView === previewTab.id && 'is-active',
              contextSelectedTabId === previewTab.id && 'is-context-selected'
            ]"
            :title="previewTab.path"
            @click="activatePreviewTab(previewTab.id)"
            @contextmenu.prevent="openTabContextMenu($event, previewTab.id)"
          >
            <component
              :is="previewTab.kind === 'file' ? File : FileDiff"
              class="w-3.5 h-3.5 shrink-0"
              :class="previewTab.kind === 'file' ? workspaceFileIconClass(previewTab.path) : 'text-warning'"
            />
            <span class="truncate max-w-24">{{ previewTab.title }}</span>
            <X class="tab-close w-3 h-3 shrink-0" @click.stop="closePreviewTabs(previewTab.id)" />
          </button>
        </div>
        <button
          type="button"
          class="workspace-tab-add shrink-0"
          :class="launcherOpen && 'is-active'"
          :title="t('workspace.newTab')"
          :aria-label="t('workspace.newTab')"
          :aria-expanded="launcherOpen"
          @click="toggleLauncher"
        >
          <Plus class="w-3.5 h-3.5" />
        </button>
        <span class="flex-1 min-w-0" />
        <button
          v-if="changes.length && !viewTabs.includes('changes')"
          type="button"
          class="workspace-header-chip hover:text-foreground"
          :title="t('workspace.changesTab')"
          @click="openPrimaryView('changes')"
        >{{ t('workspace.changeCount', { count: changes.length }) }}</button>
        <button class="workspace-icon-btn" :title="t('workspace.refresh')" type="button" @click="refreshActiveTab"><RefreshCw class="w-3.5 h-3.5" /></button>
        <!-- mr-0.5：与收起态右上角展开按钮同一位置（距右 10px），切换时不位移。 -->
        <button class="workspace-icon-btn mr-0.5" :title="t('workspace.collapseWorkspace')" :aria-label="t('workspace.collapseWorkspace')" type="button" @click="$emit('close')"><PanelRightClose class="w-4 h-4" /></button>
        <div v-if="launcherOpen" class="fixed inset-0 z-[30]" @mousedown="closeLauncher" />
        <div v-if="launcherOpen" class="workspace-launcher" role="dialog" :aria-label="t('workspace.newTab')">
          <div class="workspace-launcher-search">
            <Search class="w-3.5 h-3.5 shrink-0 text-muted" />
            <input
              ref="launcherInput"
              v-model="launcherQuery"
              type="text"
              class="min-w-0 flex-1 bg-transparent text-xs text-foreground outline-none placeholder:text-muted"
              :placeholder="t('workspace.launcherSearchPlaceholder')"
              :aria-label="t('workspace.launcherSearchPlaceholder')"
            />
          </div>
          <template v-if="launcherQuery.trim()">
            <div v-if="launcherLoading" class="workspace-launcher-empty"><Loader2 class="h-3 w-3 animate-spin" /></div>
            <div v-else-if="!launcherResults.length" class="workspace-launcher-empty">{{ t('workspace.launcherNoResults') }}</div>
            <button
              v-for="entry in launcherResults"
              :key="entry.path"
              type="button"
              class="workspace-launcher-item workspace-launcher-result"
              @click="selectLauncherEntry(entry)"
            >
              <component :is="entry.kind === 'file' ? File : FolderOpen" class="mt-0.5 w-3.5 h-3.5 shrink-0 text-muted" />
              <span class="flex min-w-0 flex-1 flex-col text-left" :title="entry.path">
                <span class="path-truncate-start truncate text-foreground">{{ ltrTail(splitDisplayPath(entry.path).name) }}</span>
                <!-- rtl + text-left：目录过长时从左侧截断，优先保留靠近文件名的后段路径 -->
                <span v-if="splitDisplayPath(entry.path).dir" class="path-truncate-start truncate text-[10.5px] text-muted">{{ ltrTail(splitDisplayPath(entry.path).dir) }}</span>
              </span>
            </button>
          </template>
          <template v-else>
            <button type="button" class="workspace-launcher-item" @click="runLauncherAction('files')">
              <FolderOpen class="w-3.5 h-3.5 shrink-0 text-muted" />
              <span class="flex-1 text-left">{{ t('workspace.launcherFiles') }}</span>
              <kbd class="workspace-kbd">⌘P</kbd>
            </button>
            <button type="button" class="workspace-launcher-item" @click="runLauncherAction('changes')">
              <GitBranch class="w-3.5 h-3.5 shrink-0 text-muted" />
              <span class="flex-1 text-left">{{ t('workspace.launcherChanges') }}</span>
              <kbd class="workspace-kbd">⌘E</kbd>
            </button>
            <button type="button" class="workspace-launcher-item" @click="runLauncherAction('terminal')">
              <SquareTerminal class="w-3.5 h-3.5 shrink-0 text-muted" />
              <span class="flex-1 text-left">{{ t('workspace.launcherTerminal') }}</span>
              <kbd class="workspace-kbd">⌘J</kbd>
            </button>
            <button v-if="desktopAvailable" type="button" class="workspace-launcher-item" @click="runLauncherAction('desktop')">
              <Monitor class="w-3.5 h-3.5 shrink-0 text-muted" />
              <span class="flex-1 text-left">{{ t('workspace.launcherDesktop') }}</span>
            </button>
            <template v-if="visibleTurnFiles.length">
              <div class="workspace-context-separator" />
              <button type="button" class="workspace-launcher-item" @click="runLauncherAction('turn-changes')">
                <FileDiff class="w-3.5 h-3.5 shrink-0 text-muted" />
                <span class="flex-1 text-left">{{ t('workspace.launcherTurnChanges', { count: visibleTurnFiles.length }) }}</span>
              </button>
            </template>
          </template>
        </div>
      </header>

    <div v-if="!hasWorkspace" class="flex-1 grid place-items-center p-6 text-center text-xs text-muted">
      {{ t('workspace.emptyHint') }}
    </div>
    <div v-else-if="error" class="p-4 text-xs text-danger break-words">{{ error }}</div>

    <template v-else>
      <!-- KeepAlive + named async panel: leaving Terminal must not remount
           (that used to spawn a new PTY even when sessions already existed). -->
      <KeepAlive>
        <TerminalPanel
          v-if="activeView === 'terminal'"
          :workspace-root="workspaceRoot"
          :conversation-id="conversationId ?? ''"
          :active="activeView === 'terminal'"
        />
      </KeepAlive>
      <!-- 接管页：只有挂载时才连 WS（v-if），离开标签页立刻断开。 -->
      <!-- `:key` 是重连用的重挂计数：wsUrl 不变时靠换实例走 onMounted 重新 connect。 -->
      <SandboxDesktopPanel
        v-if="activeView === 'desktop' && sandboxDesktop"
        :key="desktopSessionKey"
        :ws-url="sandboxDesktop.wsUrl"
        :password="sandboxDesktop.password"
        :conversation-id="conversationId ?? ''"
        @reconnect="reconnectDesktop"
      />
      <div v-if="refreshWarning" class="workspace-refresh-warning" role="status">{{ refreshWarning }}</div>
      <!-- Keep Files / Changes mounted so scroll + expanded folders survive tab switches. -->
      <div
        v-show="activeView === 'files'"
        ref="filesScroller"
        class="workspace-scroll-area relative flex-1 min-h-0 overflow-auto p-2 outline-none"
        tabindex="-1"
        @scroll="onFilesScroll"
      >
        <div
          v-if="treeSearchOpen"
          class="sticky top-0 z-20 mx-2 mb-2 flex items-center gap-1 rounded-lg border border-border shell-chat p-1.5 shadow-lg"
          role="search"
        >
          <Search class="ml-1 h-3.5 w-3.5 shrink-0 text-accent" aria-hidden="true" />
          <input
            ref="treeSearchInput"
            v-model="treeSearchQuery"
            class="w-full min-w-0 bg-transparent px-1.5 py-1 text-xs text-foreground outline-none placeholder:text-muted"
            type="search"
            :placeholder="t('workspace.findFiles')"
            :aria-label="t('workspace.findFilesAria')"
            @keydown="onTreeSearchKeydown"
          />
          <span class="min-w-10 shrink-0 text-center text-[10px] tabular-nums text-muted">
            <Loader2 v-if="treeSearchLoading" class="mx-auto h-3 w-3 animate-spin" />
            <template v-else>{{ treeSearchMatchCountLabel }}</template>
          </span>
          <button
            type="button"
            class="rounded p-1 text-muted transition hover:bg-hover hover:text-foreground disabled:opacity-40"
            :title="t('workspace.prevMatch')"
            :disabled="!treeSearchMatches.length"
            @click="stepTreeSearchMatch(-1)"
          >
            <ArrowUp class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            class="rounded p-1 text-muted transition hover:bg-hover hover:text-foreground disabled:opacity-40"
            :title="t('workspace.nextMatch')"
            :disabled="!treeSearchMatches.length"
            @click="stepTreeSearchMatch(1)"
          >
            <ArrowDown class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            class="rounded p-1 text-muted transition hover:bg-hover hover:text-foreground"
            :title="t('workspace.closeEsc')"
            @click="closeTreeSearch"
          >
            <X class="h-3.5 w-3.5" />
          </button>
        </div>
        <div v-if="loadingFiles || workspaceTransitioning" class="workspace-empty"><Loader2 class="w-4 h-4 animate-spin" /> {{ t('workspace.loadingWorkspace') }}</div>
        <div v-else-if="!roots.length" class="workspace-empty">{{ t('workspace.dirEmpty') }}</div>
        <WorkspaceTreeNode
          v-for="node in visibleRoots"
          :key="node.path"
          :node="node"
          :highlighted-path="contextSelectedTreePath || treeSearchActivePath"
          @toggle="toggleDirectory"
          @activate="selectFile"
          @contextmenu="openTreeContextMenu"
        />
        <div
          v-if="rootRenderMoreVisible"
          class="py-2 text-center text-[10px] tabular-nums text-muted"
        >
          {{ t('workspace.shownItems', { shown: visibleRootCount, total: roots.length }) }}
        </div>
      </div>

      <div v-show="activeView === 'changes'" class="flex-1 min-h-0 flex flex-col p-2">
        <div v-if="loadingChanges" class="workspace-empty"><Loader2 class="w-4 h-4 animate-spin" /> {{ t('common.loading') }}</div>
        <template v-else>
          <!-- 宽面板分栏时，分段条收进左列，右侧 Diff 卡片直接到顶（右上角不留空白）；窄面板 / 空态时占整行。 -->
          <div class="flex flex-1 min-h-0 min-w-0" :class="isReviewSplit ? 'flex-row' : 'flex-col'">
            <div
              class="flex flex-col min-h-0"
              :class="isReviewSplit ? 'workspace-review-list' : 'shrink-0'"
            >
              <!-- 非 git 仓库也能看「本轮改动」；git 错误只在未暂存/已暂存段显示（含初始化入口）。 -->
              <div class="workspace-segments" role="tablist">
                <button
                  type="button"
                  role="tab"
                  class="workspace-segment"
                  :class="changeSegment === 'turn' && 'is-active'"
                  :aria-selected="changeSegment === 'turn'"
                  @click="changeSegment = 'turn'"
                >{{ t('workspace.changesSegmentTurn') }}<span class="workspace-segment-count">{{ visibleTurnFiles.length }}</span></button>
                <button
                  type="button"
                  role="tab"
                  class="workspace-segment"
                  :class="changeSegment === 'unstaged' && 'is-active'"
                  :aria-selected="changeSegment === 'unstaged'"
                  @click="changeSegment = 'unstaged'"
                >{{ t('workspace.changesSegmentUnstaged') }}<span class="workspace-segment-count">{{ unstagedChanges.length }}</span></button>
                <button
                  type="button"
                  role="tab"
                  class="workspace-segment"
                  :class="changeSegment === 'staged' && 'is-active'"
                  :aria-selected="changeSegment === 'staged'"
                  @click="changeSegment = 'staged'"
                >{{ t('workspace.changesSegmentStaged') }}<span class="workspace-segment-count">{{ stagedChanges.length }}</span></button>
              </div>

              <div v-if="isReviewSplit" ref="reviewList" class="workspace-review-list-scroll relative min-h-0 flex-1 overflow-auto">
                <div class="relative w-full" :style="{ height: `${reviewListVirtualizer.getTotalSize()}px` }">
                  <button
                    v-for="row in reviewListRows"
                    :key="`list-${row.entry.key}`"
                    type="button"
                    class="change-row absolute inset-x-0 top-0"
                    :style="{ transform: `translateY(${row.item.start}px)` }"
                    :class="(activeReviewKey === row.entry.key || (row.entry.change && contextSelectedChangeKey === changeRowKey(row.entry.change))) && 'is-selected'"
                    :title="row.entry.path"
                    @click="scrollToReviewFile(row.entry)"
                    @contextmenu.prevent="row.entry.change && openChangeContextMenu($event, row.entry.change)"
                  >
                    <span class="status-badge">{{ row.entry.badge }}</span>
                    <span class="path-truncate-start min-w-0 flex-1 truncate select-none">{{ ltrTail(row.entry.title) }}</span>
                    <span v-if="reviewEntryStats(row.entry).adds || reviewEntryStats(row.entry).dels" class="change-stats">
                      <span class="text-success">+{{ reviewEntryStats(row.entry).adds }}</span>
                      <span class="text-danger">−{{ reviewEntryStats(row.entry).dels }}</span>
                    </span>
                  </button>
                </div>
              </div>
            </div>

          <div v-if="gitError && changeSegment !== 'turn'" class="workspace-empty flex-col text-center">
            <GitBranch class="w-4 h-4" />
            <span>{{ gitError.code === 'not_repository' ? t('workspace.notGitRepo') : gitError.code === 'git_not_installed' ? t('workspace.gitNotInstalled') : gitError.message }}</span>
            <button
              v-if="gitError.code === 'not_repository'"
              type="button"
              class="workspace-action-btn"
              @click="emit('initialize-git')"
            >{{ t('workspace.initGit') }}</button>
            <button
              v-else-if="gitError.code === 'git_not_installed'"
              type="button"
              class="workspace-action-btn"
              @click="emit('install-git')"
            >{{ t('workspace.installGit') }}</button>
          </div>

          <div v-else-if="!reviewEntries.length" class="workspace-empty">
            {{ changeSegment === 'turn' ? t('workspace.changesSegmentEmptyTurn') : changeSegment === 'unstaged' ? t('workspace.changesSegmentEmptyUnstaged') : t('workspace.changesSegmentEmptyStaged') }}
          </div>

          <!-- 变更审阅：宽面板左文件列表 + 右连续 Diff 流；窄面板单列连续滚。两端都虚拟滚动，文件上百个也只渲染视口附近。 -->
            <div
              v-else
              ref="reviewStream"
              class="workspace-review-stream flex-1 min-h-0 min-w-0 overflow-auto"
              @scroll.passive="updateActiveReviewKey"
            >
              <div class="relative w-full" :style="{ height: `${reviewStreamVirtualizer.getTotalSize()}px` }">
                <div
                  v-for="row in reviewStreamRows"
                  :key="row.entry.key"
                  :ref="setReviewBlockElement"
                  :data-index="row.item.index"
                  class="review-row absolute inset-x-0 top-0"
                  :style="{ transform: `translateY(${row.item.start}px)` }"
                >
                  <section
                    class="review-file"
                    :class="activeReviewKey === row.entry.key && 'is-active'"
                    :data-review-key="row.entry.key"
                  >
                    <header class="review-file-head" @click="activeReviewKey = row.entry.key">
                      <span class="status-badge">{{ row.entry.badge }}</span>
                      <span class="truncate flex-1 select-none" :title="row.entry.path">{{ row.entry.title }}</span>
                      <span v-if="reviewEntryStats(row.entry).adds || reviewEntryStats(row.entry).dels" class="change-stats">
                        <span class="text-success">+{{ reviewEntryStats(row.entry).adds }}</span>
                        <span class="text-danger">−{{ reviewEntryStats(row.entry).dels }}</span>
                      </span>
                      <button
                        type="button"
                        class="workspace-icon-btn"
                        :title="t('workspace.openDiffInTab')"
                        @click.stop="openReviewEntryInTab(row.entry)"
                      ><ExternalLink class="w-3.5 h-3.5" /></button>
                    </header>
                    <template v-if="reviewDiffOf(row.entry.key)">
                      <div v-if="reviewDiffOf(row.entry.key)!.loading" class="workspace-empty"><Loader2 class="w-4 h-4 animate-spin" /> {{ t('workspace.loadingDiff') }}</div>
                      <div v-else-if="reviewDiffOf(row.entry.key)!.error && !reviewDiffOf(row.entry.key)!.diffLines.length" class="text-xs text-danger break-words p-2">{{ reviewDiffOf(row.entry.key)!.error }}</div>
                      <template v-else>
                        <p v-if="reviewDiffOf(row.entry.key)!.error" class="text-[11px] text-muted px-2 pb-1">{{ reviewDiffOf(row.entry.key)!.error }}</p>
                        <DiffView v-if="reviewDiffOf(row.entry.key)!.diffLines.length" embedded :diff-lines="reviewDiffOf(row.entry.key)!.diffLines" />
                        <div v-else class="workspace-empty">{{ t('workspace.noTextDiff') }}</div>
                      </template>
                    </template>
                    <div v-else class="workspace-empty">{{ t('workspace.loadingDiff') }}</div>
                  </section>
                </div>
              </div>
            </div>
          </div>
        </template>
      </div>

      <!-- Preview tabs stay mounted (v-show) so switching between open previews
           does not remount DiffView / WorkspaceFilePreview and re-render large
           diffs or markdown on every tab switch. -->
      <div
        v-for="previewTab in previewTabs"
        v-show="activeView === previewTab.id"
        :key="previewTab.id"
        class="flex-1 min-h-0 overflow-hidden p-2"
      >
        <template v-if="previewTab.kind === 'file'">
          <div v-if="previewTab.loading" class="workspace-empty"><Loader2 class="w-4 h-4 animate-spin" /> {{ t('workspace.loadingFile') }}</div>
          <div v-else-if="previewTab.error" class="text-xs text-danger break-words p-2">{{ previewTab.error }}</div>
          <WorkspaceFilePreview
            v-else-if="previewTab.preview"
            :preview="previewTab.preview"
            :absolute-path="workspaceAbsolutePath(workspaceRoot, previewTab.path)"
            :workspace-root="workspaceRoot"
            :relative-path="previewTab.path"
            :conversation-id="conversationId"
            :target-line="previewTab.targetLine"
            :target-end-line="previewTab.targetEndLine"
            :line-seq="previewTab.lineSeq"
            @open-reference="openMarkdownReference"
          />
          <div v-else class="workspace-empty">{{ t('workspace.cannotShowFile') }}</div>
        </template>
        <template v-else-if="previewTab.kind === 'turn-diff'">
          <div v-if="previewTab.loading" class="workspace-empty"><Loader2 class="w-4 h-4 animate-spin" /> {{ t('workspace.loadingDiff') }}</div>
          <div v-else-if="previewTab.error && !previewTab.diffLines.length" class="text-xs text-danger break-words p-2">{{ previewTab.error }}</div>
          <template v-else>
            <p v-if="previewTab.error" class="text-[11px] text-muted px-1 pb-1">{{ previewTab.error }}</p>
            <DiffView
              v-if="previewTab.diffLines.length"
              fill-height
              :diff-lines="previewTab.diffLines"
              :diff-stats="previewTab.diffStats"
            />
            <div v-else class="workspace-empty">{{ t('workspace.noTextDiff') }}</div>
          </template>
        </template>
        <template v-else>
          <div v-if="previewTab.loading" class="workspace-empty"><Loader2 class="w-4 h-4 animate-spin" /> {{ t('workspace.loadingDiff') }}</div>
          <div v-else-if="previewTab.error" class="text-xs text-danger break-words p-2">{{ previewTab.error }}</div>
          <DiffView
            v-else-if="previewTab.diffLines.length"
            fill-height
            :diff-lines="previewTab.diffLines"
            :diff-stats="previewTab.diffStats"
          />
          <div v-else class="workspace-empty">{{ t('workspace.noTextDiff') }}</div>
        </template>
      </div>
      <div
        v-if="!previewTabs.length && activeView !== 'terminal' && activeView !== 'files' && activeView !== 'changes' && activeView !== 'desktop'"
        class="workspace-empty"
      >{{ t('workspace.previewTabClosed') }}</div>
    </template>
    </div>

    <WorkspaceRail
      v-if="!open && showCollapsedRail"
      :active-view="railActiveView"
      :changes-count="changes.length"
      :terminal-count="terminalCount"
      :desktop-available="desktopAvailable"
      @select="onRailSelect"
    />

    <Teleport to="body">
      <div v-if="contextMenu" class="fixed inset-0 z-[300]" @mousedown="closeContextMenu" @contextmenu.prevent="closeContextMenu">
        <div
          class="workspace-context-menu"
          role="menu"
          :style="{ left: `${contextMenu.left}px`, top: `${contextMenu.top}px` }"
          @mousedown.stop
        >
          <template v-if="contextMenu.kind === 'tree'">
            <button type="button" role="menuitem" @click="runTreeContextAction('preview')"><File />{{ contextMenu.node.kind === 'directory' ? t('workspace.toggleExpand') : t('workspace.previewFile') }}</button>
            <button v-if="isDesktop && contextMenu.node.kind === 'file'" type="button" role="menuitem" @click="runTreeContextAction('open-system')"><ExternalLink />{{ t('workspace.openWithDefault') }}</button>
            <div class="workspace-context-separator" />
            <button type="button" role="menuitem" @click="runTreeContextAction('copy-absolute')"><Copy />{{ t('workspace.copyAbsolutePath') }}</button>
            <button type="button" role="menuitem" @click="runTreeContextAction('copy-relative')"><Copy />{{ t('workspace.copyRelativePath') }}</button>
            <button v-if="isDesktop" type="button" role="menuitem" @click="runTreeContextAction('reveal')"><FolderOpen />{{ t('workspace.revealInFinder') }}</button>
            <button type="button" role="menuitem" @click="runTreeContextAction('refresh')"><RefreshCw />{{ t('workspace.refreshTree') }}</button>
            <div class="workspace-context-separator" />
            <button type="button" role="menuitem" class="is-danger" @click="runTreeContextAction('delete')"><Trash2 />{{ t('common.delete') }}</button>
          </template>

          <template v-else-if="contextMenu.kind === 'change'">
            <button type="button" role="menuitem" @click="runChangeContextAction('diff')"><FileDiff />{{ t('workspace.viewDiff') }}</button>
            <button type="button" role="menuitem" @click="runChangeContextAction('preview')"><File />{{ t('workspace.previewFile') }}</button>
            <div class="workspace-context-separator" />
            <button type="button" role="menuitem" @click="runChangeContextAction('copy-absolute')"><Copy />{{ t('workspace.copyAbsolutePath') }}</button>
            <button type="button" role="menuitem" @click="runChangeContextAction('copy-relative')"><Copy />{{ t('workspace.copyRelativePath') }}</button>
            <button v-if="isDesktop" type="button" role="menuitem" @click="runChangeContextAction('reveal')"><FolderOpen />{{ t('workspace.revealInFinder') }}</button>
          </template>

          <template v-else>
            <button type="button" role="menuitem" @click="runTabContextAction('close')"><X />{{ t('workspace.closeTab') }}</button>
            <button type="button" role="menuitem" @click="runTabContextAction('close-others')"><X />{{ t('workspace.closeOtherTabs') }}</button>
            <button type="button" role="menuitem" @click="runTabContextAction('close-right')"><X />{{ t('workspace.closeRightTabs') }}</button>
            <button type="button" role="menuitem" @click="runTabContextAction('close-all')"><X />{{ t('workspace.closeAllTabs') }}</button>
            <button type="button" role="menuitem" @click="runTabContextAction('refresh')"><RefreshCw />{{ t('workspace.refreshTab') }}</button>
            <div class="workspace-context-separator" />
            <button type="button" role="menuitem" @click="runTabContextAction('copy-absolute')"><Copy />{{ t('workspace.copyAbsolutePath') }}</button>
            <button type="button" role="menuitem" @click="runTabContextAction('copy-relative')"><Copy />{{ t('workspace.copyRelativePath') }}</button>
            <button v-if="isDesktop" type="button" role="menuitem" @click="runTabContextAction('reveal')"><FolderOpen />{{ t('workspace.revealInFinder') }}</button>
          </template>
        </div>
      </div>
    </Teleport>

    <Teleport to="body">
      <div
        v-if="pendingDelete"
        class="fixed inset-0 z-[310] flex items-center justify-center bg-[hsl(var(--foreground)/0.32)] p-4"
        @click.self="!deletingPath && (pendingDelete = null)"
      >
        <section class="w-full max-w-sm rounded-xl border border-border bg-card p-5" role="dialog" aria-modal="true" :aria-label="t('workspace.confirmDelete')">
          <h2 class="text-base font-semibold text-foreground">
            {{ pendingDelete.kind === 'directory' ? t('workspace.deleteFolderQ') : t('workspace.deleteFileQ') }}
          </h2>
          <p class="mt-2 text-sm leading-6 text-muted">
            {{ pendingDelete.kind === 'directory'
              ? t('workspace.deleteFolderBody')
              : t('workspace.deleteFileBody') }}
          </p>
          <div class="mt-3 rounded-lg border border-border bg-hover/50 px-3 py-2">
            <div class="text-[11px] font-medium text-muted">{{ t('workspace.path') }}</div>
            <div class="mt-0.5 break-all font-mono text-xs text-foreground">{{ pendingDelete.path }}</div>
          </div>
          <div class="mt-5 flex justify-end gap-2">
            <button
              type="button"
              class="rounded-md border border-border px-3 py-1.5 text-sm text-foreground hover:bg-hover disabled:opacity-50"
              :disabled="deletingPath"
              @click="pendingDelete = null"
            >{{ t('common.cancel') }}</button>
            <button
              type="button"
              class="rounded-md bg-danger px-3 py-1.5 text-sm text-white hover:opacity-90 disabled:opacity-50"
              :disabled="deletingPath"
              @click="confirmPendingDelete"
            >{{ deletingPath ? t('workspace.deleting') : t('common.delete') }}</button>
          </div>
        </section>
      </div>
    </Teleport>
  </aside>
</template>

<style scoped>
.workspace-panel.is-resizing { @apply select-none cursor-col-resize; }
.workspace-panel.is-resizing::before {
  content: '';
  @apply absolute inset-0 z-[15];
  cursor: col-resize;
}
.workspace-panel.is-resizing :deep(.file-preview-html) {
  overflow: hidden;
}
.workspace-panel.is-resizing :deep(.file-preview-iframe) {
  /* Keep in sync with WORKSPACE_IFRAME_FREEZE_WIDTH_VAR */
  pointer-events: none;
  width: var(--workspace-iframe-freeze-width, 100%);
  min-width: var(--workspace-iframe-freeze-width, 100%);
  max-width: none;
  flex-shrink: 0;
}
/* 收起态整条 aside 只作悬浮胶囊的定位容器：透明、不吃指针事件，
   否则会盖住对话区右缘的会话导航（猫眼刻度）。 */
.workspace-panel.is-collapsed { @apply border-l-transparent bg-transparent; }
.workspace-scroll-area { scrollbar-width: thin; }
.workspace-header { @apply flex h-11 shrink-0 min-w-0 items-center gap-1.5 border-b border-border px-2; }
.workspace-view-tab { @apply gap-1.5 px-2 text-[12.5px] font-semibold text-muted; }
.workspace-view-tab.is-active { @apply bg-hover text-foreground; }
.workspace-view-tab-badge { @apply min-w-4 shrink-0 rounded-full bg-background px-1 text-center text-[10px] font-medium leading-4 tabular-nums text-muted; }
.workspace-view-tab .tab-close { @apply opacity-0 transition-opacity; }
.workspace-view-tab:hover .tab-close, .workspace-view-tab.is-active .tab-close { @apply opacity-100; }
.workspace-tab-strip { @apply flex min-w-0 items-center gap-1 overflow-x-auto; scrollbar-width: none; }
.workspace-tab-strip > .workspace-tab { @apply shrink-0; }
.workspace-tab-add { @apply inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-muted transition-colors hover:bg-hover hover:text-foreground; }
.workspace-tab-add.is-active { @apply bg-hover text-foreground; }
.workspace-icon-btn { @apply inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-foreground; }
.workspace-header-chip { @apply inline-flex h-6 shrink-0 items-center gap-1 rounded-md bg-hover px-1.5 text-[10.5px] leading-none text-muted transition-colors; }
.workspace-launcher { @apply absolute left-2 top-full z-[31] mt-1 max-h-80 w-64 max-w-[calc(100%-1rem)] overflow-auto rounded-lg border border-border bg-card p-1 shadow-xl; }
.workspace-launcher-search { @apply -mx-1 -mt-1 mb-1 flex items-center gap-1.5 border-b border-border px-2.5 py-2; }
.workspace-launcher-item { @apply flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-xs text-foreground hover:bg-hover; }
.workspace-launcher-result { @apply items-start; }
.workspace-launcher-empty { @apply flex items-center justify-center gap-2 px-2 py-3 text-[11px] text-muted; }
.workspace-kbd { @apply shrink-0 rounded border border-border px-1 font-mono text-[10px] text-muted; }
.workspace-segments { @apply mb-1 flex shrink-0 items-center gap-0.5 overflow-x-auto; scrollbar-width: none; }
.workspace-segment { @apply inline-flex h-6 shrink-0 items-center gap-0.5 whitespace-nowrap rounded-lg px-1.5 text-[11.5px] text-muted transition-colors hover:text-foreground; }
.workspace-segment.is-active { @apply bg-hover text-foreground; }
.workspace-segment-count { @apply tabular-nums text-[10px] text-muted; }
.change-stats { @apply inline-flex shrink-0 items-center gap-1.5 font-mono text-[10px] tabular-nums; }
.workspace-resize-handle { @apply absolute inset-y-0 -left-1 w-2 cursor-col-resize z-20; }
.workspace-resize-handle:hover::after, .workspace-panel.is-resizing .workspace-resize-handle::after { content: ''; @apply absolute inset-y-0 left-1 w-px bg-accent; }
.workspace-tab { @apply inline-flex h-7 items-center gap-1.5 rounded-lg px-2 text-xs text-muted transition-colors; }
.workspace-tab:hover { @apply bg-hover text-foreground; }
.workspace-tab.is-active { @apply bg-hover text-foreground; }
.workspace-tab.is-context-selected { @apply text-foreground ring-1 ring-accent/40; }
.workspace-preview-tab .tab-close { @apply opacity-0 transition-opacity; }
.workspace-preview-tab:hover .tab-close, .workspace-preview-tab.is-active .tab-close { @apply opacity-100; }
.workspace-empty { @apply p-4 text-xs text-muted flex items-center justify-center gap-2; }
.workspace-refresh-warning { @apply shrink-0 border-b border-warning/30 bg-warning/10 px-3 py-1.5 text-[11px] text-warning; }
.workspace-action-btn { @apply rounded border border-border px-2.5 py-1.5 text-xs text-foreground hover:bg-hover disabled:opacity-50; }
.change-row { @apply w-full flex items-center gap-1.5 px-2 h-7 rounded-lg text-left text-xs transition-colors; }
.change-row:hover { @apply bg-hover; }
.change-row.is-selected { @apply bg-hover text-foreground; }
.status-badge { @apply min-w-7 text-center font-mono text-[10px] text-accent; }
.workspace-review-list { @apply mr-2 w-56 shrink-0 border-r border-border pr-1; }
.workspace-review-stream { scrollbar-width: thin; }
.review-row { @apply pb-2; }
.review-file { @apply overflow-hidden rounded-lg border border-border; }
.review-file.is-active { @apply border-accent/50; }
.review-file-head { @apply flex h-8 cursor-pointer items-center gap-1.5 bg-hover/50 px-2 text-xs; }
.review-file-head:hover { @apply bg-hover; }
.workspace-context-menu { @apply fixed z-[301] w-52 rounded-md border border-border bg-card p-1 shadow-xl select-none; }
.workspace-context-separator { @apply my-1 border-t border-border; }
.workspace-context-menu button { @apply w-full flex items-center gap-2 rounded px-2 py-1.5 text-left text-xs text-foreground hover:bg-hover; }
.workspace-context-menu button :deep(svg) { @apply w-3.5 h-3.5 text-accent; }
.workspace-context-menu button.is-danger { @apply text-danger; }
.workspace-context-menu button.is-danger :deep(svg) { @apply text-danger; }
/* 路径从左侧截断：direction: rtl 让省略号落在行首，LTR 文本仍按原序显示（Tailwind 的 rtl 只是变体前缀，不是工具类）。 */
.path-truncate-start { direction: rtl; text-align: left; }
</style>
