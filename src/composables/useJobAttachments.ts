/**
 * Cron job attachments: upload each file once into the job's own
 * `cronjob-{jobId}` attachment conversation, then keep only the returned
 * `storageRelPath` on the job. Removing / cancelling an attachment only drops
 * the local reference — no backend file is ever deleted.
 *
 * Mirrors the chat composer upload flow (image compression, progress, cancel,
 * retry) without touching the chat store.
 */
import { computed, ref } from 'vue'
import type { ComposerAttachment, MediaAttachment } from '../types/chat'
import { saveChatAttachment } from '../lib/api'
import { isTauriRuntime } from '../lib/runtime'
import { randomUuid } from '../lib/randomUuid'
import {
  composerAttachmentTooLargeMessage,
  composerAttachmentUploadMaxBytes,
  dataUrlToBase64,
  isEmptyImageAttachmentFile,
  isPersistableAttachmentPreviewUrl,
  isSupportedChatAttachmentFile,
  isVideoAttachmentFile,
  mediaKindFromFile
} from '../lib/attachmentSupport'
import {
  getComposerAttachmentContentBase64,
  getComposerAttachmentFile,
  registerComposerAttachmentFile,
  releaseComposerAttachment
} from '../lib/attachmentPayloadStore'
import { maybeCompressImageFile } from '../lib/imageCompress'
import { withRetries } from '../lib/retry'
import {
  isUploadAbortedError,
  UPLOAD_ABORTED_MESSAGE,
  uploadAbortedMessage
} from '../lib/multipartUpload'
import { t } from '../i18n'

/** Strip UI-only / upload fields: only backend-saveable metadata survives. */
export function toMediaAttachment(att: ComposerAttachment): MediaAttachment | null {
  const storageRelPath = att.storageRelPath?.trim()
  if (!storageRelPath) return null
  return {
    id: att.id,
    kind: att.kind,
    mimeType: att.mimeType,
    fileName: att.fileName,
    sizeBytes: att.sizeBytes,
    storageRelPath,
    ...(att.remoteUrl?.trim() ? { remoteUrl: att.remoteUrl.trim() } : {}),
    ...(att.ossObjectKey?.trim() ? { ossObjectKey: att.ossObjectKey.trim() } : {}),
    ...(att.derivedText?.trim() ? { derivedText: att.derivedText } : {})
  }
}

/** Saveable attachments only (rows without a `storageRelPath` are dropped). */
export function toMediaAttachments(attachments: readonly ComposerAttachment[]): MediaAttachment[] {
  const out: MediaAttachment[] = []
  for (const att of attachments) {
    const media = toMediaAttachment(att)
    if (media) out.push(media)
  }
  return out
}

/** Rebuild composer rows from stored job attachments (edit-form hydrate). */
export function hydrateAttachments(
  media: readonly MediaAttachment[] | null | undefined
): ComposerAttachment[] {
  const out: ComposerAttachment[] = []
  const seen = new Set<string>()
  for (const item of media ?? []) {
    if (!item || typeof item !== 'object') continue
    const id = (item.id ?? '').trim()
    if (!id || seen.has(id)) continue
    seen.add(id)
    out.push({
      id,
      kind: item.kind,
      mimeType: item.mimeType,
      fileName: item.fileName,
      sizeBytes: item.sizeBytes,
      ...(item.storageRelPath?.trim() ? { storageRelPath: item.storageRelPath.trim() } : {}),
      ...(item.remoteUrl?.trim() ? { remoteUrl: item.remoteUrl.trim() } : {}),
      ...(item.ossObjectKey?.trim() ? { ossObjectKey: item.ossObjectKey.trim() } : {}),
      ...(item.derivedText?.trim() ? { derivedText: item.derivedText } : {}),
      ...(isPersistableAttachmentPreviewUrl(item.previewUrl)
        ? { previewUrl: item.previewUrl!.trim() }
        : {}),
      uploadState: 'done',
      uploadProgress: 100
    })
  }
  return out
}

/**
 * True while any attachment is still uploading / failed, or is marked done
 * without a stored path (so it could not be saved to the job).
 */
export function attachmentsHaveBlockingUploads(
  attachments: readonly ComposerAttachment[]
): boolean {
  return attachments.some(att => {
    const state = att.uploadState
    if (state === 'pending' || state === 'compressing' || state === 'uploading' || state === 'error') {
      return true
    }
    return !att.storageRelPath?.trim()
  })
}

export interface UseJobAttachmentsOptions {
  /** Attachment owner conversation (`cronjob-${jobId}`). */
  conversationId: () => string
  /** Initial attachment rows (already hydrated by the caller). */
  initial?: readonly ComposerAttachment[]
  /** Max upload bytes for non-video files; defaults to the composer limit. */
  uploadMaxBytes?: () => number | undefined
}

function readFileAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(typeof reader.result === 'string' ? reader.result : '')
    reader.onerror = () => reject(reader.error ?? new Error('FileReader failed'))
    reader.readAsDataURL(file)
  })
}

export function useJobAttachments(options: UseJobAttachmentsOptions) {
  const attachments = ref<ComposerAttachment[]>(options.initial ? [...options.initial] : [])
  const hint = ref<string | null>(null)

  const uploadControllers = new Map<string, AbortController>()

  function findRow(id: string): ComposerAttachment | undefined {
    return attachments.value.find(a => a.id === id)
  }

  function patchRow(id: string, patch: Partial<ComposerAttachment>) {
    attachments.value = attachments.value.map(a => (a.id === id ? { ...a, ...patch } : a))
  }

  function maxUploadBytes(): number {
    return composerAttachmentUploadMaxBytes(options.uploadMaxBytes?.())
  }

  function beginUpload(id: string): AbortController {
    uploadControllers.get(id)?.abort()
    const controller = new AbortController()
    uploadControllers.set(id, controller)
    return controller
  }

  function endUpload(id: string, controller: AbortController) {
    if (uploadControllers.get(id) === controller) uploadControllers.delete(id)
  }

  function isActiveUpload(id: string, controller: AbortController): boolean {
    const current = uploadControllers.get(id)
    return !current || current === controller
  }

  function abortUpload(id: string) {
    const controller = uploadControllers.get(id)
    if (!controller) return
    uploadControllers.delete(id)
    controller.abort()
  }

  function formatUploadError(err: unknown): string {
    if (isUploadAbortedError(err)) return uploadAbortedMessage()
    const msg = err instanceof Error ? err.message.trim() : String(err ?? '').trim()
    return msg || t('chat.uploadFailed')
  }

  async function persistAttachment(
    attachmentId: string,
    source: { file?: File; contentBase64?: string }
  ): Promise<void> {
    const row = findRow(attachmentId)
    if (!row) return
    const desktop = isTauriRuntime()
    const controller = beginUpload(attachmentId)
    const { signal } = controller
    patchRow(attachmentId, {
      uploadState: 'pending',
      uploadProgress: 0,
      uploadError: undefined
    })
    try {
      const conversationId = options.conversationId().trim()
      if (!conversationId) throw new Error(t('chat.missingUploadFile'))
      const fileName = row.fileName

      let uploadFile = source.file
      let contentBase64 = source.contentBase64

      if (!desktop && row.kind === 'image' && uploadFile) {
        patchRow(attachmentId, { uploadState: 'compressing', uploadProgress: 0 })
        uploadFile = await maybeCompressImageFile(uploadFile)
        if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
        if (uploadFile !== source.file) {
          patchRow(attachmentId, {
            mimeType: uploadFile.type || row.mimeType,
            fileName: uploadFile.name || row.fileName,
            sizeBytes: uploadFile.size
          })
        }
      }

      patchRow(attachmentId, { uploadState: 'uploading', uploadProgress: 0 })

      const onProgress = (progress: { loaded: number; total: number; percent: number }) => {
        if (signal.aborted) return
        patchRow(attachmentId, {
          uploadState: 'uploading',
          uploadProgress: Math.max(0, Math.min(100, Math.round(progress.percent))),
          uploadError: undefined
        })
      }
      const markRetrying = (attempt: number) => {
        if (signal.aborted) return
        patchRow(attachmentId, {
          uploadState: 'uploading',
          uploadProgress: 0,
          uploadError: t('chat.retryingUpload', { attempt })
        })
      }
      const onRetry = (attempt: number) => markRetrying(attempt)

      let storageRelPath: string
      if (!desktop) {
        if (!uploadFile) throw new Error(t('chat.missingUploadFile'))
        const fileForUpload = uploadFile
        storageRelPath = await withRetries(
          () =>
            saveChatAttachment(
              { conversationId, attachmentId, fileName: fileForUpload.name || fileName, file: fileForUpload },
              onProgress,
              { signal, onRetry }
            ),
          {
            maxAttempts: 3,
            baseDelayMs: 800,
            jitterRatio: 0.25,
            onRetry: (_err, nextAttempt) => markRetrying(nextAttempt)
          }
        )
      } else {
        if (!contentBase64?.trim()) {
          if (!uploadFile) throw new Error(t('chat.missingAttachmentContent'))
          const dataUrl = await readFileAsDataUrl(uploadFile)
          contentBase64 = dataUrlToBase64(dataUrl)
          if (!contentBase64.trim()) throw new Error(t('chat.emptyAttachmentContent'))
        }
        if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
        const base64 = contentBase64
        storageRelPath = await withRetries(
          () =>
            saveChatAttachment(
              { conversationId, attachmentId, fileName, contentBase64: base64 },
              onProgress,
              { signal, onRetry }
            ),
          {
            maxAttempts: 3,
            baseDelayMs: 800,
            jitterRatio: 0.25,
            onRetry: (_err, nextAttempt) => markRetrying(nextAttempt)
          }
        )
      }

      if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
      if (!isActiveUpload(attachmentId, controller)) return
      if (!findRow(attachmentId)) return
      patchRow(attachmentId, {
        storageRelPath: storageRelPath.trim(),
        uploadState: 'done',
        uploadProgress: 100,
        uploadError: undefined
      })
    } catch (err) {
      if (!isUploadAbortedError(err)) {
        console.error('[job-attachments] upload failed', attachmentId, err)
      }
      if (!findRow(attachmentId)) return
      if (!isActiveUpload(attachmentId, controller)) return
      patchRow(attachmentId, {
        uploadState: 'error',
        uploadError: formatUploadError(err)
      })
    } finally {
      endUpload(attachmentId, controller)
    }
  }

  async function addOne(file: File): Promise<void> {
    if (!isSupportedChatAttachmentFile(file)) {
      hint.value = t('chat.cannotAddAttachment', { name: file.name })
      return
    }
    if (isEmptyImageAttachmentFile(file)) {
      hint.value = t('chat.emptyAttachmentContent')
      return
    }
    const video = isVideoAttachmentFile(file)
    if (video && isTauriRuntime()) {
      // Desktop cannot stream a video upload for job attachments; skip safely.
      hint.value = t('settings.automation.attachmentVideoDesktopUnsupported')
      return
    }
    if (!video && file.size > maxUploadBytes()) {
      hint.value = composerAttachmentTooLargeMessage(file.name, maxUploadBytes())
      return
    }
    const attachment: ComposerAttachment = {
      id: randomUuid(),
      kind: mediaKindFromFile(file),
      mimeType: file.type || 'application/octet-stream',
      fileName: file.name,
      sizeBytes: file.size,
      uploadState: 'pending',
      uploadProgress: 0
    }
    const registered = registerComposerAttachmentFile({ attachment, file })
    attachments.value = [...attachments.value, registered]
    void persistAttachment(attachment.id, { file })
  }

  async function addFiles(files: readonly File[]): Promise<void> {
    hint.value = null
    await Promise.all(files.map(file => addOne(file)))
  }

  /** Drop the local reference only — never calls a delete-file API. */
  function remove(id: string) {
    abortUpload(id)
    releaseComposerAttachment(id)
    attachments.value = attachments.value.filter(a => a.id !== id)
  }

  function cancel(id: string) {
    const row = findRow(id)
    if (!row) return
    const state = row.uploadState
    if (state !== 'pending' && state !== 'compressing' && state !== 'uploading') return
    abortUpload(id)
    patchRow(id, { uploadState: 'error', uploadError: uploadAbortedMessage() })
  }

  async function retry(id: string): Promise<void> {
    const row = findRow(id)
    if (!row || row.uploadState !== 'error') return
    const file = getComposerAttachmentFile(row) ?? undefined
    const contentBase64 = getComposerAttachmentContentBase64(row) ?? undefined
    if (!file && !contentBase64?.trim()) {
      patchRow(id, { uploadState: 'error', uploadError: t('chat.cannotRetryMissingFile') })
      return
    }
    await persistAttachment(id, { file, contentBase64 })
  }

  function dispose() {
    for (const controller of uploadControllers.values()) controller.abort()
    uploadControllers.clear()
    for (const att of attachments.value) releaseComposerAttachment(att.id)
    attachments.value = []
  }

  /** Replace rows (edit hydrate / external reset); aborts any in-flight upload. */
  function hydrate(media: readonly MediaAttachment[]) {
    dispose()
    attachments.value = hydrateAttachments(media)
  }

  /** Replace rows with already-hydrated composer rows. */
  function replace(list: readonly ComposerAttachment[]) {
    dispose()
    attachments.value = [...list]
  }

  const hasBlockingUploads = computed(() => attachmentsHaveBlockingUploads(attachments.value))

  return {
    attachments,
    hint,
    hasBlockingUploads,
    addFiles,
    remove,
    cancel,
    retry,
    hydrate,
    replace,
    dispose,
    toMediaAttachments: () => toMediaAttachments(attachments.value)
  }
}

export type UseJobAttachmentsReturn = ReturnType<typeof useJobAttachments>
