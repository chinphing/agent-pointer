import { ref, watch, type WatchSource } from 'vue'
import type { RenderableAttachment } from '../lib/messageNormalizer'
import {
  resolveEagerPreviewUrl,
  shouldEagerLoadPreview
} from '../lib/chatAttachmentLoad'
import { prefetchAttachmentAbsPaths, isLocalAbsPath, resolveAttachmentAbsPath } from '../lib/attachmentLocalPath'
import { isUsableAttachmentPreviewUrl } from '../lib/attachmentSupport'
import { downloadAttachment } from '../lib/openAttachment'
import { revealInFinder } from '../lib/api'
import { missingLocalPaths } from '../lib/tauri'
import { writeClipboardText } from '../lib/clipboardText'
import { isTauriRuntime } from '../lib/runtime'

/** 后端的 `Err(String)` 到这里就是 `message`；别把 `[object Object]` 端给用户。 */
function errorText(e: unknown): string {
  const msg = (e instanceof Error ? e.message : String(e)).trim()
  return msg || 'unknown error'
}

export function useChatAttachmentDisplay(
  attachmentsSource: WatchSource<RenderableAttachment[]>,
  /**
   * 当前会话 id（沙箱档位下 mediaRef 是环境内路径，预览 / 下载要按会话解析）。
   * 缺省 / 空值时服务端按宿主读，行为与以前一致。
   */
  conversationIdSource?: () => string | null | undefined,
  /**
   * 动作失败时的提示。缺省只写日志——但那样用户看到的就是「点了没反应」，
   * 所以两个调用方都必须传。
   */
  onError?: (message: string) => void
) {
  const loadedPreviews = ref<Record<string, string>>({})
  const resolvedAbsPaths = ref<Record<string, string>>({})
  const missingPaths = ref<Record<string, true>>({})
  const previewInflight = new Set<string>()

  function currentConversationId(): string | null {
    const id = conversationIdSource?.()?.trim() ?? ''
    return id || null
  }

  async function ensureMediaPreview(att: RenderableAttachment) {
    if (loadedPreviews.value[att.id] || previewInflight.has(att.id)) return
    if (isUsableAttachmentPreviewUrl(att.previewUrl)) {
      loadedPreviews.value = {
        ...loadedPreviews.value,
        [att.id]: att.previewUrl!.trim()
      }
      return
    }
    if (!shouldEagerLoadPreview(att)) return

    previewInflight.add(att.id)
    try {
      const url = await resolveEagerPreviewUrl(att, currentConversationId())
      if (url) {
        loadedPreviews.value = { ...loadedPreviews.value, [att.id]: url }
      }
    } catch (e) {
      console.warn('attachment preview failed', att.fileName, e)
    } finally {
      previewInflight.delete(att.id)
    }
  }

  function mediaSrc(att: Pick<RenderableAttachment, 'id' | 'previewUrl'>): string | null {
    if (isUsableAttachmentPreviewUrl(att.previewUrl)) return att.previewUrl!.trim()
    return loadedPreviews.value[att.id] ?? null
  }

  /**
   * 本机绝对路径（容器档位的 guest 坐标不算）。
   *
   * 菜单里的「复制路径 / 显示文件位置」只看它：没有本机路径时这些项一开始就不出现，
   * 不会出现「点了才报错」。
   */
  function filePath(att: RenderableAttachment): string | undefined {
    const path = resolvedAbsPaths.value[att.id] ?? att.localAbsPath
    if (!path || !isLocalAbsPath(path)) return undefined
    return path
  }

  async function onDownloadAttachment(att: RenderableAttachment) {
    try {
      await downloadAttachment(att, mediaSrc(att), currentConversationId())
    } catch (e) {
      console.warn('download attachment failed', e)
      onError?.(errorText(e))
    }
  }

  async function copyFilePath(att: RenderableAttachment): Promise<boolean> {
    const path = filePath(att) ?? (await resolveAttachmentAbsPath(att))
    if (!path) return false
    // 这里没有 UI：失败必须由调用方提示，静默会让用户以为已经复制了。
    return writeClipboardText(path)
  }

  async function onRevealInFinder(att: RenderableAttachment) {
    const path = filePath(att) ?? (await resolveAttachmentAbsPath(att))
    if (!path) return
    try {
      // 命令线程没有会话绑定：带上会话 id，后端重放该会话已建好的环境。
      await revealInFinder(path, currentConversationId())
    } catch (e) {
      console.warn('reveal in finder failed', e)
      onError?.(errorText(e))
    }
  }

  /**
   * 附件是原位引用：工作区里的文件被清理后路径还在历史里。批量问一次后端，
   * 缺失的那些把「打开 / 显示位置」收起来（见 `lib/attachmentActions`）。
   */
  async function refreshMissingPaths(paths: string[]) {
    if (!isTauriRuntime() || !paths.length) return
    try {
      const missing = await missingLocalPaths(paths)
      const next: Record<string, true> = {}
      for (const path of missing) next[path] = true
      missingPaths.value = next
    } catch (e) {
      // 探测失败就当都在：宁可让用户点了看到报错，也不要凭空把按钮藏掉。
      console.warn('missing attachment probe failed', e)
    }
  }

  function isMissing(att: RenderableAttachment): boolean {
    const path = filePath(att)
    return path ? missingPaths.value[path] === true : false
  }

  watch(
    attachmentsSource,
    list => {
      for (const att of list) void ensureMediaPreview(att)
      void prefetchAttachmentAbsPaths(list).then(map => {
        resolvedAbsPaths.value = map
        void refreshMissingPaths(Object.values(map))
      })
    },
    { immediate: true, deep: true }
  )

  return {
    mediaSrc,
    filePath,
    isMissing,
    onDownloadAttachment,
    copyFilePath,
    onRevealInFinder
  }
}
