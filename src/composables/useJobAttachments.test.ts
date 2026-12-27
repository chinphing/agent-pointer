// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { ComposerAttachment, MediaAttachment } from '../types/chat'
import { i18n, t } from '../i18n'

const apiState = vi.hoisted(() => ({
  saveChatAttachment: vi.fn()
}))
vi.mock('../lib/api', () => apiState)

const runtimeState = vi.hoisted(() => ({ desktop: false }))
vi.mock('../lib/runtime', () => ({ isTauriRuntime: () => runtimeState.desktop }))

vi.mock('../lib/imageCompress', () => ({
  maybeCompressImageFile: vi.fn(async (file: File) => file)
}))

import {
  attachmentsHaveBlockingUploads,
  hydrateAttachments,
  toMediaAttachment,
  toMediaAttachments,
  useJobAttachments
} from './useJobAttachments'

function row(overrides: Partial<ComposerAttachment> = {}): ComposerAttachment {
  return {
    id: 'att-1',
    kind: 'document',
    mimeType: 'text/plain',
    fileName: 'notes.txt',
    sizeBytes: 5,
    uploadState: 'done',
    uploadProgress: 100,
    ...overrides
  }
}

function media(overrides: Partial<MediaAttachment> = {}): MediaAttachment {
  return {
    id: 'att-1',
    kind: 'image',
    mimeType: 'image/png',
    fileName: 'cover.png',
    sizeBytes: 2048,
    storageRelPath: 'cronjob-cron-1/att-1/cover.png',
    ...overrides
  }
}

beforeEach(() => {
  i18n.global.locale.value = 'zh-CN'
  runtimeState.desktop = false
  apiState.saveChatAttachment.mockReset()
})

describe('useJobAttachments 纯函数', () => {
  it('toMediaAttachments 只保留后端可存字段，丢弃未上传完成的附件', () => {
    const rows: ComposerAttachment[] = [
      row({
        id: 'a1',
        kind: 'image',
        mimeType: 'image/png',
        fileName: 'a.png',
        sizeBytes: 10,
        storageRelPath: ' cronjob-cron-1/a1/a.png ',
        remoteUrl: ' https://cdn.example/a.png ',
        ossObjectKey: ' oss/a1 ',
        previewUrl: 'blob:preview',
        localSourcePath: '/tmp/a.png'
      }),
      row({ id: 'a2', uploadState: 'uploading', uploadProgress: 40, storageRelPath: undefined })
    ]

    expect(toMediaAttachments(rows)).toEqual([
      {
        id: 'a1',
        kind: 'image',
        mimeType: 'image/png',
        fileName: 'a.png',
        sizeBytes: 10,
        storageRelPath: 'cronjob-cron-1/a1/a.png',
        remoteUrl: 'https://cdn.example/a.png',
        ossObjectKey: 'oss/a1'
      }
    ])
    expect(toMediaAttachment(rows[1])).toBeNull()
    // 已落盘的预览图 URL 不进后端字段
    expect(toMediaAttachment(rows[0])).not.toHaveProperty('previewUrl')
    expect(toMediaAttachment(rows[0])).not.toHaveProperty('uploadState')
  })

  it('hydrateAttachments 回填为 done 状态，去重并丢弃不可持久化的预览 URL', () => {
    const hydrated = hydrateAttachments([
      media({ previewUrl: 'https://cdn.example/cover.png' }),
      media({ id: 'att-1' }),
      media({ id: 'att-2', previewUrl: 'blob:http://localhost/xyz' }),
      media({ id: '' })
    ])

    expect(hydrated).toHaveLength(2)
    expect(hydrated[0]).toMatchObject({
      id: 'att-1',
      uploadState: 'done',
      uploadProgress: 100,
      storageRelPath: 'cronjob-cron-1/att-1/cover.png',
      previewUrl: 'https://cdn.example/cover.png'
    })
    expect(hydrated[1]).toMatchObject({ id: 'att-2', uploadState: 'done' })
    expect(hydrated[1]).not.toHaveProperty('previewUrl')
    expect(hydrateAttachments(null)).toEqual([])
    expect(hydrateAttachments(undefined)).toEqual([])
  })

  it('attachmentsHaveBlockingUploads 覆盖上传中 / 失败 / 缺少存储路径', () => {
    expect(attachmentsHaveBlockingUploads([])).toBe(false)
    expect(attachmentsHaveBlockingUploads([row({ storageRelPath: 'p' })])).toBe(false)
    expect(attachmentsHaveBlockingUploads([row({ uploadState: 'pending', storageRelPath: 'p' })])).toBe(
      true
    )
    expect(
      attachmentsHaveBlockingUploads([row({ uploadState: 'uploading', storageRelPath: 'p' })])
    ).toBe(true)
    expect(attachmentsHaveBlockingUploads([row({ uploadState: 'error', storageRelPath: 'p' })])).toBe(
      true
    )
    expect(attachmentsHaveBlockingUploads([row({ uploadState: 'done', storageRelPath: '' })])).toBe(
      true
    )
  })
})

describe('useJobAttachments 上传', () => {
  it('web 端以 cronjob-{jobId} 会话上传一次，完成后只保留 storageRelPath', async () => {
    apiState.saveChatAttachment.mockResolvedValue(' cronjob-cron-1/att/notes.txt ')
    const job = useJobAttachments({ conversationId: () => 'cronjob-cron-1' })
    const file = new File(['hello'], 'notes.txt', { type: 'text/plain' })

    await job.addFiles([file])
    await vi.waitFor(() => expect(job.attachments.value[0]?.uploadState).toBe('done'))

    expect(apiState.saveChatAttachment).toHaveBeenCalledTimes(1)
    const [payload] = apiState.saveChatAttachment.mock.calls[0]
    expect(payload).toMatchObject({
      conversationId: 'cronjob-cron-1',
      fileName: 'notes.txt',
      file
    })
    expect(payload.attachmentId).toBe(job.attachments.value[0].id)

    expect(job.attachments.value[0]).toMatchObject({
      kind: 'document',
      storageRelPath: 'cronjob-cron-1/att/notes.txt',
      uploadState: 'done',
      uploadProgress: 100
    })
    expect(job.hasBlockingUploads.value).toBe(false)
    expect(job.toMediaAttachments()).toEqual([
      {
        id: payload.attachmentId,
        kind: 'document',
        mimeType: 'text/plain',
        fileName: 'notes.txt',
        sizeBytes: 5,
        storageRelPath: 'cronjob-cron-1/att/notes.txt'
      }
    ])
  })

  it('上传失败进入 error 且阻止提交，retry 复用内存文件重新上传', async () => {
    apiState.saveChatAttachment.mockRejectedValueOnce(new Error('unsupported upload'))
    const job = useJobAttachments({ conversationId: () => 'cronjob-cron-2' })
    await job.addFiles([new File(['x'], 'bad.txt', { type: 'text/plain' })])
    await vi.waitFor(() => expect(job.attachments.value[0]?.uploadState).toBe('error'))

    expect(job.hasBlockingUploads.value).toBe(true)
    expect(job.toMediaAttachments()).toEqual([])
    const id = job.attachments.value[0].id

    apiState.saveChatAttachment.mockResolvedValueOnce('cronjob-cron-2/att/bad.txt')
    await job.retry(id)
    expect(job.attachments.value[0].uploadState).toBe('done')
    expect(job.attachments.value[0].storageRelPath).toBe('cronjob-cron-2/att/bad.txt')
    expect(job.hasBlockingUploads.value).toBe(false)
    expect(apiState.saveChatAttachment).toHaveBeenCalledTimes(2)
  })

  it('cancel 中止上传但保留行以便重试；remove 只解除引用不调用删除接口', async () => {
    apiState.saveChatAttachment.mockImplementation(
      (_payload: unknown, _onProgress: unknown, opts?: { signal?: AbortSignal }) =>
        new Promise((_resolve, reject) => {
          opts?.signal?.addEventListener('abort', () => reject(new Error('upload aborted')))
        })
    )
    const job = useJobAttachments({ conversationId: () => 'cronjob-cron-3' })
    await job.addFiles([new File(['x'], 'slow.txt', { type: 'text/plain' })])
    await vi.waitFor(() => expect(job.attachments.value[0]?.uploadState).toBe('uploading'))

    const id = job.attachments.value[0].id
    job.cancel(id)
    await vi.waitFor(() => expect(job.attachments.value[0]?.uploadState).toBe('error'))
    expect(job.attachments.value[0].uploadError).toBe(t('errors.uploadAborted'))
    expect(job.attachments.value).toHaveLength(1)

    job.remove(id)
    expect(job.attachments.value).toEqual([])
    // 只有上传接口被调用；不存在任何删除文件 API 调用
    expect(apiState.saveChatAttachment).toHaveBeenCalledTimes(1)
    expect(Object.keys(apiState)).toEqual(['saveChatAttachment'])
  })

  it('桌面端走 contentBase64 上传，视频给出提示且不崩溃', async () => {
    runtimeState.desktop = true
    apiState.saveChatAttachment.mockResolvedValue('cronjob-cron-4/att/desk.txt')
    const job = useJobAttachments({ conversationId: () => 'cronjob-cron-4' })

    await job.addFiles([new File(['hello'], 'desk.txt', { type: 'text/plain' })])
    await vi.waitFor(() => expect(job.attachments.value[0]?.uploadState).toBe('done'))
    const [payload] = apiState.saveChatAttachment.mock.calls[0]
    expect(payload.contentBase64).toBe('aGVsbG8=')
    expect(payload.file).toBeUndefined()

    apiState.saveChatAttachment.mockClear()
    await job.addFiles([new File(['v'], 'clip.mp4', { type: 'video/mp4' })])
    expect(apiState.saveChatAttachment).not.toHaveBeenCalled()
    expect(job.hint.value).toBe(t('settings.automation.attachmentVideoDesktopUnsupported'))
    expect(job.attachments.value).toHaveLength(1)
  })

  it('hydrate 用已存附件替换当前行，dispose 清空并中止上传', async () => {
    const job = useJobAttachments({ conversationId: () => 'cronjob-cron-5' })
    job.hydrate([media({ id: 'old-1' })])
    expect(job.attachments.value).toHaveLength(1)
    expect(job.attachments.value[0]).toMatchObject({ id: 'old-1', uploadState: 'done' })
    expect(job.hasBlockingUploads.value).toBe(false)

    job.hydrate([media({ id: 'new-1' })])
    expect(job.attachments.value.map(a => a.id)).toEqual(['new-1'])

    job.dispose()
    expect(job.attachments.value).toEqual([])
  })

  it('不支持的文件（空文件名）给出提示且不创建行', async () => {
    const job = useJobAttachments({ conversationId: () => 'cronjob-cron-6' })
    await job.addFiles([new File(['x'], '', { type: 'text/plain' })])
    expect(job.attachments.value).toEqual([])
    expect(apiState.saveChatAttachment).not.toHaveBeenCalled()
    expect(job.hint.value).toBe(t('chat.cannotAddAttachment', { name: '' }))
  })
})
