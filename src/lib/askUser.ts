export interface AskUserOption {
  label: string
  /** Machine value returned with the answer; defaults to `label`. */
  value?: string
  /**
   * Picking this option opens the file picker: the option *is* the upload
   * action ("上传材料"), so the card draws no separate paperclip next to it.
   */
  opensUpload?: boolean
  /**
   * Extra controls shown after picking this option ("附带属性"). Same shape as
   * a question, one level only; submitted as `<questionId>.<fieldId>=<value>`.
   */
  fields?: AskUserQuestion[]
}

/** Control the card draws for one question. */
export type AskUserKind = 'enum' | 'string' | 'number' | 'boolean' | 'date'

/**
 * Prefill for one question. Deliberately untyped: a string for text / date /
 * an option's value or label, a 1-based number for an option index, a boolean
 * for `kind: boolean`, or an array for `multiSelect`.
 */
export type AskUserDefault = string | number | boolean | (string | number)[]

export interface AskUserQuestion {
  id: string
  title: string
  kind: AskUserKind
  options: AskUserOption[]
  multiSelect: boolean
  /** Enum only: let the user type an answer that is not in the list. */
  allowOther: boolean
  default?: AskUserDefault
  unit?: string
  /**
   * Grey hint inside this question's free-form box (text / number, and an
   * enum's「其他」input). Native date inputs drop placeholders, and `boolean`
   * has no box, so those two ignore it.
   */
  placeholder?: string
  /** Markdown kept behind a 详情 toggle; only when the title cannot carry it. */
  detail?: string
  /** Allow attaching files. The paperclip shows only when no option opens the picker. */
  allowUpload?: boolean
}

/** One file attached to a question, already stored in the conversation. */
export interface AskUserFile {
  question_id: string
  name: string
  size_bytes: number
  /**
   * `pointer-media://…` reference — the handle the model passes to
   * `media_understand`. These files never become a chat message, so there is no
   * attachment manifest entry for them.
   */
  ref_uri: string
  /** Short id of the stored file, same handle composer attachments carry. */
  attachment_id?: string
  /**
   * Inferred at upload time the same way the composer fills a
   * `ComposerAttachment`; the backend echoes them instead of re-reading the
   * stored file.
   */
  kind?: string
  mime_type?: string
  storage_rel_path?: string
}

/**
 * A file echoed back inside an answer. Same shape as a composer attachment
 * summary (`attachment_summary_json` in Rust), so the model sees one
 * vocabulary for attachments whether they came from the composer or the card.
 */
export interface AskUserAnsweredFile {
  attachmentId?: string
  kind?: string
  fileName: string
  mimeType?: string
  sizeBytes?: number
  storageRelPath?: string
  ref?: string
  localPath?: string
  remoteUrl?: string
  derivedText?: string
}

export interface AskUserArgs {
  title?: string
  intro?: string
  outro?: string
  /** The only question shape. A single question is an array of one. */
  questions: AskUserQuestion[]
}

/** One answered question: what the user saw and what it maps to. */
export interface AskUserAnswer {
  label: string
  value: string
  /** Attached-field answers of the picked option, keyed by field id. */
  fields?: Record<string, AskUserAnswer>
}

const KINDS: AskUserKind[] = ['enum', 'string', 'number', 'boolean', 'date']

function extractBalancedJsonArray(text: string): string | null {
  const start = text.indexOf('[')
  if (start < 0) return null
  let depth = 0
  let inString = false
  let escape = false
  for (let i = start; i < text.length; i += 1) {
    const ch = text[i]!
    if (inString) {
      if (escape) {
        escape = false
        continue
      }
      if (ch === '\\') {
        escape = true
        continue
      }
      if (ch === '"') inString = false
      continue
    }
    if (ch === '"') {
      inString = true
      continue
    }
    if (ch === '[') depth += 1
    else if (ch === ']') {
      depth -= 1
      if (depth === 0) return text.slice(start, i + 1)
    }
  }
  return null
}

/** Models sometimes send `options` as a stringified JSON array. */
function coerceOptions(options: unknown): unknown[] | null {
  if (Array.isArray(options)) return options
  if (typeof options !== 'string') return null
  const trimmed = options.trim()
  if (!trimmed) return null
  let parsed: unknown
  try {
    parsed = JSON.parse(trimmed)
  } catch {
    const slice = extractBalancedJsonArray(trimmed)
    if (!slice) return null
    try {
      parsed = JSON.parse(slice)
    } catch {
      return null
    }
  }
  return Array.isArray(parsed) ? parsed : null
}

function optionalText(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() ? value.trim() : undefined
}

function defaultFromUnknown(raw: unknown): AskUserDefault | undefined {
  if (typeof raw === 'string' || typeof raw === 'number' || typeof raw === 'boolean') return raw
  if (Array.isArray(raw)) {
    const list = raw.filter(
      (item): item is string | number => typeof item === 'string' || typeof item === 'number'
    )
    return list.length > 0 ? list : undefined
  }
  return undefined
}

function optionValue(option: AskUserOption): string {
  return option.value ?? option.label
}

/** Mirrors the runtime's `option_for`: machine value first, then the label. */
function optionFor(question: AskUserQuestion, needle: string): AskUserOption | undefined {
  const text = needle.trim()
  if (!text) return undefined
  const exact = question.options.find(option => optionValue(option) === text)
  if (exact) return exact
  const lower = text.toLowerCase()
  return question.options.find(
    option => option.label.toLowerCase() === lower || optionValue(option).toLowerCase() === lower
  )
}

function indexPick(question: AskUserQuestion, index: number): string | null {
  if (!Number.isInteger(index) || index < 1) return null
  const option = question.options[index - 1]
  return option ? optionValue(option) : null
}

/** One element of `default`: an option's value/label, or a 1-based index. */
function pickFromDefault(question: AskUserQuestion, raw: string | number): string | null {
  if (typeof raw === 'number') return indexPick(question, raw)
  const option = optionFor(question, raw)
  if (option) return optionValue(option)
  // A bare integer is an index only when no option claims that text.
  const text = raw.trim()
  return /^\d+$/.test(text) ? indexPick(question, Number(text)) : null
}

/**
 * The prefill a question actually gets, already resolved to answer values.
 *
 * Nothing here throws or warns: an unresolvable prefill simply yields `[]`.
 * A convenience value must never be able to break the card.
 */
export function defaultValues(question: AskUserQuestion): string[] {
  const raw = question.default
  if (raw === undefined || raw === null) return []

  if (question.kind === 'enum') {
    const items = Array.isArray(raw) ? raw : [raw]
    const picked: string[] = []
    for (const item of items) {
      if (typeof item !== 'string' && typeof item !== 'number') continue
      const value = pickFromDefault(question, item)
      if (value && !picked.includes(value)) picked.push(value)
    }
    return question.multiSelect ? picked : picked.slice(0, 1)
  }

  if (question.kind === 'boolean') {
    if (typeof raw === 'boolean') return [raw ? '是' : '否']
    if (typeof raw === 'string') {
      const text = raw.trim().toLowerCase()
      if (['是', 'true', 'yes', 'y', '1'].includes(text)) return ['是']
      if (['否', 'false', 'no', 'n', '0'].includes(text)) return ['否']
    }
    return []
  }

  if (Array.isArray(raw) || typeof raw === 'boolean') return []
  if (typeof raw === 'number') return [String(raw)]
  const text = raw.trim()
  return text ? [text] : []
}

/** First prefill, for input placeholders. */
export function defaultText(question: AskUserQuestion): string {
  return defaultValues(question)[0] ?? ''
}

function optionsFromUnknown(raw: unknown): AskUserOption[] {
  const list = coerceOptions(raw)
  if (!list) return []
  return list
    .filter(
      (item): item is { label: string; value?: string; opens_upload?: boolean; fields?: unknown } =>
        !!item &&
        typeof item === 'object' &&
        typeof (item as { label?: unknown }).label === 'string'
    )
    .map(item => {
      const fields = questionsFromUnknown(item.fields, 'F')
      return {
        label: item.label.trim(),
        value: optionalText(item.value),
        ...(item.opens_upload === true ? { opensUpload: true } : {}),
        ...(fields.length > 0 ? { fields } : {})
      }
    })
    .filter(item => item.label)
}

function questionsFromUnknown(raw: unknown, idPrefix = 'Q'): AskUserQuestion[] {
  if (!Array.isArray(raw)) return []
  const out: AskUserQuestion[] = []
  raw.forEach((item, index) => {
    if (!item || typeof item !== 'object') return
    const row = item as Record<string, unknown>
    const title = optionalText(row.title)
    if (!title) return
    const kindRaw = optionalText(row.kind) ?? 'enum'
    const kind = (KINDS as string[]).includes(kindRaw) ? (kindRaw as AskUserKind) : 'enum'
    const id = optionalText(row.id) ?? `${idPrefix}${index + 1}`
    out.push({
      id,
      title,
      kind,
      options: kind === 'enum' ? optionsFromUnknown(row.options) : [],
      multiSelect: kind === 'enum' && row.multi_select === true,
      allowOther: kind === 'enum' && row.allow_other !== false,
      default: defaultFromUnknown(row.default),
      unit: optionalText(row.unit),
      placeholder: optionalText(row.placeholder),
      detail: optionalText(row.detail),
      allowUpload: row.allow_upload === true
    })
  })
  return out
}

/** Legacy single-question calls fold into the one shape, like the runtime does. */
function legacyQuestion(value: Record<string, unknown>): AskUserQuestion | null {
  const question = optionalText(value.question)
  if (!question) return null
  const options = optionsFromUnknown(value.options)
  if (options.length < 2) return null
  return {
    id: 'Q1',
    title: question,
    kind: 'enum',
    options,
    multiSelect: value.multi_select === true,
    allowOther: true
  }
}

export function parseAskUserArgs(raw?: string): AskUserArgs | null {
  if (!raw?.trim()) return null
  try {
    const value = JSON.parse(raw) as Record<string, unknown>
    const questions = questionsFromUnknown(value.questions)
    if (questions.length > 0) {
      return {
        title: optionalText(value.title),
        intro: optionalText(value.intro),
        outro: optionalText(value.outro),
        questions
      }
    }
    const single = legacyQuestion(value)
    if (!single) return null
    return { questions: [single] }
  } catch {
    return null
  }
}

/**
 * Backend display summary when arguments are still empty:
 * question, then `1. label`. 旧记录里 label 后面还跟着 ` - description`，
 * 那一段现在没有归属了，切掉只留 label。
 */
export function parseAskUserSummary(raw?: string): AskUserArgs | null {
  const lines = (raw ?? '')
    .split('\n')
    .map(line => line.trim())
    .filter(Boolean)
  if (lines.length < 3) return null
  const question = lines[0]!
  const options: AskUserOption[] = []
  for (const line of lines.slice(1)) {
    const match = /^(\d+)\.\s+(.+)$/.exec(line)
    if (!match) continue
    const body = match[2]!.trim()
    const dash = body.indexOf(' - ')
    const label = dash > 0 ? body.slice(0, dash).trim() : body
    if (label) options.push({ label })
  }
  if (!question || options.length < 2) return null
  return {
    questions: [
      {
        id: 'Q1',
        title: question,
        kind: 'enum',
        options,
        multiSelect: false,
        allowOther: true
      }
    ]
  }
}

/**
 * Whether this question can take files at all — either an option that *is* an
 * upload action, or the paperclip for everything else.
 *
 * One definition on purpose: the card decides three things from it (whether to
 * draw the paperclip, whether to keep a submit button on a lone question, and
 * whether a picked option answers by itself). Missing one of them is what left
 * an uploaded file with no way to submit it.
 */
export function askUserAcceptsFiles(question: AskUserQuestion): boolean {
  return question.allowUpload === true || askUserHasUploadOption(question)
}

/** Whether one of the options opens the picker by itself. */
export function askUserHasUploadOption(question: AskUserQuestion): boolean {
  return question.options.some(option => option.opensUpload === true)
}

/**
 * Whether the option card can actually draw this call.
 *
 * `ask_user` streams its arguments, and the backend `displaySummary` fallback only
 * carries the question once arguments exist. Queueing a call before that mounts the
 * banner shell with nothing inside it — an empty bar above the composer.
 */
export function askUserQuestionIsDrawable(toolCall: {
  arguments?: string
  displaySummary?: string
}): boolean {
  return (
    (parseAskUserArgs(toolCall.arguments) ?? parseAskUserSummary(toolCall.displaySummary)) !== null
  )
}

/** Legacy results: `{ selected: ["A"] }`. Kept for old transcripts. */
export function parseAskUserSelection(raw?: string): string[] {
  if (!raw?.trim()) return []
  try {
    const value = JSON.parse(raw) as { selected?: unknown }
    return Array.isArray(value.selected)
      ? value.selected.filter((item): item is string => typeof item === 'string')
      : []
  } catch {
    return []
  }
}

function answerFromUnknown(raw: unknown): AskUserAnswer | null {
  if (typeof raw === 'string' && raw.trim()) return { label: raw.trim(), value: raw.trim() }
  if (!raw || typeof raw !== 'object') return null
  const row = raw as Record<string, unknown>
  const label = optionalText(row.label)
  const value = optionalText(row.value)
  if (!label && !value) return null
  const answer: AskUserAnswer = { label: label ?? value!, value: value ?? label! }
  if (row.fields && typeof row.fields === 'object' && !Array.isArray(row.fields)) {
    const fields: Record<string, AskUserAnswer> = {}
    for (const [key, item] of Object.entries(row.fields as Record<string, unknown>)) {
      const parsed = answerFromUnknown(item)
      if (parsed) fields[key] = parsed
    }
    if (Object.keys(fields).length > 0) answer.fields = fields
  }
  return answer
}

/**
 * Runtime result: `{ answers: { M1: {label, value, files?} }, unanswered: ["M3"] }`.
 *
 * Multi-select carries arrays in the same object (`{label: [...], value: [...]}`),
 * so one question's picks and its files live together. Older transcripts have the
 * bare `{label, value}` / `[{label, value}]` shapes and still parse.
 */
export function parseAskUserAnswers(
  raw?: string
): Record<string, AskUserAnswer | AskUserAnswer[]> {
  if (!raw?.trim()) return {}
  try {
    const value = JSON.parse(raw) as { answers?: unknown }
    if (!value.answers || typeof value.answers !== 'object') return {}
    const out: Record<string, AskUserAnswer | AskUserAnswer[]> = {}
    for (const [key, entry] of Object.entries(value.answers as Record<string, unknown>)) {
      if (Array.isArray(entry)) {
        const list = entry
          .map(answerFromUnknown)
          .filter((item): item is AskUserAnswer => item !== null)
        if (list.length > 0) out[key] = list
        continue
      }
      const multi = multiAnswerFromUnknown(entry)
      if (multi) {
        out[key] = multi
        continue
      }
      const single = answerFromUnknown(entry)
      if (single) out[key] = single
    }
    return out
  } catch {
    return {}
  }
}

/** `{label: [...], value: [...]}` — multi-select picks stored as arrays. */
function multiAnswerFromUnknown(raw: unknown): AskUserAnswer[] | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const row = raw as Record<string, unknown>
  if (!Array.isArray(row.value)) return null
  const labels = Array.isArray(row.label) ? row.label : []
  const list: AskUserAnswer[] = []
  row.value.forEach((item, index) => {
    const value = typeof item === 'string' ? item.trim() : ''
    if (!value) return
    const rawLabel = labels[index]
    const label = typeof rawLabel === 'string' && rawLabel.trim() ? rawLabel.trim() : value
    list.push({ label, value })
  })
  return list.length > 0 ? list : null
}
