// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  UPLOAD_ABORTED_MESSAGE,
  isUploadAbortedError,
  mapUploadTransferPercent,
  postMultipartJson
} from './multipartUpload'

class FakeXMLHttpRequest {
  static last: FakeXMLHttpRequest | null = null
  upload: { onprogress?: (ev: ProgressEvent) => void; onload?: () => void } = {}
  onload?: () => void
  onerror?: () => void
  onabort?: () => void
  status = 200
  responseText = JSON.stringify({ ok: true })
  withCredentials = false
  open() {}
  send() {
    FakeXMLHttpRequest.last = this
  }
  abort() {
    this.onabort?.()
  }
}

describe('mapUploadTransferPercent', () => {
  it('maps mid-transfer bytes into 0–100', () => {
    expect(mapUploadTransferPercent(50, 100)).toBe(50)
    expect(mapUploadTransferPercent(0, 100)).toBe(0)
  })

  it('reaches 100% when all bytes are sent', () => {
    expect(mapUploadTransferPercent(100, 100)).toBe(100)
    expect(mapUploadTransferPercent(999, 1000)).toBe(100)
  })

  it('returns 0 for invalid totals', () => {
    expect(mapUploadTransferPercent(10, 0)).toBe(0)
    expect(mapUploadTransferPercent(10, -1)).toBe(0)
  })
})

describe('isUploadAbortedError', () => {
  it('detects cancelled uploads', () => {
    expect(isUploadAbortedError(new Error(UPLOAD_ABORTED_MESSAGE))).toBe(true)
    expect(isUploadAbortedError(new Error('网络错误'))).toBe(false)
  })
})

describe('postMultipartJson timeout', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    FakeXMLHttpRequest.last = null
    vi.stubGlobal('XMLHttpRequest', FakeXMLHttpRequest)
  })
  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it('resets the idle timeout when upload progress arrives', async () => {
    const promise = postMultipartJson<{ ok: boolean }>('/api/x', new FormData(), {
      timeoutMs: 1000
    })
    const xhr = FakeXMLHttpRequest.last!
    await vi.advanceTimersByTimeAsync(800)
    xhr.upload.onprogress?.({
      lengthComputable: true,
      loaded: 5,
      total: 10
    } as ProgressEvent)
    await vi.advanceTimersByTimeAsync(800)
    xhr.onload?.()
    await expect(promise).resolves.toEqual({ ok: true })
  })

  it('rejects with a retryable timeout error instead of an abort error', async () => {
    const promise = postMultipartJson('/api/x', new FormData(), { timeoutMs: 1000 })
    let caught: unknown
    const settled = promise.catch(err => {
      caught = err
    })
    await vi.advanceTimersByTimeAsync(1000)
    await settled
    expect(isUploadAbortedError(caught)).toBe(false)
    expect(String(caught)).toMatch(/超时|timed out/)
  })
})
