<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  FileWarning,
  Search,
  WrapText,
  X
} from 'lucide-vue-next'
import { convertFileSrc } from '@tauri-apps/api/core'
import type { WorkspaceFilePreview } from '../../lib/api'
import { parseMarkdown } from '../../lib/markdownConfig'
import { load as parseYaml } from 'js-yaml'
import { useMarkdownCharts } from '../../composables/useMarkdownCharts'
import { useMarkdownSvgs } from '../../composables/useMarkdownSvgs'
import { useMarkdownMermaid } from '../../composables/useMarkdownMermaid'
import { isTauriRuntime } from '../../lib/runtime'
import { workspaceFileMediaObjectUrl } from '../../lib/web'
import {
  clearSearchTextMarks,
  highlightSearchText
} from '../../lib/sidebarSearchTextHighlight'
import {
  filePreviewSearchParts,
  findFilePreviewMatches,
  tokenizeCodeLine
} from '../../lib/workspaceFilePreview'
import type { FilePreviewSearchPart } from '../../lib/workspaceFilePreview'
import {
  workspaceFileExtension,
  workspaceRichPreviewKindFromExt,
  workspaceTextPreviewSurface,
  type WorkspacePreviewViewMode,
  type WorkspaceRichPreviewKind
} from '../../lib/workspacePreviewMode'
import WorkspaceJsonTree from './WorkspaceJsonTree.vue'
import {
  collectJsonAncestorIds,
  defaultCollapsedIds,
  findJsonPreviewMatches,
  parseJsonPreview
} from '../../lib/workspaceJsonPreview'
import { buildHtmlPreviewSrcdoc, HTML_PREVIEW_SANDBOX } from '../../lib/workspaceHtmlPreview'
import { writeClipboardText } from '../../lib/clipboardText'

const FILE_PREVIEW_SEARCH_MARK_CLASS = 'file-preview-search-mark'

const props = defineProps<{
  preview: WorkspaceFilePreview
  absolutePath: string
  /** Workspace root; required on web for image/PDF byte streaming. */
  workspaceRoot?: string
  /** Path relative to workspace root; required on web for image/PDF byte streaming. */
  relativePath?: string
  /** Active conversation; required on web so sandbox tiers resolve the right environment. */
  conversationId?: string
  /** 1-based 目标行（来自 `pointer-file://…/x.ts#L42`），缺省不定位。 */
  targetLine?: number
  /** 1-based 目标行区间结束（`#L42-L50`）。 */
  targetEndLine?: number
  /** 每次行号请求自增，用于同一行重复点击时再次滚动。 */
  lineSeq?: number
}>()
const emit = defineEmits<{
  (e: 'open-reference', href: string): void
}>()

const { t } = useI18n()
const rootElement = ref<HTMLElement | null>(null)
const searchInput = ref<HTMLInputElement | null>(null)
const markdownRoot = ref<HTMLElement | null>(null)
const htmlFrame = ref<HTMLIFrameElement | null>(null)

const wrapLines = ref(false)
const copied = ref(false)
/** 复制失败：图标变红 1.2 秒，工具栏按钮没有别的地方能报错。 */
const copyFailed = ref(false)
const viewMode = ref<WorkspacePreviewViewMode>('preview')
const jsonCollapsed = ref<Set<string>>(new Set())
const searchOpen = ref(false)
const searchQuery = ref('')
const activeMatchIndex = ref(0)
const markdownMatchCount = ref(0)
const htmlMatchCount = ref(0)
const mediaUrl = ref('')
const mediaLoading = ref(false)
const mediaError = ref('')
let mediaObjectUrl: string | null = null
let mediaLoadSeq = 0
/** 行号定位的目标区间（1-based，闭区间）；常驻到切走文件 / 关闭 tab / 新的定位请求。 */
const targetRange = ref<{ start: number; end: number } | null>(null)

useMarkdownCharts(markdownRoot, () => `${viewMode.value}\n${props.preview.content ?? ''}`)
useMarkdownSvgs(markdownRoot, () => `${viewMode.value}\n${props.preview.content ?? ''}`)
useMarkdownMermaid(markdownRoot, () => `${viewMode.value}\n${props.preview.content ?? ''}`)

const IMAGE_EXTS = new Set(['jpg', 'jpeg', 'png', 'gif', 'webp', 'svg', 'bmp', 'ico'])
const ext = computed(() =>
  workspaceFileExtension(props.relativePath, props.preview.path, props.absolutePath)
)
const isImage = computed(() => IMAGE_EXTS.has(ext.value))
const isPdf = computed(() => ext.value === 'pdf')
const richKind = computed(() => workspaceRichPreviewKindFromExt(ext.value))
const content = computed(() => props.preview.content ?? '')
const jsonPreview = computed(() => {
  if (richKind.value !== 'json' || props.preview.binary) return null
  const parsed = parseJsonPreview(content.value)
  if (!parsed.ok) {
    console.warn('[WorkspaceFilePreview] JSON tree unavailable', parsed.reason, props.preview.path)
    return null
  }
  return parsed.root
})
const richContentReady = computed(() => {
  const kind = richKind.value
  if (!kind) return false
  const ready: Record<WorkspaceRichPreviewKind, boolean> = {
    markdown: true,
    json: jsonPreview.value != null,
    html: true
  }
  return ready[kind]
})
const textSurface = computed(() =>
  workspaceTextPreviewSurface(richKind.value, viewMode.value, richContentReady.value)
)
const showModeSwitch = computed(() => Boolean(richKind.value) && richContentReady.value)
const showingMarkdownPreview = computed(() => textSurface.value === 'markdown')

/** Parse YAML frontmatter (--- ... ---); return data + body separately. */
function splitYamlFrontmatter(src: string): {
  frontmatter: Record<string, unknown> | null
  body: string
} {
  if (!src.startsWith('---')) return { frontmatter: null, body: src }
  const end = src.indexOf('\n---', 3)
  if (end < 0) return { frontmatter: null, body: src }
  const yamlStr = src.slice(3, end).trim()
  const body = src.slice(end + 4).replace(/^\n+/, '')
  try {
    const data = parseYaml(yamlStr)
    if (data && typeof data === 'object' && !Array.isArray(data)) {
      return { frontmatter: data as Record<string, unknown>, body }
    }
  } catch {
    // Invalid YAML — treat as no frontmatter.
  }
  return { frontmatter: null, body: src }
}

const frontmatterCollapsed = ref(false)
const markdownParts = computed(() =>
  splitYamlFrontmatter(props.preview.content ?? '')
)
const frontmatterData = computed(() => markdownParts.value.frontmatter)
const markdownPreviewContent = computed(() => markdownParts.value.body)

/** Flatten frontmatter into display rows (key → value). */
const frontmatterRows = computed(() => {
  const fm = frontmatterData.value
  if (!fm) return []
  const rows: Array<{ key: string; value: string }> = []
  for (const [k, v] of Object.entries(fm)) {
    if (v && typeof v === 'object' && !Array.isArray(v)) {
      // Nested object (e.g. metadata:) — flatten one level.
      for (const [sk, sv] of Object.entries(v as Record<string, unknown>)) {
        rows.push({ key: `${k}.${sk}`, value: String(sv ?? '') })
      }
    } else {
      rows.push({ key: k, value: String(v ?? '') })
    }
  }
  return rows
})
const showingJsonPreview = computed(() => textSurface.value === 'json')
const showingHtmlPreview = computed(() => textSurface.value === 'html')
const showingSource = computed(() => textSurface.value === 'source')
const htmlPreviewSrcdoc = computed(() =>
  showingHtmlPreview.value ? buildHtmlPreviewSrcdoc(content.value) : ''
)
const lines = computed(() => content.value.split('\n'))
const canSearch = computed(() => !props.preview.binary && !isImage.value && !isPdf.value)
const searchMatches = computed(() =>
  canSearch.value && (showingSource.value || showingHtmlPreview.value)
    ? findFilePreviewMatches(content.value, searchQuery.value)
    : []
)
const jsonSearchMatches = computed(() => {
  const root = jsonPreview.value
  if (!root || !showingJsonPreview.value || !searchOpen.value) return []
  return findJsonPreviewMatches(root, searchQuery.value)
})

function revokeMediaObjectUrl() {
  if (!mediaObjectUrl) return
  URL.revokeObjectURL(mediaObjectUrl)
  mediaObjectUrl = null
}

async function refreshMediaUrl() {
  const seq = ++mediaLoadSeq
  revokeMediaObjectUrl()
  mediaUrl.value = ''
  mediaError.value = ''
  if (!isImage.value && !isPdf.value) {
    mediaLoading.value = false
    return
  }

  mediaLoading.value = true
  try {
    if (isTauriRuntime()) {
      const url = convertFileSrc(props.absolutePath)
      if (seq !== mediaLoadSeq) return
      mediaUrl.value = url
      console.info('[WorkspaceFilePreview] Desktop media src ready', props.absolutePath)
      return
    }

    const root = props.workspaceRoot?.trim() ?? ''
    const relative = props.relativePath?.trim() ?? ''
    if (!root || !relative) {
      throw new Error(t('workspace.missingPathForPreview'))
    }
    const url = await workspaceFileMediaObjectUrl(root, relative, props.conversationId)
    if (seq !== mediaLoadSeq) {
      URL.revokeObjectURL(url)
      return
    }
    mediaObjectUrl = url
    mediaUrl.value = url
    console.info('[WorkspaceFilePreview] Web media object URL ready', relative)
  } catch (err) {
    if (seq !== mediaLoadSeq) return
    const message = err instanceof Error ? err.message : String(err)
    mediaError.value = message
    console.warn('[WorkspaceFilePreview] Failed to load media preview', message)
  } finally {
    if (seq === mediaLoadSeq) mediaLoading.value = false
  }
}

watch(
  () =>
    [
      isImage.value,
      isPdf.value,
      props.absolutePath,
      props.workspaceRoot,
      props.relativePath,
      props.conversationId
    ] as const,
  () => {
    void refreshMediaUrl()
  },
  { immediate: true }
)

const language = computed(() => {
  const names: Record<string, string> = {
    ts: 'TypeScript', tsx: 'TSX', js: 'JavaScript', jsx: 'JSX', vue: 'Vue',
    rs: 'Rust', py: 'Python', go: 'Go', java: 'Java', kt: 'Kotlin', swift: 'Swift',
    json: 'JSON', jsonc: 'JSONC', toml: 'TOML', yaml: 'YAML', yml: 'YAML',
    md: 'Markdown', css: 'CSS', scss: 'SCSS', html: 'HTML', xml: 'XML',
    sh: 'Shell', sql: 'SQL', txt: 'Text'
  }
  return names[ext.value] || (ext.value ? ext.value.toUpperCase() : 'Text')
})
const sizeLabel = computed(() => {
  const bytes = props.preview.sizeBytes
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
})
const matchTotal = computed(() => {
  if (showingMarkdownPreview.value) return markdownMatchCount.value
  if (showingHtmlPreview.value) return searchMatches.value.length
  if (showingJsonPreview.value) return jsonSearchMatches.value.length
  return searchMatches.value.length
})
const matchCountLabel = computed(() => {
  if (!searchQuery.value.trim()) return '0/0'
  if (!matchTotal.value) return '0/0'
  return `${activeMatchIndex.value + 1}/${matchTotal.value}`
})
const hasSearchMatches = computed(() => Boolean(searchQuery.value.trim()) && matchTotal.value > 0)

/**
 * 一行的渲染片段：搜索打开且有查询时按命中切分，否则整行一个片段。
 *
 * 抽成函数而不是写在模板的三元里，是为了让返回类型明确是
 * `FilePreviewSearchPart[]`。模板里那个三元会推断出 `{ text: string }`
 * 这个不含 `matchIndex` 的联合分支，读 `part.matchIndex` 就报类型错。
 */
function lineSearchParts(line: string, index: number): FilePreviewSearchPart[] {
  if (searchOpen.value && searchQuery.value.trim()) {
    return filePreviewSearchParts(line, index, searchMatches.value)
  }
  return [{ text: line || '\u00A0' }]
}

async function copyPath() {
  if (!(await writeClipboardText(props.absolutePath))) {
    copyFailed.value = true
    window.setTimeout(() => { copyFailed.value = false }, 1200)
    return
  }
  copied.value = true
  window.setTimeout(() => { copied.value = false }, 1200)
}

function openMarkdownReference(event: MouseEvent) {
  const target = event.target
  const root = event.currentTarget
  if (!(target instanceof Element) || !(root instanceof HTMLElement)) return
  const anchor = target.closest('a')
  if (!anchor || !root.contains(anchor)) return
  const href = anchor.getAttribute('href')?.trim() ?? ''
  event.preventDefault()
  event.stopPropagation()
  if (!href) {
    console.warn('[WorkspaceFilePreview] Markdown link has no destination')
    return
  }

  if (href.startsWith('#')) {
    let id = href.slice(1)
    try {
      id = decodeURIComponent(id)
    } catch {
      console.warn('[WorkspaceFilePreview] Markdown anchor is malformed', href)
      return
    }
    const destination = id ? root.querySelector(`#${CSS.escape(id)}`) as HTMLElement | null : null
    if (destination) destination.scrollIntoView({ behavior: 'smooth', block: 'start' })
    else console.warn('[WorkspaceFilePreview] Markdown anchor not found', href)
    return
  }
  emit('open-reference', href)
}

function isFilePreviewFindTarget(event: KeyboardEvent): boolean {
  const root = rootElement.value
  if (!root) return false
  const panel = root.closest('[data-workspace-panel]')
  const active = document.activeElement
  // File tab is active: accept focus anywhere in the workspace panel, or the event target.
  if (panel) {
    if (active instanceof Node && panel.contains(active)) return true
    if (event.target instanceof Node && panel.contains(event.target)) return true
  }
  return active instanceof Node && root.contains(active)
}

function openSearch() {
  if (!canSearch.value) {
    console.warn('[WorkspaceFilePreview] Find is unavailable for this preview')
    return
  }
  searchOpen.value = true
  void nextTick(() => {
    searchInput.value?.focus()
    searchInput.value?.select()
  })
}

function closeSearch() {
  searchOpen.value = false
  searchQuery.value = ''
  activeMatchIndex.value = 0
  clearMarkdownSearchMarks()
  clearHtmlSearchMarks()
}

function clearMarkdownSearchMarks() {
  if (markdownRoot.value) clearSearchTextMarks(markdownRoot.value, FILE_PREVIEW_SEARCH_MARK_CLASS)
  markdownMatchCount.value = 0
}

function markdownMatchElements(): HTMLElement[] {
  if (!markdownRoot.value) return []
  return Array.from(markdownRoot.value.querySelectorAll<HTMLElement>(`.${FILE_PREVIEW_SEARCH_MARK_CLASS}`))
}

function htmlPreviewBody(): HTMLElement | null {
  const doc = htmlFrame.value?.contentDocument
  return doc?.body ?? null
}

function clearHtmlSearchMarks() {
  const body = htmlPreviewBody()
  if (body) clearSearchTextMarks(body, FILE_PREVIEW_SEARCH_MARK_CLASS)
  htmlMatchCount.value = 0
}

function htmlMatchElements(): HTMLElement[] {
  const body = htmlPreviewBody()
  if (!body) return []
  return Array.from(body.querySelectorAll<HTMLElement>(`.${FILE_PREVIEW_SEARCH_MARK_CLASS}`))
}

function applyHtmlSearchHighlights() {
  const body = htmlPreviewBody()
  if (!body || !showingHtmlPreview.value || !searchOpen.value) return
  const query = searchQuery.value.trim()
  if (!query) {
    clearSearchTextMarks(body, FILE_PREVIEW_SEARCH_MARK_CLASS)
    htmlMatchCount.value = 0
    activeMatchIndex.value = 0
    return
  }
  const result = highlightSearchText(body, query, { markClass: FILE_PREVIEW_SEARCH_MARK_CLASS })
  htmlMatchCount.value = result.count
  if (result.count === 0) {
    activeMatchIndex.value = 0
    console.info('[WorkspaceFilePreview] No find matches in HTML preview')
    return
  }
  if (activeMatchIndex.value >= result.count) activeMatchIndex.value = 0
  syncHtmlActiveMatch()
}

function syncHtmlActiveMatch() {
  const marks = htmlMatchElements()
  marks.forEach((mark, index) => {
    mark.classList.toggle('is-active-match', index === activeMatchIndex.value)
  })
  marks[activeMatchIndex.value]?.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

function onHtmlPreviewLoad() {
  const frame = htmlFrame.value
  if (!frame) return
  console.info('[WorkspaceFilePreview] HTML preview ready', props.preview.path)
  applyHtmlSearchHighlights()
}

function applyMarkdownSearchHighlights() {
  const root = markdownRoot.value
  if (!root || !showingMarkdownPreview.value || !searchOpen.value) return
  const query = searchQuery.value.trim()
  if (!query) {
    clearSearchTextMarks(root, FILE_PREVIEW_SEARCH_MARK_CLASS)
    activeMatchIndex.value = 0
    return
  }
  const result = highlightSearchText(root, query, { markClass: FILE_PREVIEW_SEARCH_MARK_CLASS })
  markdownMatchCount.value = result.count
  if (result.count === 0) {
    activeMatchIndex.value = 0
    console.info('[WorkspaceFilePreview] No find matches in Markdown preview')
    return
  }
  if (activeMatchIndex.value >= result.count) activeMatchIndex.value = 0
  syncMarkdownActiveMatch()
}

function syncMarkdownActiveMatch() {
  const marks = markdownMatchElements()
  marks.forEach((mark, index) => {
    mark.classList.toggle('is-active-match', index === activeMatchIndex.value)
  })
  marks[activeMatchIndex.value]?.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

async function scrollToSourceMatch(index: number) {
  await nextTick()
  const target = rootElement.value?.querySelector<HTMLElement>(
    `[data-file-search-match="${index}"]`
  )
  target?.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

function clearTargetHighlight() {
  targetRange.value = null
}

/**
 * 行号定位：`pointer-file://…/x.ts#L42` 打开文件后滚到目标行并高亮。
 * 高亮常驻，直到切走文件 / 关闭 tab / 新的定位请求（targetLine 被清掉时清高亮）。
 * 行号只在源码视图存在，md/json/html 富预览下先切回 source。
 */
async function scrollToTargetLine() {
  const line = props.targetLine
  if (!line) return
  if (richKind.value && viewMode.value === 'preview') viewMode.value = 'source'
  await nextTick()
  const total = lines.value.length
  if (total === 0) return
  const start = Math.min(Math.max(1, Math.floor(line)), total)
  const end = Math.min(Math.max(start, Math.floor(props.targetEndLine ?? start)), total)
  targetRange.value = { start, end }
  await nextTick()
  const row = rootElement.value?.querySelector<HTMLElement>(`[data-line="${start}"]`)
  row?.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

function expandJsonAncestors(nodeId: string) {
  const root = jsonPreview.value
  if (!root) return
  const ancestors = collectJsonAncestorIds(root, nodeId)
  const next = new Set(jsonCollapsed.value)
  for (const id of ancestors) next.delete(id)
  next.delete(nodeId)
  jsonCollapsed.value = next
}

async function scrollToJsonMatch(index: number) {
  const match = jsonSearchMatches.value[index]
  if (!match) return
  expandJsonAncestors(match.nodeId)
  await nextTick()
  const target = rootElement.value?.querySelector<HTMLElement>(
    `[data-file-search-match="${index}"]`
  )
  target?.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

function toggleJsonNode(nodeId: string) {
  const next = new Set(jsonCollapsed.value)
  if (next.has(nodeId)) next.delete(nodeId)
  else next.add(nodeId)
  jsonCollapsed.value = next
}

async function stepMatch(direction: 1 | -1) {
  if (showingMarkdownPreview.value) {
    const marks = markdownMatchElements()
    if (!marks.length) return
    activeMatchIndex.value = (activeMatchIndex.value + direction + marks.length) % marks.length
    syncMarkdownActiveMatch()
    return
  }
  if (showingHtmlPreview.value) {
    const marks = htmlMatchElements()
    if (!marks.length) return
    activeMatchIndex.value = (activeMatchIndex.value + direction + marks.length) % marks.length
    syncHtmlActiveMatch()
    return
  }
  if (showingJsonPreview.value) {
    const matches = jsonSearchMatches.value
    if (!matches.length) return
    activeMatchIndex.value = (activeMatchIndex.value + direction + matches.length) % matches.length
    await scrollToJsonMatch(activeMatchIndex.value)
    return
  }
  const matches = searchMatches.value
  if (!matches.length) return
  activeMatchIndex.value = (activeMatchIndex.value + direction + matches.length) % matches.length
  await scrollToSourceMatch(activeMatchIndex.value)
}

function onSearchKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    event.preventDefault()
    event.stopPropagation()
    closeSearch()
  } else if (event.key === 'Enter') {
    event.preventDefault()
    void stepMatch(event.shiftKey ? -1 : 1)
  }
}

function onGlobalFindShortcut(event: KeyboardEvent) {
  if (event.key.toLocaleLowerCase() !== 'f' || (!event.metaKey && !event.ctrlKey)) return
  if (event.defaultPrevented || !canSearch.value || !isFilePreviewFindTarget(event)) return
  event.preventDefault()
  event.stopImmediatePropagation()
  openSearch()
}

function onGlobalEscape(event: KeyboardEvent) {
  if (event.key !== 'Escape' || !searchOpen.value) return
  if (!isFilePreviewFindTarget(event) && document.activeElement !== searchInput.value) return
  event.preventDefault()
  closeSearch()
}

watch(searchMatches, async matches => {
  if (showingMarkdownPreview.value || showingJsonPreview.value || showingHtmlPreview.value) return
  if (!matches.length) {
    activeMatchIndex.value = 0
    return
  }
  if (activeMatchIndex.value >= matches.length) activeMatchIndex.value = 0
  if (searchOpen.value && searchQuery.value.trim()) await scrollToSourceMatch(activeMatchIndex.value)
})

watch(jsonSearchMatches, async matches => {
  if (!showingJsonPreview.value) return
  if (!matches.length) {
    activeMatchIndex.value = 0
    return
  }
  if (activeMatchIndex.value >= matches.length) activeMatchIndex.value = 0
  if (searchOpen.value && searchQuery.value.trim()) await scrollToJsonMatch(activeMatchIndex.value)
})

watch(jsonPreview, root => {
  jsonCollapsed.value = root ? defaultCollapsedIds(root) : new Set()
  if (root) {
    console.info('[WorkspaceFilePreview] JSON tree ready', props.preview.path)
  }
}, { immediate: true })

watch(
  [searchQuery, showingHtmlPreview, () => props.preview.content, searchOpen],
  async () => {
    if (!showingHtmlPreview.value || !searchOpen.value) {
      clearHtmlSearchMarks()
      return
    }
    await nextTick()
    applyHtmlSearchHighlights()
  }
)

watch(
  [searchQuery, showingMarkdownPreview, () => props.preview.content, searchOpen],
  async () => {
    if (!showingMarkdownPreview.value || !searchOpen.value) {
      clearMarkdownSearchMarks()
      return
    }
    await nextTick()
    applyMarkdownSearchHighlights()
  }
)

watch(
  () => props.preview.path,
  () => {
    if (searchOpen.value) closeSearch()
  }
)

watch(richKind, kind => {
  if (kind) {
    console.info('[WorkspaceFilePreview] Rich preview kind', kind, props.preview.path)
  }
}, { immediate: true })

// 行号定位：lineSeq 变化（同文件重复点击）或 targetLine 变化都会触发；
// 定位请求被清掉（切走这个文件）时同步清高亮。
watch(
  [() => props.lineSeq, () => props.targetLine, () => props.targetEndLine],
  () => {
    if (props.targetLine) void scrollToTargetLine()
    else clearTargetHighlight()
  },
  { immediate: true }
)

onMounted(() => {
  window.addEventListener('keydown', onGlobalFindShortcut, true)
  window.addEventListener('keydown', onGlobalEscape)
})

onBeforeUnmount(() => {
  mediaLoadSeq += 1
  clearTargetHighlight()
  revokeMediaObjectUrl()
  window.removeEventListener('keydown', onGlobalFindShortcut, true)
  window.removeEventListener('keydown', onGlobalEscape)
  clearMarkdownSearchMarks()
  clearHtmlSearchMarks()
})
</script>

<template>
  <div ref="rootElement" class="file-preview" data-workspace-file-preview tabindex="-1">
    <div class="file-preview-toolbar">
      <span>{{ language }}</span>
      <span>{{ sizeLabel }}</span>
      <span v-if="preview.truncated" class="text-warning">{{ t('workspace.truncated1mb') }}</span>
      <span class="flex-1" />
      <div
        v-if="showModeSwitch"
        class="file-preview-mode-switch"
        role="group"
        :aria-label="t('workspace.displayMode')"
      >
        <button
          type="button"
          :class="viewMode === 'source' && 'is-active'"
          :aria-pressed="viewMode === 'source'"
          @click="viewMode = 'source'"
        >{{ t('workspace.source') }}</button>
        <button
          type="button"
          :class="viewMode === 'preview' && 'is-active'"
          :aria-pressed="viewMode === 'preview'"
          @click="viewMode = 'preview'"
        >{{ t('workspace.preview') }}</button>
      </div>
      <button
        v-if="canSearch"
        type="button"
        :class="searchOpen && 'is-active'"
        :title="t('workspace.findShortcut')"
        @click="searchOpen ? closeSearch() : openSearch()"
      >
        <Search />
      </button>
      <button
        v-if="showingSource"
        type="button"
        :class="wrapLines && 'is-active'"
        :title="t('workspace.toggleWrap')"
        @click="wrapLines = !wrapLines"
      >
        <WrapText />
      </button>
      <button
        type="button"
        :class="copyFailed ? 'text-danger' : copied ? 'text-success' : undefined"
        :title="copied ? t('common.copied') : copyFailed ? t('common.copyFailed') : t('workspace.copyAbsolutePath')"
        @click="copyPath"
      >
        <Check v-if="copied" /><Copy v-else />
      </button>
    </div>

    <div
      v-if="searchOpen && canSearch"
      class="file-preview-search"
      role="search"
    >
      <Search class="file-preview-search-icon" aria-hidden="true" />
      <input
        ref="searchInput"
        v-model="searchQuery"
        type="search"
        :placeholder="t('workspace.find')"
        :aria-label="t('workspace.findInFile')"
        @keydown="onSearchKeydown"
      />
      <span class="file-preview-search-count">{{ matchCountLabel }}</span>
      <button
        type="button"
        :title="t('workspace.prevMatchShift')"
        :disabled="!hasSearchMatches"
        @click="stepMatch(-1)"
      >
        <ArrowUp />
      </button>
      <button
        type="button"
        :title="t('workspace.nextMatchEnter')"
        :disabled="!hasSearchMatches"
        @click="stepMatch(1)"
      >
        <ArrowDown />
      </button>
      <button type="button" :title="t('workspace.closeEsc')" @click="closeSearch">
        <X />
      </button>
    </div>

    <div v-if="isImage || isPdf" class="file-preview-media">
      <div v-if="mediaLoading" class="file-preview-empty">{{ t('workspace.loadingPreview') }}</div>
      <div v-else-if="mediaError" class="file-preview-empty">
        <FileWarning class="w-5 h-5" />
        <strong>{{ t('workspace.previewLoadFailed') }}</strong>
        <span>{{ mediaError }}</span>
      </div>
      <img v-else-if="isImage && mediaUrl" :src="mediaUrl" :alt="preview.path" />
      <iframe v-else-if="isPdf && mediaUrl" :src="mediaUrl" class="file-preview-iframe" />
    </div>
    <div v-else-if="preview.binary" class="file-preview-empty">
      <FileWarning class="w-5 h-5" />
      <strong>{{ t('workspace.binaryCannotPreview') }}</strong>
      <span>{{ preview.path }} · {{ sizeLabel }}</span>
    </div>
    <div
      v-else-if="showingMarkdownPreview"
      class="file-preview-scroll"
      @click.capture="openMarkdownReference"
    >
      <div v-if="frontmatterRows.length" class="frontmatter-card">
        <button
          type="button"
          class="frontmatter-toggle"
          @click="frontmatterCollapsed = !frontmatterCollapsed"
        >
          <ChevronRight v-if="frontmatterCollapsed" />
          <ChevronDown v-else />
        </button>
        <div v-show="!frontmatterCollapsed" class="frontmatter-body">
          <div
            v-for="row in frontmatterRows"
            :key="row.key"
            class="frontmatter-row"
          >
            <span class="frontmatter-key">{{ row.key }}</span>
            <span class="frontmatter-value">{{ row.value }}</span>
          </div>
        </div>
      </div>
      <div
        ref="markdownRoot"
        class="file-preview-markdown md-body px-3 py-2"
        v-html="parseMarkdown(markdownPreviewContent)"
      />
    </div>
    <div v-else-if="showingJsonPreview && jsonPreview" class="file-preview-scroll">
      <WorkspaceJsonTree
        class="py-1"
        :node="jsonPreview"
        :collapsed="jsonCollapsed"
        :matches="jsonSearchMatches"
        :search-open="searchOpen && Boolean(searchQuery.trim())"
        :active-match-index="activeMatchIndex"
        @toggle="toggleJsonNode"
      />
    </div>
    <div v-else-if="showingHtmlPreview" class="file-preview-html">
      <iframe
        ref="htmlFrame"
        class="file-preview-iframe"
        :sandbox="HTML_PREVIEW_SANDBOX"
        referrerpolicy="no-referrer"
        :srcdoc="htmlPreviewSrcdoc"
        :title="t('workspace.htmlPreview')"
        @load="onHtmlPreviewLoad"
      />
    </div>
    <div v-else class="file-preview-scroll">
      <div class="file-preview-code" :class="wrapLines && 'wrap-lines'">
        <div
          v-for="(line, index) in lines"
          :key="index"
          class="file-preview-row"
          :data-line="index + 1"
          :class="{
            'has-match': searchMatches.some(match => match.lineIndex === index),
            'is-target-line': targetRange != null && index + 1 >= targetRange.start && index + 1 <= targetRange.end
          }"
        >
          <span class="file-preview-line-number">{{ index + 1 }}</span>
          <code>
            <template
              v-for="(part, partIndex) in lineSearchParts(line, index)"
              :key="partIndex"
            >
              <mark
                v-if="part.matchIndex != null"
                class="file-preview-search-mark"
                :class="part.matchIndex === activeMatchIndex && 'is-active-match'"
                :data-file-search-match="part.matchIndex"
              >{{ part.text }}</mark>
              <template v-else>
                <span
                  v-for="(token, tokenIndex) in tokenizeCodeLine(part.text === '\u00A0' ? '' : part.text)"
                  :key="tokenIndex"
                  :class="`token-${token.kind}`"
                >{{ token.text }}</span>
              </template>
            </template>
          </code>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.file-preview { @apply h-full min-h-0 flex flex-col overflow-hidden rounded-lg border border-border bg-card; }
.file-preview-toolbar { @apply h-9 shrink-0 flex items-center gap-2 border-b border-border px-2 text-[11px] text-muted; }
.file-preview-toolbar button { @apply rounded p-1 text-muted hover:bg-hover hover:text-foreground; }
.file-preview-toolbar button.is-active { @apply bg-hover text-accent; }
.file-preview-toolbar button :deep(svg) { @apply w-3.5 h-3.5; }
.file-preview-mode-switch { @apply flex items-center rounded-md bg-hover/60 p-0.5; }
.file-preview-mode-switch button { @apply px-1.5 py-0.5 leading-none; }
.file-preview-mode-switch button.is-active { @apply bg-card text-foreground shadow-sm; }
.file-preview-search {
  @apply h-9 shrink-0 flex items-center gap-1 border-b border-border px-2;
}
.file-preview-search-icon { @apply w-3.5 h-3.5 shrink-0 text-muted; }
.file-preview-search input {
  @apply min-w-0 flex-1 bg-transparent px-1 py-1 text-xs text-foreground outline-none placeholder:text-muted;
}
.file-preview-search-count { @apply min-w-10 shrink-0 text-center text-[11px] tabular-nums text-muted; }
.file-preview-search button {
  @apply rounded p-1 text-muted hover:bg-hover hover:text-foreground disabled:cursor-not-allowed disabled:opacity-30;
}
.file-preview-search button :deep(svg) { @apply w-3.5 h-3.5; }
.file-preview-scroll { @apply flex-1 min-h-0 overflow-auto; }
.file-preview-code { @apply min-w-full w-max py-1 font-mono text-xs; }
.file-preview-row { @apply flex min-h-[1.55rem] leading-[1.55rem]; }
.file-preview-row.has-match { background: hsl(var(--search-mark) / 0.18); }
.file-preview-line-number { @apply sticky left-0 z-[1] w-12 shrink-0 select-none border-r border-border bg-card px-2 text-right text-[11px] text-muted; }
.file-preview-row.has-match .file-preview-line-number { background: hsl(var(--search-mark) / 0.18); }
.file-preview-row.is-target-line { background: hsl(var(--accent) / 0.12); }
.file-preview-row.is-target-line .file-preview-line-number { background: hsl(var(--accent) / 0.12); color: hsl(var(--accent)); }
.file-preview-row code { @apply block px-3 text-foreground whitespace-pre; tab-size: 2; }
.file-preview-code.wrap-lines { @apply w-full min-w-0; }
.file-preview-code.wrap-lines .file-preview-row code { @apply min-w-0 flex-1 whitespace-pre-wrap break-words; }
.file-preview-search-mark,
:deep(.file-preview-search-mark) {
  color: inherit;
  background: hsl(var(--search-mark) / 0.5);
  border-radius: 0.2rem;
  box-shadow: 0 0 0 1px hsl(var(--search-mark) / 0.28);
  padding: 0 0.08em;
}
.file-preview-search-mark.is-active-match,
:deep(.file-preview-search-mark.is-active-match) {
  background: hsl(var(--search-mark) / 0.72);
  box-shadow: 0 0 0 1px hsl(var(--warning) / 0.55);
}
.frontmatter-card {
  @apply mx-3 mt-3 mb-1 rounded-lg border border-border bg-hover/40 text-xs;
}
.frontmatter-toggle {
  @apply flex w-full items-center gap-1 px-3 py-1.5 text-muted hover:text-foreground;
}
.frontmatter-toggle :deep(svg) { @apply w-3.5 h-3.5 shrink-0; }
.frontmatter-body {
  @apply border-t border-border px-3 py-2;
}
.frontmatter-row {
  @apply flex items-baseline gap-2 py-0.5;
}
.frontmatter-key {
  @apply shrink-0 font-medium text-muted;
  min-width: 5rem;
}
.frontmatter-value {
  @apply text-foreground break-words;
}
.file-preview-empty { @apply flex-1 flex flex-col items-center justify-center gap-2 p-5 text-center text-xs text-muted; }
.file-preview-empty strong { @apply text-foreground; }
.file-preview-media { @apply flex-1 min-h-0 flex items-center justify-center overflow-auto; }
.file-preview-media img { @apply max-w-full max-h-full object-contain; }
.file-preview-html { @apply flex-1 min-h-0 flex flex-col bg-white; }
.file-preview-iframe { @apply w-full h-full border-0; }
</style>
