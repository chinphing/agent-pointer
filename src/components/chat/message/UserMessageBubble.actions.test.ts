// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { readFileSync } from 'node:fs'
import { i18n } from '../../../i18n'
import { applyUiLocale } from '../../../lib/uiLocale'
import type { ChatMessage, MediaAttachment } from '../../../types/chat'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'
import UserMessageBubble from './UserMessageBubble.vue'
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

vi.mock('../../../stores/skills', () => ({
  useSkillsStore: () => ({ skills: [], available: [] })
}))

vi.mock('../../../stores/messageMilestones', () => ({
  useMessageMilestoneStore: () => ({
    isMilestone: () => false,
    isPending: () => false,
    setMilestone: vi.fn(async () => {})
  })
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

const HOST_PATH = '/Users/me/a.png'

const KINDS: Array<Pick<MediaAttachment, 'kind' | 'fileName' | 'mimeType'>> = [
  { kind: 'image', fileName: 'a.png', mimeType: 'image/png' },
  { kind: 'video', fileName: 'b.mp4', mimeType: 'video/mp4' },
  { kind: 'audio', fileName: 'c.m4a', mimeType: 'audio/mp4' },
  { kind: 'file', fileName: 'd.pdf', mimeType: 'application/pdf' }
]

function mediaAttachment(
  overrides: Partial<MediaAttachment>,
  index = 0
): MediaAttachment {
  return {
    id: `att-${index}`,
    kind: 'file',
    fileName: 'a.bin',
    mimeType: 'application/octet-stream',
    sizeBytes: 1024,
    localAbsPath: HOST_PATH,
    ...overrides
  }
}

function userMessage(attachments: MediaAttachment[]): ChatMessage {
  return {
    id: 'u1',
    role: 'user',
    content: '',
    status: 'done',
    createdAt: 1,
    attachments
  }
}

function renderable(att: MediaAttachment): RenderableAttachment {
  return {
    id: att.id,
    kind: att.kind,
    fileName: att.fileName,
    mimeType: att.mimeType,
    localAbsPath: att.localAbsPath,
    mediaRef: att.localAbsPath
  }
}

function mountUserBubble(message: ChatMessage): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(UserMessageBubble, { message })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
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

/** 桌面端的悬停浮层（「打开 / 复制路径 / 显示文件位置」所在的那层）。 */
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

function actionLabels(host: Element | null): string[] {
  if (!host) return []
  return [...host.querySelectorAll('button')].map(button =>
    (button.textContent ?? '').trim()
  )
}

function sfc(path: string): string {
  return readFileSync(new URL(path, import.meta.url), 'utf8')
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  hoisted.chatState.currentId = 'c1'
  hoisted.chatState.showUiToast.mockClear()
  hoisted.tauri = true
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

describe('UserMessageBubble attachment actions', () => {
  it.each(KINDS)('renders the action group for a user-sent $kind', async kind => {
    const host = mountUserBubble(userMessage([mediaAttachment({ ...kind })]))
    await flush()

    // 用户自己发的附件和助手侧一样，四类都挂同一组动作（以前音频 / 文件一个按钮都没有）。
    if (hoverHost(host)) {
      // 视频（以及有预览地址的图片）仍走 overlay 浮层。
      expect(actionTitles(hoverHost(host))).toEqual([
        `打开 ${kind.fileName}`,
        '复制文件路径',
        '显示文件位置'
      ])
      expect(touchTrigger(host)).not.toBeNull()
      return
    }
    // 紧凑行只有一个常驻 ⋯ 菜单，桌面端不再摆一排 invisible 占位按钮。
    const trigger = touchTrigger(host)
    expect(trigger).not.toBeNull()
    trigger!.click()
    await flush()
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual([
      '打开',
      '复制文件路径',
      '显示文件位置'
    ])
  })

  it('opens the same actions from the touch trigger', async () => {
    const host = mountUserBubble(
      userMessage([mediaAttachment({ kind: 'audio', fileName: 'c.m4a', mimeType: 'audio/mp4' })])
    )
    await flush()

    touchTrigger(host)!.click()
    await flush()

    const sheet = document.querySelector('.attachment-actions-sheet')
    expect(sheet).not.toBeNull()
    expect(actionLabels(sheet)).toEqual(['打开', '复制文件路径', '显示文件位置'])
  })

  it('hides the local-path actions when the attachment has no local path', async () => {
    const host = mountUserBubble(
      userMessage([
        mediaAttachment({
          kind: 'image',
          fileName: 'a.png',
          mimeType: 'image/png',
          localAbsPath: undefined,
          storageRelPath: 'conv/a.png'
        })
      ])
    )
    await flush()

    touchTrigger(host)!.click()
    await flush()
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual(['打开'])
  })

  it('uses the web download action instead of open on the web runtime', async () => {
    hoisted.tauri = false
    const host = mountUserBubble(
      userMessage([mediaAttachment({ kind: 'image', fileName: 'a.png', mimeType: 'image/png' })])
    )
    await flush()

    touchTrigger(host)!.click()
    await flush()
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual([
      '下载',
      '复制文件路径'
    ])
  })

  it('runs the matching handler for each action', async () => {
    const host = mountUserBubble(
      userMessage([mediaAttachment({ kind: 'file', fileName: 'd.pdf', mimeType: 'application/pdf' })])
    )
    await flush()

    // 紧凑行的动作在 ⋯ 菜单里：每次点开菜单再点一项（选完会自动收起）。
    const runAction = async (index: number) => {
      touchTrigger(host)!.click()
      await flush()
      const sheet = document.querySelector('.attachment-actions-sheet')!
      ;(sheet.querySelectorAll('button')[index] as HTMLElement).click()
      await flush()
    }

    await runAction(0)
    expect(hoisted.openPathWithDefaultApp).toHaveBeenCalledWith(HOST_PATH)

    await runAction(1)
    expect(hoisted.writeClipboardText).toHaveBeenCalledWith(HOST_PATH)

    await runAction(2)
    // 命令线程没有会话绑定：会话 id 必须一起传下去，后端才能重放环境。
    expect(hoisted.revealInFinder).toHaveBeenCalledWith(HOST_PATH, 'c1')
  })

  it('shows the same action group as the assistant-side gallery', async () => {
    const att = mediaAttachment({ kind: 'audio', fileName: 'c.m4a', mimeType: 'audio/mp4' })

    const userHost = mountUserBubble(userMessage([att]))
    const galleryHost = mountGallery([renderable(att)])
    await flush()

    // 两边都走 lib/attachmentActions 的同一份实现：动作、顺序、文案必须一致。
    touchTrigger(userHost)!.click()
    touchTrigger(galleryHost)!.click()
    await flush()
    const sheets = [...document.querySelectorAll('.attachment-actions-sheet')]
    expect(sheets).toHaveLength(2)
    expect(actionLabels(sheets[1]!)).toEqual(actionLabels(sheets[0]!))
  })

  it('keeps the video overlay and moves compact-row actions inline', async () => {
    const videoHost = mountUserBubble(
      userMessage([mediaAttachment({ kind: 'video', fileName: 'b.mp4', mimeType: 'video/mp4' })])
    )
    await flush()
    const videoRoot = videoHost.querySelector('.attachment-actions-root') as HTMLElement
    expect(videoRoot.dataset.variant).toBe('overlay')
    expect(videoRoot.className).toContain('absolute')
    expect(videoHost.querySelector('.attachment-compact-row')).toBeNull()

    const fileHost = mountUserBubble(
      userMessage([
        mediaAttachment({ kind: 'file', fileName: '报表.xlsx', mimeType: 'application/vnd.ms-excel' })
      ])
    )
    await flush()
    const row = fileHost.querySelector('.attachment-compact-row') as HTMLElement
    // 文件胶囊固定 280 宽，同一条消息里的右边缘才对齐。
    const rowTokens = row.className.split(/\s+/)
    expect(rowTokens).toContain('w-[280px]')
    expect(rowTokens).not.toContain('min-w-[280px]')
    expect(row.className).toContain('min-h-[38px]')
    const fileRoot = row.querySelector('.attachment-actions-root') as HTMLElement
    expect(fileRoot.dataset.variant).toBe('inline')
    expect(fileRoot.className).not.toContain('absolute')
    // ⋯ 嵌在文件胶囊内部，不再作为胶囊外的一列。
    expect(row.querySelector('.attachment-compact-file .attachment-actions-root')).toBe(fileRoot)
    // 动作内容不随变体改变：还是同一组，只是收进了 ⋯ 菜单。
    expect(hoverHost(row)).toBeNull()
    touchTrigger(row)!.click()
    await flush()
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual([
      '打开',
      '复制文件路径',
      '显示文件位置'
    ])
  })

  it('keeps the audio row on its own width instead of the fixed file width', async () => {
    const audioHost = mountUserBubble(
      userMessage([mediaAttachment({ kind: 'audio', fileName: 'c.m4a', mimeType: 'audio/mp4' })])
    )
    await flush()

    const row = audioHost.querySelector('.attachment-compact-row') as HTMLElement
    const rowTokens = row.className.split(/\s+/)
    // 播放器 220–280 自己撑开，固定 280 会把播放器挤掉。
    expect(rowTokens).toContain('min-w-[280px]')
    expect(rowTokens).not.toContain('w-[280px]')
    expect(row.querySelector('.attachment-compact-file')).toBeNull()
  })
})

describe('attachment actions live in one place', () => {
  const userBubble = sfc('./UserMessageBubble.vue')
  const gallery = sfc('./ChatMessageMediaGallery.vue')

  it('both bubbles take the action group from lib/attachmentActions', () => {
    for (const source of [userBubble, gallery]) {
      expect(source).toContain("from '../../../lib/attachmentActions'")
      expect(source).toContain('useAttachmentActions(')
      // 任何一侧再抄一份动作列表，都会在这里露馅。
      expect(source).not.toContain("key: 'reveal'")
    }
  })

  it('the user bubble renders the shared overlay instead of its own', () => {
    expect(userBubble).toContain('<ChatAttachmentActions :att="att" :actions="actionsFor(att)" />')
    // 旧的内联浮层只覆盖图片 / 视频，音频和文件因此没有按钮。
    expect(userBubble).not.toContain(
      "v-if=\"filePath(att) && (att.kind === 'image' || att.kind === 'video')\""
    )
  })
})
