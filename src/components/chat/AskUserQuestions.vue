<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { Check, Loader2 } from 'lucide-vue-next'
import type { ToolCall } from '../../types/chat'
import { submitAskUser } from '../../lib/api'
import {
  parseAskUserAnswers,
  parseAskUserArgs,
  parseAskUserSelection,
  type AskUserAnswer,
  type AskUserArgs,
  type AskUserOption,
  type AskUserQuestion
} from '../../lib/askUser'
import { parseInlineMarkdown, parseMarkdown } from '../../lib/markdownConfig'
import { useMarkdownCodeCopy } from '../../composables/useMarkdownCodeCopy'
import { useMarkdownCharts } from '../../composables/useMarkdownCharts'
import { useMarkdownSvgs } from '../../composables/useMarkdownSvgs'
import { useMarkdownMermaid } from '../../composables/useMarkdownMermaid'
import { useMarkdownExternalLinks } from '../../composables/useMarkdownExternalLinks'
import { useChatStore } from '../../stores/chat'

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
  () => props.args ?? (props.toolCall ? parseAskUserArgs(props.toolCall.arguments) : null)
)
const questions = computed<AskUserQuestion[]>(() => args.value?.questions ?? [])

/** New results carry `{label, value}`; old transcripts only carry labels. */
const completedAnswers = computed(() => {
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
 */
const footerHint = computed(() => {
  if (!props.toolCall) return t('chat.askUserFenceHint')
  if (replyMode.value === 'late') return t('chat.askUserLateHint')
  if (replyMode.value === 'async') return t('chat.askUserAsyncHint')
  return t('chat.askUserPartialHint')
})

const values = ref<Record<string, string>>({})
const submitting = ref(false)
const submitted = ref(false)
const error = ref('')

const bodyRef = ref<HTMLElement | null>(null)
const markdownHtml = (text?: string) => (text ? parseMarkdown(text) : '')
const introHtml = computed(() => markdownHtml(args.value?.intro))
const outroHtml = computed(() => markdownHtml(args.value?.outro))
const descriptionHtml = (question: AskUserQuestion) => markdownHtml(question.description)

useMarkdownCodeCopy(bodyRef, () => introHtml.value)
useMarkdownCharts(bodyRef, () => introHtml.value)
useMarkdownSvgs(bodyRef, () => introHtml.value)
useMarkdownMermaid(bodyRef, () => introHtml.value)
useMarkdownExternalLinks(bodyRef, () => introHtml.value)

/**
 * Layout budget, in `em` of the 12.5px label font.
 *
 * A question stays on one line (label left, control right) only while the whole
 * option set still fits the control column. Chips are measured by their own
 * text plus padding and the gaps between them — a per-option limit would let
 * six short options overflow, and an aggregate limit on raw character count
 * would ignore that a CJK glyph is twice as wide as an ASCII one.
 */
const CONTROL_EM = 26
const CHIP_PADDING_EM = 1.7
const GAP_EM = 0.5

function textEm(text: string): number {
  let total = 0
  for (const char of text) {
    total += /[\u1100-\u11ff\u2e80-\u9fff\ua960-\ua97f\uac00-\ud7ff\uf900-\ufaff\ufe30-\ufe4f\uff00-\uff60\uffe0-\uffe6]/.test(char)
      ? 1
      : 0.56
  }
  return total
}

function chipCost(options: AskUserOption[]): number {
  if (options.length === 0) return 0
  const chips = options.reduce((sum, option) => sum + textEm(option.label) + CHIP_PADDING_EM, 0)
  return chips + GAP_EM * (options.length - 1)
}

/** One line when the whole set fits the control column, otherwise stacked rows. */
function isInline(question: AskUserQuestion): boolean {
  if (isCompleted.value) {
    // A read-only answer never truncates: long text drops to its own row.
    const answers = completedList(question)
    if (answers.length === 0) return true
    const cost = answers.reduce((sum, item) => sum + textEm(item.label) + CHIP_PADDING_EM, 0)
    return cost <= CONTROL_EM / 2
  }
  if (question.kind === 'boolean') return true
  if (question.kind !== 'enum') return true
  return chipCost(question.options) <= CONTROL_EM
}

/** Prefill from `default` once, without stomping what the user typed. */
function ensureDefaults() {
  for (const question of questions.value) {
    if (values.value[question.id] !== undefined) continue
    const preset = question.default ?? ''
    const option = question.options.find(
      item => (item.value ?? item.label) === preset || item.label === preset
    )
    values.value[question.id] = option ? (option.value ?? option.label) : preset
  }
}
ensureDefaults()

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
  return valueOf(question) === value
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
  } else {
    next = isPicked(question, value) ? '' : value
  }
  setValue(question, next)
  // A lone single-select question behaves like the old card: picking is answering.
  if (next && questions.value.length === 1 && !question.multiSelect) void submit()
}

/** Boolean questions reuse the option rows without carrying descriptions. */
function rowsFor(question: AskUserQuestion): AskUserOption[] {
  if (question.kind === 'boolean') return [{ label: '是' }, { label: '否' }]
  return question.options
}

/** Display text for a stored value: the matching option's label when known. */
function displayFor(question: AskUserQuestion, value: string): string {
  const option = question.options.find(item => optionValue(item) === value)
  return option ? option.label : value
}

function answeredCount(): number {
  if (isCompleted.value) {
    return questions.value.filter(q => completedList(q).length > 0).length
  }
  return questions.value.filter(q => valueOf(q).trim()).length
}

const progress = computed(() =>
  t('chat.askUserProgress', { done: answeredCount(), total: questions.value.length })
)
const canSubmit = computed(
  () => answeredCount() > 0 && !submitting.value && !submitted.value && !isCompleted.value
)

/** `M1=值` entries the runtime expects; a multi-select question repeats its id. */
function answerEntries(): string[] {
  const out: string[] = []
  for (const question of questions.value) {
    const raw = valueOf(question).trim()
    if (!raw) continue
    for (const value of raw.split('\u0001').filter(Boolean)) {
      out.push(`${question.id}=${value}`)
    }
  }
  return out
}

/** Plain-text answer used when the ask is non-blocking (no waiter registered). */
function composeMessage(): string {
  return questions.value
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
      return `${question.title}：${parts.join('、')}`
    })
    .filter((line): line is string => line !== null)
    .join('\n')
}

/**
 * A note stays on the header line only when it is a single inline paragraph.
 * Lists, tables and line breaks need the block below the header.
 */
function descriptionIsBlock(question: AskUserQuestion): boolean {
  const text = (question.description ?? '').trim()
  if (!text) return false
  // Only structure forces a new line: one-line notes always stay on the header.
  return /\n/.test(text) || /^(?:[-*+]\s|\d+\.\s|\||#{1,6}\s|>)/.test(text)
}

/** Inline markdown for the header note (bold / code / links, no block wrappers). */
function inlineDescriptionHtml(question: AskUserQuestion): string {
  return parseInlineMarkdown(question.description ?? '')
}

/** Plain text for the header note's tooltip. */
function plainDescription(question: AskUserQuestion): string {
  return (question.description ?? '')
    .replace(/[*_`#>]/g, '')
    .replace(/\s+/g, ' ')
    .trim()
}

function completedList(question: AskUserQuestion): AskUserAnswer[] {
  const entry = completedAnswers.value[question.id]
  if (!entry) return []
  return Array.isArray(entry) ? entry : [entry]
}

async function submit() {
  if (!canSubmit.value) return
  const entries = answerEntries()
  if (entries.length === 0) return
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
    await submitAskUser(props.toolCall.id, entries)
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
    class="ask-card-wrap mb-2 min-w-0 max-w-2xl"
    @click.stop
  >
    <!-- intro reads as part of the message, not as a field inside the card -->
    <div
      v-if="introHtml"
      class="ask-card-md mb-2 text-[13px] leading-6"
      v-html="introHtml"
    />

  <div class="ask-card overflow-hidden rounded-xl border border-border bg-card">
    <div class="ask-card-header flex items-baseline justify-between gap-3 border-b border-border bg-hover/40 px-4 py-2.5">
      <span class="min-w-0 whitespace-normal break-words text-[13px] font-semibold leading-5 text-foreground">
        {{ args?.title || t('chat.askUserQuestionsTitle') }}
      </span>
      <span class="shrink-0 text-[11px] tabular-nums text-muted">{{ progress }}</span>
    </div>

    <div class="ask-card-scroll">
      <div
        v-for="(question, index) in questions"
        :key="question.id"
        class="ask-card-row px-4 py-2.5"
        :class="index > 0 ? 'border-t border-border' : ''"
      >
        <div class="flex items-center gap-4">
        <!-- label: id + title + note on one line -->
        <div class="flex min-w-0 flex-1 items-center gap-2 overflow-hidden">
          <span class="shrink-0 text-[10px] font-medium tabular-nums text-accent">{{ question.id }}</span>
          <!-- Title must shrink: a long title used to spill over the control column. -->
          <span
            class="min-w-0 shrink truncate text-[12.5px] font-medium leading-5 text-foreground"
            :title="question.title"
          >{{ question.title }}</span>
          <span
            v-if="question.description && !descriptionIsBlock(question)"
            class="ask-card-md min-w-0 shrink-[3] truncate text-[11.5px] leading-5 text-muted"
            :title="plainDescription(question)"
            v-html="inlineDescriptionHtml(question)"
          />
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
              class="inline-flex max-w-full items-start gap-1 rounded-md bg-accent/10 px-2 py-0.5 text-[11.5px] leading-5 text-foreground"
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
              class="max-w-full whitespace-normal break-words rounded-md px-2 py-0.5 text-[11.5px] leading-5 transition-colors hover:bg-hover/50 disabled:cursor-default"
              :class="isPicked(question, optionValue(option))
                ? 'bg-accent/12 text-foreground'
                : 'text-foreground/80'"
              :disabled="submitting || isCompleted"
              :title="option.description"
              @click="pick(question, optionValue(option))"
            >{{ option.label }}</button>
            <input
              v-if="question.kind === 'enum' && question.allowOther"
              type="text"
              class="w-24 rounded-md border border-foreground/15 bg-background px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none placeholder:text-muted/80 focus:border-accent"
              :value="question.options.some(o => optionValue(o) === valueOf(question)) ? '' : valueOf(question)"
              :placeholder="t('chat.askUserOtherShort')"
              :disabled="submitting || isCompleted"
              @input="setValue(question, ($event.target as HTMLInputElement).value)"
            >
          </template>

          <template v-else-if="question.kind === 'date'">
            <input
              type="date"
              class="rounded-md border border-foreground/15 bg-background px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none focus:border-accent"
              :value="valueOf(question)"
              :disabled="submitting || isCompleted"
              @input="setValue(question, ($event.target as HTMLInputElement).value)"
            >
          </template>

          <template v-else>
            <span class="flex min-w-0 items-stretch overflow-hidden rounded-md border border-foreground/15 bg-background focus-within:border-accent">
              <input
                :type="question.kind === 'number' ? 'number' : 'text'"
                class="min-w-0 flex-1 bg-transparent px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none placeholder:text-muted/80"
                :value="valueOf(question)"
                :placeholder="question.default ?? t('chat.askUserInputPlaceholder')"
                :disabled="submitting || isCompleted"
                @input="setValue(question, ($event.target as HTMLInputElement).value)"
              >
              <span
                v-if="question.unit"
                class="flex shrink-0 items-center border-l border-foreground/15 bg-foreground/5 px-1.5 text-[11px] text-muted"
              >{{ question.unit }}</span>
            </span>
          </template>
        </div>

        </div>

        <!-- block note: lists / tables / multi-line markdown need their own lines -->
        <div
          v-if="descriptionIsBlock(question)"
          class="ask-card-md mt-1 text-[11.5px] leading-5 text-muted"
          v-html="descriptionHtml(question)"
        />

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
            <button
              v-for="option in rowsFor(question)"
              :key="optionValue(option)"
              type="button"
              class="flex w-full min-w-0 items-center gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors hover:bg-hover/50 disabled:cursor-default"
              :class="isPicked(question, optionValue(option)) ? 'bg-accent/12' : ''"
              :disabled="submitting || isCompleted"
              @click="pick(question, optionValue(option))"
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
                >{{ option.label }}</span>
                <span
                  v-if="option.description"
                  class="mt-0.5 block whitespace-normal break-words text-[11px] leading-4 text-muted"
                >
                  {{ option.description }}
                </span>
              </span>
            </button>
          </div>
        </div>
      </div>

    </div>

    <div
      v-if="!isCompleted"
      class="flex items-center gap-2 border-t border-border bg-hover/30 px-4 py-2"
    >
      <span class="mr-auto min-w-0 text-[11px] leading-4 text-muted">
        {{ footerHint }}
      </span>
      <button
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
      class="ask-card-md mt-2 text-[13px] leading-6"
      v-html="outroHtml"
    />
  </div>
</template>
