const MEDIA_PREFIX = 'MEDIA:'
const POINTER_SCHEME = 'pointer-media://'
const ATTACHMENT_ID_QUERY = '?attachmentId='

function trimTrailingPathPunct(s: string): string {
  return s.replace(/[,;)\]}.。、]+$/u, '').trim()
}

/** Split `path?attachmentId=…` (only this query key). */
export function splitAttachmentIdQuery(raw: string): { path: string; attachmentId: string | null } {
  const s = raw.trim()
  const i = s.lastIndexOf(ATTACHMENT_ID_QUERY)
  if (i < 0) return { path: s, attachmentId: null }
  const path = s.slice(0, i).trimEnd()
  if (!path) return { path: s, attachmentId: null }
  const idRaw = s.slice(i + ATTACHMENT_ID_QUERY.length).trim()
  const id = idRaw.split(/[\s&]/)[0]?.trim() || ''
  if (!id) return { path, attachmentId: null }
  return { path, attachmentId: id }
}

/** `MEDIA:` 之后解析出的路径；`end` 是它在原串里的结束位置（含包裹引号）。 */
interface MediaPathSpan {
  path: string
  end: number
}

/** 无引号路径可能带空格：先整段取，取不到再退回首个 token。 */
function unquotedMediaSpan(rest: string, offset: number): MediaPathSpan | null {
  const trimmedStart = rest.trimStart()
  const lead = rest.length - trimmedStart.length
  const full = trimTrailingPathPunct(trimmedStart)
  if (full) return { path: full, end: offset + lead + full.length }

  const token = trimmedStart.split(/\s+/)[0]
  if (!token) return null
  const path = trimTrailingPathPunct(token)
  return path ? { path, end: offset + lead + path.length } : null
}

/** `MEDIA:` 之后的路径及其跨度：引号、空格只有这一套规则。 */
function parseMediaPathSpan(afterMarker: string): MediaPathSpan | null {
  const rest = afterMarker.trimStart()
  const offset = afterMarker.length - rest.length
  if (!rest) return null

  const quote = rest[0]
  if (quote === '`' || quote === '"' || quote === "'") {
    const end = rest.indexOf(quote, 1)
    if (end > 0) {
      const inner = rest.slice(1, end).trim()
      if (inner) return { path: inner, end: offset + end + 1 }
    }
    // 引号没闭合：按无引号规则从引号之后继续取。
    return unquotedMediaSpan(rest.slice(1), offset + 1)
  }

  return unquotedMediaSpan(rest, offset)
}

/** Path that follows a `MEDIA:` marker (supports spaces; quoted or unquoted). */
function parseMediaPathAfterMarker(afterMarker: string): string | null {
  return parseMediaPathSpan(afterMarker)?.path ?? null
}

interface TextRange {
  start: number
  end: number
}

function findClosingBacktickRun(line: string, from: number, len: number): number {
  let i = from
  while (i < line.length) {
    if (line[i] !== '`') {
      i += 1
      continue
    }
    let j = i
    while (j < line.length && line[j] === '`') j += 1
    if (j - i === len) return i
    i = j
  }
  return -1
}

/** Markdown 行内代码 span（`...` / ``...``），里面的 MEDIA: 是正文不是交付标记。 */
function markdownCodeSpanRanges(line: string): TextRange[] {
  const ranges: TextRange[] = []
  let i = 0
  while (i < line.length) {
    if (line[i] !== '`') {
      i += 1
      continue
    }
    let j = i
    while (j < line.length && line[j] === '`') j += 1
    const len = j - i
    const close = findClosingBacktickRun(line, j, len)
    if (close < 0) {
      i = j
      continue
    }
    ranges.push({ start: i, end: close + len })
    i = close + len
  }
  return ranges
}

function isInsideRanges(index: number, ranges: TextRange[]): boolean {
  return ranges.some(r => index >= r.start && index < r.end)
}

function isMediaLine(trimmed: string): boolean {
  if (
    trimmed.length >= MEDIA_PREFIX.length
    && trimmed.slice(0, MEDIA_PREFIX.length).toUpperCase() === MEDIA_PREFIX
  ) {
    return true
  }
  return trimmed.toLowerCase().startsWith(POINTER_SCHEME)
}

/** Extract path references from assistant `MEDIA:` / bare `pointer-media://` lines. */
export function extractOutboundMediaPaths(text: string): string[] {
  if (!text.trim()) return []

  const paths: string[] = []
  const mediaRe = /\bMEDIA:/gi
  for (const line of text.split('\n')) {
    const trimmed = line.trim()
    if (
      trimmed.length >= MEDIA_PREFIX.length
      && trimmed.slice(0, MEDIA_PREFIX.length).toUpperCase() === MEDIA_PREFIX
    ) {
      const path = parseMediaPathAfterMarker(trimmed.slice(MEDIA_PREFIX.length))
      if (path) paths.push(splitAttachmentIdQuery(path).path)
      continue
    }
    if (trimmed.toLowerCase().startsWith(POINTER_SCHEME)) {
      paths.push(splitAttachmentIdQuery(trimmed).path)
      continue
    }
    mediaRe.lastIndex = 0
    const codeSpans = markdownCodeSpanRanges(line)
    let match: RegExpExecArray | null
    while ((match = mediaRe.exec(line)) !== null) {
      if (isInsideRanges(match.index, codeSpans)) continue
      const after = line.slice(match.index + match[0].length)
      const span = parseMediaPathSpan(after)
      if (span) {
        const clean = splitAttachmentIdQuery(span.path).path
        paths.push(clean)
        mediaRe.lastIndex = match.index + match[0].length + span.end
      }
    }
  }
  return paths
}

const FENCE_RE = /^(`{3,}|~{3,})/

/** 行首的围栏串（``` 或 ~~~）；不是围栏行返回空串。 */
function leadingFence(trimmed: string): string {
  const match = FENCE_RE.exec(trimmed)
  return match ? match[1] : ''
}

/** 围栏是否在同一行闭合（`inner` 是围栏串之后的剩余内容）。 */
function closesFence(inner: string, fence: string): boolean {
  return inner.length > fence.length && inner.endsWith(fence)
}

/** 整行只是围栏包裹的 MEDIA 标记：```MEDIA:<path> / ```MEDIA:<path>``` / ~~~ 同理。 */
function isFencedMediaLine(trimmed: string): boolean {
  const fence = leadingFence(trimmed)
  if (!fence) return false
  const inner = trimmed.slice(fence.length)
  const body = closesFence(inner, fence) ? inner.slice(0, -fence.length) : inner
  return isMediaLine(body.trim())
}

/** 行内 `MEDIA:` / `pointer-media://` 段整段剥掉，路径带空格时也吃干净。 */
function stripInlineMediaMarkers(line: string): string {
  const markerRe = /\bMEDIA:|pointer-media:\/\//gi
  const codeSpans = markdownCodeSpanRanges(line)
  let out = ''
  let cursor = 0
  let match: RegExpExecArray | null
  while ((match = markerRe.exec(line)) !== null) {
    const start = match.index
    if (isInsideRanges(start, codeSpans)) continue
    const span = parseMediaPathSpan(line.slice(start + match[0].length))
    out += line.slice(cursor, start)
    if (!span) {
      cursor = start + match[0].length
      continue
    }
    cursor = start + match[0].length + span.end
    markerRe.lastIndex = cursor
  }
  return out + line.slice(cursor)
}

/** 丢弃空围栏块：开行与闭行之间没有内容的代码块只会渲染成一个灰框。 */
function dropEmptyFenceBlocks(lines: string[]): string[] {
  const kept: string[] = []
  for (let i = 0; i < lines.length; i += 1) {
    if (leadingFence(lines[i].trim())) {
      let j = i + 1
      while (j < lines.length && !lines[j].trim()) j += 1
      if (j < lines.length && leadingFence(lines[j].trim())) {
        i = j
        continue
      }
    }
    kept.push(lines[i])
  }
  return kept
}

/** Strip `MEDIA:` / bare `pointer-media://` lines for bubble display (chips use attachments). */
export function stripOutboundMediaMarkers(text: string): string {
  const lines = text.split('\n')
  const kept: string[] = []
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]
    const trimmed = line.trim()
    // 整行只有 MEDIA 标记（含围栏包裹的写法）：整行丢弃。
    if (isMediaLine(trimmed) || isFencedMediaLine(trimmed)) {
      // 围栏开行被丢弃时，紧跟的闭合围栏一并丢弃，免得留下空代码块。
      const fence = leadingFence(trimmed)
      const unclosed = fence !== '' && !closesFence(trimmed.slice(fence.length), fence)
      if (unclosed && i + 1 < lines.length && leadingFence(lines[i + 1].trim())) {
        i += 1
      }
      continue
    }
    // Drop inline MEDIA:… segments on otherwise prose lines.
    if (!/\bMEDIA:/i.test(line) && !line.toLowerCase().includes(POINTER_SCHEME)) {
      kept.push(line)
      continue
    }
    const rest = stripInlineMediaMarkers(line)
    if (rest === line) {
      kept.push(line)
      continue
    }
    if (!rest.trim()) continue
    kept.push(rest.replace(/[ \t]{2,}/g, ' ').trimEnd())
  }
  return dropEmptyFenceBlocks(kept)
    .join('\n')
    .replace(/\n{3,}/g, '\n\n')
    .trim()
}
