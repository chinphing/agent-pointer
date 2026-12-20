// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  postMultipartJson: vi.fn()
}))

vi.mock('./multipartUpload', async importOriginal => {
  const actual = await importOriginal<typeof import('./multipartUpload')>()
  return { ...actual, postMultipartJson: mocks.postMultipartJson }
})

import { saveChatAttachment } from './web'

describe('saveChatAttachment chunked upload', () => {
  beforeEach(() => {
    mocks.postMultipartJson.mockReset()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('uploads large files in sequential chunks and reports overall progress', async () => {
    const chunkSize = 4 * 1024 * 1024
    const size = 2 * chunkSize + 123
    const file = new File([new Uint8Array(size)], 'big.mp4', { type: 'video/mp4' })
    mocks.postMultipartJson
      .mockResolvedValueOnce({ nextOffset: chunkSize })
      .mockResolvedValueOnce({ nextOffset: 2 * chunkSize })
      .mockResolvedValueOnce({ storageRelPath: 'data:attachments/c/big.mp4' })

    const progress: Array<{ loaded: number; total: number; percent: number }> = []
    const result = await saveChatAttachment(
      { conversationId: 'c', attachmentId: 'a', fileName: 'big.mp4', file },
      p => progress.push(p)
    )

    expect(result).toBe('data:attachments/c/big.mp4')
    expect(mocks.postMultipartJson).toHaveBeenCalledTimes(3)
    const firstForm = mocks.postMultipartJson.mock.calls[0][1] as FormData
    expect(firstForm.get('offset')).toBe('0')
    expect(firstForm.get('totalSize')).toBe(String(size))
    expect(firstForm.get('isLast')).toBe('false')
    const lastForm = mocks.postMultipartJson.mock.calls[2][1] as FormData
    expect(lastForm.get('offset')).toBe(String(2 * chunkSize))
    expect(lastForm.get('isLast')).toBe('true')
    expect(progress[progress.length - 1]).toEqual({ loaded: size, total: size, percent: 100 })
  })

  it('retries a failed chunk from the same offset', async () => {
    vi.useFakeTimers()
    const chunkSize = 4 * 1024 * 1024
    const size = 2 * chunkSize + 123
    const file = new File([new Uint8Array(size)], 'big.mp4', { type: 'video/mp4' })
    mocks.postMultipartJson
      .mockRejectedValueOnce(new Error('网络错误，上传失败'))
      .mockResolvedValueOnce({ nextOffset: chunkSize })
      .mockResolvedValueOnce({ nextOffset: 2 * chunkSize })
      .mockResolvedValueOnce({ storageRelPath: 'data:attachments/c/big.mp4' })

    const onRetry = vi.fn()
    const promise = saveChatAttachment(
      { conversationId: 'c', attachmentId: 'a', fileName: 'big.mp4', file },
      undefined,
      { onRetry }
    )
    await vi.runAllTimersAsync()
    await expect(promise).resolves.toBe('data:attachments/c/big.mp4')

    expect(mocks.postMultipartJson).toHaveBeenCalledTimes(4)
    const retryForm = mocks.postMultipartJson.mock.calls[1][1] as FormData
    expect(retryForm.get('offset')).toBe('0')
    expect(onRetry).toHaveBeenCalledWith(2)
  })
})
