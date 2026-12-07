// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../../i18n'
import { applyUiLocale } from '../../../lib/uiLocale'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'
import ChatMessageMediaGallery from './ChatMessageMediaGallery.vue'

const hoisted = vi.hoisted(() => ({
  chatState: { currentId: 'c1' as string | null, showUiToast: vi.fn() },
  /** 桌面端（Tauri）还是网页端；动作组按它选「打开」还是「下载」。 */
  tauri: true,
  getChatMediaLocalPath: vi.fn(async (_rel: string, _conv?: string | null) => {
    throw new Error('沙箱里的媒体没有本机文件地址')
  }),
  writeClipboardText: vi.fn(async (_text: string) => true),
  revealInFinder: vi.fn(async (..._args: unknown[]) => {}),
  openPathWithDefaultApp: vi.fn(async (..._args: unknown[]) => {}),
  openChatMedia: vi.fn(async (..._args: unknown[]) => {}),
  downloadChatMedia: vi.fn(async (..._args: unknown[]) => {}),
  downloadChatMediaRef: vi.fn(async (..._args: unknown[]) => {})
}))

vi.mock('../../../stores/chat', () => ({
  useChatStore: () => hoisted.chatState
}))

vi.mock('../../../lib/runtime', () => ({ isTauriRuntime: () => hoisted.tauri }))

vi.mock('../../../lib/tauri', () => ({
  getChatMediaLocalPath: (rel: string, conv?: string | null) =>
    hoisted.getChatMediaLocalPath(rel, conv)
}))

vi.mock('../../../lib/clipboardText', () => ({
  writeClipboardText: (text: string) => hoisted.writeClipboardText(text)
}))

// 预览 / 弹窗都走 API：预览失败即可（这里只关心动作），不拉真实 IPC。
vi.mock('../../../lib/api', () => ({
  previewChatMedia: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  previewMediaRef: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  revealInFinder: (...args: unknown[]) => hoisted.revealInFinder(...args),
  openPathWithDefaultApp: (...args: unknown[]) => hoisted.openPathWithDefaultApp(...args),
  openChatMedia: (...args: unknown[]) => hoisted.openChatMedia(...args),
  downloadChatMedia: (...args: unknown[]) => hoisted.downloadChatMedia(...args),
  downloadChatMediaRef: (...args: unknown[]) => hoisted.downloadChatMediaRef(...args)
}))

const mountedApps: Array<ReturnType<typeof createApp>> = []

function attachment(overrides: Partial<RenderableAttachment>): RenderableAttachment {
  return {
    id: 'a1',
    kind: 'image',
    fileName: 'a.png',
    mimeType: 'image/png',
    ...overrides
  }
}

const HOST_PATH = '/Users/me/a.png'

const KINDS: Array<Pick<RenderableAttachment, 'kind' | 'fileName' | 'mimeType'>> = [
  { kind: 'image', fileName: 'a.png', mimeType: 'image/png' },
  { kind: 'video', fileName: 'b.mp4', mimeType: 'video/mp4' },
  { kind: 'audio', fileName: 'c.m4a', mimeType: 'audio/mp4' },
  { kind: 'file', fileName: 'd.pdf', mimeType: 'application/pdf' }
]

function mountGallery(list: RenderableAttachment[]): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(ChatMessageMediaGallery, { attachments: list })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

async function flush() {
  for (let i = 0; i < 4; i += 1) await nextTick()
}

/** 桌面端的悬停浮层（「打开 / 复制路径 / 在访达中显示」所在的那层）。 */
function hoverHost(host: HTMLElement): HTMLElement | null {
  return host.querySelector('.attachment-actions-hover')
}

/** 触屏 / 窄屏的常驻触发按钮。 */
function touchTrigger(host: HTMLElement): HTMLElement | null {
  return host.querySelector('.attachment-actions-trigger')
}

function actionTitles(host: Element | null): string[] {
  if (!host) return []
  return [...host.querySelectorAll('button')].map(
    button => button.getAttribute('title') ?? ''
  )
}

/** 触屏菜单里按钮显示的是文案（浮层里才是 title 图标）。 */
function actionLabels(host: Element | null): string[] {
  if (!host) return []
  return [...host.querySelectorAll('button')].map(button =>
    (button.textContent ?? '').trim()
  )
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  hoisted.chatState.currentId = 'c1'
  hoisted.chatState.showUiToast.mockClear()
  hoisted.tauri = true
  hoisted.getChatMediaLocalPath.mockClear()
  hoisted.writeClipboardText.mockClear()
  hoisted.revealInFinder.mockClear()
  hoisted.openPathWithDefaultApp.mockClear()
  hoisted.openChatMedia.mockClear()
  hoisted.downloadChatMedia.mockClear()
  hoisted.downloadChatMediaRef.mockClear()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('ChatMessageMediaGallery attachment actions', () => {
  it.each(KINDS)('renders the same action group for $kind', async kind => {
    const host = mountGallery([attachment({ ...kind, localAbsPath: HOST_PATH })])
    await flush()

    // 四类附件同一组动作：打开（桌面端）/ 复制路径 / 在访达中显示。
    expect(actionTitles(hoverHost(host))).toEqual([
      `打开 ${kind.fileName}`,
      '复制文件路径',
      '在 Finder 中显示'
    ])
  })

  it('keeps the desktop overlay hover-only and always renders the touch trigger', async () => {
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    // 桌面端：浮层默认隐藏，靠 group-hover 展开（触屏的显示切换在组件 scoped CSS 里）。
    const hover = hoverHost(host)
    expect(hover).not.toBeNull()
    expect(hover!.classList.contains('hidden')).toBe(true)
    expect(hover!.classList.contains('group-hover/media-attachment:flex')).toBe(true)
    // 触屏：常驻 ⋯ 按钮始终在 DOM 里，点开是同一组动作。
    expect(touchTrigger(host)).not.toBeNull()
  })

  it('opens the same actions from the touch trigger', async () => {
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    expect(host.querySelector('.attachment-actions-sheet')).toBeNull()
    touchTrigger(host)!.click()
    await flush()

    const sheet = host.querySelector('.attachment-actions-sheet')
    expect(sheet).not.toBeNull()
    expect(actionLabels(sheet)).toEqual(['打开', '复制文件路径', '在 Finder 中显示'])

    // 选完一个动作就收起，不留悬空菜单。
    ;(sheet!.querySelectorAll('button')[1] as HTMLElement).click()
    await flush()
    expect(host.querySelector('.attachment-actions-sheet')).toBeNull()
  })

  it('hides the menu actions when the attachment has no local path (sandbox conversation)', async () => {
    const host = mountGallery([attachment({ storageRelPath: 'conv/a.png' })])
    await flush()

    // 容器档位：后端不给 localAbsPath，会话侧也拿不到本机地址 → 只剩「打开」。
    expect(actionTitles(hoverHost(host))).toEqual(['打开 a.png'])
    expect(host.textContent).toContain('a.png')
  })

  it('hides reveal-in-finder on the web runtime', async () => {
    hoisted.tauri = false
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    // 网页端：动作是「下载」，本机路径还在所以仍可复制，但没有 Finder。
    expect(actionTitles(hoverHost(host))).toEqual(['下载 a.png', '复制文件路径'])
  })

  it('runs the matching handler for each action', async () => {
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    const [open, copy, reveal] = [...hoverHost(host)!.querySelectorAll('button')] as HTMLElement[]
    open.click()
    await flush()
    expect(hoisted.openPathWithDefaultApp).toHaveBeenCalledWith(HOST_PATH)

    copy.click()
    await flush()
    expect(hoisted.writeClipboardText).toHaveBeenCalledWith(HOST_PATH)

    reveal.click()
    await flush()
    expect(hoisted.revealInFinder).toHaveBeenCalledWith(HOST_PATH)
  })
})
