/**
 * Chrome 63 compatibility rules — the executable version of the audit.
 *
 * Every entry is a feature the app would silently lose on the hospital
 * Windows 7 image (`chrome >= 63`, see `browserslist`). The point of writing
 * them down here is that a `merge origin/main` keeps bringing new frontend code
 * in, and nothing about that code says "this will not run here".
 *
 * `mitigation` says what already covers the feature. Anything **without** one
 * is a violation: the declaration/API simply disappears on Chrome 63, usually
 * without an error, which is the expensive kind of failure.
 *
 *   core-js  — injected by `@vitejs/plugin-legacy` (`modernPolyfills`) for the
 *              `chrome >= 63` browserslist target. Verified against
 *              `core-js-compat`'s chrome 63 module list.
 *   shim     — installed at startup by `src/lib/legacyPolyfills.ts`, before any
 *              business module runs (`src/main.ts` imports it first).
 *   postcss  — rewritten at build time by `scripts/lib/postcss-legacy-compat.mjs`.
 *   accepted — a documented degradation: polish is lost, layout and state are
 *              not. See the "Accepted degradations" note in `globals.css`.
 *
 * `allowIn` pins a rule to the files where the feature is already handled
 * correctly. It is intentionally per-file rather than per-line: a new file
 * using the feature has to make the same decision, and a new *use* inside an
 * allow-listed file is still visible in review.
 *
 * Escape hatch: appending `legacy-compat-ok: <reason>` to the offending line
 * silences it. Use it only for a false positive (the name in a string or a
 * comment), never to wave a real incompatibility through.
 */

/** Lowest browser version the app claims to support. */
export const CHROME_FLOOR = 63

/** Marker that silences a single line. */
export const ESCAPE_MARKER = 'legacy-compat-ok'

/**
 * `pattern` is kept as a string so every scan compiles a fresh `RegExp`; a
 * shared `/g` instance would carry `lastIndex` between files.
 */
export const JS_RULES = [
  // ── covered by core-js at the chrome 63 target ────────────────────────────
  { id: 'array-at', pattern: '\\.at\\(', chrome: 92, mitigation: 'core-js' },
  { id: 'object-has-own', pattern: 'Object\\.hasOwn\\b', chrome: 93, mitigation: 'core-js' },
  { id: 'structured-clone', pattern: '\\bstructuredClone\\b', chrome: 98, mitigation: 'core-js' },
  { id: 'string-replace-all', pattern: '\\.replaceAll\\(', chrome: 85, mitigation: 'core-js' },
  { id: 'array-flat', pattern: '\\.flat(Map)?\\(', chrome: 69, mitigation: 'core-js' },
  { id: 'object-from-entries', pattern: 'Object\\.fromEntries\\b', chrome: 73, mitigation: 'core-js' },
  { id: 'promise-combinators', pattern: 'Promise\\.(allSettled|any)\\b', chrome: 76, mitigation: 'core-js' },
  { id: 'array-find-last', pattern: '\\.findLast(Index)?\\(', chrome: 97, mitigation: 'core-js' },
  { id: 'object-group-by', pattern: 'Object\\.groupBy\\b', chrome: 117, mitigation: 'core-js' },
  { id: 'array-from-async', pattern: 'Array\\.fromAsync\\b', chrome: 121, mitigation: 'core-js' },
  { id: 'promise-with-resolvers', pattern: 'Promise\\.withResolvers\\b', chrome: 119, mitigation: 'core-js' },
  { id: 'array-change-by-copy', pattern: '\\.to(Sorted|Reversed|Spliced)\\(', chrome: 110, mitigation: 'core-js' },
  { id: 'string-match-all', pattern: '\\.matchAll\\(', chrome: 73, mitigation: 'core-js' },
  { id: 'string-trim-start', pattern: '\\.trim(Start|End)\\(', chrome: 66, mitigation: 'core-js' },
  { id: 'global-this', pattern: '\\bglobalThis\\b', chrome: 71, mitigation: 'core-js' },

  // ── installed by src/lib/legacyPolyfills.ts before app code ───────────────
  { id: 'resize-observer', pattern: '\\bResizeObserver\\b', chrome: 64, mitigation: 'shim' },
  { id: 'abort-controller', pattern: '\\bAbortController\\b', chrome: 66, mitigation: 'shim' },
  { id: 'crypto-random-uuid', pattern: '\\brandomUUID\\b', chrome: 92, mitigation: 'shim' },
  { id: 'queue-microtask', pattern: '\\bqueueMicrotask\\b', chrome: 71, mitigation: 'shim' },
  { id: 'replace-children', pattern: '\\.replaceChildren\\(', chrome: 86, mitigation: 'shim' },
  { id: 'constructable-stylesheet', pattern: 'new CSSStyleSheet\\b', chrome: 73, mitigation: 'shim' },

  // ── nothing covers these: a hit is a real breakage ────────────────────────
  {
    id: 'intl-format',
    pattern: 'Intl\\.(RelativeTimeFormat|ListFormat|Segmenter|DisplayNames)\\b',
    chrome: 71,
    note: 'core-js 不提供这些 Intl 构造器；Chrome 63 上直接是 undefined。'
  },
  {
    id: 'weak-ref',
    pattern: '\\b(WeakRef|FinalizationRegistry)\\b',
    chrome: 84,
    note: '没有 polyfill（也不可能真垫），只能在缺少时跳过缓存逻辑。'
  },
  {
    id: 'toggle-attribute',
    pattern: '\\.toggleAttribute\\(',
    chrome: 69,
    note: 'core-js 未覆盖；改用 classList.toggle(name, force) 或手写 setAttribute/removeAttribute。'
  },
  {
    id: 'abort-signal-static',
    pattern: 'AbortSignal\\.(timeout|any)\\(',
    chrome: 103,
    note: '静态方法没有 polyfill；用 AbortController + setTimeout 自己实现。'
  },
  {
    id: 'url-can-parse',
    pattern: 'URL\\.canParse\\b',
    chrome: 120,
    note: '用 try { new URL(x) } catch 代替。'
  },
  {
    id: 'navigator-clipboard',
    pattern: 'navigator\\.clipboard\\b',
    chrome: 66,
    note: 'Chrome 63 无异步剪贴板，且桌面 WebView 里常被拒；只能走 src/lib/clipboardText.ts（含 execCommand 兜底）。',
    allowIn: [/^src\/lib\/clipboardText\.ts$/]
  }
]

export const CSS_RULES = [
  // ── downgraded by scripts/lib/postcss-legacy-compat.mjs ───────────────────
  { id: 'css-is-where', pattern: ':is\\(|:where\\(', chrome: 88, mitigation: 'postcss' },
  { id: 'css-focus-visible', pattern: ':focus-visible\\b', chrome: 86, mitigation: 'postcss' },
  { id: 'css-has', pattern: ':has\\(', chrome: 105, mitigation: 'postcss' },
  { id: 'css-inset-shorthand', pattern: '(?<![\\w-])inset(-block|-inline)?(-start|-end)?\\s*:', chrome: 87, mitigation: 'postcss' },
  { id: 'css-space-hsl', pattern: '(?<![\\w-])hsla?\\(\\s*var\\([^)]*\\)\\s*/', chrome: 65, mitigation: 'postcss' },
  { id: 'css-flex-gap', pattern: '(?<![\\w-])gap\\s*:', chrome: 84, mitigation: 'postcss', note: 'flex 容器由 html.no-flex-gap 的 margin 兜底；grid 在 66 就支持。' },

  // ── documented, accepted degradations (polish only) ───────────────────────
  { id: 'css-backdrop-filter', pattern: '(?<![\\w-])backdrop-filter\\s*:', chrome: 76, mitigation: 'accepted', note: '表面不模糊，仍是不透明背景。' },
  { id: 'css-text-wrap', pattern: '(?<![\\w-])text-wrap\\s*:', chrome: 114, mitigation: 'accepted', note: '标题按贪婪换行，不影响布局。' },
  { id: 'css-viewport-units', pattern: ':\\s*[^;{}]*\\b[dsl]vh\\b', chrome: 108, mitigation: 'accepted', note: '必须先声明 height: 100% 之类的普通值。' },
  { id: 'css-scrollbar-gutter', pattern: 'scrollbar-gutter\\s*:', chrome: 94, mitigation: 'accepted', note: '未知声明被丢弃，滚动条可能挤压 1px。' },
  { id: 'css-clamp', pattern: '(?<![\\w-])clamp\\(', chrome: 79, mitigation: 'accepted', note: '必须先声明一个普通值。' },

  // ── nothing downgrades these: a hit is a real breakage ────────────────────
  {
    id: 'css-logical-box',
    pattern: '(?<![\\w-])(margin|padding)-(inline|block)(-(start|end))?\\s*:',
    chrome: 87,
    note: '插件只处理 inset 家族；逻辑 margin/padding 在 Chrome 63 被整条丢弃，间距直接归零。'
  },
  {
    id: 'css-logical-size',
    pattern: '(?<![\\w-])(inline|block)-size\\s*:',
    chrome: 87,
    note: '用 width / height 代替。'
  },
  {
    id: 'css-aspect-ratio',
    pattern: '(?<![\\w-])aspect-ratio\\s*:',
    chrome: 88,
    note: '没有降级；用 padding-top 百分比撑比例。'
  },
  {
    id: 'css-container-query',
    pattern: '@container\\b',
    chrome: 105,
    note: '容器查询整块失效，里面的规则在 Chrome 63 不存在；需要配套 @supports not (container-type: inline-size) 兜底。',
    allowIn: [/^src\/styles\/globals\.css$/]
  },
  {
    id: 'css-color-mix',
    pattern: '(?<![\\w-])color-mix\\(\\s*in\\b',
    chrome: 111,
    note: '解析期无效 → 该声明被丢弃。必须先声明同属性的普通兜底值，或整块放进 @supports (color: color-mix(...))。',
    allowIn: [
      // 只有 @supports 条件里用到，不进任何声明值。
      /^src\/styles\/globals\.css$/,
      // 同属性先声明了 `border: 1px solid currentColor` 兜底。
      /^src\/components\/chat\/ChatTopBar\.vue$/,
      // 整块在 @supports (color: color-mix(in srgb, red, blue)) 里。
      /^src\/components\/layout\/AppShell\.vue$/
    ]
  }
]

/** Blank every character outside `<tag>…</tag>` bodies, preserving offsets. */
function maskOutsideTag(text, tag) {
  let masked = text.replace(/[^\n]/g, ' ')
  const re = new RegExp(`<${tag}\\b[^>]*>([\\s\\S]*?)</${tag}>`, 'g')
  let match
  while ((match = re.exec(text))) {
    const bodyStart = match.index + match[0].indexOf('>') + 1
    const body = text.slice(bodyStart, bodyStart + match[1].length)
    masked = masked.slice(0, bodyStart) + body + masked.slice(bodyStart + body.length)
  }
  return masked
}

/** Blank `/* … *\/` bodies, keeping newlines so line numbers stay correct. */
function stripCssComments(text) {
  return text.replace(/\/\*[\s\S]*?\*\//g, (comment) => comment.replace(/[^\n]/g, ' '))
}

/** Offsets of every line start, for index → line/column. */
function lineStarts(text) {
  const starts = [0]
  for (let i = 0; i < text.length; i += 1) {
    if (text[i] === '\n') starts.push(i + 1)
  }
  return starts
}

function locate(starts, index) {
  let low = 0
  let high = starts.length - 1
  while (low < high) {
    const mid = (low + high + 1) >> 1
    if (starts[mid] <= index) low = mid
    else high = mid - 1
  }
  return { line: low + 1, column: index - starts[low] + 1 }
}

/**
 * Which half of a `.vue` file a rule applies to.
 *
 * Template markup is deliberately not scanned: class names like `gap-2` are
 * Tailwind utilities whose output is already covered by the flex-gap fallback,
 * and matching them here would only produce noise.
 */
export function sectionsFor(file, text) {
  if (file.endsWith('.vue')) {
    return [
      { kind: 'js', text: maskOutsideTag(text, 'script') },
      { kind: 'css', text: stripCssComments(maskOutsideTag(text, 'style')) }
    ]
  }
  if (file.endsWith('.css')) return [{ kind: 'css', text: stripCssComments(text) }]
  return [{ kind: 'js', text }]
}

/**
 * Scan one file's text and return violations.
 *
 * @param {{ file: string, text: string, includeMitigated?: boolean }} input
 * @returns {Array<{ ruleId: string, file: string, line: number, column: number,
 *   chrome: number, mitigation?: string, note?: string, snippet: string }>}
 */
export function scanText({ file, text, includeMitigated = false }) {
  const starts = lineStarts(text)
  const hits = []

  for (const section of sectionsFor(file, text)) {
    const rules = section.kind === 'css' ? CSS_RULES : JS_RULES
    for (const rule of rules) {
      if (rule.mitigation && !includeMitigated) continue
      if (rule.allowIn?.some((allowed) => allowed.test(file))) continue

      const re = new RegExp(rule.pattern, 'g')
      let match
      while ((match = re.exec(section.text))) {
        const { line, column } = locate(starts, match.index)
        const lineText = text.slice(starts[line - 1], starts[line] ?? text.length)
        // A zero-width match would spin forever.
        if (match[0].length === 0) re.lastIndex += 1
        if (lineText.includes(ESCAPE_MARKER)) continue
        hits.push({
          ruleId: rule.id,
          file,
          line,
          column,
          chrome: rule.chrome,
          mitigation: rule.mitigation,
          note: rule.note,
          snippet: lineText.trim().slice(0, 160)
        })
      }
    }
  }

  return hits.sort((a, b) => a.line - b.line || a.column - b.column)
}
