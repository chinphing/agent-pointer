// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { effect, nextTick } from 'vue'
import {
  recordTurnStatus,
  resetTurnStatusStateForTests,
  turnStatus
} from './turnStatus'

/**
 * The row-level `v-memo` in `MessageList` only repaints when its dependency
 * vector moves, and the stop caption is part of that vector. That requires two
 * things at once: the read must be tracked, and the write must trigger. A plain
 * object records the status and then never repaints — the caption silently
 * never appears.
 */
describe('turnStatus reactivity', () => {
  beforeEach(() => resetTurnStatusStateForTests())

  it('re-runs a tracked reader when a turn is recorded', async () => {
    const seen: Array<string | null> = []
    const stop = effect(() => {
      seen.push(turnStatus('conv-1', 'user-1'))
    })
    expect(seen).toEqual([null])

    recordTurnStatus('conv-1', 'user-1', 'cancelled')
    await nextTick()

    expect(seen).toEqual([null, 'cancelled'])
    stop()
  })

  it('does not wake readers of a different turn', async () => {
    const spy = vi.fn()
    const stop = effect(() => {
      turnStatus('conv-1', 'other-turn')
      spy()
    })
    spy.mockClear()

    recordTurnStatus('conv-1', 'user-1', 'cancelled')
    await nextTick()

    expect(spy).not.toHaveBeenCalled()
    stop()
  })
})
