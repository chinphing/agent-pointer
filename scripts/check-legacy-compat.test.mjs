import { mkdtemp, mkdir, rm, writeFile, readFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { afterAll, beforeAll, describe, expect, it } from 'vitest'
import { runScan } from './check-legacy-compat.mjs'
import { CHROME_FLOOR, scanText } from './lib/legacy-compat-rules.mjs'

const repoRoot = path.resolve(import.meta.dirname, '..')

describe('Chrome 63 gate — the repo as it stands', () => {
  it('has no unmitigated incompatibility in src/', async () => {
    const { violations, scanned } = await runScan(repoRoot)
    // A failure here is the gate doing its job: print the hits, do not relax it.
    expect(violations.map((hit) => `${hit.file}:${hit.line} ${hit.ruleId}`)).toEqual([])
    expect(scanned).toBeGreaterThan(100)
  })

  it('locks the CSS minifier to the same target as the syntax downlevel', async () => {
    // Without `cssTarget` esbuild's CSS minifier merges `top/right/bottom/left`
    // straight back into `inset` (Chrome 87+), undoing the postcss downgrade.
    const config = await readFile(path.join(repoRoot, 'vite.config.ts'), 'utf8')
    expect(config).toMatch(/cssTarget:\s*'chrome63'/)
    expect(config).toMatch(/modernTargets:\s*\['chrome >= 63'\]/)
  })
})

describe('Chrome 63 gate — JS rules', () => {
  const scan = (text, file = 'src/lib/thing.ts') => scanText({ file, text })

  it('fails an API that nothing polyfills', () => {
    const hits = scan("const fmt = new Intl.RelativeTimeFormat('zh-CN')")
    expect(hits).toHaveLength(1)
    expect(hits[0].ruleId).toBe('intl-format')
    expect(hits[0].chrome).toBe(71)
  })

  it('fails WeakRef, toggleAttribute, AbortSignal.timeout and URL.canParse', () => {
    const hits = scan(
      [
        'const ref = new WeakRef(node)',
        'el.toggleAttribute("hidden", true)',
        'const signal = AbortSignal.timeout(1000)',
        'if (URL.canParse(x)) {}'
      ].join('\n')
    )
    expect(hits.map((hit) => hit.ruleId).sort()).toEqual([
      'abort-signal-static',
      'toggle-attribute',
      'url-can-parse',
      'weak-ref'
    ])
  })

  it('does not fail APIs core-js covers, but keeps them in the inventory', () => {
    const text = 'const v = [1, 2].at(0)\nObject.hasOwn(o, "k")\nconst s = x.replaceAll("a", "b")'
    expect(scan(text)).toEqual([])
    const inventory = scanText({ file: 'src/lib/thing.ts', text, includeMitigated: true })
    expect(inventory.map((hit) => hit.ruleId).sort()).toEqual([
      'array-at',
      'object-has-own',
      'string-replace-all'
    ])
    expect(inventory.every((hit) => hit.mitigation === 'core-js')).toBe(true)
  })

  it('honours allowIn for the clipboard wrapper', () => {
    const text = 'await navigator.clipboard.writeText(v)'
    expect(scan(text, 'src/lib/clipboardText.ts')).toEqual([])
    expect(scan(text, 'src/components/other.ts')).toHaveLength(1)
  })

  it('reports the real line and column', () => {
    const hits = scan(['// header', 'const a = 1', 'const r = new WeakRef(a)'].join('\n'))
    // `WeakRef` starts at column 15 of line 3 — not at the `new` that precedes it.
    expect(hits[0]).toMatchObject({ line: 3, column: 15 })
  })
})

describe('Chrome 63 gate — CSS rules', () => {
  /**
   * `.vue` files are scanned only inside `<style>`, so bare CSS is wrapped here
   * the way a real component would carry it.
   */
  const scanCss = (text, file = 'src/components/Thing.vue') => {
    const body =
      file.endsWith('.vue') && !text.includes('<style')
        ? `<style scoped>\n${text}\n</style>`
        : text
    return scanText({ file, text: body })
  }

  it('fails logical margin/padding, logical sizes and aspect-ratio', () => {
    const hits = scanCss(
      ['<style scoped>', '.a { padding-inline: 4px }', '.b { margin-block-start: 2px }', '.c { inline-size: 10px }', '.d { aspect-ratio: 16 / 9 }', '</style>'].join('\n')
    )
    expect(hits.map((hit) => hit.ruleId)).toEqual([
      'css-logical-box',
      'css-logical-box',
      'css-logical-size',
      'css-aspect-ratio'
    ])
  })

  it('does not fail what the postcss plugin downgrades', () => {
    const text = [
      '<style scoped>',
      '.a { inset-block: 0 }',
      '.b:is(.x, .y) { color: hsl(var(--foreground) / .5) }',
      '.c { display: flex; gap: 8px }',
      '</style>'
    ].join('\n')
    expect(scanCss(text)).toEqual([])
    const inventory = scanText({ file: 'src/components/Thing.vue', text, includeMitigated: true })
    expect(new Set(inventory.map((hit) => hit.ruleId))).toEqual(
      new Set(['css-inset-shorthand', 'css-is-where', 'css-space-hsl', 'css-flex-gap'])
    )
  })

  it('ignores rules that only look like CSS because they sit in the template', () => {
    const text = [
      '<template>',
      '  <div class="flex gap-2 inset-0" style="padding-inline: 4px" />',
      '</template>',
      '<style scoped>',
      '.a { color: red }',
      '</style>'
    ].join('\n')
    expect(scanCss(text)).toEqual([])
  })

  it('ignores commented-out rules', () => {
    const text = ['<style scoped>', '/* .a { padding-inline: 4px } */', '.a { color: red }', '</style>'].join('\n')
    expect(scanCss(text)).toEqual([])
  })

  it('allows @container only in globals.css, where @supports covers it', () => {
    const text = '@container chat (min-width: 720px) { .a { color: red } }'
    expect(scanCss(text, 'src/styles/globals.css')).toEqual([])
    expect(scanCss(text, 'src/components/Thing.vue')).toHaveLength(1)
  })

  it('allows color-mix only where a fallback or @supports guard exists', () => {
    const text = '.a { color: color-mix(in srgb, red, blue) }'
    expect(scanCss(text, 'src/components/Thing.vue')).toHaveLength(1)
    expect(scanCss(text, 'src/components/chat/ChatTopBar.vue')).toEqual([])
  })

  it('keeps accepted degradations out of the failure list', () => {
    const text = '.a { backdrop-filter: blur(4px); text-wrap: balance; height: 100dvh }'
    expect(scanCss(text)).toEqual([])
    const inventory = scanText({ file: 'src/components/Thing.vue', text, includeMitigated: true })
    expect(inventory.every((hit) => hit.mitigation === 'accepted')).toBe(true)
  })
})

describe('Chrome 63 gate — escape hatch', () => {
  it('silences a line carrying the marker', () => {
    const text = 'const re = /Intl.RelativeTimeFormat/ // legacy-compat-ok: matching a string, not calling it'
    expect(scanText({ file: 'src/lib/thing.ts', text })).toEqual([])
  })
})

describe('Chrome 63 gate — the CLI fails on a dirty tree', () => {
  let dirtyRoot

  beforeAll(async () => {
    dirtyRoot = await mkdtemp(path.join(tmpdir(), 'pointer-legacy-'))
    await mkdir(path.join(dirtyRoot, 'src', 'components'), { recursive: true })
    await writeFile(
      path.join(dirtyRoot, 'src', 'components', 'Bad.vue'),
      ['<script setup lang="ts">', 'const r = new WeakRef(null)', '</script>', '<style scoped>', '.a { padding-inline: 2px }', '</style>'].join('\n')
    )
    // Test files never run in the browser and must not trip the gate.
    await writeFile(path.join(dirtyRoot, 'src', 'components', 'Bad.test.ts'), 'const r = new WeakRef(null)\n')
  })

  afterAll(async () => {
    await rm(dirtyRoot, { recursive: true, force: true })
  })

  it('reports the real breakages and skips test files', async () => {
    const { violations, scanned } = await runScan(dirtyRoot)
    expect(scanned).toBe(1)
    expect(violations.map((hit) => hit.ruleId).sort()).toEqual(['css-logical-box', 'weak-ref'])
    expect(violations.every((hit) => hit.chrome >= CHROME_FLOOR)).toBe(true)
  })
})
