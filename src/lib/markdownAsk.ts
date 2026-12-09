import { decodeChartConfigAttr, encodeChartConfigAttr } from './markdownChart'

/**
 * ```ask fence: an ask card written into the assistant's own text.
 *
 * The fence body is the same JSON the `ask_user` tool takes (`title`, `intro`,
 * `outro`, `questions`). It renders as a host element that `useMarkdownAsk`
 * mounts `AskUserQuestions` into, so the card can sit between paragraphs.
 * There is no tool call behind it, so answers go back as a user message.
 */
export const ASK_FENCE_LANGS = new Set(['ask'])

export function isAskFenceLang(lang: string): boolean {
  return ASK_FENCE_LANGS.has(lang.trim().toLowerCase())
}

export function askHostHtml(raw: string): string {
  const body = raw.trim()
  if (!body) return ''
  const encoded = encodeChartConfigAttr(body)
  return `<div class="md-ask" data-ask-config="${encoded}"></div>\n`
}

export function decodeAskConfig(encoded: string): string | null {
  return decodeChartConfigAttr(encoded)
}
