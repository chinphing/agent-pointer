export interface AskUserOption {
  label: string
  /** Machine value returned with the answer; defaults to `label`. */
  value?: string
  description?: string
}

/** Control the card draws for one question. */
export type AskUserKind = 'enum' | 'string' | 'number' | 'boolean' | 'date'

export interface AskUserQuestion {
  id: string
  title: string
  description?: string
  kind: AskUserKind
  options: AskUserOption[]
  multiSelect: boolean
  /** Enum only: let the user type an answer that is not in the list. */
  allowOther: boolean
  default?: string
  unit?: string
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

function optionsFromUnknown(raw: unknown): AskUserOption[] {
  const list = coerceOptions(raw)
  if (!list) return []
  return list
    .filter((item): item is { label: string; value?: string; description?: string } =>
      !!item && typeof item === 'object' && typeof (item as { label?: unknown }).label === 'string'
    )
    .map(item => ({
      label: item.label.trim(),
      value: optionalText(item.value),
      description: optionalText(item.description)
    }))
    .filter(item => item.label)
}

function questionsFromUnknown(raw: unknown): AskUserQuestion[] {
  if (!Array.isArray(raw)) return []
  const out: AskUserQuestion[] = []
  raw.forEach((item, index) => {
    if (!item || typeof item !== 'object') return
    const row = item as Record<string, unknown>
    const title = optionalText(row.title)
    if (!title) return
    const kindRaw = optionalText(row.kind) ?? 'enum'
    const kind = (KINDS as string[]).includes(kindRaw) ? (kindRaw as AskUserKind) : 'enum'
    const id = optionalText(row.id) ?? `Q${index + 1}`
    out.push({
      id,
      title,
      description: optionalText(row.description),
      kind,
      options: kind === 'enum' ? optionsFromUnknown(row.options) : [],
      multiSelect: kind === 'enum' && row.multi_select === true,
      allowOther: kind === 'enum' && row.allow_other !== false,
      default: optionalText(row.default),
      unit: optionalText(row.unit)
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
 * question, then `1. label` or `1. label - description`.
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
    if (dash > 0) {
      const label = body.slice(0, dash).trim()
      const description = body.slice(dash + 3).trim()
      if (label) options.push({ label, description: description || undefined })
    } else if (body) {
      options.push({ label: body })
    }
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
  return { label: label ?? value!, value: value ?? label! }
}

/** Runtime result: `{ answers: { M1: {label,value} }, unanswered: ["M3"] }`. */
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
      const single = answerFromUnknown(entry)
      if (single) out[key] = single
    }
    return out
  } catch {
    return {}
  }
}
