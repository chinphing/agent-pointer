import { convertFileSrc } from '@tauri-apps/api/core'
import type { RenderableAttachment } from './messageNormalizer'
import { previewChatMedia, previewMediaRef } from './api'
import { resolveAttachmentAbsPath } from './attachmentLocalPath'
import { isUsableAttachmentPreviewUrl } from './attachmentSupport'
import {
  resolveVideoPreviewUrl,
  videoPreviewUrlFromLocalPath,
  videoPreviewUrlFromStorage
} from './chatMediaPreview'
import { isTauriRuntime } from './runtime'

/** Only images are eagerly preview-loaded in chat bubbles. */
export function shouldEagerLoadPreview(att: Pick<RenderableAttachment, 'kind'>): boolean {
  if (att.kind === 'image') return true
  return isTauriRuntime() && (att.kind === 'video' || att.kind === 'audio')
}

/** Web: non-image attachments show a download action instead of inline media. */
export function showsWebDownloadOnly(att: Pick<RenderableAttachment, 'kind'>): boolean {
  return !isTauriRuntime() && att.kind !== 'image'
}

export async function resolveImagePreviewDataUrl(
  att: RenderableAttachment,
  conversationId?: string | null
): Promise<string | null> {
  if (isUsableAttachmentPreviewUrl(att.previewUrl)) return att.previewUrl!.trim()

  // `storageRelPath` first: it is the app-data-relative location and resolves
  // through the session environment. `localAbsPath` is a HOST absolute path —
  // inside a sandbox it points at a file the environment cannot see, so using
  // it first made sandboxed images fall back to a file chip.
  // A locator failing is not fatal while another one may still resolve the
  // same file (e.g. the storage env lookup fails but the host path works).
  const loaders: Array<() => Promise<Awaited<ReturnType<typeof previewChatMedia>>>> = []
  const seenLocators = new Set<string>()
  const addLoader = (
    locator: string | undefined,
    load: (value: string) => Promise<Awaited<ReturnType<typeof previewChatMedia>>>
  ) => {
    const value = locator?.trim()
    if (!value || seenLocators.has(value)) return
    seenLocators.add(value)
    loaders.push(() => load(value))
  }
  addLoader(att.storageRelPath, rel => previewChatMedia(rel, conversationId))
  addLoader(att.localAbsPath, ref => previewMediaRef(ref, conversationId))
  addLoader(att.mediaRef, ref => previewMediaRef(ref, conversationId))
  if (!loaders.length) return null

  let preview: Awaited<ReturnType<typeof previewChatMedia>> | undefined
  let lastError: unknown
  for (const load of loaders) {
    try {
      preview = await load()
      break
    } catch (e) {
      lastError = e
    }
  }
  if (!preview) throw lastError

  const mime =
    preview.mimeType && preview.mimeType !== 'application/octet-stream'
      ? preview.mimeType
      : att.mimeType || preview.mimeType || 'application/octet-stream'
  return `data:${mime};base64,${preview.dataBase64}`
}

/** Desktop playback URL. Local files use a file URL; sandbox media is read through the session. */
export async function resolveDesktopPlaybackUrl(
  att: RenderableAttachment,
  conversationId?: string | null
): Promise<string | null> {
  if (!isTauriRuntime()) return null

  if (att.kind === 'video') {
    const fromStorage = await resolveVideoPreviewUrl(att, conversationId)
    if (fromStorage) return fromStorage
    if (att.localAbsPath?.trim()) {
      return videoPreviewUrlFromLocalPath(att.localAbsPath)
    }
    const abs = await resolveAttachmentAbsPath(att, conversationId)
    if (abs) return convertFileSrc(abs)
    return null
  }

  if (att.kind === 'audio') {
    if (isUsableAttachmentPreviewUrl(att.previewUrl)) return att.previewUrl!.trim()
    if (att.storageRelPath?.trim()) {
      const fromStorage = await videoPreviewUrlFromStorage(att.storageRelPath, conversationId)
      if (fromStorage) return fromStorage
    }
    const abs = await resolveAttachmentAbsPath(att, conversationId)
    if (abs) return convertFileSrc(abs)
    return null
  }

  return null
}

export async function resolveEagerPreviewUrl(
  att: RenderableAttachment,
  conversationId?: string | null
): Promise<string | null> {
  if (att.kind === 'image') return resolveImagePreviewDataUrl(att, conversationId)
  if (isTauriRuntime() && (att.kind === 'video' || att.kind === 'audio')) {
    return resolveDesktopPlaybackUrl(att, conversationId)
  }
  return null
}
