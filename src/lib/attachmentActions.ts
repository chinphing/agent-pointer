import type { Component } from 'vue'
import { useI18n } from 'vue-i18n'
import { Clipboard, Download, ExternalLink, FolderOpen } from 'lucide-vue-next'
import type { RenderableAttachment } from './messageNormalizer'
import { isTauriRuntime } from './runtime'

/**
 * 一个附件动作：图标 + 文案 + 回调。
 *
 * 文案分两份：`label` 是触屏菜单里的短标签（「打开」「复制文件路径」），
 * `title` 带文件名，给桌面端的悬停浮层做 tooltip —— 那层只有图标。
 */
export interface ChatAttachmentAction {
  key: string
  label: string
  title: string
  icon: Component
  run: () => void | Promise<void>
}

export interface AttachmentActionHandlers {
  /** 本机绝对路径；没有就整组「复制路径 / 显示文件位置」都不出现。 */
  filePath: (att: RenderableAttachment) => string | undefined
  /**
   * 文件已经不在了（原位引用被清理）。这类附件只留「复制路径」：打开和显示位置
   * 都只会失败，摆在那里等于骗用户点。
   */
  isMissing?: (att: RenderableAttachment) => boolean
  onOpen: (att: RenderableAttachment) => void | Promise<void>
  onDownload: (att: RenderableAttachment) => void | Promise<void>
  onCopyPath: (att: RenderableAttachment) => Promise<boolean> | boolean
  onReveal: (att: RenderableAttachment) => void | Promise<void>
  /** 复制失败时的提示：菜单按钮本身没有反馈位，静默会让用户以为已经复制了。 */
  onCopyFailed: () => void
  /** 缺省按运行时判断：桌面端「打开」，网页端「下载」。 */
  isDesktop?: () => boolean
}

/**
 * 附件动作组：用户消息和助手消息共用这一份实现。
 *
 * 桌面端「下载」本来就是用系统默认程序打开（`downloadAttachment` 与
 * `openAttachmentWithSystemDefault` 同一条路），所以只留一个入口，不重复两个按钮。
 * 复制路径 / 显示文件位置依赖本机绝对路径：没有路径时一开始就不出现，
 * 不会出现「点了才报错」。
 */
export function useAttachmentActions(handlers: AttachmentActionHandlers) {
  const { t } = useI18n()
  const isDesktop = handlers.isDesktop ?? isTauriRuntime

  return function actionsFor(att: RenderableAttachment): ChatAttachmentAction[] {
    const desktop = isDesktop()
    const missing = handlers.isMissing?.(att) ?? false
    // 文件已经不在：打开 / 下载 / 显示位置都只会失败，只留「复制路径」。
    const actions: ChatAttachmentAction[] = missing
      ? []
      : [
          desktop
            ? {
                key: 'open',
                label: t('chat.open'),
                title: t('chat.openFile', { name: att.fileName }),
                icon: ExternalLink,
                run: () => handlers.onOpen(att)
              }
            : {
                key: 'download',
                label: t('chat.s_f26ef9'),
                title: t('chat.downloadFile', { name: att.fileName }),
                icon: Download,
                run: () => handlers.onDownload(att)
              }
        ]
    if (handlers.filePath(att)) {
      actions.push({
        key: 'copy-path',
        label: t('chat.s_87f5fb'),
        title: t('chat.s_87f5fb'),
        icon: Clipboard,
        run: async () => {
          if (!(await handlers.onCopyPath(att))) handlers.onCopyFailed()
        }
      })
      if (desktop && !missing) {
        actions.push({
          key: 'reveal',
          label: t('workspace.revealInFinder'),
          title: t('workspace.revealInFinder'),
          icon: FolderOpen,
          run: () => handlers.onReveal(att)
        })
      }
    }
    return actions
  }
}
