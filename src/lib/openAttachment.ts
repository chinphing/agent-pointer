import type { RenderableAttachment } from './messageNormalizer'
import { isLocalAbsPath } from './attachmentLocalPath'
import { openPathWithDefaultApp, openChatMedia, downloadChatMedia, downloadChatMediaRef } from './api'
import { isTauriRuntime } from './runtime'

export function isOpenableFileAttachment(kind: string): boolean {
  return kind === 'document' || kind === 'file'
}

function triggerBrowserDownload(url: string, fileName: string) {
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = fileName || 'attachment'
  anchor.rel = 'noopener'
  anchor.click()
}

/** Download (web) or open with the OS default app (desktop). */
export async function downloadAttachment(
  att: RenderableAttachment,
  loadedPreviewUrl?: string | null,
  conversationId?: string | null
): Promise<void> {
  return openAttachmentWithSystemDefault(att, loadedPreviewUrl, conversationId)
}

/** Open a file attachment with the OS default app (desktop) or download/open preview (web). */
export async function openAttachmentWithSystemDefault(
  att: RenderableAttachment,
  loadedPreviewUrl?: string | null,
  conversationId?: string | null
): Promise<void> {
  if (isTauriRuntime()) {
    // 容器档位下 `localAbsPath` / `mediaRef` 可能是 guest 坐标（`/data/...`）：
    // 本机没有这个文件，跳过它们，按 storage rel 交给后端（后端按会话解析或明确拒绝）。
    if (att.localAbsPath && isLocalAbsPath(att.localAbsPath)) {
      await openPathWithDefaultApp(att.localAbsPath)
      return
    }
    if (att.storageRelPath) {
      await openChatMedia(att.storageRelPath)
      return
    }
    const ref = att.mediaRef?.trim()
    if (ref && isLocalAbsPath(ref)) {
      await openPathWithDefaultApp(ref)
      return
    }
    throw new Error('无法打开该附件')
  }

  const preview = loadedPreviewUrl || att.previewUrl
  if (preview?.startsWith('data:') || preview?.startsWith('blob:')) {
    triggerBrowserDownload(preview, att.fileName || 'attachment')
    return
  }
  if (preview?.startsWith('http://') || preview?.startsWith('https://')) {
    window.open(preview, '_blank', 'noopener,noreferrer')
    return
  }
  if (att.storageRelPath?.trim()) {
    await downloadChatMedia(att.storageRelPath.trim(), att.fileName || 'attachment', conversationId)
    return
  }
  const mediaRef = att.localAbsPath?.trim() || att.mediaRef?.trim()
  if (mediaRef) {
    await downloadChatMediaRef(mediaRef, att.fileName || 'attachment', conversationId)
    return
  }
  throw new Error('网页端暂不支持打开该附件')
}
