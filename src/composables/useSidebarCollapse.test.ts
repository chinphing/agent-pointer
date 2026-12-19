// @vitest-environment happy-dom

import { beforeEach, describe, expect, it, vi } from 'vitest'

function stubMatchMedia(narrow: boolean) {
  const listeners: Array<(event: { matches: boolean }) => void> = []
  const mql = {
    matches: narrow,
    addEventListener: (_type: string, listener: (event: { matches: boolean }) => void) => {
      listeners.push(listener)
    },
    removeEventListener: () => undefined
  }
  window.matchMedia = vi.fn(() => mql as unknown as MediaQueryList)
  return {
    set(next: boolean) {
      mql.matches = next
      for (const listener of listeners) listener({ matches: next })
    }
  }
}

async function loadComposable() {
  const mod = await import('./useSidebarCollapse')
  return mod.useSidebarCollapse()
}

describe('useSidebarCollapse', () => {
  beforeEach(() => {
    localStorage.clear()
    vi.resetModules()
  })

  it('宽屏默认展开，toggle 落盘', async () => {
    stubMatchMedia(false)
    const { collapsed, toggle } = await loadComposable()
    expect(collapsed.value).toBe(false)
    toggle()
    expect(collapsed.value).toBe(true)
    expect(localStorage.getItem('pointer.sidebar.collapsed')).toBe('1')
  })

  it('窄屏默认收起，手动展开不覆盖宽屏偏好', async () => {
    const media = stubMatchMedia(true)
    const { collapsed, toggle } = await loadComposable()
    expect(collapsed.value).toBe(true)
    toggle()
    expect(collapsed.value).toBe(false)
    expect(localStorage.getItem('pointer.sidebar.collapsed')).toBeNull()
    media.set(false)
    expect(collapsed.value).toBe(false)
  })

  it('窗口缩到窄屏时自动收起，拉宽后恢复用户偏好', async () => {
    const media = stubMatchMedia(false)
    const { collapsed } = await loadComposable()
    expect(collapsed.value).toBe(false)
    media.set(true)
    expect(collapsed.value).toBe(true)
    media.set(false)
    expect(collapsed.value).toBe(false)
  })
})
