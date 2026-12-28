// @vitest-environment happy-dom
import { createApp, nextTick, type App } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import RenderPerfHud from './RenderPerfHud.vue'
import {
  PERF_ACTIVITY_LAYOUT_REBUILD,
  PERF_HUD_SHORTCUT_LABEL,
  PERF_HUD_SNAPSHOT_MS,
  beginPerfActivity,
  bump,
  endPerfActivity,
  record,
  recordScrollDistance,
  resetPerf,
  setGauge,
  setRenderPerfEnabled,
  setRenderPerfMemorySampler
} from '../../lib/renderPerf'
import type { MemoryGaugeReading } from '../../lib/memoryProbe'
import { CLIPBOARD_FEEDBACK_MS } from '../../lib/clipboardText'
import { MESSAGE_VIRTUAL_ROW_ESTIMATE } from '../../lib/messageVirtualization'
import { formatStackFrames } from '../../lib/jsonParseProbe'
import {
  EMPTY_RESIDENCY_CHAT,
  RESIDENCY_CACHES,
  type ResidencyChatReading
} from '../../lib/residencyProbe'

let container: HTMLDivElement | null = null
let app: App | null = null
/** Manually driven clock — vitest's `toFake: ['performance']` does not advance it. */
let fakeNowMs = 0

function mountHud(
  props: {
    readGauges?: () => MemoryGaugeReading[]
    readResidency?: () => ResidencyChatReading
  } = {}
): void {
  container = document.createElement('div')
  document.body.appendChild(container)
  app = createApp(RenderPerfHud, props)
  app.mount(container)
}

function hudText(): string {
  return container?.textContent ?? ''
}

/**
 * Manual rAF harness for the tests that need to fire frames. Declared at module
 * scope (like `renderPerf.test.ts`) so TypeScript keeps the nullable type at the
 * use sites instead of narrowing it to the `null` initializer.
 */
let frameCallback: ((ts: number) => void) | null = null

function installManualFrames(): void {
  frameCallback = null
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
    frameCallback = cb as (ts: number) => void
    return 1
  })
  vi.stubGlobal('cancelAnimationFrame', () => {
    frameCallback = null
  })
}

/** Fire the pending frame callback; a no-op when none is scheduled. */
function fireFrame(ts: number): void {
  frameCallback?.(ts)
}

/** `count` snapshot ticks, keeping the manual clock in step with the timer. */
async function advanceTicks(count: number): Promise<void> {
  for (let i = 0; i < count; i++) {
    fakeNowMs += PERF_HUD_SNAPSHOT_MS
    vi.advanceTimersByTime(PERF_HUD_SNAPSHOT_MS)
  }
  await nextTick()
}

/** Four 250 ms ticks = one completed aggregation window, then flush the render. */
async function advanceOneSecond(): Promise<void> {
  await advanceTicks(4)
}

/** The overlay's clickable block. */
function hudElement(): HTMLElement {
  const element = container?.querySelector<HTMLElement>('[data-testid="render-perf-hud"]')
  if (!element) throw new Error('HUD element is not mounted')
  return element
}

/**
 * Let a click's clipboard promise settle and the confirmation render: the handler
 * awaits the clipboard API (and possibly the fallback), so the state change lands a
 * few microtasks after the click, not on the next tick alone.
 */
async function settleCopy(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0)
  await nextTick()
}

/** Own-property override: happy-dom ships a working `navigator.clipboard`. */
function stubClipboard(clipboard: unknown): void {
  Object.defineProperty(navigator, 'clipboard', {
    value: clipboard,
    configurable: true,
    writable: true
  })
}

function stubExecCommand(execCommand: unknown): void {
  Object.defineProperty(document, 'execCommand', {
    value: execCommand,
    configurable: true,
    writable: true
  })
}

beforeEach(() => {
  // The copy confirmation rides a `setTimeout`, the snapshot tick a `setInterval`.
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] })
  fakeNowMs = 0
  vi.spyOn(performance, 'now').mockImplementation(() => fakeNowMs)
  setRenderPerfEnabled(false, { persist: false })
  resetPerf()
})

afterEach(() => {
  app?.unmount()
  app = null
  container?.remove()
  container = null
  setRenderPerfEnabled(false, { persist: false })
  setRenderPerfMemorySampler(null)
  Reflect.deleteProperty(navigator as unknown as Record<string, unknown>, 'clipboard')
  Reflect.deleteProperty(document as unknown as Record<string, unknown>, 'execCommand')
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('RenderPerfHud', () => {
  it('shows frames, rows and per-second counters', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    expect(hudText()).toContain(PERF_HUD_SHORTCUT_LABEL)
    expect(hudText()).toContain('fps')
    expect(hudText()).toContain('sus')
    expect(hudText()).toContain('renders/row')

    bump('render:MessageList')
    bump('render:MessageList')
    bump('mount:SubAgentContentBlock')
    bump('call:toolRunAssistantMessage')
    record('ms:extraScopedForWindow', 4.2)
    setGauge('visibleRows', 4)
    setGauge('scopedRows', 11)
    await advanceOneSecond()

    const text = hudText()
    expect(text).toMatch(/render:MessageList\s+2/)
    expect(text).toMatch(/render:AssistantModelMessage\s+0/)
    expect(text).toMatch(/mount:SubAgentContentBlock\s+1/)
    expect(text).toMatch(/call:toolRunAssistantMessage\s+1/)
    expect(text).toMatch(/ms:extraScopedForWindow\s+4\.2/)
    expect(text).toMatch(/vis rows\s+4/)
    expect(text).toMatch(/scoped\s+11/)
    // 2 renders / 4 visible rows
    expect(text).toMatch(/renders\/row\s+0\.50/)
  })

  it('shows frontend memory rows with current, peak and delta', async () => {
    setRenderPerfEnabled(true, { persist: false })
    let leadMsgs = 10
    mountHud({ readGauges: () => [{ label: 'lead msgs', value: leadMsgs }] })

    // happy-dom exposes no `performance.memory` — the heap row must say so.
    expect(hudText()).toMatch(/mem\s+heap n\/a \/ n\/a\s+pk n\/a\s+Δ n\/a/)
    expect(hudText()).toMatch(/mem\s+nodes \d+\s+pk \d+\s+Δ 0/)
    expect(hudText()).toMatch(/mem\s+lead msgs 10\s+pk 10\s+Δ 0/)

    leadMsgs = 25
    await advanceOneSecond()
    expect(hudText()).toMatch(/mem\s+lead msgs 25\s+pk 25\s+Δ \+15/)
  })

  it('keeps session peaks visible after the per-second counters reset', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()
    setGauge('visibleRows', 4)

    bump('render:MessageList')
    bump('render:MessageList')
    bump('render:MessageList')
    record('ms:extraScopedForWindow', 7)
    await advanceOneSecond()

    expect(hudText()).toMatch(/render:MessageList\s+3\s+pk\s+3/)
    expect(hudText()).toMatch(/ms:extraScopedForWindow\s+7\.0\s+pk\s+7\.0/)
    expect(hudText()).toMatch(/renders\/s\s+3\s+pk\s+3/)
    expect(hudText()).toMatch(/renders\/row\s+0\.75\s+pk\s+0\.75/)

    // A quiet second resets the per-second value but not the peak — this is what
    // makes a screenshot taken after a scroll still readable.
    await advanceOneSecond()
    expect(hudText()).toMatch(/render:MessageList\s+0\s+pk\s+3/)
    expect(hudText()).toMatch(/renders\/s\s+0\s+pk\s+3/)
    expect(hudText()).toMatch(/renders\/row\s+0\.00\s+pk\s+0\.75/)
  })

  it('clears counters and stops refreshing once the HUD is turned off', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    bump('render:MessageList')
    await advanceOneSecond()
    expect(hudText()).toMatch(/render:MessageList\s+1/)

    setRenderPerfEnabled(false, { persist: false })
    await nextTick()
    expect(hudText()).toMatch(/render:MessageList\s+0/)

    // No interval is scheduled while off, so the text freezes.
    const frozen = hudText()
    vi.advanceTimersByTime(PERF_HUD_SNAPSHOT_MS * 4)
    await nextTick()
    expect(hudText()).toBe(frozen)
  })

  it('shows the accumulated scroll distance and the per-1000-px costs', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    expect(hudText()).toContain('per 1k px  n/a (nothing scrolled yet)')

    recordScrollDistance(2500)
    bump('render:MessageList')
    bump('render:MessageList')
    bump('mount:AssistantModelMessage')
    record('ms:measureElement', 10)
    record('ms:scrollPass', 2.5)
    await advanceOneSecond()

    const text = hudText()
    expect(text).toMatch(/scroll\s+2500 px/)
    // 2 renders / 2500 px, 1 mount / 2500 px, 10 ms and 2.5 ms per 2500 px.
    expect(text).toMatch(/per 1k px\s+renders 0\.80\s+mounts 0\.40/)
    expect(text).toMatch(/measure 4\.0ms\s+pass 1\.0ms/)
  })

  it('reads idle for the worst gap and the slowest second when nothing was marked', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    expect(hudText()).toMatch(/worst gap\s+0ms @ idle/)
    expect(hudText()).toMatch(/pass pk\s+0\.0ms @ idle/)
  })

  it('attributes the worst frame gap and the slowest scroll second to an operation', async () => {
    // Manual frame harness: the gap is only detected on a frame callback.
    installManualFrames()

    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    fireFrame(0)
    fireFrame(16)

    // A rebuild that opens and closes inside the 753 ms stall it causes, plus a
    // slow scroll second dominated by that same rebuild.
    fakeNowMs = 100
    beginPerfActivity(PERF_ACTIVITY_LAYOUT_REBUILD)
    fakeNowMs = 160
    endPerfActivity(PERF_ACTIVITY_LAYOUT_REBUILD)
    record('ms:scrollPass', 86)
    fireFrame(16 + 753)

    await advanceOneSecond()

    expect(hudText()).toMatch(/worst gap\s+753ms @ layoutRebuild/)
    expect(hudText()).toMatch(/pass pk\s+86\.0ms @ layoutRebuild/)
  })

  it('shows virtualizer geometry, the row slack beside the marked blank gauge', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    setGauge('virtualTotal', 5000)
    setGauge('virtualScrollHeight', 5400)
    setGauge('virtualFirst', 4)
    setGauge('virtualLast', 19)
    setGauge('virtualMeasured', 128)
    setGauge('virtualBlank', 400)
    setGauge('virtualPullSpacer', 24)
    setGauge('virtualEstimate', MESSAGE_VIRTUAL_ROW_ESTIMATE)
    // The stripe spikes, then passes: the current value is 124, the peak 980.
    setGauge('virtualSlack', 980)
    setGauge('virtualSlack', 124)
    setGauge('virtualOverlap', 0)
    record('ms:scrollPass:read', 3.5)
    record('ms:scrollPass:write', 14.5)
    await advanceOneSecond()

    const text = hudText()
    expect(text).toMatch(/v\.total\s+5000 px/)
    expect(text).toMatch(/v\.scrollH\s+5400 px/)
    expect(text).toMatch(/v\.range\s+4-19/)
    // `v.est` sits right after the measured-row count it is the alternative to.
    expect(text).toMatch(/v\.measured\s+128\s+v\.est\s+180 px/)
    // Both halves of the pass are listed next to the whole-pass total.
    expect(text).toMatch(/ms:scrollPass\s+0\.0/)
    expect(text).toMatch(/ms:scrollPass:read\s+3\.5/)
    expect(text).toMatch(/ms:scrollPass:write\s+14\.5/)
    // `v.pull` sits on the same row, immediately after the gap it decomposes.
    expect(text).toMatch(/v\.blank\*\s+\+400 px\s+v\.pull\s+24 px/)
    // The per-row pair is the headline, each with the peak that outlives it; the
    // box-level gauge is marked as agreeing by construction, with a footnote.
    expect(text).toMatch(/v\.slack\s+124 px\s+pk\s+980 px/)
    expect(text).toMatch(/v\.overlap\s+0 px\s+pk\s+0 px/)
    expect(text).toMatch(/v\.blank agrees by construction/)
  })
})

describe('RenderPerfHud copy to clipboard', () => {
  it('copies the exact rendered text in one click', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()
    bump('render:MessageList')
    record('ms:scrollPass:write', 14.5)
    await advanceOneSecond()

    const writeText = vi.fn(async (_text: string) => {})
    stubClipboard({ writeText })

    // What is on screen at the moment of the click — every row, footnote included.
    const shown = hudText()
    expect(shown).toContain(PERF_HUD_SHORTCUT_LABEL)
    expect(shown).toContain('render:MessageList')
    expect(shown).toContain('ms:scrollPass:write')
    expect(shown).toContain('v.slack')
    expect(shown).toContain('v.blank agrees by construction')

    hudElement().click()
    await settleCopy()

    expect(writeText).toHaveBeenCalledTimes(1)
    expect(writeText).toHaveBeenCalledWith(shown)
    // The confirmation took over the title row; the payload kept the real one.
    expect(hudText()).toContain('copied')
    expect(shown).not.toContain('copied')
  })

  it('falls back to the textarea path when the primary API rejects', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    const writeText = vi.fn(async (_text: string) => {
      throw new Error('Document is not focused')
    })
    stubClipboard({ writeText })
    const execCommand = vi.fn(() => true)
    stubExecCommand(execCommand)

    const shown = hudText()
    hudElement().click()
    await settleCopy()

    expect(writeText).toHaveBeenCalledWith(shown)
    expect(execCommand).toHaveBeenCalledWith('copy')
    // The fallback succeeded, so the confirmation is the success one.
    expect(hudText()).toContain('copied')
  })

  it('shows a failure state instead of doing nothing when both paths fail', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    stubClipboard({
      writeText: async () => {
        throw new Error('denied')
      }
    })
    stubExecCommand(undefined)

    hudElement().click()
    await settleCopy()

    expect(hudText()).toContain('copy failed')
  })

  it('clears the confirmation after a couple of seconds', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()
    stubClipboard({ writeText: vi.fn(async (_text: string) => {}) })

    hudElement().click()
    await settleCopy()
    expect(hudText()).toContain('copied')

    vi.advanceTimersByTime(CLIPBOARD_FEEDBACK_MS)
    await nextTick()

    expect(hudText()).not.toContain('copied')
    // Back to the idle title row, affordance included.
    expect(hudText()).toContain(PERF_HUD_SHORTCUT_LABEL)
    expect(hudText()).toContain('click to copy')
  })

  it('never touches the clipboard on a re-render', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    const writeText = vi.fn(async (_text: string) => {})
    stubClipboard({ writeText })

    // Several snapshot ticks, each re-rendering the whole block.
    await advanceOneSecond()
    await advanceOneSecond()

    expect(writeText).not.toHaveBeenCalled()
  })
})

describe('RenderPerfHud JSON.parse meter rows', () => {
  it('says so while nothing slow has been parsed yet', async () => {
    setRenderPerfEnabled(true, { persist: false })
    mountHud()

    expect(hudText()).toContain('parse calls 0  total 0.0ms  max 0.0ms  chars 0  slow 0')
    expect(hudText()).toContain('parse  (no JSON.parse call since the HUD opened)')
  })

  it('names the parse call site that stalled, as file:line', async () => {
    // Every clock read advances 200 ms, so the parse measured here reads as slow
    // and gets its stack captured. Called before the HUD mounts, so this call is
    // the first slow sample the meter keeps.
    let clock = 0
    vi.mocked(performance.now).mockImplementation(() => (clock += 200))
    setRenderPerfEnabled(true, { persist: false })
    JSON.parse('{"a":1}')

    mountHud()
    await advanceTicks(1)

    const text = hudText()
    expect(text).toMatch(/parse calls \d+  total [\d.]+ms  max [\d.]+ms  chars [\d.km]+  slow \d+/)
    // The row that answers "which JS path parsed this": this very test file.
    // Only the file part is compared against a frame captured here — the
    // stack's shape depends on how the tests run (`src/...` under vite-node, a
    // bundled asset against a build), so no file name is hard-coded.
    const frameFile = (frame: string): string => frame.replace(/:\d+$/, '')
    const ownFile = frameFile(formatStackFrames(new Error().stack)[0] ?? '')
    expect(ownFile).not.toBe('')
    expect(ownFile).toMatch(/\.[^./]+$/)
    const site = /parse #\d+ [\d.]+ms 7 ch\s+(\S+:\d+)/.exec(text)
    expect(site).not.toBeNull()
    expect(frameFile(site?.[1] ?? '')).toBe(ownFile)
    // The meter's own wrapper is never the interesting frame.
    expect(text).not.toContain('jsonParseProbe')
  })
})

describe('RenderPerfHud residency panel', () => {
  it('reports every cache, the retained text and the growth since open', async () => {
    setRenderPerfEnabled(true, { persist: false })
    let reading: ResidencyChatReading = {
      ...EMPTY_RESIDENCY_CHAT,
      leadMessages: 12,
      leadChars: 4_000,
      scopedRows: 3,
      scopedChars: 500,
      scopedSpawns: 1,
      toolBodies: 4,
      asides: 2
    }
    mountHud({ readResidency: () => reading })

    // The first tick takes the baseline.
    await advanceTicks(1)
    const baseline = hudText()

    // Every cache in the registry has its own row, with an entry count.
    for (const cache of RESIDENCY_CACHES) {
      expect(baseline).toMatch(new RegExp(`${cache.label}\\s+\\d+ ent`))
    }
    expect(baseline).toMatch(/cache total\s+\d+ ent/)
    expect(baseline).toMatch(/residency\s+open 0\.0 min/)
    expect(baseline).toMatch(/lead chars\s+4000\s+msgs\s+12/)
    expect(baseline).toMatch(/scoped chars\s+500\s+rows\s+3\s+spawns\s+1/)
    expect(baseline).toMatch(/tool bodies\s+4\s+asides\s+2\s+nodes\s+\d/)
    // No time has passed yet, so there is a delta but no rate to divide by.
    expect(baseline).toMatch(/growth chars\s+0\s+n\/a\/min/)
    expect(baseline).toMatch(/growth caches\s+0\s+n\/a\/min/)

    reading = { ...reading, leadChars: 6_000 }
    // Ticks 2..13: the read at +3000 ms is the first one outside the throttle.
    await advanceTicks(12)

    // +2000 characters over exactly 3 s = +40k/min.
    expect(hudText()).toMatch(/growth chars\s+\+2000\s+\+40\.0k\/min/)
    expect(hudText()).toMatch(/lead chars\s+6000\s+msgs\s+12/)
    // The cache entries and the DOM nodes have their own growth rows.
    expect(hudText()).toMatch(/growth caches\s+0\s+0\/min/)
    expect(hudText()).toMatch(/growth nodes\s+[-+0-9.km]+\s+[-+0-9.km]+\/min/)
  })

  it('does not read the chat counters while the HUD is off', async () => {
    const readResidency = vi.fn(() => EMPTY_RESIDENCY_CHAT)
    mountHud({ readResidency })

    // Unmounted HUD: no probe, so no tick and no read at all.
    await advanceTicks(4)
    expect(readResidency).not.toHaveBeenCalled()

    setRenderPerfEnabled(true, { persist: false })
    await advanceTicks(1)
    expect(readResidency).toHaveBeenCalledTimes(1)
  })
})

describe('RenderPerfHud composer grow path', () => {
  /** `null` = a host with no `CSS.supports` at all. */
  function stubFieldSizingSupport(supported: boolean | null): void {
    vi.stubGlobal('CSS', supported === null ? {} : { supports: () => supported })
  }

  function mountComposerTextarea(marked: boolean): HTMLTextAreaElement {
    const textarea = document.createElement('textarea')
    textarea.className = 'composer-textarea'
    if (marked) textarea.dataset.fieldSizingApplied = '1'
    document.body.appendChild(textarea)
    return textarea
  }

  afterEach(() => {
    for (const el of document.querySelectorAll('textarea.composer-textarea')) el.remove()
  })

  it('names the native path once the composer has written its marker', async () => {
    setRenderPerfEnabled(true, { persist: false })
    stubFieldSizingSupport(true)
    const textarea = mountComposerTextarea(false)
    mountHud()

    // Mounted, engine supports it, but the one-time native write has not run yet:
    // reporting `js fallback` here would name the wrong branch.
    expect(hudText()).toContain('grow  field-sizing yes  composer native pending')

    textarea.dataset.fieldSizingApplied = '1'
    await advanceTicks(1)
    expect(hudText()).toContain('grow  field-sizing yes  composer native')
  })

  it('names the js fallback when the engine refuses field-sizing', async () => {
    setRenderPerfEnabled(true, { persist: false })
    stubFieldSizingSupport(false)
    mountComposerTextarea(false)
    mountHud()

    expect(hudText()).toContain('grow  field-sizing no   composer js fallback')
  })

  it('treats a missing CSS.supports as the fallback, like the composer does', async () => {
    setRenderPerfEnabled(true, { persist: false })
    stubFieldSizingSupport(null)
    mountComposerTextarea(false)
    mountHud()

    expect(hudText()).toContain('grow  field-sizing n/a  composer js fallback')
  })

  it('says there is no composer instead of guessing a path', async () => {
    setRenderPerfEnabled(true, { persist: false })
    stubFieldSizingSupport(true)
    mountHud()

    expect(hudText()).toContain('grow  field-sizing yes  composer n/a (no composer)')
  })
})
