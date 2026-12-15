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
  /** 后端说哪些本机路径已经不存在；默认「都还在」。 */
  missingLocalPaths: vi.fn(async (_paths: string[]) => [] as string[]),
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
    hoisted.getChatMediaLocalPath(rel, conv),
  missingLocalPaths: (paths: string[]) => hoisted.missingLocalPaths(paths)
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

/** 图片 / 视频走大面积渲染，需要可用的预览地址（data: 才算可用）。 */
const IMAGE_PREVIEW = 'data:image/png;base64,iVBORw0KGgo='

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

/** 触屏菜单里按钮显示的是文案（浮层里才是 title 图标）。 */
function actionLabels(host: Element | null): string[] {
  if (!host) return []
  return [...host.querySelectorAll('button')].map(button =>
    (button.textContent ?? '').trim()
  )
}

/** 紧凑行：点开 ⋯ 菜单，返回菜单里的按钮（桌面 / 触屏同一条路径）。 */
async function menuButtons(host: HTMLElement): Promise<HTMLElement[]> {
  const trigger = touchTrigger(host)
  expect(trigger).not.toBeNull()
  trigger!.click()
  await flush()
  const sheet = document.querySelector('.attachment-actions-sheet') as HTMLElement | null
  expect(sheet).not.toBeNull()
  return [...sheet!.querySelectorAll('button')] as HTMLElement[]
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  hoisted.chatState.currentId = 'c1'
  hoisted.chatState.showUiToast.mockClear()
  hoisted.tauri = true
  hoisted.missingLocalPaths.mockReset()
  hoisted.missingLocalPaths.mockImplementation(async () => [])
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

    // 四类附件同一组动作：打开（桌面端）/ 复制路径 / 显示文件位置。
    // 没有预览地址的图片 / 视频和音频 / 文件都落到紧凑行，动作收在常驻 ⋯ 菜单里。
    expect(hoverHost(host)).toBeNull()
    const buttons = await menuButtons(host)
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual([
      '打开',
      '复制文件路径',
      '显示文件位置'
    ])
    expect(buttons).toHaveLength(3)
  })

  it('keeps the desktop overlay hover-only and always renders the touch trigger', async () => {
    // 带预览地址的图片才走图片分支（overlay 变体）。
    const host = mountGallery([
      attachment({ localAbsPath: HOST_PATH, previewUrl: IMAGE_PREVIEW })
    ])
    await flush()

    // 桌面端：浮层默认隐藏，靠 group-hover 展开（触屏的显示切换在组件 scoped CSS 里）。
    const hover = hoverHost(host)
    expect(hover).not.toBeNull()
    expect(hover!.classList.contains('hidden')).toBe(true)
    expect(hover!.classList.contains('group-hover/media-attachment:flex')).toBe(true)
    // 触屏：常驻 ⋯ 按钮始终在 DOM 里，点开是同一组动作。
    expect(touchTrigger(host)).not.toBeNull()
  })

  it('keeps image actions in the overlay variant, out of the layout flow', async () => {
    const host = mountGallery([
      attachment({ localAbsPath: HOST_PATH, previewUrl: IMAGE_PREVIEW })
    ])
    await flush()

    const root = host.querySelector('.attachment-actions-root') as HTMLElement
    expect(root.dataset.variant).toBe('overlay')
    expect(root.className).toContain('absolute')
    expect(root.className).toContain('top-2')
    // 图片本身不被包进紧凑行。
    expect(host.querySelector('.attachment-compact-row')).toBeNull()
  })

  it.each(['audio', 'file'] as const)(
    'puts %s actions inline on a compact row instead of covering the name',
    async kind => {
      const host = mountGallery([
        attachment({
          kind,
          fileName: '报表.xlsx',
          mimeType: kind === 'audio' ? 'audio/mp4' : 'application/vnd.ms-excel',
          localAbsPath: HOST_PATH
        })
      ])
      await flush()

      // 紧凑行：内容 + 右侧动作，统一 280×38 给按钮留位置。
      const row = host.querySelector('.attachment-compact-row') as HTMLElement
      expect(row).not.toBeNull()
      const rowTokens = row.className.split(/\s+/)
      // 文件胶囊固定 280 宽（右边缘对齐）；音频行按播放器自己撑开，不参与对齐。
      if (kind === 'audio') {
        expect(rowTokens).toContain('min-w-[280px]')
        expect(rowTokens).not.toContain('w-[280px]')
      } else {
        expect(rowTokens).toContain('w-[280px]')
        expect(rowTokens).not.toContain('min-w-[280px]')
      }
      expect(row.className).toContain('min-h-[38px]')

      const root = row.querySelector('.attachment-actions-root') as HTMLElement
      expect(root.dataset.variant).toBe('inline')
      // 不再是绝对定位的浮层 —— 这正是文件名被盖住的原因。
      expect(root.className).not.toContain('absolute')
      expect(root.className).not.toContain('right-2')
      // 桌面端也只留一个 ⋯：不再有一排 invisible 占位按钮吃掉 ~90px。
      expect(hoverHost(row)).toBeNull()
      const trigger = touchTrigger(row)
      expect(trigger).not.toBeNull()
      // 文件胶囊：⋯ 嵌在胶囊内部；音频播放器不是胶囊，动作仍在其外侧。
      if (kind === 'file') {
        expect(row.querySelector('.attachment-compact-file .attachment-actions-root')).toBe(root)
      } else {
        expect(row.querySelector('.attachment-compact-file')).toBeNull()
      }
      trigger!.click()
      await flush()
      expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual([
        '打开',
        '复制文件路径',
        '显示文件位置'
      ])
      // 菜单 Teleport 到 body 并 fixed 定位，消息容器的 overflow 裁不到它。
      const sheet = document.querySelector('.attachment-actions-sheet') as HTMLElement
      expect(row.contains(sheet)).toBe(false)
      expect(sheet.style.position).toBe('fixed')
    }
  )

  it('truncates long file names instead of letting them run under the buttons', async () => {
    const host = mountGallery([
      attachment({
        kind: 'file',
        fileName: '很长的报表文件名'.repeat(6) + '.xlsx',
        mimeType: 'application/vnd.ms-excel',
        localAbsPath: HOST_PATH
      })
    ])
    await flush()

    const row = host.querySelector('.attachment-compact-row') as HTMLElement
    const capsule = row.querySelector('button') as HTMLElement
    // flex-1 min-w-0：内容让位给动作按钮，文件名自己省略号。
    expect(capsule.className).toContain('flex-1')
    expect(capsule.className).toContain('min-w-0')
    // 文件类型徽标也是 span，按文案挑出文件名那个。
    const name = [...capsule.querySelectorAll('span')].find(el =>
      (el.textContent ?? '').includes('很长的报表文件名')
    ) as HTMLElement
    expect(name.className).toContain('truncate')
    // 宽度由 280 的容器约束，文件名不再写死 max-w，否则和容器打架。
    expect(name.className).not.toContain('max-w-[200px]')
  })

  it('gives every file capsule the same fixed width so right edges line up', async () => {
    const host = mountGallery([
      attachment({
        id: 'a1',
        kind: 'file',
        fileName: '报表.xlsx',
        mimeType: 'application/vnd.ms-excel',
        localAbsPath: HOST_PATH
      }),
      attachment({
        id: 'a2',
        kind: 'file',
        fileName: '2026-年度财务审计底稿与附件汇总-最终版.zip',
        mimeType: 'application/zip',
        localAbsPath: HOST_PATH
      })
    ])
    await flush()

    const rows = [...host.querySelectorAll('.attachment-compact-row')] as HTMLElement[]
    expect(rows).toHaveLength(2)
    // 长文件名不再把行撑宽：两行宽度类名完全一致。
    const widthTokens = rows.map(row =>
      row.className.split(/\s+/).filter(token => token === 'w-[280px]' || token === 'min-w-[280px]')
    )
    expect(widthTokens[0]).toEqual(['w-[280px]'])
    expect(widthTokens[1]).toEqual(widthTokens[0])
  })

  it('opens the same actions from the touch trigger', async () => {
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    expect(document.querySelector('.attachment-actions-sheet')).toBeNull()
    touchTrigger(host)!.click()
    await flush()

    const sheet = document.querySelector('.attachment-actions-sheet')
    expect(sheet).not.toBeNull()
    expect(actionLabels(sheet)).toEqual(['打开', '复制文件路径', '显示文件位置'])

    // 选完一个动作就收起，不留悬空菜单。
    ;(sheet!.querySelectorAll('button')[1] as HTMLElement).click()
    await flush()
    expect(document.querySelector('.attachment-actions-sheet')).toBeNull()
  })

  it('hides the menu actions when the attachment has no local path (sandbox conversation)', async () => {
    const host = mountGallery([attachment({ storageRelPath: 'conv/a.png' })])
    await flush()

    // 容器档位：后端不给 localAbsPath，会话侧也拿不到本机地址 → 只剩「打开」。
    await menuButtons(host)
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual(['打开'])
    expect(host.textContent).toContain('a.png')
  })

  it('hides reveal-in-finder on the web runtime', async () => {
    hoisted.tauri = false
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    // 网页端：动作是「下载」，本机路径还在所以仍可复制，但没有 Finder。
    await menuButtons(host)
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual([
      '下载',
      '复制文件路径'
    ])
  })

  it('does not repeat download in a web file capsule menu', async () => {
    hoisted.tauri = false
    const host = mountGallery([
      attachment({
        kind: 'file',
        fileName: 'upgrade.sh',
        mimeType: 'application/x-sh',
        localAbsPath: HOST_PATH
      })
    ])
    await flush()

    // 胶囊本身就是下载按钮，菜单里不再重复一个「下载」。
    const capsule = host.querySelector('.attachment-compact-file button') as HTMLElement
    expect(capsule.textContent).toContain('下载')
    await menuButtons(host)
    expect(actionLabels(document.querySelector('.attachment-actions-sheet'))).toEqual([
      '复制文件路径'
    ])
  })

  it('drops the menu trigger when a web capsule has no other action', async () => {
    hoisted.tauri = false
    const host = mountGallery([
      attachment({
        kind: 'file',
        fileName: 'upgrade.sh',
        mimeType: 'application/x-sh',
        storageRelPath: 'conv/upgrade.sh'
      })
    ])
    await flush()

    const capsule = host.querySelector('.attachment-compact-file button') as HTMLElement
    expect(capsule.textContent).toContain('下载')
    expect(host.querySelector('.attachment-actions-trigger')).toBeNull()
  })

  it('runs the matching handler for each action', async () => {
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    const runAction = async (index: number) => {
      const buttons = await menuButtons(host)
      buttons[index]!.click()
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

  /**
   * 附件是原位引用：工作区文件被清理后路径还在历史里。后端能报「文件不存在」，
   * 但按钮还摆着就等于骗用户点——胶囊标出来，动作只留「复制路径」。
   */
  it('marks a vanished local file and keeps only the copy action', async () => {
    hoisted.missingLocalPaths.mockImplementation(async (paths: string[]) => paths)
    const host = mountGallery([
      attachment({ kind: 'file', fileName: 'd.pdf', mimeType: 'application/pdf', localAbsPath: HOST_PATH })
    ])
    await flush()
    await flush()

    expect(host.textContent).toContain('文件已不存在')
    // 文件胶囊是紧凑行，动作在 ⋯ 菜单里。
    touchTrigger(host)!.click()
    await flush()
    const labels = actionLabels(document.querySelector('.attachment-actions-sheet'))
    expect(labels).toEqual(['复制文件路径'])
    // 「打开」和「显示文件位置」都收起来了，只剩复制路径。
    expect(labels[0]).not.toContain('Finder')
    expect(hoisted.missingLocalPaths).toHaveBeenCalledWith([HOST_PATH])
  })

  /** 点了打不开时必须有反馈：后端已经把原因说清楚，别吞成 console.warn。 */
  it('surfaces an open failure instead of swallowing it', async () => {
    hoisted.openPathWithDefaultApp.mockRejectedValueOnce(new Error('文件不存在: /Users/me/a.png'))
    const host = mountGallery([attachment({ localAbsPath: HOST_PATH })])
    await flush()

    const [open] = await menuButtons(host)
    open!.click()
    await flush()

    expect(hoisted.chatState.showUiToast).toHaveBeenCalledWith('文件已不存在', 'error')
  })
})
