/**
 * Chrome 63/66 CSS compatibility layer.
 *
 * The app targets `chrome >= 63`, but several authoring conveniences only
 * landed much later. Three classes of failure matter:
 *
 *   1. A selector list with ONE unsupported selector invalidates the whole
 *      rule. `:focus-visible` (Chrome 86+) usually shares a list with `:hover`,
 *      so old browsers lose the hover styling too.
 *   2. Unknown declarations are dropped, so logical shorthands such as
 *      `inset-block` (Chrome 87+) silently lose their positioning.
 *   3. Space-separated `hsl()` (Chrome 65+) invalidates every declaration built
 *      from the theme tokens, which left the whole app on the UA canvas.
 *
 * This plugin rewrites all three into forms every supported browser
 * understands. Modern browsers get the same computed result, so nothing changes
 * there.
 */
const LEGACY_FLAG = 'pointerLegacyCompat'

/** Split a selector list on top-level commas only. */
function splitSelectorList(selector) {
  const out = []
  let depth = 0
  let buf = ''
  for (const ch of selector) {
    if (ch === '(' || ch === '[') depth += 1
    else if (ch === ')' || ch === ']') depth = Math.max(0, depth - 1)
    if (ch === ',' && depth === 0) {
      if (buf.trim()) out.push(buf.trim())
      buf = ''
      continue
    }
    buf += ch
  }
  if (buf.trim()) out.push(buf.trim())
  return out
}

/**
 * Selector features with **no legacy equivalent** — they cannot be rewritten,
 * only isolated. A selector list is invalid as a whole when one entry uses an
 * unknown feature, so these have to be pulled out of the list or they take the
 * whole rule down with them.
 *
 * `:focus-visible` is Chrome 86+, `:has()` is 105+.
 */
const UNEMULATABLE = [':focus-visible', ':has(']

/** Upper bound on how many selectors one rule may expand into. */
const MAX_EXPANDED_SELECTORS = 32

/**
 * Locate the first `:is(` / `:where(` that is **not** nested inside another
 * functional pseudo. Nesting matters: expanding `:not(:is(a, b))` into
 * `:not(a)` / `:not(b)` would turn a conjunction into a disjunction.
 */
function findFunctionalPseudo(selector, names) {
  let depth = 0
  for (let i = 0; i < selector.length; i += 1) {
    const ch = selector[i]
    if (ch === '(' || ch === '[') {
      depth += 1
      continue
    }
    if (ch === ')' || ch === ']') {
      depth = Math.max(0, depth - 1)
      continue
    }
    if (depth !== 0) continue
    for (const name of names) {
      if (!selector.startsWith(name, i)) continue
      let close = i + name.length - 1
      let inner = 0
      for (; close < selector.length; close += 1) {
        if (selector[close] === '(') inner += 1
        else if (selector[close] === ')') {
          inner -= 1
          if (inner === 0) break
        }
      }
      if (close >= selector.length) return null
      return { start: i, end: close + 1, args: selector.slice(i + name.length, close) }
    }
  }
  return null
}

/**
 * `:is(a, b) x` -> `a x, b x`. `:where()` gets the same treatment.
 *
 * Specificity caveat: `:where()` is zero-specificity, so expanding it to plain
 * selectors raises the weight of these rules on every browser. That is a
 * deliberate trade — the alternative is Chrome 63 dropping the rule entirely.
 *
 * Returns `null` when the selector would blow past the budget; the caller then
 * leaves the rule alone instead of emitting something enormous.
 */
function expandIsWhere(selector) {
  const out = []
  const stack = [selector]
  while (stack.length) {
    const current = stack.pop()
    const found = findFunctionalPseudo(current, [':is(', ':where('])
    if (!found) {
      out.push(current)
      continue
    }
    const alternatives = splitSelectorList(found.args)
    if (!alternatives.length) {
      out.push(current)
      continue
    }
    const head = current.slice(0, found.start)
    const tail = current.slice(found.end)
    if (out.length + stack.length + alternatives.length > MAX_EXPANDED_SELECTORS) return null
    // Push in reverse so popping yields the source order.
    for (let i = alternatives.length - 1; i >= 0; i -= 1) {
      stack.push(`${head}${alternatives[i]}${tail}`)
    }
  }
  return out
}

/**
 * The Chrome-63-safe form of a selector, or `null` when it is already safe.
 *
 * Two steps, in this order:
 *   1. drop entries using a feature we cannot emulate (`:has()`, `:focus-visible`)
 *      — but only when other entries survive, otherwise there is nothing to save;
 *   2. expand `:is()` / `:where()` on the survivors.
 */
function legacySelector(selector) {
  const parts = splitSelectorList(selector)
  const clean = parts.filter((part) => !UNEMULATABLE.some((marker) => part.includes(marker)))
  if (!clean.length) return null
  const expanded = []
  for (const part of clean) {
    const variants = expandIsWhere(part)
    if (!variants) return null
    expanded.push(...variants)
  }
  const out = expanded.join(', ')
  return out === selector ? null : out
}

/** `inset: <1..4 values>` -> top/right/bottom/left, per the CSS shorthand rules. */
function insetBox(value) {
  const parts = value.trim().split(/\s+/)
  if (!parts.length || parts.length > 4) return null
  const [a, b = a, c = a, d = b] = parts
  return [
    ['top', a],
    ['right', b],
    ['bottom', c],
    ['left', d]
  ]
}

/**
 * Chrome 63 has no space-separated `hsl()`: `hsl(240 4% 8%)` **and**
 * `hsl(240 4% 8% / 0.5)` are both invalid there, so every declaration built
 * from the theme tokens (`--background: 240 4% 8%` +
 * `hsl(var(--background))`) ends up invalid — the app falls back to the UA
 * canvas (white) and black text.
 *
 * Both forms are downgraded at build time, derived from the tokens themselves:
 *
 *   1. each space-separated triplet token gets a comma-separated twin in the
 *      same rule (`--background-c: 240, 4%, 8%`), so `light`/`dark` keep
 *      overriding both halves together;
 *   2. every declaration using such a token is rewritten **in place** to
 *      `hsla(var(--x-c), a)` — `hsl(var(--x))` becomes `hsla(var(--x-c), 1)`,
 *      and a slash alpha is passed through as the fourth argument (four-argument
 *      `hsl()` is not supported either).
 *
 * Why replace instead of appending a fallback: `hsl(var(--x))` parses fine in
 * Chrome 63 (the `var()` hides the syntax), then substitutes to
 * `hsl(240 4% 8%)`, which is *invalid at computed-value time*. That does not
 * rewind the cascade to an earlier declaration — it turns the property into
 * `unset`. A "legacy first, modern after" pair therefore erases itself on the
 * very browser it targets; only a single, always-valid declaration can win.
 * Modern browsers compute the same colour from `hsla(h, s%, l%, 1)`.
 *
 * Custom properties are the exception: they are never validated, so both values
 * survive and the legacy one has to come **after** to win the cascade.
 */
const HSL_TRIPLET = /^(-?[\d.]+)(?:deg)?\s+([\d.]+%)\s+([\d.]+%)\s*$/

/** `240 4% 8%` -> `240, 4%, 8%`; `null` when the value is not a triplet. */
function commaTriplet(value) {
  const match = HSL_TRIPLET.exec(value.trim())
  return match ? `${match[1]}, ${match[2]}, ${match[3]}` : null
}

/** Index of the first `/` outside any function call, or `-1`. */
function topLevelSlash(body) {
  let depth = 0
  for (let i = 0; i < body.length; i += 1) {
    const ch = body[i]
    if (ch === '(') depth += 1
    else if (ch === ')') depth = Math.max(0, depth - 1)
    else if (ch === '/' && depth === 0) return i
  }
  return -1
}

/** Index of the `)` closing the `(` at `open`, or `-1`. */
function matchingParen(value, open) {
  let depth = 0
  for (let i = open; i < value.length; i += 1) {
    if (value[i] === '(') depth += 1
    else if (value[i] === ')') {
      depth -= 1
      if (depth === 0) return i
    }
  }
  return -1
}

/** `var(--x)` / `var(--x, <fallback>)`, capturing the name and the fallback. */
const HSL_TOKEN_REF = /^var\(\s*(--[\w-]+)\s*(?:,([\s\S]*))?\)$/

/** `hsla()` fourth argument: `/ 50%` has to become `0.5` for Chrome 63. */
function legacyAlpha(raw) {
  const alpha = raw.trim()
  if (!alpha) return '1'
  const percent = /^([\d.]+)%$/.exec(alpha)
  return percent ? String(Number(percent[1]) / 100) : alpha
}

/**
 * The Chrome-63-safe form of a declaration value, or `null` when it holds no
 * token-based colour. Every `hsl(var(--x)[ / alpha])` is rewritten in place, so
 * shorthands (`border`, `outline`), gradients and shadows keep their other
 * parts untouched.
 *
 * `tokenKind` answers one question per token: can a `-c` twin exist for it?
 *
 *   `'colour'`  — defined **here** as a space-separated triplet, so the twin
 *                 above is emitted next to it. Safe to point at.
 *   `'other'`   — defined here as something else (`8px`, `inherit`, a colour
 *                 function). No twin can ever exist, and `hsl()` around a
 *                 non-colour token is dead CSS in every browser: `onInvalid`
 *                 aborts the build instead of shipping it.
 *   `'unknown'` — not defined here. The theme tokens live in `globals.css`
 *                 while most usages sit in another stylesheet (an SFC `<style>`
 *                 block), so an unknown name is assumed to be a colour token;
 *                 the bundle-wide gate (`findMissingColorTwins`) is what proves
 *                 the twin really exists.
 *
 * The `'unknown'` case is why the rewrite is not self-verifying: a wrong guess
 * produces `hsla(var(--x-c), 1)` with `--x-c` undefined, which parses fine and
 * then unsets the property at computed-value time — no error, no warning, the
 * colour just disappears.
 */
function legacyColorValue(value, tokenKind, onInvalidToken) {
  const lower = value.toLowerCase()
  let out = ''
  let cursor = 0
  let changed = false
  while (cursor < value.length) {
    const start = lower.indexOf('hsl(', cursor)
    if (start === -1) break
    // `hsla(` cannot match here; also skip anything glued to an identifier,
    // e.g. a custom `xhsl(`.
    if (start > 0 && /[\w-]/.test(value[start - 1])) {
      out += value.slice(cursor, start + 4)
      cursor = start + 4
      continue
    }
    const close = matchingParen(value, start + 3)
    if (close === -1) break
    const body = value.slice(start + 4, close)
    const slash = topLevelSlash(body)
    const ref = HSL_TOKEN_REF.exec((slash === -1 ? body : body.slice(0, slash)).trim())
    if (ref) {
      if (tokenKind(ref[1]) === 'other') onInvalidToken(ref[1])
      const fallback = ref[2] === undefined ? null : commaTriplet(ref[2])
      if (ref[2] === undefined || fallback) {
        const token = fallback ? `var(${ref[1]}-c, ${fallback})` : `var(${ref[1]}-c)`
        out += `${value.slice(cursor, start)}hsla(${token}, ${legacyAlpha(slash === -1 ? '' : body.slice(slash + 1))})`
        cursor = close + 1
        changed = true
        continue
      }
    }
    out += value.slice(cursor, close + 1)
    cursor = close + 1
  }
  return changed ? out + value.slice(cursor) : null
}

/**
 * Two passes over the finished stylesheet: mirror the colour tokens first, then
 * rewrite the colours. Runs as `OnceExit` because the selector clones created by
 * this plugin need the same treatment.
 */
function emitLegacyColorTokens(root) {
  const colourTokens = new Set()
  /** Tokens this stylesheet defines as something other than a triplet: name -> value. */
  const otherTokens = new Map()
  root.walkDecls((decl) => {
    if (!decl.prop.startsWith('--')) return
    const twin = commaTriplet(decl.value)
    if (!twin) {
      otherTokens.set(decl.prop, decl.value.trim())
      return
    }
    colourTokens.add(decl.prop)
    const clone = decl.clone({ prop: `${decl.prop}-c`, value: twin })
    clone.raws[LEGACY_FLAG] = true
    decl.parent.insertAfter(decl, clone)
  })
  // Three outcomes, because guessing wrong is silent at runtime — see the
  // `tokenKind` contract on `legacyColorValue`.
  const tokenKind = (name) =>
    colourTokens.has(name) ? 'colour' : otherTokens.has(name) ? 'other' : 'unknown'

  root.walkDecls((decl) => {
    if (decl.raws[LEGACY_FLAG]) return
    if (!/hsl\(/i.test(decl.value)) return
    const legacy = legacyColorValue(decl.value, tokenKind, (token) => {
      // Defined here, but not as a triplet: no twin can exist, so the rewritten
      // declaration would be dropped by the very browser this layer targets.
      // Failing the build beats shipping a colour that silently disappears.
      throw decl.error(
        `hsl(var(${token})) cannot be downgraded: ${token} is defined here as ` +
          `\`${otherTokens.get(token)}\`, not a space-separated HSL triplet, so ` +
          `\`${token}-c\` can never exist and Chrome 63 would drop this declaration ` +
          'at computed-value time. Define the token as `<h> <s>% <l>%` or drop the ' +
          'hsl() wrapper.'
      )
    })
    if (!legacy) return
    if (!decl.prop.startsWith('--')) {
      // One declaration only. `hsl(var(--x))` survives parsing here and only
      // becomes invalid once `var()` is substituted, which unsets the property
      // instead of falling back to an earlier declaration — so a second
      // "modern" sibling would delete the colour it was meant to protect.
      decl.value = legacy
      return
    }
    const clone = decl.clone({ value: legacy })
    clone.raws[LEGACY_FLAG] = true
    decl.parent.insertAfter(decl, clone)
  })
}

/** `--x-c: …` — the twin a rewrite is allowed to point at. */
const COLOR_TWIN_DEF = /(--[\w-]+-c)(?![\w-])\s*:/g

/** `var(--x-c)` / `var(--x-c, …)`, capturing the name and whether a fallback follows. */
const COLOR_TWIN_USE = /var\(\s*(--[\w-]+-c)(?![\w-])\s*(,?)/g

/**
 * Bundle-wide proof that every `var(--x-c)` the rewrite produced has a twin.
 *
 * The rewrite cannot verify itself: a usage and its token routinely live in
 * different stylesheets (component `<style>` blocks never define the theme
 * tokens), so `hsl(var(--x))` is rewritten on the assumption that `globals.css`
 * emits the twin. If that assumption is wrong — a token added without being a
 * triplet, a typo, a token removed from the theme — the result is
 * `hsla(var(--x-c), 1)` with `--x-c` undefined: valid at parse time, invalid at
 * computed-value time, so the property is dropped and the colour silently
 * disappears. No build error, no console warning.
 *
 * @param {Array<{ name: string, css: string }>} stylesheets every emitted stylesheet
 * @returns {Array<{ token: string, name: string }>} usages with no definition anywhere
 */
export function findMissingColorTwins(stylesheets) {
  const defined = new Set()
  const uses = []
  for (const { name, css } of stylesheets) {
    for (const match of css.matchAll(COLOR_TWIN_DEF)) defined.add(match[1])
    for (const match of css.matchAll(COLOR_TWIN_USE)) {
      // `var(--x-c, <comma triplet>)` stays valid without the twin: the
      // fallback is a complete colour on its own.
      if (match[2] === ',') continue
      uses.push({ token: match[1], name })
    }
  }
  return uses.filter((use) => !defined.has(use.token))
}

/**
 * Chrome < 84 has no flex `gap`. Utility classes written straight into a
 * template are covered by the `[class~='gap-N']` rules in globals.css, but
 * component classes receive their layout through `@apply` — the element carries
 * no `gap-*` token, so those rules never match (this is what left `New task`,
 * the project rows and the composer pickers cramped).
 *
 * Derive the fallback from the final CSS instead: any rule that sets both a
 * flex display and a `gap` gets a sibling rule that spaces children with
 * margins. Grid containers are skipped — `gap` already works there in 66.
 */
function emitFlexGapFallback(rule) {
  if (!rule.selector) return
  let display = ''
  let gap = ''
  let direction = ''
  rule.walkDecls((decl) => {
    if (decl.prop === 'display') display = decl.value.trim()
    else if (decl.prop === 'gap') gap = decl.value.trim()
    else if (decl.prop === 'flex-direction') direction = decl.value.trim()
  })
  if (!/^(inline-)?flex$/.test(display) || !gap) return
  const parts = gap.split(/\s+/).filter(Boolean)
  if (!parts.length) return
  const isColumn = direction.startsWith('column')
  // Row flex spaces children horizontally (column-gap); column flex vertically.
  const value = isColumn ? parts[0] : (parts[1] ?? parts[0])
  if (!value || /^0[a-z%]*$/.test(value)) return

  const base = []
  for (const part of splitSelectorList(rule.selector)) {
    // A `:has()` / `:focus-visible` entry cannot be emulated; a margin fallback
    // built on it would be invalid in the very browsers this targets.
    if (UNEMULATABLE.some((marker) => part.includes(marker))) continue
    const variants = expandIsWhere(part)
    if (!variants) return
    base.push(...variants)
  }
  if (!base.length) return
  const prop = isColumn ? 'margin-top' : 'margin-left'
  const iconProp = isColumn ? 'margin-bottom' : 'margin-right'

  // Three rules instead of one: an icon followed by a *bare text node* is not
  // reachable by `> * + *` (text nodes are not elements), so icons also get a
  // trailing margin. The sibling rule then skips icon-adjacent nodes so nothing
  // is spaced twice.
  const variants = [
    { selector: base.map((s) => `html.no-flex-gap ${s} > svg`).join(', '), prop: iconProp },
    {
      selector: base.map((s) => `html.no-flex-gap ${s} > :not(svg) + *:not(svg)`).join(', '),
      prop
    },
    { selector: base.map((s) => `html.no-flex-gap ${s} > * + svg`).join(', '), prop }
  ]

  let anchor = rule
  for (const variant of variants) {
    const fallback = rule.clone({ selector: variant.selector, nodes: [] })
    fallback.raws[LEGACY_FLAG] = true
    fallback.append({ prop: variant.prop, value })
    rule.parent.insertAfter(anchor, fallback)
    anchor = fallback
  }
}

export default function legacyCssCompat() {
  return {
    postcssPlugin: 'pointer-legacy-css-compat',

    Rule(rule) {
      if (rule.raws[LEGACY_FLAG]) return
      if (rule.selector) {
        const legacy = legacySelector(rule.selector)
        if (legacy) {
          const clone = rule.clone({ selector: legacy })
          clone.raws[LEGACY_FLAG] = true
          rule.parent.insertBefore(rule, clone)
        }
      }
      emitFlexGapFallback(rule)
    },

    /**
     * Logical-box shorthands (`inset`, `inset-block`, …) are **replaced** by
     * their longhands rather than shadowed by a legacy clone placed before
     * them.
     *
     * Emitting both does not survive minification: esbuild treats
     * `top/right/bottom/left` as redundant when the `inset` shorthand follows
     * them in the same rule and drops the longhands — leaving the shorthand as
     * the only declaration, which Chrome 63 throws away. The computed value of
     * the longhands is identical on every browser, so removing the shorthand
     * costs nothing and keeps the fallback in the bundle. `build.cssTarget`
     * in `vite.config.ts` covers the other half: without it the minifier would
     * merge the longhands straight back into `inset`.
     */
    Declaration(decl) {
      if (decl.raws[LEGACY_FLAG]) return
      let pairs = null
      switch (decl.prop) {
        case 'inset':
          // Skip values with functions: splitting `calc()` on spaces is wrong.
          if (decl.value.includes('(')) return
          pairs = insetBox(decl.value)
          break
        case 'inset-block':
          pairs = [['top', decl.value], ['bottom', decl.value]]
          break
        case 'inset-inline':
          pairs = [['left', decl.value], ['right', decl.value]]
          break
        case 'inset-block-start':
          pairs = [['top', decl.value]]
          break
        case 'inset-block-end':
          pairs = [['bottom', decl.value]]
          break
        case 'inset-inline-start':
          pairs = [['left', decl.value]]
          break
        case 'inset-inline-end':
          pairs = [['right', decl.value]]
          break
        default:
          return
      }
      if (!pairs) return
      for (const [prop, value] of pairs) {
        const clone = decl.clone({ prop, value })
        clone.raws[LEGACY_FLAG] = true
        decl.parent.insertBefore(decl, clone)
      }
      // The shorthand itself goes: keeping it lets the minifier delete the
      // longhands above as redundant, which is exactly the declaration Chrome
      // 63 cannot parse.
      decl.remove()
    },

    // Last thing to run: the tree is final, selector clones included.
    OnceExit(root) {
      emitLegacyColorTokens(root)
    }
  }
}

legacyCssCompat.postcss = true
