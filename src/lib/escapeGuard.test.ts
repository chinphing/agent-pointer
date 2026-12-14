// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest'

const hoisted = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue(undefined),
  listen: vi.fn(),
  handler: null as (() => void) | null
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: hoisted.invoke,
  isTauri: () => true
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: hoisted.listen
}))

async function loadGuard() {
  vi.resetModules()
  return await import('./escapeGuard')
}

describe('escapeGuard', () => {
  beforeEach(() => {
    hoisted.invoke.mockClear()
    hoisted.listen.mockReset()
    hoisted.handler = null
    hoisted.listen.mockImplementation(async (_event: string, cb: () => void) => {
      hoisted.handler = cb
      return () => {}
    })
  })

  it('arms the native guard and routes the native Esc event to close', async () => {
    const { holdEscape, ESCAPE_GUARD_EVENT } = await loadGuard()
    const close = vi.fn()
    const release = holdEscape(close)
    await Promise.resolve()
    await Promise.resolve()

    expect(hoisted.listen).toHaveBeenCalledWith(ESCAPE_GUARD_EVENT, expect.any(Function))
    expect(hoisted.invoke).toHaveBeenCalledWith('set_escape_guard', { active: true })
    hoisted.handler?.()
    expect(close).toHaveBeenCalledTimes(1)

    release()
    await Promise.resolve()
    expect(hoisted.invoke).toHaveBeenCalledWith('set_escape_guard', { active: false })
  })

  it('keeps the guard armed while another overlay holds it', async () => {
    const { holdEscape } = await loadGuard()
    const first = holdEscape(() => {})
    const secondClose = vi.fn()
    const second = holdEscape(secondClose)
    first()
    await Promise.resolve()

    // First release must not disarm the second holder.
    expect(hoisted.invoke).not.toHaveBeenCalledWith('set_escape_guard', { active: false })
    hoisted.handler?.()
    expect(secondClose).toHaveBeenCalledTimes(1)

    second()
    await Promise.resolve()
    expect(hoisted.invoke).toHaveBeenCalledWith('set_escape_guard', { active: false })
  })
})
