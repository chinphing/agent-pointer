<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Check, Loader2, Paperclip, X } from 'lucide-vue-next'
import type { ToolCall } from '../../types/chat'
import { submitAskUser } from '../../lib/api'
import {
  askUserAcceptsFiles,
  askUserHasUploadOption,
  defaultText,
  defaultValues,
  parseAskUserAnswers,
  parseAskUserArgs,
  parseAskUserSelection,
  type AskUserAnswer,
  type AskUserAnsweredFile,
  type AskUserArgs,
  type AskUserFile,
  type AskUserOption,
  type AskUserQuestion
} from '../../lib/askUser'
import { storeAskUserFiles, type AskUserPick } from '../../lib/askUserUpload'
import { isSupportedChatAttachmentFile } from '../../lib/attachmentSupport'
import { isTauriRuntime } from '../../lib/runtime'
import { getLocalFileSize } from '../../lib/tauri'
import { usePlatformAuthStore } from '../../stores/platformAuth'
import { parseMarkdown } from '../../lib/markdownConfig'
import {
  DEFAULT_CONTROL_EM,
  controlEmFromCardWidth,
  isInlineQuestion,
  labelCostEm,
  rowEmFromCardWidth
} from '../../lib/askUserLayout'
import { useMarkdownCodeCopy } from '../../composables/useMarkdownCodeCopy'
import { useMarkdownCharts } from '../../composables/useMarkdownCharts'
import { useMarkdownSvgs } from '../../composables/useMarkdownSvgs'
import { useMarkdownMermaid } from '../../composables/useMarkdownMermaid'
import { useMarkdownExternalLinks } from '../../composables/useMarkdownExternalLinks'
import { useChatStore } from '../../stores/chat'
import AskUserFields from './AskUserFields.vue'

const { t } = useI18n()
const chat = useChatStore()

const props = defineProps<{
  /** Tool-call form: rendered inside a `ToolCallRow`. */
  toolCall?: ToolCall
  /** Fence form: parsed args handed in by `useMarkdownAsk`. */
  args?: AskUserArgs
  /** Fence form: no waiter exists, so the card hands the answer back. */
  onSubmit?: (entries: string[], text: string) => Promise<void>
}>()
const emit = defineEmits<{ submitted: [labels: string[]] }>()

const args = computed(
  () =>
    props.args ??
    (props.toolCall
      ? parseAskUserArgs(props.toolCall.resolvedArguments ?? props.toolCall.arguments)
      : null)
)
const questions = computed<AskUserQuestion[]>(() => args.value?.questions ?? [])

/** New results carry `{label, value}`; old transcripts only carry labels. */
const completedAnswers = computed<Record<string, AskUserAnswer | AskUserAnswer[]>>(() => {
  const parsed = parseAskUserAnswers(props.toolCall?.result)
  if (Object.keys(parsed).length > 0) return parsed
  const legacy = parseAskUserSelection(props.toolCall?.result)
  return legacy.length > 0 ? { Q1: legacy.map(label => ({ label, value: label })) } : {}
})
const isCompleted = computed(() => Object.keys(completedAnswers.value).length > 0)

/**
 * The runtime stopped waiting for this ask (`timed_out`, or `status: asked` in
 * non-blocking mode). The card stays usable: the answer goes back as an
 * ordinary user message instead of resolving a waiter that no longer exists.
 */
type AskReplyMode = 'waiter' | 'late' | 'async'

/**
 * How the answer travels back:
 * - `waiter` — a tool call is still blocked on it.
 * - `late` — the wait expired (`timed_out`), so nothing is listening any more.
 * - `async` — `timeout_secs: 0`: the runtime never waited on purpose.
 */
const replyMode = computed<AskReplyMode>(() => {
  const raw = props.toolCall?.result
  if (!raw?.trim()) return 'waiter'
  try {
    const value = JSON.parse(raw) as { timed_out?: unknown; status?: unknown }
    if (value.timed_out === true) return 'late'
    if (value.status === 'asked') return 'async'
    return 'waiter'
  } catch {
    return 'waiter'
  }
})

const answersViaMessage = computed(() => replyMode.value !== 'waiter')

/**
 * Fence cards have no waiter at all — they are not "timed out", so they get
 * their own wording instead of the late-answer hint.
 *
 * A lone question never has a "rest to answer later", so the partial hint would
 * be a lie there. The timeout and non-blocking variants still carry real
 * information and stay.
 */
const footerHint = computed(() => {
  if (!props.toolCall) {
    return isLone.value ? t('chat.askUserAsyncHint') : t('chat.askUserFenceHint')
  }
  if (replyMode.value === 'late') return t('chat.askUserLateHint')
  if (replyMode.value === 'async') return t('chat.askUserAsyncHint')
  return isLone.value ? '' : t('chat.askUserPartialHint')
})

const values = ref<Record<string, string>>({})
/** Attached-field values of the picked option, keyed by `<questionId>.<fieldId>`. */
const fieldValues = ref<Record<string, string>>({})
const submitting = ref(false)
const submitted = ref(false)
const error = ref('')
/** True while an IME is composing in a free-text input; guards Enter submit. */
const inputComposing = ref(false)
let inputCompositionTimer: ReturnType<typeof setTimeout> | null = null

/** Files attached to each question, keyed by question id. */
const filesByQuestion = ref<Record<string, AskUserFile[]>>({})
/**
 * 哪一行选项把材料叫出来的（key = question id, value = 选项的机器值）。
 *
 * 只为了“钉住位置”：用户传完再改选别的选项时，材料仍显示在当初那一行，
 * 不会在选项列表里跳来跳去，也不会掉回整题末尾。
 */
const fileHostByQuestion = ref<Record<string, string>>({})
/** Question whose file picker is open right now; its option reads「选择文件…」. */
const pickingFor = ref<string | null>(null)
/** Question whose `+N` file menu is open; only one can be open at a time. */
const openAttMenu = ref<string | null>(null)
const fileError = ref('')

/** Files already attached in a finished ask, read back from the tool result. */
const completedFiles = computed<Record<string, AskUserAnsweredFile[]>>(() => {
  const raw = props.toolCall?.result
  if (!raw?.trim()) return {}
  try {
    const parsed = JSON.parse(raw) as {
      answers?: Record<string, unknown>
      /** Older results kept the files in a sibling map. */
      files?: Record<string, AskUserAnsweredFile[]>
    }
    const out: Record<string, AskUserAnsweredFile[]> = {}
    for (const [id, entry] of Object.entries(parsed.answers ?? {})) {
      if (!entry || typeof entry !== 'object' || Array.isArray(entry)) continue
      const files = (entry as { files?: unknown }).files
      if (Array.isArray(files) && files.length > 0) out[id] = files as AskUserAnsweredFile[]
    }
    for (const [id, files] of Object.entries(parsed.files ?? {})) {
      if (!out[id] && Array.isArray(files) && files.length > 0) out[id] = files
    }
    return out
  } catch {
    return {}
  }
})

function filesFor(question: AskUserQuestion): (AskUserFile | AskUserAnsweredFile)[] {
  if (isCompleted.value) return completedFiles.value[question.id] ?? []
  return filesByQuestion.value[question.id] ?? []
}

/** Both shapes render here: the pending picker and the answered echo. */
function fileNameOf(file: AskUserFile | AskUserAnsweredFile): string {
  return 'fileName' in file ? file.fileName : file.name
}

/**
 * 一行最多摆 3 个文件名：再多就不加行了，剩下的收进 `+N`，点开列全部。
 *
 * 两个以上时宽度均分（`.ask-att-split`），排不下就压缩文件名（省略号）而不是
 * 换行，所以这一行的高度永远是一行，不会把左边的选项文案撑歪。
 */
const INLINE_ATT_MAX = 3

function visibleFiles(question: AskUserQuestion): (AskUserFile | AskUserAnsweredFile)[] {
  return filesFor(question).slice(0, INLINE_ATT_MAX)
}

function overflowFiles(question: AskUserQuestion): (AskUserFile | AskUserAnsweredFile)[] {
  return filesFor(question).slice(INLINE_ATT_MAX)
}

function fileKeyOf(file: AskUserFile | AskUserAnsweredFile): string {
  if ('ref' in file && file.ref) return file.ref
  return 'ref_uri' in file ? file.ref_uri : fileNameOf(file)
}

/**
 * The paperclip is the fallback entry. An `opens_upload` option already is one,
 * and showing both would make the user guess which of the two does what.
 */
function needsPaperclip(question: AskUserQuestion): boolean {
  return askUserAcceptsFiles(question) && !askUserHasUploadOption(question)
}

/**
 * 材料贴在哪一行：优先用 `fileHostByQuestion` 记下的那一行——用户点「补发票」
 * 传的文件，改选「整笔本次不报」之后仍然显示在「补发票」那一行，位置不挪。
 *
 * 回形针题（没有上传选项）和单行（compact）模式没有可挂的行，返回 null，
 * 由整题末尾那一行接手。
 */
function inlineAttHost(question: AskUserQuestion): string | null {
  if (isCompleted.value || isInline(question) || filesFor(question).length === 0) return null
  const host = fileHostByQuestion.value[question.id]
  if (host && rowsFor(question).some(item => item.opensUpload && optionValue(item) === host)) {
    return host
  }
  const value = valueOf(question).trim()
  if (!value) return null
  const option = rowsFor(question).find(item => optionValue(item) === value)
  return option?.opensUpload ? value : null
}

const bodyRef = ref<HTMLElement | null>(null)
const markdownHtml = (text?: string) => (text ? parseMarkdown(text) : '')
const introHtml = computed(() => markdownHtml(args.value?.intro))
const outroHtml = computed(() => markdownHtml(args.value?.outro))

/** 折叠态固定显示：头部 5 块、尾部 5 块，中间不渲染。块高不参与判断。 */
const INTRO_HEAD_BLOCKS = 5
const INTRO_TAIL_BLOCKS = 5

/**
 * 首段常显 + 头尾折叠：折叠态只渲染「内容最顶部 N 块」和「最底部 M 块」，
 * 中间被收缩的部分直接不渲染，两端向中间的按钮渐隐 / 渐显。
 *
 * 块类型不参与判断：表格 / 代码块 / 段落都按同一套块数切，头部高度因此一致。
 */
function splitIntro(html: string): { head: string; tail: string; rest: string } {
  const whole = { head: '', tail: '', rest: html }
  if (!html || typeof DOMParser === 'undefined') return whole
  const doc = new DOMParser().parseFromString(
    `<div id="intro-root">${html}</div>`,
    'text/html'
  )
  const root = doc.getElementById('intro-root')
  if (!root) return whole
  const rest = root.innerHTML
  const blocks = [...root.children]
  const headN = Math.min(INTRO_HEAD_BLOCKS, blocks.length)
  const tailN = Math.min(INTRO_TAIL_BLOCKS, blocks.length - headN)
  // 头尾已经接上，中间没有可收缩的内容 —— 整段按原样显示，不出按钮。
  if (headN + tailN >= blocks.length) {
    return { head: '', tail: '', rest }
  }
  const head = blocks.slice(0, headN).map(el => el.outerHTML).join('')
  const tail = blocks.slice(blocks.length - tailN).map(el => el.outerHTML).join('')
  return { head, tail, rest }
}

const introParts = computed(() => splitIntro(introHtml.value))
const introRestHtml = computed(() => introParts.value.rest)
const introHeadHtml = computed(() => introParts.value.head)
const introTailHtml = computed(() => introParts.value.tail)
/** 块数超过「头 + 尾」才折：否则中间没有可收缩的内容。 */
const introFoldable = computed(() => introParts.value.head !== '')

/**
 * `detail` opens in a modal (Teleport to body): long markdown, tables and
 * diagrams don't push the question row around. At most one at a time; closed
 * by the close button, the backdrop, or Escape. The answer never depends on it.
 */
const detailQuestion = ref<AskUserQuestion | null>(null)
const detailModalRef = ref<HTMLElement | null>(null)
const detailHtml = (question: AskUserQuestion) => markdownHtml(question.detail)
const detailModalHtml = computed(() =>
  detailQuestion.value ? detailHtml(detailQuestion.value) : ''
)
function openDetail(question: AskUserQuestion) {
  detailQuestion.value = question
}
function closeDetail() {
  detailQuestion.value = null
}
function onDetailKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') closeDetail()
}
watch(detailQuestion, question => {
  if (question) document.addEventListener('keydown', onDetailKeydown)
  else document.removeEventListener('keydown', onDetailKeydown)
})
onBeforeUnmount(() => document.removeEventListener('keydown', onDetailKeydown))

/**
 * `bodyRef` covers the whole wrapper (intro + card + outro), so the tick source
 * must cover both markdown blocks — an outro-only change would otherwise leave
 * its hosts unprocessed. The modal is teleported out of that wrapper, so it
 * gets its own root ref + tick to mount code-copy buttons and diagrams.
 */
const markdownTick = () => `${introHtml.value}\u0000${outroHtml.value}`
const detailModalTick = () => detailModalHtml.value

useMarkdownCodeCopy(bodyRef, markdownTick)
useMarkdownCharts(bodyRef, markdownTick)
useMarkdownSvgs(bodyRef, markdownTick)
useMarkdownMermaid(bodyRef, markdownTick)
useMarkdownExternalLinks(bodyRef, markdownTick)
useMarkdownCodeCopy(detailModalRef, detailModalTick)
useMarkdownCharts(detailModalRef, detailModalTick)
useMarkdownSvgs(detailModalRef, detailModalTick)
useMarkdownMermaid(detailModalRef, detailModalTick)
useMarkdownExternalLinks(detailModalRef, detailModalTick)

/**
 * 折叠态只渲染「头 N 块 + 尾 M 块」，中间不渲染 —— 所以折叠与否由块数决定，
 * 不需要测量高度。`introExpanded` 只控制展开后回到完整内容。
 */
const introExpanded = ref(false)

function toggleIntro() {
  introExpanded.value = !introExpanded.value
}

/**
 * Layout budget comes from the measured card width: a constant can only be
 * right for one window size. See `lib/askUserLayout.ts` for the arithmetic.
 */
const cardRef = ref<HTMLElement | null>(null)
const cardWidth = ref(0)
let cardObserver: ResizeObserver | null = null

const controlEm = computed(
  () => controlEmFromCardWidth(cardWidth.value) ?? DEFAULT_CONTROL_EM
)
const rowWidthEm = computed(() => rowEmFromCardWidth(cardWidth.value) ?? undefined)

onMounted(() => {
  const el = cardRef.value
  if (!el) return
  cardWidth.value = el.clientWidth
  // Layout-less environments (and older webviews) simply keep the fallback.
  if (typeof ResizeObserver === 'undefined') return
  cardObserver = new ResizeObserver(entries => {
    const entry = entries[0]
    if (entry) cardWidth.value = entry.contentRect.width
  })
  cardObserver.observe(el)
})

onBeforeUnmount(() => {
  cardObserver?.disconnect()
  cardObserver = null
  if (inputCompositionTimer) {
    clearTimeout(inputCompositionTimer)
    inputCompositionTimer = null
  }
})

/** One line when both the label and the control set fit, otherwise stacked rows. */
function isInline(question: AskUserQuestion): boolean {
  return isInlineQuestion(question, {
    controlEm: controlEm.value,
    rowWidthEm: rowWidthEm.value,
    labelEm: labelCostEm({
      id: questions.value.length > 1 ? question.id : null,
      title: question.title,
      detailLabel: question.detail ? t('chat.askUserDetailShow') : null
    }),
    completedLabels: isCompleted.value ? completedList(question).map(item => item.label) : null
  })
}

/**
 * Hint inside a free-form box. A tool-supplied `placeholder` wins over the
 * prefill and the built-in text; `default` still wins in practice because a
 * filled box hides its placeholder.
 */
function hintFor(question: AskUserQuestion, fallback: string): string {
  return defaultText(question) || question.placeholder || fallback
}

/** The enum "other" box has no prefill, so only its own hint or the built-in one. */
function otherHint(question: AskUserQuestion): string {
  return question.placeholder || t('chat.askUserOtherShort')
}

/** Prefill from `default` once, without stomping what the user typed. */
function ensureDefaults() {
  for (const question of questions.value) {
    if (values.value[question.id] === undefined) {
      // One resolver covers every control: an index, a label, a boolean, or the
      // array a multi-select needs.
      values.value[question.id] = defaultValues(question).join('\u0001')
    }
    ensureFieldDefaults(question)
  }
}
ensureDefaults()

/** The option currently picked for a single-select question (fields live on options). */
function pickedOption(question: AskUserQuestion): AskUserOption | undefined {
  if (question.multiSelect) return undefined
  const value = valueOf(question).trim()
  if (!value) return undefined
  return rowsFor(question).find(option => optionValue(option) === value)
}

/** Attached controls of the picked option; empty for options without fields. */
function activeFields(question: AskUserQuestion): AskUserQuestion[] {
  return pickedOption(question)?.fields ?? []
}

function fieldKey(question: AskUserQuestion, field: AskUserQuestion): string {
  return `${question.id}.${field.id}`
}

function fieldValueOf(question: AskUserQuestion, field: AskUserQuestion): string {
  return fieldValues.value[fieldKey(question, field)] ?? ''
}

function setFieldValue(question: AskUserQuestion, field: AskUserQuestion, value: string) {
  fieldValues.value = { ...fieldValues.value, [fieldKey(question, field)]: value }
}

/** Prefill the picked option's fields once, without stomping typed values. */
function ensureFieldDefaults(question: AskUserQuestion) {
  const fields = activeFields(question)
  if (fields.length === 0) return
  const next = { ...fieldValues.value }
  let changed = false
  for (const field of fields) {
    const key = fieldKey(question, field)
    if (next[key] !== undefined) continue
    next[key] = defaultValues(field).join('\u0001')
    changed = true
  }
  if (changed) fieldValues.value = next
}

/** Switching options drops the previous option's field values and re-prefills. */
function resetFieldDefaults(question: AskUserQuestion) {
  const prefix = `${question.id}.`
  const next: Record<string, string> = {}
  for (const [key, value] of Object.entries(fieldValues.value)) {
    if (!key.startsWith(prefix)) next[key] = value
  }
  fieldValues.value = next
  ensureFieldDefaults(question)
}

function valueOf(question: AskUserQuestion): string {
  return values.value[question.id] ?? ''
}

function setValue(question: AskUserQuestion, value: string) {
  values.value = { ...values.value, [question.id]: value }
}

/** The machine value an option submits: `value` when set, else the label. */
function optionValue(option: AskUserOption): string {
  return option.value?.trim() || option.label
}

function isPicked(question: AskUserQuestion, value: string): boolean {
  const current = valueOf(question)
  if (!current) return false
  // A multi-select stores its picks joined by `\u0001`; comparing the whole
  // string would uncheck the first option the moment a second one is added.
  if (!question.multiSelect) return current === value
  return current.split('\u0001').includes(value)
}

/** True when the current value is free text, i.e. not one of the listed options. */
function isOtherPicked(question: AskUserQuestion): boolean {
  const value = valueOf(question)
  if (!value) return false
  const values = value.split('\u0001').filter(Boolean)
  return values.some(item => !question.options.some(option => optionValue(option) === item))
}

/** Only the free-text portion, so the box does not echo a picked option. */
function otherValue(question: AskUserQuestion): string {
  return valueOf(question)
    .split('\u0001')
    .filter(item => item && !question.options.some(option => optionValue(option) === item))
    .join(' ')
}

/**
 * Typing replaces the free-text portion and keeps any picked options, so a
 * multi-select can hold "选项A" and a typed answer at the same time.
 */
function setOther(question: AskUserQuestion, text: string) {
  const picked = valueOf(question)
    .split('\u0001')
    .filter(item => item && question.options.some(option => optionValue(option) === item))
  const typed = text.trim()
  const next = question.multiSelect
    ? (typed ? [...picked, text] : picked).join('\u0001')
    : text
  setValue(question, next)
}

function pick(question: AskUserQuestion, value: string) {
  if (submitting.value || isCompleted.value) return
  let next: string
  if (question.multiSelect) {
    const current = valueOf(question).split('\u0001').filter(Boolean)
    const index = current.indexOf(value)
    if (index >= 0) current.splice(index, 1)
    else current.push(value)
    next = current.join('\u0001')
  } else if (isPicked(question, value) && autoSubmits.value && activeFields(question).length === 0) {
    // A lone single-select hides the submit button, so a second click on the
    // picked row has to mean "confirm" — otherwise a prefilled `default` could
    // never be submitted at all. An option with attached fields keeps its
    // submit button, so a second click deselects as usual.
    void submit()
    return
  } else {
    next = isPicked(question, value) ? '' : value
  }
  setValue(question, next)
  if (!question.multiSelect) resetFieldDefaults(question)
  // A lone single-select question behaves like the old card: picking is answering.
  // An option that opens attached fields needs a look at them first, so it waits
  // for the submit button instead.
  if (next && autoSubmits.value && activeFields(question).length === 0) void submit()
}

/** One file the user picked, or a cancelled picker (empty list). */
async function pickLocalFiles(): Promise<AskUserPick[]> {
  const { open } = await import('@tauri-apps/plugin-dialog')
  const selected = await open({ multiple: true })
  if (!selected) return []
  const paths = typeof selected === 'string' ? [selected] : selected
  const picks: AskUserPick[] = []
  for (const path of paths) {
    const name = path.split(/[\\/]/).pop()?.trim() || 'file'
    if (!isSupportedChatAttachmentFile({ name, size: 0, type: '' })) {
      fileError.value = t('chat.askUserFileUnsupported', { name })
      continue
    }
    const sizeBytes = await getLocalFileSize(path).catch(() => 0)
    picks.push({ name, sizeBytes, path })
  }
  return picks
}

const webInput = ref<HTMLInputElement | null>(null)
let resolveWebPick: ((files: File[]) => void) | null = null

function pickWebFiles(): Promise<AskUserPick[]> {
  const input = webInput.value
  if (!input) return Promise.resolve([])
  input.value = ''
  return new Promise(resolve => {
    resolveWebPick = files =>
      resolve(files.map(file => ({ name: file.name, sizeBytes: file.size, file })))
    // A cancelled dialog fires nothing at all; the window regaining focus is the
    // only signal that it closed without a selection.
    const onFocus = () => {
      window.removeEventListener('focus', onFocus)
      setTimeout(() => {
        const done = resolveWebPick
        if (!done) return
        resolveWebPick = null
        done([])
      }, 300)
    }
    window.addEventListener('focus', onFocus)
    input.click()
  })
}

function onWebPickChange(event: Event) {
  const input = event.target as HTMLInputElement
  const files = Array.from(input.files ?? [])
  const done = resolveWebPick
  resolveWebPick = null
  done?.(files)
}

function ensureConversationId(): string {
  if (!chat.current) chat.newConversation()
  const id = chat.current?.id?.trim()
  if (!id) throw new Error(t('chat.cannotCreateConversation'))
  return id
}

/**
 * Open the picker for one question, then store what came back.
 *
 * Nothing is recorded until the files are in the store: cancelling the dialog
 * must leave the card exactly as it was, and an option that says「上传材料」
 * must never end up selected with no file behind it.
 */
async function pickFiles(question: AskUserQuestion, option?: AskUserOption) {
  if (submitting.value || isCompleted.value || pickingFor.value) return
  fileError.value = ''
  pickingFor.value = question.id
  try {
    const picks = isTauriRuntime() ? await pickLocalFiles() : await pickWebFiles()
    if (picks.length === 0) return
    // Resolved here, not at setup: a card that never uploads should not need a
    // platform session (nor a mounted store).
    await usePlatformAuthStore().requireSession({
      purpose: 'attachment',
      onTransient: 'allow',
      maxAgeMs: 60_000
    })
    const conversationId = ensureConversationId()
    const stored = await storeAskUserFiles(conversationId, question.id, picks)
    filesByQuestion.value = {
      ...filesByQuestion.value,
      [question.id]: [...(filesByQuestion.value[question.id] ?? []), ...stored]
    }
    if (option) {
      setValue(question, optionValue(option))
      // 记住是哪一行把它叫出来的：之后改选别的选项，材料也钉在这一行，不挪窝。
      fileHostByQuestion.value = {
        ...fileHostByQuestion.value,
        [question.id]: optionValue(option)
      }
    }
  } catch (cause) {
    fileError.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    pickingFor.value = null
  }
}

/** Choosing an option opens the picker when the option *is* the upload action. */
function pickOption(question: AskUserQuestion, option: AskUserOption) {
  if (option.opensUpload) {
    const value = optionValue(option)
    // 材料还在：选回来就行，不必再逼着过一遍选择器——取消一次就等于「选不中」。
    // 已经选着它再点一次，才是「继续加」。
    if (filesFor(question).length > 0 && valueOf(question) !== value) {
      pick(question, value)
      return
    }
    void pickFiles(question, option)
    return
  }
  pick(question, optionValue(option))
}

/** Drop one file; emptying the row clears the option that opened the picker. */
function removeFile(question: AskUserQuestion, file: AskUserFile | AskUserAnsweredFile) {
  if (submitting.value || isCompleted.value) return
  const rest = (filesByQuestion.value[question.id] ?? []).filter(item => item !== file)
  filesByQuestion.value = { ...filesByQuestion.value, [question.id]: rest }
  if (rest.length === 0 && fileHostByQuestion.value[question.id]) {
    const hosts = { ...fileHostByQuestion.value }
    delete hosts[question.id]
    fileHostByQuestion.value = hosts
  }
  const openedIt = question.options.some(
    option => option.opensUpload && optionValue(option) === valueOf(question)
  )
  if (rest.length === 0 && openedIt) setValue(question, '')
}

/**
 * 这些材料算不算数：只有「答案仍然是那个打开选择器的选项」时才随提交一起走。
 *
 * 回形针题没有可挂的选项，文件本身就是答案，永远算数；答案为空时也算数
 * —— 删到最后一张会连带清掉选项，这里再吞一次就等于凭空丢内容。
 */
function filesSkipped(question: AskUserQuestion): boolean {
  if (filesFor(question).length === 0) return false
  const uploads = question.options.filter(option => option.opensUpload)
  if (uploads.length === 0) return false
  const picked = valueOf(question).split('\u0001').filter(Boolean)
  if (picked.length === 0) return false
  return !uploads.some(option => picked.includes(optionValue(option)))
}

/**
 * Boolean rows carry a fixed machine value and a localized label: what the user
 * sees follows the UI language, what lands in the transcript does not.
 */
function rowsFor(question: AskUserQuestion): AskUserOption[] {
  if (question.kind !== 'boolean') return question.options
  return [
    { label: t('chat.askUserBoolYes'), value: '是' },
    { label: t('chat.askUserBoolNo'), value: '否' }
  ]
}

/** Display text for a stored value: the matching option's label when known. */
function displayFor(question: AskUserQuestion, value: string): string {
  const option = rowsFor(question).find(item => optionValue(item) === value)
  return option ? option.label : value
}

function answeredCount(): number {
  if (isCompleted.value) {
    return questions.value.filter(q => completedList(q).length > 0).length
  }
  return questions.value.filter(q => valueOf(q).trim() || filesFor(q).length > 0).length
}

const progress = computed(() =>
  t('chat.askUserProgress', { done: answeredCount(), total: questions.value.length })
)
const canSubmit = computed(
  () => answeredCount() > 0 && !submitting.value && !submitted.value && !isCompleted.value
)

/**
 * A lone question never has a "rest to answer later" to speak of, whatever its
 * kind — that half of the partial hint is dead as soon as there is one question.
 */
const isLone = computed(() => questions.value.length === 1)

/**
 * A lone single-select question answers itself: `pick()` calls `submit()` right
 * away, so the footer button can never be reached. Everything the multi-question
 * card needs around that button — the `filled 1/1` counter, the "answer the rest
 * later" hint — is noise here, because there is no rest.
 *
 * Except when the question can take files: an upload option only opens the
 * picker (it does not answer), so the card has to keep a button to submit with.
 */
const autoSubmits = computed(() => {
  if (!isLone.value) return false
  const question = questions.value[0]
  if (question.multiSelect) return false
  if (question.kind !== 'enum' && question.kind !== 'boolean') return false
  if (askUserAcceptsFiles(question)) return false
  return true
})

/**
 * Typing into "other" goes through `setOther`, not `pick`, so it never fires the
 * auto-submit. Hiding the button outright would strand that free-text path —
 * keep it while "other" holds a value.
 */
const otherPending = computed(() => {
  if (!autoSubmits.value) return false
  const question = questions.value[0]
  return question.kind === 'enum' && !!question.allowOther && otherValue(question).trim() !== ''
})

/**
 * A picked option that opens attached fields needs the submit button: the
 * defaults are a starting point the user can edit, not the final answer.
 */
const fieldsPending = computed(() => {
  if (!isLone.value) return false
  return activeFields(questions.value[0]).length > 0
})

/**
 * A lone single-select prefilled from `default` already shows an answer; keep
 * the submit button so that answer can be confirmed without knowing that a
 * second click on the picked row also submits.
 */
const defaultPending = computed(() => {
  if (!autoSubmits.value) return false
  return defaultValues(questions.value[0]).length > 0
})

/** The button is only dead weight when the question can submit on its own. */
const showSubmit = computed(
  () => !autoSubmits.value || otherPending.value || fieldsPending.value || defaultPending.value
)

/**
 * Enter inside a lone question's input submits it, just like clicking the
 * button. Multi-question cards stay out of this: an accidental Enter there
 * would send a partial answer while the user is still filling the rest.
 */
function onInputEnter(event: KeyboardEvent) {
  if (event.isComposing || inputComposing.value) return
  if (!isLone.value || !canSubmit.value) return
  event.preventDefault()
  void submit()
}

function onInputCompositionStart() {
  if (inputCompositionTimer) {
    clearTimeout(inputCompositionTimer)
    inputCompositionTimer = null
  }
  inputComposing.value = true
}

/**
 * Keep guarding a short window after compositionend: some IMEs deliver the
 * confirming Enter after `isComposing` has already flipped back to false.
 */
function onInputCompositionEnd() {
  inputCompositionTimer = setTimeout(() => {
    inputComposing.value = false
    inputCompositionTimer = null
  }, 50)
}

/** Keep the footer when either the button or the hint still says something. */
const showFooter = computed(
  () => !isCompleted.value && (showSubmit.value || footerHint.value !== '')
)

/** Display text for an attached field's stored value. */
function fieldDisplayFor(field: AskUserQuestion, value: string): string {
  const option = rowsFor(field).find(item => optionValue(item) === value)
  const label = option ? option.label : value
  return field.kind === 'number' && field.unit ? `${label} ${field.unit}` : label
}

/** `M1=值` entries the runtime expects; a multi-select question repeats its id.
 *  A picked option's attached fields follow as `M1.<fieldId>=<value>`. */
function answerEntries(): string[] {
  const out: string[] = []
  for (const question of questions.value) {
    const raw = valueOf(question).trim()
    if (!raw) continue
    for (const value of raw.split('\u0001').filter(Boolean)) {
      out.push(`${question.id}=${value}`)
    }
    for (const field of activeFields(question)) {
      const value = fieldValueOf(question, field).trim()
      if (value) out.push(`${question.id}.${field.id}=${value}`)
    }
  }
  return out
}

/** Plain-text answer used when the ask is non-blocking (no waiter registered). */
function composeMessage(): string {
  const lines = questions.value
    .map(question => {
      const raw = valueOf(question).trim()
      if (!raw) return null
      const parts = raw
        .split('\u0001')
        .filter(Boolean)
        .map(value => {
          const label = displayFor(question, value)
          return label === value ? label : `${label}（${value}）`
        })
      const fields = activeFields(question)
        .map(field => {
          const value = fieldValueOf(question, field).trim()
          return value ? `${field.title} ${fieldDisplayFor(field, value)}` : ''
        })
        .filter(Boolean)
      const base = `${question.title}：${parts.join('、')}`
      return fields.length > 0 ? `${base}（${fields.join('，')}）` : base
    })
    .filter((line): line is string => line !== null)
  // No waiter means no file channel either — the message can only carry names.
  // 被改选淘汰的材料同样不算数，正文里也不列。
  const names = questions.value
    .filter(question => !filesSkipped(question))
    .flatMap(question => filesByQuestion.value[question.id] ?? [])
    .map(file => file.name)
  if (names.length > 0) lines.push(`${t('chat.askUserAttached')}：${names.join('、')}`)
  return lines.join('\n')
}

/** Inline markdown for the header note (bold / code / links, no block wrappers). */

function completedList(question: AskUserQuestion): AskUserAnswer[] {
  const entry = completedAnswers.value[question.id]
  if (!entry) return []
  return Array.isArray(entry) ? entry : [entry]
}

/** Answered attached fields of the picked option, for the completed echo. */
function completedFieldRows(question: AskUserQuestion): { title: string; label: string }[] {
  const rows: { title: string; label: string }[] = []
  for (const answer of completedList(question)) {
    if (!answer.fields) continue
    const option = question.options.find(item => optionValue(item) === answer.value)
    for (const [id, fieldAnswer] of Object.entries(answer.fields)) {
      const field = option?.fields?.find(item => item.id === id)
      rows.push({ title: field?.title ?? id, label: fieldAnswer.label })
    }
  }
  return rows
}

async function submit() {
  if (!canSubmit.value) return
  const entries = answerEntries()
  // 只带「答案仍然是上传选项」那题的材料；改选之后还留着的文件不跟着走。
  const files = questions.value
    .filter(question => !filesSkipped(question))
    .flatMap(question => filesByQuestion.value[question.id] ?? [])
  if (entries.length === 0 && files.length === 0) return
  submitting.value = true
  error.value = ''
  try {
    if (props.onSubmit) {
      await props.onSubmit(entries, composeMessage())
      submitted.value = true
      emit('submitted', entries)
      return
    }
    // Nobody is waiting any more (timeout / non-blocking): post it as a message.
    if (answersViaMessage.value) {
      await chat.sendUserMessage(composeMessage())
      submitted.value = true
      emit('submitted', entries)
      return
    }
    if (!props.toolCall) {
      throw new Error('ask_user: 缺少工具调用上下文')
    }
    // The waiter lives in the conversation that issued the card — never create a
    // new one here: a missing id means the user switched away, and the fallback
    // below posts the answer as a message instead.
    const conversationId = chat.currentId?.trim() || chat.current?.id?.trim()
    if (!conversationId) throw new Error(t('chat.cannotCreateConversation'))
    await submitAskUser(conversationId, props.toolCall.id, entries, files)
    submitted.value = true
    emit('submitted', entries)
  } catch (cause) {
    const message = cause instanceof Error ? cause.message : String(cause)
    const body = composeMessage()
    if (message.includes('未找到待选择') && body) {
      try {
        await chat.sendUserMessage(body)
        submitted.value = true
        emit('submitted', entries)
        return
      } catch (sendCause) {
        error.value = sendCause instanceof Error ? sendCause.message : String(sendCause)
        return
      }
    }
    error.value = message
  } finally {
    submitting.value = false
  }
}
</script>

<template>
  <div
    v-if="questions.length > 0"
    ref="bodyRef"
    class="ask-card-wrap mb-2 min-w-0 max-w-2xl"
    @click.stop
  >
    <!-- intro reads as part of the message, not as a field inside the card.
         It gets its own surface so it stops looking like bare text dropped
         between the tool row and the card: same fill as the card header, same
         left edge as the card's inner text, still a separate block.
         `md-body` opts it into the shared markdown chrome (code fences, tables,
         charts, SVG, Mermaid) — without it those hosts render unstyled. -->
    <div
      v-if="introHtml"
      class="ask-intro-wrap ask-card-md md-body mb-2 px-4 py-3 text-[13px] leading-6"
    >
      <div class="ask-intro-fold-wrap">
        <!-- 折叠态：头 N 块 + 尾 M 块，中间不渲染。两端由 wrap 的伪元素做渐隐 / 渐显。 -->
        <div
          v-if="introFoldable && !introExpanded"
          class="ask-intro-fold ask-intro-clamped"
        >
          <div class="ask-intro-head" v-html="introHeadHtml" />
          <div class="ask-intro-tail" v-html="introTailHtml" />
        </div>
        <!-- 展开态 / 短内容：完整渲染。 -->
        <div
          v-else
          class="ask-intro-fold"
          :class="introExpanded ? 'is-expanded' : ''"
          v-html="introRestHtml"
        />
        <!-- Sits above the fade, so it stays legible over it and does not add
             height when it toggles. -->
        <button
          v-if="introFoldable"
          type="button"
          class="ask-intro-toggle"
          :class="introExpanded ? 'is-expanded' : ''"
          @click.stop="toggleIntro"
        >
          {{
            introExpanded
              ? t('chat.askUserIntroCollapse')
              : t('chat.askUserIntroExpand')
          }}
        </button>
      </div>
    </div>

  <div ref="cardRef" class="ask-card overflow-hidden rounded-xl border border-border bg-card">
    <div class="ask-card-header flex items-baseline justify-between gap-3 border-b border-border bg-hover/40 px-4 py-2.5">
      <span class="min-w-0 whitespace-normal break-words text-[13px] font-semibold leading-5 text-foreground">
        {{ args?.title || t('chat.askUserQuestionsTitle') }}
      </span>
      <!-- A lone question is either filled or not; `0/1` tells nobody anything. -->
      <span
        v-if="questions.length > 1"
        class="shrink-0 text-[11px] tabular-nums text-muted"
      >{{ progress }}</span>
    </div>

    <div class="ask-card-scroll">
      <div
        v-for="(question, index) in questions"
        :key="question.id"
        class="ask-card-row px-4 py-2.5"
        :class="index > 0 ? 'border-t border-border' : ''"
      >
        <div class="flex items-center gap-4">
        <!-- label: id + title + detail on one line; when the row is too
             narrow the title truncates instead of dropping the detail toggle
             onto a line of its own. -->
        <div class="flex min-w-0 flex-1 items-center gap-x-2 overflow-hidden">
          <!-- The id only earns its space when several questions need telling apart. -->
          <span
            v-if="questions.length > 1"
            class="shrink-0 text-[10px] font-medium tabular-nums text-accent"
          >{{ question.id }}</span>
          <!-- Title must shrink: a long title used to spill over the control column. -->
          <span
            class="min-w-0 shrink truncate text-[12.5px] font-medium leading-5 text-foreground"
            :title="question.title"
          >{{ question.title }}</span>
          <!-- Only questions that carry a `detail` pay for this toggle. It
               stays on the title line; the title shrinks first. -->
          <button
            v-if="question.detail"
            type="button"
            class="shrink-0 whitespace-nowrap rounded text-[11px] leading-4 text-muted transition-colors hover:text-foreground"
            aria-haspopup="dialog"
            @click.stop="openDetail(question)"
          >
            {{ t('chat.askUserDetailShow') }}
          </button>
        </div>

        <!-- compact: control sits on the same line, right aligned -->
        <div
          v-if="isInline(question)"
          class="flex min-w-0 max-w-[52%] shrink-0 flex-wrap items-center justify-end gap-1.5 overflow-hidden"
        >
          <template v-if="isCompleted">
            <span
              v-if="completedList(question).length === 0"
              class="text-[11.5px] text-muted"
            >{{ t('chat.askUserUnanswered') }}</span>
            <span
              v-for="answer in completedList(question)"
              :key="answer.label"
              class="inline-flex max-w-full items-start gap-1 rounded-md border border-accent bg-accent/10 px-2 py-0.5 text-[11.5px] leading-5 text-foreground"
            >
              <Check class="mt-[3px] h-3 w-3 shrink-0 text-accent" />
              <span class="min-w-0 whitespace-normal break-words">{{ answer.label }}</span>
            </span>
          </template>

          <template v-else-if="question.kind === 'enum' || question.kind === 'boolean'">
            <button
              v-for="option in rowsFor(question)"
              :key="optionValue(option)"
              type="button"
              class="max-w-full whitespace-normal break-words rounded-md border px-2 py-0.5 text-[11.5px] leading-5 transition-colors disabled:cursor-default"
              :class="[
                isPicked(question, optionValue(option))
                  ? 'border-accent bg-accent/10 text-accent'
                  : 'border-foreground/20 text-foreground/80 hover:border-foreground/35 hover:bg-hover/50',
                option.opensUpload && pickingFor === question.id ? 'border-dashed' : ''
              ]"
              :disabled="submitting || isCompleted || (option.opensUpload && pickingFor === question.id)"
              :title="option.label"
              @click="pickOption(question, option)"
            >{{ option.opensUpload && pickingFor === question.id ? t('chat.askUserPicking') : option.label }}</button>
            <input
              v-if="question.kind === 'enum' && question.allowOther"
              type="text"
              class="w-24 rounded-md border border-foreground/15 bg-background px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none placeholder:text-muted/80 focus:border-accent"
              :value="otherValue(question)"
              :placeholder="otherHint(question)"
              :disabled="submitting || isCompleted"
              @input="setOther(question, ($event.target as HTMLInputElement).value)"
              @keydown.enter="onInputEnter"
              @compositionstart="onInputCompositionStart"
              @compositionend="onInputCompositionEnd"
            >
            <!-- Fallback entry: this question has no option that opens the picker. -->
            <button
              v-if="needsPaperclip(question) && !isCompleted"
              type="button"
              class="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-md border border-dashed border-foreground/30 text-muted transition-colors hover:border-foreground/50 hover:text-foreground disabled:cursor-default"
              :disabled="submitting || pickingFor === question.id"
              :title="t('chat.askUserAddFile')"
              @click.stop="pickFiles(question)"
            >
              <Paperclip class="h-3 w-3" />
            </button>
          </template>

          <template v-else-if="question.kind === 'date'">
            <input
              type="date"
              class="rounded-md border border-foreground/15 bg-background px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none focus:border-accent"
              :value="valueOf(question)"
              :disabled="submitting || isCompleted"
              @input="setValue(question, ($event.target as HTMLInputElement).value)"
              @keydown.enter="onInputEnter"
            >
          </template>

          <template v-else>
            <span class="flex min-w-0 items-stretch overflow-hidden rounded-md border border-foreground/15 bg-background focus-within:border-accent">
              <input
                :type="question.kind === 'number' ? 'number' : 'text'"
                class="min-w-0 flex-1 bg-transparent px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none placeholder:text-muted/80"
                :value="valueOf(question)"
                :placeholder="hintFor(question, t('chat.askUserInputPlaceholder'))"
                :disabled="submitting || isCompleted"
                @input="setValue(question, ($event.target as HTMLInputElement).value)"
                @keydown.enter="onInputEnter"
                @compositionstart="onInputCompositionStart"
                @compositionend="onInputCompositionEnd"
              >
              <span
                v-if="question.unit"
                class="flex shrink-0 items-center border-l border-foreground/15 bg-foreground/5 px-1.5 text-[11px] text-muted"
              >{{ question.unit }}</span>
            </span>
          </template>
        </div>

        </div>

        <!-- expanded: control below the label, full width -->
        <div
          v-if="!isInline(question)"
          class="mt-1.5"
        >
          <div
            v-if="isCompleted"
            class="space-y-1"
          >
            <div
              v-for="answer in completedList(question)"
              :key="answer.label"
              class="flex w-full min-w-0 items-center gap-2 py-0.5"
            >
              <Check class="h-3.5 w-3.5 shrink-0 text-accent" />
              <span class="min-w-0 flex-1 whitespace-normal break-words text-[12.5px] leading-5 text-foreground">
                {{ answer.label }}
              </span>
            </div>
            <div
              v-if="completedList(question).length === 0"
              class="text-[12px] leading-5 text-muted"
            >
              {{ t('chat.askUserUnanswered') }}
            </div>
          </div>

          <div
            v-else
            class="space-y-1"
          >
            <template
              v-for="option in rowsFor(question)"
              :key="optionValue(option)"
            >
            <div
              class="flex w-full min-w-0 items-stretch gap-1.5"
            >
              <button
                type="button"
                class="flex min-w-0 flex-1 items-center gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-hover/50 disabled:cursor-default"
                :class="isPicked(question, optionValue(option)) ? 'bg-accent/10' : ''"
                :disabled="submitting || isCompleted || (option.opensUpload && pickingFor === question.id)"
                @click="pickOption(question, option)"
              >
                <span
                  class="flex h-3.5 w-3.5 shrink-0 items-center justify-center border transition-colors"
                  :class="[
                    question.multiSelect ? 'rounded-[4px]' : 'rounded-full',
                    isPicked(question, optionValue(option)) ? 'border-accent' : 'border-foreground/45'
                  ]"
                >
                  <span
                    v-if="isPicked(question, optionValue(option))"
                    class="bg-accent"
                    :class="question.multiSelect ? 'h-2 w-2 rounded-[2px]' : 'h-1.5 w-1.5 rounded-full'"
                  />
                </span>
                <span class="min-w-0 flex-1">
                  <span
                    class="line-clamp-2 block whitespace-normal break-words text-[12px] leading-[18px] text-foreground"
                    :title="option.label"
                  >{{ option.opensUpload && pickingFor === question.id ? t('chat.askUserPicking') : option.label }}</span>
                </span>
              </button>

              <!-- 材料贴着选项显示：点哪个选项传的，就挂在那一行末尾。
                   一行最多 3 个且宽度均分，超出的收进 `+N`，点开列全部。 -->
              <div
                v-if="inlineAttHost(question) === optionValue(option)"
                class="ask-att-inline"
                :class="{ 'ask-att-split': visibleFiles(question).length > 1 }"
              >
                <span
                  v-for="file in visibleFiles(question)"
                  :key="fileKeyOf(file)"
                  class="ask-att-chip"
                  :title="fileNameOf(file)"
                >
                  <Paperclip class="h-2.5 w-2.5 shrink-0 text-muted" />
                  <span class="ask-att-name">{{ fileNameOf(file) }}</span>
                  <button
                    v-if="!isCompleted"
                    type="button"
                    class="ask-att-x"
                    :disabled="submitting"
                    :title="t('chat.askUserRemoveFile')"
                    @click.stop="removeFile(question, file)"
                  >
                    <X class="h-2.5 w-2.5" />
                  </button>
                </span>
                <span
                  v-if="overflowFiles(question).length > 0"
                  class="relative shrink-0"
                >
                  <button
                    type="button"
                    class="ask-att-chip ask-att-more"
                    :aria-expanded="openAttMenu === question.id"
                    @click.stop="openAttMenu = openAttMenu === question.id ? null : question.id"
                  >+{{ overflowFiles(question).length }}</button>
                  <template v-if="openAttMenu === question.id">
                    <div
                      class="fixed inset-0 z-20"
                      @click.stop="openAttMenu = null"
                    />
                    <div
                      class="ask-att-menu"
                      @click.stop
                    >
                      <span
                        v-for="file in overflowFiles(question)"
                        :key="fileKeyOf(file)"
                        class="ask-att-chip"
                        :title="fileNameOf(file)"
                      >
                        <Paperclip class="h-2.5 w-2.5 shrink-0 text-muted" />
                        <span class="ask-att-name">{{ fileNameOf(file) }}</span>
                        <button
                          v-if="!isCompleted"
                          type="button"
                          class="ask-att-x"
                          :disabled="submitting"
                          :title="t('chat.askUserRemoveFile')"
                          @click.stop="removeFile(question, file)"
                        >
                          <X class="h-2.5 w-2.5" />
                        </button>
                      </span>
                    </div>
                  </template>
                </span>
                <button
                  v-if="!isCompleted"
                  type="button"
                  class="ask-att-add"
                  :disabled="submitting || pickingFor === question.id"
                  @click.stop="pickFiles(question)"
                >{{ t('chat.askUserAddMore') }}</button>
              </div>
            </div>

            <!-- 属性紧贴声明它的选项：缩进到选项文字下方，归属一眼可见。 -->
            <AskUserFields
              v-if="isPicked(question, optionValue(option)) && activeFields(question).length > 0"
              :question="question"
              :fields="activeFields(question)"
              :values="fieldValues"
              :disabled="submitting"
              class="ml-8 mr-2.5 my-1 border-l-2 border-foreground/15 pl-2"
              @set="(field, value) => setFieldValue(question, field, value)"
            />
            </template>

            <button
              v-if="needsPaperclip(question) && !isCompleted"
              type="button"
              class="flex w-full min-w-0 items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12px] leading-[18px] text-muted transition-colors hover:bg-hover/50 disabled:cursor-default"
              :disabled="submitting || pickingFor === question.id"
              @click.stop="pickFiles(question)"
            >
              <Paperclip class="h-3.5 w-3.5 shrink-0" />
              {{ t('chat.askUserAddFile') }}
            </button>

            <!-- The compact row carries "other" inline; the stacked layout owes it a row. -->
            <label
              v-if="question.kind === 'enum' && question.allowOther"
              class="flex w-full min-w-0 items-center gap-2 rounded-lg px-2.5 py-1.5 transition-colors"
              :class="isOtherPicked(question) ? 'bg-accent/10' : ''"
            >
              <span
                class="flex h-3.5 w-3.5 shrink-0 items-center justify-center border transition-colors"
                :class="[
                  question.multiSelect ? 'rounded-[4px]' : 'rounded-full',
                  isOtherPicked(question) ? 'border-accent' : 'border-foreground/45'
                ]"
              >
                <span
                  v-if="isOtherPicked(question)"
                  class="bg-accent"
                  :class="question.multiSelect ? 'h-2 w-2 rounded-[2px]' : 'h-1.5 w-1.5 rounded-full'"
                />
              </span>
              <input
                type="text"
                class="w-48 min-w-0 rounded-md border border-foreground/15 bg-background px-2 py-1 text-[12px] leading-[18px] text-foreground outline-none placeholder:text-muted/80 focus:border-accent disabled:cursor-default"
                :value="otherValue(question)"
                :placeholder="otherHint(question)"
                :disabled="submitting || isCompleted"
                @input="setOther(question, ($event.target as HTMLInputElement).value)"
                @keydown.enter="onInputEnter"
                @compositionstart="onInputCompositionStart"
                @compositionend="onInputCompositionEnd"
              >
            </label>
          </div>
        </div>

        <!-- Compact layout draws its options on one line, so the picked option's
             attached fields sit right below that line. The stacked layout puts
             them directly under the picked option instead (see the option loop). -->
        <AskUserFields
          v-if="!isCompleted && isInline(question) && activeFields(question).length > 0"
          :question="question"
          :fields="activeFields(question)"
          :values="fieldValues"
          :disabled="submitting"
          class="mt-1.5 ml-[10px] border-l-2 border-foreground/15 pl-2"
          @set="(field, value) => setFieldValue(question, field, value)"
        />

        <!-- Completed echo of the picked option's attached fields. -->
        <div
          v-if="isCompleted && completedFieldRows(question).length > 0"
          class="mt-1.5 ml-[10px] space-y-0.5 border-l-2 border-foreground/15 pl-2"
        >
          <div
            v-for="row in completedFieldRows(question)"
            :key="row.title"
            class="text-[11.5px] leading-5 text-muted"
          >{{ row.title }}：{{ row.label }}</div>
        </div>

        <!-- Files belong to this question, not to the card: the row sits inside
             the question's own container and the next question's border-t closes
             it off. The 2px rule repeats the `detail` idiom one level quieter so
             "belongs to the row above" reads the same way in both places.

             Exception: when a file came from an `opens_upload` option, the chips
             are drawn on that option's row instead (see `inlineAttHost`) — and
             they stay there even if the answer is switched to another option.
             This row then only carries what has no option to sit on:
             paperclip-only questions and compact rows. -->
        <div
          v-if="filesFor(question).length > 0 && !inlineAttHost(question)"
          class="ask-att-row"
        >
          <span
            v-for="file in filesFor(question)"
            :key="fileKeyOf(file)"
            class="ask-att-chip"
            :title="fileNameOf(file)"
          >
            <Paperclip class="h-2.5 w-2.5 shrink-0 text-muted" />
            <span class="ask-att-name">{{ fileNameOf(file) }}</span>
            <button
              v-if="!isCompleted"
              type="button"
              class="ask-att-x"
              :disabled="submitting"
              :title="t('chat.askUserRemoveFile')"
              @click.stop="removeFile(question, file)"
            >
              <X class="h-2.5 w-2.5" />
            </button>
          </span>
          <button
            v-if="!isCompleted"
            type="button"
            class="ask-att-add"
            :disabled="submitting || pickingFor === question.id"
            @click.stop="pickFiles(question)"
          >{{ t('chat.askUserAddMore') }}</button>
        </div>

      </div>

    </div>

    <!-- Web: one shared input, opened from JS so the option and the paperclip
         both go through the same path. Desktop uses plugin-dialog instead. -->
    <input
      ref="webInput"
      type="file"
      multiple
      class="hidden"
      @change="onWebPickChange"
    >
    <div
      v-if="fileError"
      class="border-t border-border px-4 py-2 text-[11px] text-danger"
    >
      {{ fileError }}
    </div>

    <div
      v-if="showFooter"
      class="flex items-center justify-end gap-2 border-t border-border bg-hover/30 px-4 py-2"
    >
      <span
        v-if="footerHint"
        class="mr-auto min-w-0 text-[11px] leading-4 text-muted"
      >
        {{ footerHint }}
      </span>
      <button
        v-if="showSubmit"
        type="button"
        class="inline-flex shrink-0 items-center gap-1 rounded-md bg-accent px-3 py-1 text-[12px] font-medium text-accent-foreground transition-opacity disabled:opacity-40"
        :disabled="!canSubmit"
        @click="submit"
      >
        <Loader2
          v-if="submitting"
          class="h-3 w-3 animate-spin"
        />
        <Check
          v-else
          class="h-3 w-3"
        />
        {{ t('chat.askUserSubmit') }}
      </button>
    </div>

    <div
      v-if="error"
      class="border-t border-border px-4 py-2 text-[11px] text-danger"
    >
      {{ error }}
    </div>
  </div>

    <div
      v-if="outroHtml"
      class="ask-card-md md-body mt-2 px-4 py-3 text-[13px] leading-6"
      v-html="outroHtml"
    />

    <Teleport to="body">
      <div
        v-if="detailQuestion"
        class="fixed inset-0 z-[220] flex items-center justify-center bg-foreground/32 p-4 backdrop-blur-sm"
        role="dialog"
        aria-modal="true"
        :aria-label="detailQuestion.title"
        @click.self="closeDetail"
      >
        <div class="relative flex max-h-[80vh] w-full max-w-2xl flex-col overflow-hidden rounded-2xl border border-border bg-[hsl(var(--card-elevated))] shadow-2xl">
          <header class="flex items-start gap-3 border-b border-border px-5 py-3.5">
            <h2 class="min-w-0 flex-1 break-words text-sm font-semibold leading-6 text-foreground">
              {{ detailQuestion.title }}
            </h2>
            <button
              type="button"
              class="-mr-1 shrink-0 rounded-lg p-1.5 text-muted transition-colors hover:bg-hover hover:text-foreground"
              :title="t('common.close')"
              :aria-label="t('common.close')"
              @click="closeDetail"
            >
              <X class="h-4 w-4" />
            </button>
          </header>
          <div
            ref="detailModalRef"
            class="ask-detail-modal md-body min-h-0 flex-1 overflow-y-auto px-5 py-4 text-[13px] leading-relaxed text-foreground"
            v-html="detailModalHtml"
          />
        </div>
      </div>
    </Teleport>
  </div>
</template>
