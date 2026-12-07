import { describe, expect, it } from 'vitest'
import postcss from 'postcss'
import legacyCssCompat, { findMissingColorTwins } from './postcss-legacy-compat.mjs'

async function run(css) {
  const result = await postcss([legacyCssCompat()]).process(css, { from: undefined })
  // Canonical spacing: `raws` round-tripping (and inserted siblings) leaves
  // stray blanks before `;`/`}` that do not matter once the build minifies.
  return result.css
    .replace(/\s+/g, ' ')
    .replace(/\s*;\s*/g, '; ')
    .replace(/\s*\{\s*/g, ' { ')
    .replace(/\s*\}\s*/g, ' } ')
    .trim()
}

describe(':is() / :where() expansion', () => {
  it('expands :is() into a plain selector list', async () => {
    const out = await run(':is(.a, .b) svg { color: red }')
    expect(out).toContain('.a svg, .b svg { color: red }')
  })

  it('expands :where() the same way', async () => {
    const out = await run(':where(.x, .y) { color: red }')
    expect(out).toContain('.x, .y { color: red }')
  })

  it('expands nested :is() as a cartesian product', async () => {
    const out = await run(':is(.a, .b) :is(rect, path) { fill: red }')
    expect(out).toContain('.a rect, .a path, .b rect, .b path { fill: red }')
  })

  it('leaves a single-argument :is() as the bare selector', async () => {
    const out = await run(':is(.only) { color: red }')
    expect(out).toContain('.only { color: red }')
  })

  it('does NOT expand :is() nested inside another functional pseudo', async () => {
    // `:not(:is(a, b))` means "neither a nor b"; expanding would mean "not a, or not b".
    const out = await run('.card:not(:is(.a, .b)) { color: red }')
    expect(out).toContain('.card:not(:is(.a, .b)) { color: red }')
    expect(out).not.toContain('.card:not(.a)')
  })

  it('keeps the original rule alongside the legacy clone', async () => {
    const out = await run(':is(.a, .b) { color: red }')
    expect(out).toContain(':is(.a, .b) { color: red }')
    expect(out).toContain('.a, .b { color: red }')
  })

  it('leaves an already-safe selector untouched', async () => {
    const out = await run('.plain > span { color: red }')
    expect(out).toBe('.plain > span { color: red }')
  })
})

describe(':has() isolation', () => {
  it('drops the :has() entry but keeps the rest of the list', async () => {
    const out = await run('.a:has(img), .b { color: red }')
    expect(out).toContain('.b { color: red }')
    // The original rule survives for modern browsers.
    expect(out).toContain('.a:has(img), .b { color: red }')
  })

  it('emits nothing extra when every selector needs :has()', async () => {
    const out = await run('.a:has(img), .b:has(svg) { color: red }')
    expect(out).toBe('.a:has(img), .b:has(svg) { color: red }')
  })

  it('still isolates :focus-visible the way it did before', async () => {
    const out = await run('.btn:focus-visible, .btn:hover { color: red }')
    expect(out).toContain('.btn:hover { color: red }')
  })
})

describe('flex gap fallback', () => {
  it('expands :is() in the generated margin rules', async () => {
    const out = await run(':is(.row, .col) { display: flex; gap: 8px }')
    expect(out).toContain('html.no-flex-gap .row > svg')
    expect(out).toContain('html.no-flex-gap .col > svg')
  })

  it('skips the fallback when the selector needs :has()', async () => {
    const out = await run('.card:has(img) { display: flex; gap: 8px }')
    expect(out).not.toContain('no-flex-gap')
  })
})

describe('logical box shorthands', () => {
  it('replaces `inset` with longhands instead of shadowing it', async () => {
    const out = await run('.a { position: absolute; inset: 0 }')
    expect(out).toContain('top: 0; right: 0; bottom: 0; left: 0')
    expect(out).not.toContain('inset:')
  })

  it('expands the 1–4 value form per the shorthand rules', async () => {
    const out = await run('.a { inset: 1px 2px }')
    expect(out).toContain('top: 1px; right: 2px; bottom: 1px; left: 2px')
  })

  it('expands inset-block / inset-inline', async () => {
    const out = await run('.a { inset-block: 4px } .b { inset-inline: 8px } .c { inset-block-start: 1px }')
    expect(out).toContain('.a { top: 4px; bottom: 4px }')
    expect(out).toContain('.b { left: 8px; right: 8px }')
    expect(out).toContain('.c { top: 1px }')
    expect(out).not.toContain('inset-block')
    expect(out).not.toContain('inset-inline')
  })

  it('leaves function values alone — splitting calc() on spaces is wrong', async () => {
    const out = await run('.a { inset: calc(0px + 1px) }')
    expect(out).toBe('.a { inset: calc(0px + 1px) }')
  })

  it('emits each longhand exactly once', async () => {
    const out = await run('.a { inset: 0 }')
    expect(out.match(/(?<![\w-])top:/g)).toHaveLength(1)
    expect(out.match(/(?<![\w-])left:/g)).toHaveLength(1)
  })

  /**
   * The whole point of replacing instead of shadowing: esbuild's CSS minifier
   * drops `top/right/bottom/left` as redundant when the `inset` shorthand is
   * still in the rule, and merges longhands back into `inset` when its target
   * allows the shorthand. Either way Chrome 63 would end up with a declaration
   * it cannot parse, so the round-trip is asserted end to end.
   */
  it('survives CSS minification at the chrome63 target', async () => {
    const esbuild = await import('esbuild')
    const out = await run('.a { position: absolute; inset: 0 } .b { inset-block: 4px; right: 0 }')
    const minified = await esbuild.transform(out, { loader: 'css', minify: true, target: 'chrome63' })
    expect(minified.code).not.toMatch(/(?<![\w-])inset(-block|-inline)?\s*:/)
    expect(minified.code).toContain('top:0')
    expect(minified.code).toContain('bottom:4px')
  })
})

describe('space-separated hsl() downgrade', () => {
  const tokens = ':root { --background: 240 4% 8%; --foreground: 240 6% 96% }'

  it('mirrors each triplet token as a comma-separated twin in the same rule', async () => {
    const out = await run(tokens)
    expect(out).toContain(':root { --background: 240 4% 8%; --background-c: 240, 4%, 8%; --foreground: 240 6% 96%; --foreground-c: 240, 6%, 96% }')
  })

  it('replaces the modern declaration outright', async () => {
    const out = await run(
      `${tokens} body { background: hsl(var(--background)); color: hsl(var(--foreground)); opacity: 1 }`
    )
    expect(out).toContain('background: hsla(var(--background-c), 1);')
    expect(out).toContain('color: hsla(var(--foreground-c), 1);')
    expect(out).not.toContain('hsl(var(--background))')
    expect(out).not.toContain('hsl(var(--foreground))')
  })

  it('leaves exactly one declaration per colour property', async () => {
    // Cascade order cannot rescue this: `hsl(var(--x))` is valid at parse time
    // and only becomes invalid once `var()` is substituted, and an
    // invalid-at-computed-value-time declaration unsets the property instead of
    // letting an earlier declaration win. A second declaration would therefore
    // erase the one it was meant to back up.
    const out = await run(`${tokens} body { background: hsl(var(--background)) }`)
    expect(out.match(/(?<![\w-])background:/g)).toHaveLength(1)
    expect(out).toContain('body { background: hsla(var(--background-c), 1) }')
  })

  it('passes a slash alpha through as the fourth argument', async () => {
    const out = await run(
      `${tokens} .a { background-color: hsl(var(--background) / var(--tw-bg-opacity, 1)); opacity: 1 }`
    )
    expect(out).toContain('background-color: hsla(var(--background-c), var(--tw-bg-opacity, 1));')
    expect(out).not.toContain('hsl(var(--background) / var(--tw-bg-opacity, 1))')
  })

  it('rewrites numeric and percentage alphas', async () => {
    const out = await run(`${tokens} .a { color: hsl(var(--foreground) / .5) } .b { color: hsl(var(--foreground) / 50%) }`)
    expect(out).toContain('color: hsla(var(--foreground-c), .5) }')
    expect(out).toContain('color: hsla(var(--foreground-c), 0.5) }')
  })

  it('only replaces the colour part of a shorthand', async () => {
    const out = await run(`${tokens} .a { border: 1px solid hsl(var(--background)); opacity: 1 }`)
    expect(out).toContain('border: 1px solid hsla(var(--background-c), 1);')
    expect(out).not.toContain('hsl(var(--background))')
  })

  it('rewrites every colour inside gradients and shadows', async () => {
    const out = await run(
      `${tokens} .a { background-image: linear-gradient(to right, hsl(var(--background)), hsl(var(--foreground) / .5)); box-shadow: 0 0 0 1px hsl(var(--foreground) / .25) }`
    )
    expect(out).toContain(
      'background-image: linear-gradient(to right, hsla(var(--background-c), 1), hsla(var(--foreground-c), .5));'
    )
    expect(out).toContain('box-shadow: 0 0 0 1px hsla(var(--foreground-c), .25) }')
  })

  it('keeps a var() fallback usable by converting it too', async () => {
    const out = await run(`${tokens} .a { color: hsl(var(--background, 240 4% 8%)) }`)
    expect(out).toContain('color: hsla(var(--background-c, 240, 4%, 8%), 1) }')
  })

  it('downgrades custom properties after the modern value, since both survive', async () => {
    // Chrome 63 never validates a custom property, so last-wins is the only
    // order that reaches it — and unlike a real property, both values stay.
    const out = await run(`${tokens} .a { --tw-shadow: 0 8px 28px hsl(var(--foreground) / .18); opacity: 1 }`)
    expect(out).toContain(
      '--tw-shadow: 0 8px 28px hsl(var(--foreground) / .18); --tw-shadow: 0 8px 28px hsla(var(--foreground-c), .18);'
    )
  })

  it('downgrades usages whose token is defined in another stylesheet', async () => {
    // Component `<style>` blocks never contain the `:root` tokens.
    const out = await run('.a { color: hsl(var(--muted)); opacity: 1 }')
    expect(out).toContain('color: hsla(var(--muted-c), 1);')
    expect(out).not.toContain('hsl(var(--muted))')
  })

  it('leaves literal colours and tokens it cannot see alone', async () => {
    const out = await run(
      ':root { --radius: 8px; --tw-bg-opacity: 1 } .a { color: hsl(211 100% 46%); background: hsl(var(--defined-elsewhere)) }'
    )
    expect(out).toContain('color: hsl(211 100% 46%)')
    // Not defined in this stylesheet → assumed to be a theme token from
    // globals.css; the bundle gate is what proves the twin exists.
    expect(out).toContain('background: hsla(var(--defined-elsewhere-c), 1)')
  })

  it('fails the build when the token cannot have a twin', async () => {
    // `--radius` is defined here as `8px`, so `--radius-c` can never exist.
    // Shipping `hsla(var(--radius-c), 1)` would parse and then unset the
    // property — the exact silent failure this guard exists to stop.
    await expect(
      postcss([legacyCssCompat()]).process(
        ':root { --radius: 8px } .a { background: hsl(var(--radius)) }',
        { from: undefined }
      )
    ).rejects.toThrow(/--radius-c` can never exist/)
  })

  it('does not touch an already-legacy hsla() declaration', async () => {
    const out = await run(`${tokens} .a { color: hsla(var(--background-c), 1) }`)
    expect(out).not.toContain('hsla(var(--background-c), 1); color: hsla')
    expect(out.match(/hsla\(/g)).toHaveLength(1)
  })

  it('downgrades the legacy-selector clone as well', async () => {
    const out = await run(`${tokens} :is(.a, .b) { background: hsl(var(--background)) }`)
    expect(out).toContain('.a, .b { background: hsla(var(--background-c), 1) }')
    expect(out).toContain(':is(.a, .b) { background: hsla(var(--background-c), 1) }')
    expect(out).not.toContain('hsl(var(--background))')
  })

  it('tracks light and dark overrides independently', async () => {
    const out = await run(
      ':root { --card: 0 0% 100% } html.dark { --card: 240 4% 11% } body { background: hsl(var(--card)) }'
    )
    expect(out).toContain(':root { --card: 0 0% 100%; --card-c: 0, 0%, 100% }')
    expect(out).toContain('html.dark { --card: 240 4% 11%; --card-c: 240, 4%, 11% }')
  })
})

/**
 * The rewrite points at a `-c` twin it cannot see: usages live in component
 * stylesheets, tokens in `globals.css`. `findMissingColorTwins` is the build
 * gate that closes that loop — a twin that is referenced but never defined is
 * invisible at build time and silently unsets the property at runtime.
 */
describe('colour twin bundle gate', () => {
  it('flags a reference whose twin no stylesheet defines', () => {
    expect(
      findMissingColorTwins([{ name: 'index.css', css: '.a{color:hsla(var(--muted-c),1)}' }])
    ).toEqual([{ token: '--muted-c', name: 'index.css' }])
  })

  it('accepts a twin defined in another stylesheet', () => {
    expect(
      findMissingColorTwins([
        { name: 'index.css', css: ':root{--muted-c: 240, 4%, 42%}' },
        { name: 'MessageList.css', css: '.a{color:hsla(var(--muted-c),1)}' }
      ])
    ).toEqual([])
  })

  it('accepts a reference that carries its own comma-triplet fallback', () => {
    expect(
      findMissingColorTwins([{ name: 'a.css', css: '.a{color:hsla(var(--x-c, 240, 4%, 8%),1)}' }])
    ).toEqual([])
  })

  it('ignores custom properties that only look like twins', () => {
    // Set at runtime (JS) or by utilities — never a `-c` twin.
    expect(
      findMissingColorTwins([
        {
          name: 'a.css',
          css: '.a{width:var(--tool-live-box, 24em);color:var(--tw-shadow-color)}'
        }
      ])
    ).toEqual([])
  })

  it('catches the cross-file rewrite when the token never gets a twin', async () => {
    // `--ghost` is not defined in the component stylesheet, so the rewrite
    // assumes globals.css provides it — and nothing does.
    const component = await run('.a { color: hsl(var(--ghost)) }')
    const globals = await run(':root { --muted: 240 4% 42% }')
    expect(component).toContain('color: hsla(var(--ghost-c), 1)')
    expect(
      findMissingColorTwins([
        { name: 'index.css', css: globals },
        { name: 'Component.css', css: component }
      ])
    ).toEqual([{ token: '--ghost-c', name: 'Component.css' }])
  })

  it('passes for the live-sweep token, both themes', async () => {
    // Regression guard for the sheen: the token is a triplet, so the plugin
    // emits `--tool-live-shimmer-c` in each theme and the gate stays quiet.
    const globals = await run(
      ':root { --tool-live-shimmer: 240 6% 10% } html.dark { --tool-live-shimmer: 240 6% 96% }'
    )
    const sheen = await run('.tool-live-pulse-sheen { color: hsl(var(--tool-live-shimmer)) }')
    expect(sheen).toContain('color: hsla(var(--tool-live-shimmer-c), 1)')
    expect(globals).toContain('--tool-live-shimmer-c: 240, 6%, 10%')
    expect(globals).toContain('--tool-live-shimmer-c: 240, 6%, 96%')
    expect(
      findMissingColorTwins([
        { name: 'index.css', css: globals },
        { name: 'ToolCallRow.css', css: sheen }
      ])
    ).toEqual([])
  })
})
