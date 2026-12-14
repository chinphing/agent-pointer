import { marked, type Token } from 'marked'
import { askHostHtml, isAskFenceLang } from './markdownAsk'
import {
  encodeChartConfigAttr,
  isChartFenceLang,
  tryParseChartConfig,
} from './markdownChart'
import {
  isHtmlFenceLang,
  sanitizeHtmlFence,
} from './markdownHtml'
import { diffFenceHtml, isDiffFenceLang } from './markdownDiff'
import {
  isMermaidFenceLang,
  mermaidHostHtml,
  STREAMING_MERMAID_HOST_HTML,
  STREAMING_MERMAID_STUB,
} from './markdownMermaid'
import { mathExtensions } from './markdownMath'
import {
  encodeSvgConfigAttr,
  isSvgFenceLang,
  tryParseSvgFence,
} from './markdownSvg'
import { highlightCodeFenceHtml } from './workspaceFilePreview'
import {
  PERF_ACTIVITY_MARKDOWN_PARSE,
  PERF_ACTIVITY_MARKDOWN_PARSE_MARKED,
  PERF_ACTIVITY_MARKDOWN_PARSE_PREP,
  PERF_ACTIVITY_MARKDOWN_PARSE_WRAP,
  beginPerfActivity,
  endPerfActivity,
  record,
  renderPerfEnabled
} from './renderPerf'

// Configure marked once at module load — all importers share this instance.
marked.setOptions({ breaks: true, gfm: true })

/** Fixed JSON body for streaming chart placeholders (not a real chart). */
export const STREAMING_CHART_STUB_JSON = '{"pointerChartPending":true}'

/**
 * Stable markdown fence emitted while the assistant turn is still streaming.
 * Growing Chart.js JSON is discarded so parsed HTML stays identical across ticks.
 */
export const STREAMING_CHART_FENCE =
  '```chartjs\n' + STREAMING_CHART_STUB_JSON + '\n```'

/** Pre-built pending host — identical string every stream tick. */
export const STREAMING_CHART_HOST_HTML =
  `<div class="md-chart group md-chart--pending" data-chart-config="${encodeChartConfigAttr(STREAMING_CHART_STUB_JSON)}">` +
  `<div class="md-chart-toolbar" hidden></div>` +
  `<div class="md-chart-canvas-wrap"><div class="md-chart-status md-chart-status-pending">图表生成中…</div></div>` +
  `<pre class="md-chart-source" hidden></pre>` +
  `</div>\n`

/** Fixed SVG body for streaming placeholders. */
export const STREAMING_SVG_STUB =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1" data-pointer-svg-pending="1"></svg>'

export const STREAMING_SVG_FENCE = '```svg\n' + STREAMING_SVG_STUB + '\n```'

export const STREAMING_SVG_HOST_HTML =
  `<div class="md-svg group md-svg--pending" data-svg-config="${encodeSvgConfigAttr(STREAMING_SVG_STUB)}">` +
  `<div class="md-svg-toolbar" hidden></div>` +
  `<div class="md-svg-frame"><div class="md-svg-status md-svg-status-pending">图示生成中…</div></div>` +
  `<pre class="md-svg-source" hidden></pre>` +
  `</div>\n`

/** Set only for the duration of `parseMarkdown(..., { streamingCharts/Svgs: true })`. */
let parseStreamingCharts = false
let parseStreamingSvgs = false

function escapeHtml(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

/**
 * GFM tables already emit `<div class="table-wrapper"><table>…`.
 * Raw HTML `<table>` from the model does not — wrap those so theme chrome applies.
 *
 * Uses a stack to match nested tables: a non-greedy regex would stop at the
 * first inner `</table>`, leaving the outer table's closing tags orphaned.
 */
export function wrapBareHtmlTables(html: string): string {
  if (!html.includes('<table')) return html

  // Collect all table open/close tags in document order.
  const TABLE_TAG_RE = /<(table\b[^>]*|\/table\s*)>/gi
  const tags: Array<{ index: number; isOpen: boolean; length: number }> = []
  for (const m of html.matchAll(TABLE_TAG_RE)) {
    const isOpen = !m[1]!.startsWith('/')
    tags.push({ index: m.index, isOpen, length: m[0].length })
  }

  let out = ''
  let lastIndex = 0
  let depth = 0
  let wrapStart = -1

  for (const tag of tags) {
    if (tag.isOpen) {
      if (depth === 0) {
        // Check if already wrapped (preceded by `<div class="table-wrapper">`).
        const before = html.slice(Math.max(0, tag.index - 30), tag.index)
        if (before.endsWith('<div class="table-wrapper">')) {
          // Already wrapped — track depth to skip past its close.
          depth = 1
          wrapStart = -2 // sentinel: already wrapped, don't re-wrap
          continue
        }
        wrapStart = tag.index
        out += html.slice(lastIndex, tag.index)
        depth = 1
      } else {
        depth++
      }
    } else {
      if (depth > 0) {
        depth--
        if (depth === 0) {
          if (wrapStart === -2) {
            // Already-wrapped table ended — just copy it through.
            wrapStart = -1
          } else if (wrapStart >= 0) {
            const tableEnd = tag.index + tag.length
            out += `<div class="table-wrapper">${html.slice(wrapStart, tableEnd)}</div>`
            lastIndex = tableEnd
            wrapStart = -1
          }
        }
      }
    }
  }
  out += html.slice(lastIndex)
  return out
}

const LIST_ITEM_RE = /^ {0,3}(?:[*+-]|\d{1,9}[.)])(?:[ \t]|$)/
const FENCE_MARKER_RE = /^ {0,3}(`{3,}|~{3,})/
/** Blockquote marker; allow list-item indent before `>`. */
const BLOCKQUOTE_LINE_RE = /^[ \t]{0,8}>/

/**
 * CommonMark lazy-continues an unindented line into the last list item.
 * Only close the list when the next line starts with `**` (bold section title);
 * other wraps stay in the item. Insert one blank line; skip fenced code.
 */
export function ensureBlankLineAfterListBeforeSection(src: string): string {
  // This pass only ever writes a line before one that starts with `**`, so a
  // source without that marker cannot change: skip the split + line scan.
  if (!src.includes('\n') || !src.includes('**')) return src
  const lines = src.split('\n')
  const out: string[] = []
  let inList = false
  let fence: string | null = null
  let changed = false

  for (const line of lines) {
    const fenceOpen = line.match(FENCE_MARKER_RE)
    if (fence) {
      out.push(line)
      if (
        fenceOpen &&
        fenceOpen[1]![0] === fence[0] &&
        fenceOpen[1]!.length >= fence.length
      ) {
        fence = null
      }
      continue
    }

    if (/^\s*$/.test(line)) {
      inList = false
      out.push(line)
      continue
    }

    if (LIST_ITEM_RE.test(line)) {
      inList = true
      out.push(line)
      continue
    }

    if (inList && line.startsWith('**')) {
      out.push('')
      changed = true
      inList = false
    }

    if (fenceOpen) fence = fenceOpen[1]!
    out.push(line)
  }

  return changed ? out.join('\n') : src
}

/**
 * CommonMark lazy-continues a line without `>` into the open blockquote.
 * Chat / model output almost always puts `>` on every quote line; a following
 * plain line is meant to leave the quote (e.g. “按这个改吗？” after an example).
 * Insert one blank line before such a line so authors need not add it. Soft
 * wraps that omit `>` become a new paragraph — acceptable for this product.
 * Skip fenced code.
 */
export function ensureBlankLineAfterBlockquote(src: string): string {
  if (!src.includes('\n') || !src.includes('>')) return src
  const lines = src.split('\n')
  const out: string[] = []
  let inBlockquote = false
  let fence: string | null = null
  let changed = false

  for (const line of lines) {
    const fenceOpen = line.match(FENCE_MARKER_RE)
    if (fence) {
      out.push(line)
      inBlockquote = false
      if (
        fenceOpen &&
        fenceOpen[1]![0] === fence[0] &&
        fenceOpen[1]!.length >= fence.length
      ) {
        fence = null
      }
      continue
    }

    if (/^\s*$/.test(line)) {
      inBlockquote = false
      out.push(line)
      continue
    }

    if (BLOCKQUOTE_LINE_RE.test(line)) {
      inBlockquote = true
      out.push(line)
      continue
    }

    if (inBlockquote) {
      out.push('')
      changed = true
      inBlockquote = false
    }

    if (fenceOpen) fence = fenceOpen[1]!
    out.push(line)
  }

  return changed ? out.join('\n') : src
}

/**
 * CommonMark treats HTML blocks as opaque until a blank line. Models often emit:
 *   </table>
 *   ## Next heading
 * without a blank line, so subsequent Markdown is left unparsed. Insert gaps.
 */
export function ensureBlankLinesAroundHtmlTables(src: string): string {
  if (!src.includes('<table') && !src.includes('</table')) return src
  let out = src
  // Blank line before <table> when the previous line has content.
  out = out.replace(/([^\n])\n([ \t]*)(<table\b)/gi, '$1\n\n$2$3')
  // Blank line after </table> when the next line has content (not already blank).
  out = out.replace(/<\/table>([ \t]*)\n(?=[ \t]*\S)/gi, '</table>$1\n\n')
  return out
}

/**
 * Close a GFM table row that is directly followed by a non-blank line, so the
 * following prose is not swallowed into the table.
 *
 * The regex needs both a `|` and a `\n`, so sources without either are returned
 * as-is instead of running it.
 */
export function ensureBlankLineAfterTableRow(src: string): string {
  if (!src.includes('|') || !src.includes('\n')) return src
  return src.replace(/(\|[^\n]*\|\s*\n)(?=[^\s|])/g, '$1\n')
}

/** 裸 SVG 的块级起始行：行首（允许缩进）才是块级，行内出现的不处理。 */
const BARE_SVG_OPEN_RE = /^[ \t]*<svg\b/i
/** 裸 SVG 的结束行：`</svg>` 必须在行尾，避免把后面的正文一起吞进围栏。 */
const BARE_SVG_CLOSE_RE = /<\/svg>[ \t]*$/i
/** 围栏开/关标记（``` 或 ~~~，允许缩进）。 */
const ANY_FENCE_RE = /^[ \t]*(`{3,}|~{3,})/

/**
 * 行首的 HTML 开标签（`<div>`、`<p>文字`…），会开启 CommonMark 的 HTML 块。
 * 这种块里插入 ``` 只会变成可见文本，所以块内不动裸 SVG。
 */
const RAW_HTML_BLOCK_OPEN_RE = /^[ \t]*<([a-zA-Z][\w:-]*)\b/
const RAW_HTML_BLOCK_TAGS = new Set([
  'address', 'article', 'aside', 'base', 'basefont', 'blockquote', 'body', 'caption',
  'center', 'col', 'colgroup', 'dd', 'details', 'dialog', 'dir', 'div', 'dl', 'dt',
  'fieldset', 'figcaption', 'figure', 'footer', 'form', 'frame', 'frameset', 'h1',
  'h2', 'h3', 'h4', 'h5', 'h6', 'head', 'header', 'hr', 'html', 'iframe', 'legend',
  'li', 'link', 'main', 'menu', 'menuitem', 'nav', 'noframes', 'ol', 'optgroup',
  'option', 'p', 'param', 'pre', 'section', 'source', 'summary', 'table', 'tbody',
  'td', 'tfoot', 'th', 'thead', 'title', 'tr', 'track', 'ul',
])

/**
 * 把围栏外的裸 `<svg>…</svg>` 规范成 ```svg 围栏。
 *
 * CommonMark 的 HTML 块遇到空行就结束，而模型输出的裸 SVG 内部几乎总有空行，
 * 于是 marked 把一张图切成两半：前半段是裸 `<svg>`（浏览器碰到后面的 `<p>` 就强制
 * 闭合，只画出前几个元素），后半段变成 `<p>` 里的未知标签、文字漏到卡片外。
 *
 * 包成围栏后走 `tryParseSvgFence` 的既有校验和卡片挂载，裸 SVG 也能拿到卡片尺寸、
 * 缩放和工具栏。已在围栏内的内容（用户手写的代码示例）原样透传；流式输出中尚未
 * 闭合的裸 `<svg>` 也保持原样，避免把后续正文吞进围栏。
 */
export function fenceBareSvgBlocks(src: string): string {
  if (!/<svg/i.test(src)) return src
  const lines = src.split('\n')
  const out: string[] = []
  // 已收集、但还没见到 `</svg>` 的裸 SVG 行；到文末仍未闭合就原样吐回。
  let pending: string[] | null = null
  // 当前所在的用户围栏（``` 或 ~~~）：围栏内一律不处理。
  let fenceChar = ''
  let fenceLen = 0
  // 是否处在用户手写的 HTML 块里（`<div>` 之类）：块内插围栏会漏成可见文本。
  let inRawHtmlBlock = false

  for (const line of lines) {
    if (pending) {
      pending.push(line)
      if (BARE_SVG_CLOSE_RE.test(line)) {
        out.push('```svg', ...pending, '```')
        pending = null
      }
      continue
    }

    if (fenceChar) {
      out.push(line)
      const close = /^[ \t]*(`{3,}|~{3,})[ \t]*$/.exec(line)
      if (close && close[1]!.charAt(0) === fenceChar && close[1]!.length >= fenceLen) {
        fenceChar = ''
        fenceLen = 0
      }
      continue
    }

    const fenceOpen = ANY_FENCE_RE.exec(line)
    if (fenceOpen) {
      fenceChar = fenceOpen[1]!.charAt(0)
      fenceLen = fenceOpen[1]!.length
      out.push(line)
      continue
    }

    // 手写 HTML 块从开标签行开始，遇到空行结束（CommonMark 的 type-6 规则）。
    if (inRawHtmlBlock) {
      out.push(line)
      if (!line.trim()) inRawHtmlBlock = false
      continue
    }

    if (BARE_SVG_OPEN_RE.test(line)) {
      if (BARE_SVG_CLOSE_RE.test(line)) {
        // 单行 `<svg>…</svg>`：直接包一层围栏。
        out.push('```svg', line, '```')
      } else {
        pending = [line]
      }
      continue
    }

    const htmlOpen = RAW_HTML_BLOCK_OPEN_RE.exec(line)
    if (htmlOpen && RAW_HTML_BLOCK_TAGS.has(htmlOpen[1]!.toLowerCase())) {
      inRawHtmlBlock = true
      out.push(line)
      continue
    }

    out.push(line)
  }

  // 收集到文末仍未闭合：保持原样，不能把后续正文吞进围栏。
  if (pending) out.push(...pending)
  return out.join('\n')
}

/** 围栏开启行：缩进 + 标记 + info string。 */
const FENCE_OPEN_LINE_RE = /^([ \t]*)(`{3,}|~{3,})(.*)$/

/** 围栏闭合行：与开启标记同字符、长度不短于开启，且行内没有其他内容。 */
function isFenceCloseLine(line: string, marker: string): boolean {
  const close = /^[ \t]*(`{3,}|~{3,})[ \t]*$/.exec(line)
  return (
    !!close &&
    close[1]!.charAt(0) === marker.charAt(0) &&
    close[1]!.length >= marker.length
  )
}

/** 去掉首尾空行，保留行内内容与相对缩进。 */
function trimBlankLines(text: string): string {
  const lines = text.split('\n')
  while (lines.length && !lines[0]!.trim()) lines.shift()
  while (lines.length && !lines[lines.length - 1]!.trim()) lines.pop()
  return lines.join('\n')
}

/** 围栏体切段：`svg` 段是一个完整的 `<svg>…</svg>`，其余按原顺序留作文本段。 */
interface SvgFenceChunk {
  kind: 'svg' | 'text'
  text: string
}

function splitSvgFenceBody(body: string): SvgFenceChunk[] {
  const chunks: SvgFenceChunk[] = []
  const openRe = /<svg\b/gi
  const closeRe = /<\/svg>/gi
  let cursor = 0
  while (cursor < body.length) {
    openRe.lastIndex = cursor
    const open = openRe.exec(body)
    if (!open) break
    // SVG 不允许嵌套根，起始后的第一个 `</svg>` 就是它的结尾。
    closeRe.lastIndex = open.index + open[0].length
    const close = closeRe.exec(body)
    if (!close) break
    if (open.index > cursor) chunks.push({ kind: 'text', text: body.slice(cursor, open.index) })
    chunks.push({ kind: 'svg', text: body.slice(open.index, close.index + close[0].length) })
    cursor = close.index + close[0].length
  }
  if (cursor < body.length) chunks.push({ kind: 'text', text: body.slice(cursor) })
  return chunks
}

/**
 * 把一个 ```svg 围栏里的多个 `<svg>` 根拆成各自独立的围栏。
 *
 * XML 只允许单一根节点。两个 `<svg>` 塞进同一个围栏时，`sanitizeSvgMarkup` 的
 * 贪婪正则（`^\s*<svg\b[\s\S]*</\s*svg\s*>\s*$`）照样放行，但卡片挂载时的
 * `DOMParser` 会报 “Extra content at the end of the document”，整张图退化成
 * 「图示无效」。在围栏层拆开后，每个根走同一套校验，各自拿到一张卡片。
 *
 * 只处理语言为 `svg` 的围栏（大小写不敏感，允许 `svg title=…` 这类 info string）；
 * 空语言围栏是代码块语义，一律不动。围栏体里的非 SVG 文本按原顺序留在围栏之间，
 * 单根围栏与未闭合围栏逐字透传，避免重新拼装改掉空行与缩进。
 */
export function splitMultiRootSvgFences(src: string): string {
  if (!/<svg/i.test(src)) return src
  const lines = src.split('\n')
  const out: string[] = []
  let index = 0
  while (index < lines.length) {
    const open = FENCE_OPEN_LINE_RE.exec(lines[index]!)
    if (!open) {
      out.push(lines[index]!)
      index += 1
      continue
    }
    const indent = open[1]!
    const marker = open[2]!
    // info string 的首个词才是语言，`svg title=…` 仍算 svg 围栏。
    const lang = (open[3]!.trim().split(/\s+/)[0] || '').toLowerCase()
    let close = index + 1
    while (close < lines.length && !isFenceCloseLine(lines[close]!, marker)) close += 1
    if (close >= lines.length) {
      // 流式输出中尚未闭合：整段原样透传，拆分只发生在完整的围栏上。
      out.push(...lines.slice(index))
      break
    }
    const body = lines.slice(index + 1, close).join('\n')
    const chunks = isSvgFenceLang(lang) ? splitSvgFenceBody(body) : []
    const svgCount = chunks.filter(chunk => chunk.kind === 'svg').length
    if (svgCount < 2) {
      // 单根 / 非 svg 围栏：逐字原样输出。
      out.push(...lines.slice(index, close + 1))
    } else {
      const pieces: string[] = []
      for (const chunk of chunks) {
        if (chunk.kind === 'svg') {
          pieces.push(`${indent}\`\`\`svg\n${chunk.text.trim()}\n${indent}\`\`\``)
          continue
        }
        const text = trimBlankLines(chunk.text)
        if (text) pieces.push(text)
      }
      out.push(...pieces.join('\n\n').split('\n'))
    }
    index = close + 1
  }
  return out.join('\n')
}

function tableAlignClass(align: string | null | undefined): string | null {
  if (align === 'right') return 'md-align-right'
  if (align === 'center') return 'md-align-center'
  if (align === 'left') return 'md-align-left'
  return null
}

function tableCellHtml(tag: 'th' | 'td', text: string, align: string | null | undefined): string {
  const cls = tableAlignClass(align)
  const attr = cls ? ` class="${cls}"` : ''
  return `<${tag}${attr}>` + marked.parseInline(text) + `</${tag}>`
}

function chartHostHtml(raw: string, valid: boolean): string {
  const encoded = encodeChartConfigAttr(raw.trim() || '{}')
  const stateClass = valid ? '' : ' md-chart--invalid'
  return (
    `<div class="md-chart group${stateClass}" data-chart-config="${encoded}">` +
    `<div class="md-chart-toolbar"></div>` +
    `<div class="md-chart-canvas-wrap"><div class="md-chart-canvas-box"><canvas role="img" aria-label="chart"></canvas></div></div>` +
    `<pre class="md-chart-source" hidden></pre>` +
    `</div>\n`
  )
}

/**
 * Turn a pasted `<svg>…</svg>` block into a diagram card, or `null` when the
 * markup is not a standalone SVG.
 *
 * A bare SVG has a viewBox ratio but no intrinsic width, so CSS resolves its
 * `width: auto` against the containing block — the same as `width: 100%`. That
 * percentage contributes nothing to a `w-fit` user bubble's max-content, so the
 * bubble collapsed onto its text and the diagram shrank to a thumbnail. Routing
 * it through the same host as a ```svg fence gives it a pixel width, the card
 * chrome and the zoom overlay.
 */
function bareSvgCard(markup: string): string | null {
  const trimmed = markup.trim()
  if (!/^<svg\b/i.test(trimmed) || !/<\/svg>$/i.test(trimmed)) return null
  const parsed = tryParseSvgFence(trimmed)
  return parsed.ok ? svgHostHtml(parsed.svg, true) : null
}

function svgHostHtml(raw: string, valid: boolean): string {
  const encoded = encodeSvgConfigAttr(raw.trim() || STREAMING_SVG_STUB)
  const stateClass = valid ? '' : ' md-svg--invalid'
  return (
    `<div class="md-svg group${stateClass}" data-svg-config="${encoded}">` +
    `<div class="md-svg-toolbar"></div>` +
    `<div class="md-svg-frame"></div>` +
    `<pre class="md-svg-source" hidden></pre>` +
    `</div>\n`
  )
}

const CHART_OPEN_RE = /^[ \t]*```(chartjs|chart)[ \t]*$/i
const SVG_OPEN_RE = /^[ \t]*```svg[ \t]*$/i
const MERMAID_OPEN_RE = /^[ \t]*```mermaid[ \t]*$/i
const FENCE_CLOSE_RE = /^[ \t]*```[ \t]*$/

/**
 * Replace open/closed `chartjs` / `chart` fences with a fixed stub fence so
 * streaming Markdown re-parses do not rewrite the chart card HTML every token.
 */
export function stabilizeStreamingChartFences(src: string): string {
  if (!src.includes('```')) return src
  const lines = src.split('\n')
  const out: string[] = []
  let i = 0
  let replaced = false
  while (i < lines.length) {
    const line = lines[i]!
    if (CHART_OPEN_RE.test(line)) {
      i += 1
      while (i < lines.length && !FENCE_CLOSE_RE.test(lines[i]!)) i += 1
      if (i < lines.length) i += 1
      out.push('```chartjs', STREAMING_CHART_STUB_JSON, '```')
      replaced = true
      continue
    }
    out.push(line)
    i += 1
  }
  return replaced ? out.join('\n') : src
}

/**
 * While streaming: stub **incomplete** `svg` fences only.
 * Closed fences are kept so the diagram can mount before the rest of the reply finishes.
 */
export function stabilizeStreamingSvgFences(src: string): string {
  if (!src.includes('```')) return src
  const lines = src.split('\n')
  const out: string[] = []
  let i = 0
  let replaced = false
  while (i < lines.length) {
    const line = lines[i]!
    if (SVG_OPEN_RE.test(line)) {
      const openLine = line
      i += 1
      const bodyStart = i
      while (i < lines.length && !FENCE_CLOSE_RE.test(lines[i]!)) i += 1
      if (i < lines.length) {
        // Closed fence — keep authored body (stable once closed).
        out.push(openLine)
        for (let j = bodyStart; j <= i; j++) out.push(lines[j]!)
        i += 1
        continue
      }
      // Still open — fixed stub so growing tokens do not reshuffle card HTML.
      out.push('```svg', STREAMING_SVG_STUB, '```')
      replaced = true
      continue
    }
    out.push(line)
    i += 1
  }
  return replaced ? out.join('\n') : src
}

/**
 * While streaming: stub **incomplete** `mermaid` fences only.
 * Closed fences are kept so the diagram can mount before the rest of the reply finishes.
 */
export function stabilizeStreamingMermaidFences(src: string): string {
  if (!src.includes('```')) return src
  const lines = src.split('\n')
  const out: string[] = []
  let i = 0
  let replaced = false
  while (i < lines.length) {
    const line = lines[i]!
    if (MERMAID_OPEN_RE.test(line)) {
      const openLine = line
      i += 1
      const bodyStart = i
      while (i < lines.length && !FENCE_CLOSE_RE.test(lines[i]!)) i += 1
      if (i < lines.length) {
        // Closed fence — keep authored body (stable once closed).
        out.push(openLine)
        for (let j = bodyStart; j <= i; j++) out.push(lines[j]!)
        i += 1
        continue
      }
      // Still open — fixed stub so growing tokens do not reshuffle card HTML.
      out.push('```mermaid', STREAMING_MERMAID_STUB, '```')
      replaced = true
      continue
    }
    out.push(line)
    i += 1
  }
  return replaced ? out.join('\n') : src
}

/** After a leading `**…**`, these openers mean “title then body”. */
function significantParagraphTokens(tokens: Token[]): Token[] {
  return tokens.filter(t => {
    if (t.type === 'space') return false
    if (t.type === 'text' && !t.text.trim()) return false
    return true
  })
}

/**
 * A paragraph that is **only** bold (`**小节标题**` on its own line) is an LLM's
 * stand-in for an ATX heading, so CSS gives it heading weight.
 *
 * Anything else stays a normal paragraph: markdown says bold is inline
 * emphasis, so `**标题**：` or `**项** — 说明` must not introduce a line break
 * the author did not write.
 */
export function classifyMarkdownParagraph(tokens: Token[]): 'title' | null {
  const sig = significantParagraphTokens(tokens)
  if (sig.length !== 1) return null
  return sig[0]!.type === 'strong' ? 'title' : null
}

marked.use({
  renderer: {
    paragraph({ tokens }) {
      const html = this.parser.parseInline(tokens)
      // A single-line `<svg>…</svg>` parses as inline HTML inside a paragraph,
      // so the block-level `html` renderer below never sees it.
      const card = bareSvgCard(html)
      if (card) return card
      const kind = classifyMarkdownParagraph(tokens)
      if (kind === 'title') {
        return `<p class="md-section-title">${html}</p>\n`
      }
      return `<p>${html}</p>\n`
    },
    table({ header, rows, align }) {
      const h = header
        .map((c, i) => tableCellHtml('th', c.text ?? '', c.align ?? align?.[i]))
        .join('')
      const body = rows
        .map(r => '<tr>' + r.map((c, i) => tableCellHtml('td', c.text ?? '', c.align ?? align?.[i])).join('') + '</tr>')
        .join('')
      return (
        '<div class="table-wrapper"><table><thead><tr>' +
        h +
        '</tr></thead><tbody>' +
        body +
        '</tbody></table></div>'
      )
    },
    /**
     * A pasted `<svg>…</svg>` block goes through the diagram pipeline instead of
     * being dropped in as raw markup.
     *
     * A bare SVG has a viewBox ratio but no intrinsic width, so CSS resolves its
     * `width: auto` against the containing block — exactly like `width: 100%`.
     * That percentage contributes nothing to a `w-fit` user bubble's max-content,
     * so the bubble collapsed onto its text and the diagram shrank to a
     * thumbnail. Routing it through `svgHostHtml` gives it the same card, pixel
     * width and zoom overlay as a ```svg fence.
     */
    html({ text }) {
      return bareSvgCard(text) ?? text
    },
    code({ text, lang, escaped }) {
      const langString = (lang || '').match(/^\S*/)?.[0] || ''
      const code = text.replace(/\n$/, '') + '\n'
      if (isChartFenceLang(langString)) {
        if (parseStreamingCharts) return STREAMING_CHART_HOST_HTML
        const raw = text.replace(/\n$/, '')
        if (raw.trim() === STREAMING_CHART_STUB_JSON) return STREAMING_CHART_HOST_HTML
        const parsed = tryParseChartConfig(raw)
        if (parsed.ok) return chartHostHtml(parsed.json, true)
        // Incomplete stream or bad JSON: keep a host so the UI can show pending/error.
        return chartHostHtml(raw, false)
      }
      if (isMermaidFenceLang(langString)) {
        const raw = text.replace(/\n$/, '')
        if (raw.trim() === STREAMING_MERMAID_STUB) return STREAMING_MERMAID_HOST_HTML
        return mermaidHostHtml(raw)
      }
      if (isSvgFenceLang(langString)) {
        const raw = text.replace(/\n$/, '')
        if (raw.trim() === STREAMING_SVG_STUB) return STREAMING_SVG_HOST_HTML
        const parsed = tryParseSvgFence(raw)
        if (parsed.ok) return svgHostHtml(parsed.svg, true)
        // Unclosed fences are already stubbed. A closed body that fails
        // sanitize is invalid — do not keep the streaming placeholder.
        const incomplete = !raw.includes('</svg>')
        if (parseStreamingSvgs && incomplete) return STREAMING_SVG_HOST_HTML
        return svgHostHtml(raw, false)
      }
      if (isAskFenceLang(langString)) {
        return askHostHtml(text.replace(/\n$/, ''))
      }
      if (isDiffFenceLang(langString)) {
        return diffFenceHtml(text)
      }
      if (isHtmlFenceLang(langString)) {
        // Render ```html as HTML (tables with colgroup widths, etc.) — not a code card.
        const fragment = sanitizeHtmlFence(text.replace(/\n$/, ''))
        if (!fragment) return ''
        return `${wrapBareHtmlTables(fragment)}\n`
      }
      // When marked already escaped, restore plain text before tokenizing.
      const rawForHighlight = escaped
        ? code
            .replace(/&lt;/g, '<')
            .replace(/&gt;/g, '>')
            .replace(/&quot;/g, '"')
            .replace(/&#39;/g, "'")
            .replace(/&amp;/g, '&')
        : code
      const body = highlightCodeFenceHtml(rawForHighlight)
      const langClass = langString ? ` class="language-${escapeHtml(langString)}"` : ''
      const langLabel = langString
        ? `<div class="fence-block-lang">${escapeHtml(langString)}</div>`
        : ''
      return (
        `<div class="code-block">${langLabel}<pre><code${langClass}>${body}</code></pre></div>\n`
      )
    },
  },
})

// KaTeX math: inline `$…$` and display `$$…$$` (see `lib/markdownMath.ts`).
marked.use({ extensions: mathExtensions })

export type ParseMarkdownOptions = {
  /**
   * While the assistant turn is streaming, collapse chart fences to a fixed
   * pending host so `v-html` does not flash on every token.
   */
  streamingCharts?: boolean
  /**
   * While the assistant turn is streaming, collapse svg fences to a fixed
   * pending host so `v-html` does not flash on every token.
   */
  streamingSvgs?: boolean
  /**
   * While the assistant turn is streaming, stub **incomplete** mermaid fences
   * (closed ones are kept; the mount layer defers rendering until streaming ends).
   */
  streamingMermaid?: boolean
}

/**
 * Cap on cached parse results. The virtualizer unmounts and remounts message
 * rows while scrolling; without a cache every remount re-runs the whole
 * pipeline for a message that has not changed. Least-recently-used entries are
 * dropped first once either bound is crossed.
 */
export const MARKDOWN_PARSE_CACHE_MAX_ENTRIES = 120
/** Cap on the source characters the cache may hold in total (memory proxy). */
export const MARKDOWN_PARSE_CACHE_MAX_SOURCE_CHARS = 200_000

interface MarkdownParseCacheEntry {
  html: string
  sourceChars: number
}

/** Map insertion order is the LRU order: a hit re-inserts its key at the end. */
const markdownParseCache = new Map<string, MarkdownParseCacheEntry>()
let markdownParseCacheSourceChars = 0

/**
 * Entries currently held by `markdownParseCache`. Read-only: the HUD reports it
 * (see `lib/residencyProbe.ts`) and nothing here branches on it, so the bound and
 * the eviction order above stay the only thing that decides the cache's size.
 */
export function markdownParseCacheSize(): number {
  return markdownParseCache.size
}

/**
 * Source characters the cached entries retain, the second dimension of the same
 * cache (bounded by `MARKDOWN_PARSE_CACHE_MAX_SOURCE_CHARS`). This is the number
 * that makes the entry count interpretable: 120 short messages and 120 long ones
 * cost very different amounts of memory.
 */
export function markdownParseCacheRetainedChars(): number {
  return markdownParseCacheSourceChars
}

/**
 * Cache key: a fixed-width flag prefix followed by the source verbatim, so two
 * different (flags, source) pairs can never collide.
 */
function markdownParseCacheKey(
  src: string,
  streamingCharts: boolean,
  streamingSvgs: boolean,
  streamingMermaid: boolean
): string {
  const flags =
    (streamingCharts ? '1' : '0') +
    (streamingSvgs ? '1' : '0') +
    (streamingMermaid ? '1' : '0')
  return `${flags}\n${src}`
}

function rememberMarkdownParse(key: string, sourceChars: number, html: string): void {
  const previous = markdownParseCache.get(key)
  if (previous) {
    markdownParseCache.delete(key)
    markdownParseCacheSourceChars -= previous.sourceChars
  }
  // One source larger than the whole budget would evict every other entry and
  // still not fit: leave it uncached instead of flushing the cache for it.
  if (sourceChars > MARKDOWN_PARSE_CACHE_MAX_SOURCE_CHARS) return
  markdownParseCache.set(key, { html, sourceChars })
  markdownParseCacheSourceChars += sourceChars
  while (
    markdownParseCache.size > MARKDOWN_PARSE_CACHE_MAX_ENTRIES ||
    markdownParseCacheSourceChars > MARKDOWN_PARSE_CACHE_MAX_SOURCE_CHARS
  ) {
    const oldestKey = markdownParseCache.keys().next().value
    if (oldestKey === undefined) break
    const oldest = markdownParseCache.get(oldestKey)
    markdownParseCache.delete(oldestKey)
    if (oldest) markdownParseCacheSourceChars -= oldest.sourceChars
  }
}

/**
 * Parse Markdown to HTML with shared configuration.
 *
 * Includes pre-processing that inserts blank lines after GFM / HTML tables,
 * after a list when the next line starts with `**`, and after a blockquote when
 * the next line omits `>` (CommonMark lazy continuation), so chat prose does not
 * swallow the following paragraph into the quote.
 *
 * Results are cached per source + streaming flags (see the cache constants), so
 * re-rendering an unchanged message costs one `Map` lookup.
 */
/**
 * Inline-only markdown (bold, code, links) — no block wrappers.
 *
 * Used where a note has to sit on one line inside a form row: `parseMarkdown`
 * would wrap the result in `<p>` and break the row layout.
 */
export function parseInlineMarkdown(src: string): string {
  if (!src.trim()) return ''
  return marked.parseInline(src) as string
}

export function parseMarkdown(src: string, options?: ParseMarkdownOptions): string {
  if (!src.trim()) return ''
  const streamingCharts = options?.streamingCharts === true
  const streamingSvgs = options?.streamingSvgs === true
  const streamingMermaid = options?.streamingMermaid === true

  const cacheKey = markdownParseCacheKey(src, streamingCharts, streamingSvgs, streamingMermaid)
  const cached = markdownParseCache.get(cacheKey)
  if (cached) {
    // Re-insert to move the key to the end: the front of the Map is the LRU end.
    markdownParseCache.delete(cacheKey)
    markdownParseCache.set(cacheKey, cached)
    return cached.html
  }

  // Single funnel for every markdown render in the app, so the marker goes here
  // rather than at each `parseMarkdown` call site. The three phases nest inside
  // it, so a gap is still blamed on `markdownParse` as a whole.
  const perf = renderPerfEnabled()
  const parseStartedAt = perf ? performance.now() : 0
  if (perf) beginPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE)
  try {
    if (perf) beginPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE_PREP)
    let prepared = src
    prepared = fenceBareSvgBlocks(prepared)
    // 裸 SVG 已变成单根围栏，这里再统一拆分手写的多根围栏。
    prepared = splitMultiRootSvgFences(prepared)
    if (streamingCharts) prepared = stabilizeStreamingChartFences(prepared)
    if (streamingSvgs) prepared = stabilizeStreamingSvgFences(prepared)
    if (streamingMermaid) prepared = stabilizeStreamingMermaidFences(prepared)
    prepared = ensureBlankLineAfterListBeforeSection(prepared)
    prepared = ensureBlankLineAfterBlockquote(prepared)
    prepared = ensureBlankLinesAroundHtmlTables(prepared)
    const fixed = ensureBlankLineAfterTableRow(prepared)
    if (perf) endPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE_PREP)

    parseStreamingCharts = streamingCharts
    parseStreamingSvgs = streamingSvgs
    let raw: string
    if (perf) beginPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE_MARKED)
    try {
      raw = marked.parse(fixed) as string
    } finally {
      if (perf) endPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE_MARKED)
      parseStreamingCharts = false
      parseStreamingSvgs = false
    }

    if (perf) beginPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE_WRAP)
    const html = wrapBareHtmlTables(raw)
    if (perf) endPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE_WRAP)

    rememberMarkdownParse(cacheKey, src.length, html)
    return html
  } finally {
    if (perf) {
      endPerfActivity(PERF_ACTIVITY_MARKDOWN_PARSE)
      // The activity attributes a frame gap to the parse; this also puts the cost in the
      // `ms:` table, where a heavy first render of streamed content is visible next to the
      // measure batch it precedes.
      record('ms:markdownParse', performance.now() - parseStartedAt)
    }
  }
}
