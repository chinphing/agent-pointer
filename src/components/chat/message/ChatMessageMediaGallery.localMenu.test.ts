// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../../i18n'
import { applyUiLocale } from '../../../lib/uiLocale'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'
import ChatMessageMediaGallery from './ChatMessageMediaGallery.vue'

const hoisted = vi.hoisted(() => ({
  chatState: { currentId: 'c1' as string | null, showUiToast: vi.fn() },
  getChatMediaLocalPath: vi.fn(async (_rel: string, _conv?: string | null) => {
    throw new Error('沙箱里的媒体没有本机文件地址')
  })
}))

vi.mock('../../../stores/chat', () => ({
  useChatStore: () => hoisted.chatState
}))

vi.mock('../../../lib/runtime', () => ({ isTauriRuntime: () => true }))

vi.mock('../../../lib/tauri', () => ({
  getChatMediaLocalPath: (rel: string, conv?: string | null) =>
    hoisted.getChatMediaLocalPath(rel, conv)
}))

// 预览 / 弹窗都走 API：预览失败即可（这里只关心菜单项），不拉真实 IPC。
vi.mock('../../../lib/api', () => ({
  previewChatMedia: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  previewMediaRef: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  revealInFinder: vi.fn(async () => {})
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

/** 悬停菜单容器（「复制路径 / 在访达中显示」所在的那层）。 */
function menuHost(host: HTMLElement): Element | null {
  return host.querySelector('.absolute')
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  hoisted.chatState.currentId = 'c1'
  hoisted.getChatMediaLocalPath.mockClear()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('ChatMessageMediaGallery local-file menu', () => {
  it('hides the menu when the attachment only has container (guest) coordinates', async () => {
    const host = mountGallery([
      attachment({
        localAbsPath: '/data/media/chat/a.png',
        storageRelPath: 'conv/a.png'
      })
    ])
    await flush()

    // 容器档位：没有本机路径 → 菜单项一开始就不出现（不是点了才报错）。
    expect(menuHost(host)).toBeNull()
    expect(host.textContent).toContain('a.png')
  })

  it('keeps the menu for a real host path', async () => {
    const host = mountGallery([attachment({ localAbsPath: '/Users/me/a.png' })])
    await flush()

    expect(menuHost(host)).not.toBeNull()
  })
})
