// @vitest-environment happy-dom

import { beforeEach, describe, expect, it, vi } from 'vitest'

const hoisted = vi.hoisted(() => ({
  tauri: true,
  getChatMediaLocalPath: vi.fn(async (_rel: string, _conv?: string | null) => '/Users/me/media/a.png')
}))

vi.mock('./runtime', () => ({ isTauriRuntime: () => hoisted.tauri }))

vi.mock('./tauri', () => ({
  getChatMediaLocalPath: (rel: string, conv?: string | null) =>
    hoisted.getChatMediaLocalPath(rel, conv)
}))

import {
  isLocalAbsPath,
  isUserFilesystemPath,
  resolveAttachmentAbsPath
} from './attachmentLocalPath'

beforeEach(() => {
  hoisted.tauri = true
  hoisted.getChatMediaLocalPath.mockClear()
})

describe('isLocalAbsPath', () => {
  it('treats any absolute path as a local path (backend decides sandbox)', () => {
    // 后端只在宿主档位填 localAbsPath；前端不再按 `/data`、`/home/pointer` 猜环境。
    expect(isLocalAbsPath('/Users/me/a.png')).toBe(true)
    expect(isLocalAbsPath('/data/media/chat/a.png')).toBe(true)
    expect(isLocalAbsPath('/home/pointer/work/x.mp4')).toBe(true)
  })

  it('keeps the previous rule off desktop', () => {
    hoisted.tauri = false
    expect(isLocalAbsPath('/data/media/chat/a.png')).toBe(isUserFilesystemPath('/data/media/chat/a.png'))
    expect(isLocalAbsPath('/Users/me/a.png')).toBe(true)
    expect(isLocalAbsPath('relative/a.png')).toBe(false)
  })
})

describe('resolveAttachmentAbsPath', () => {
  it('returns the localAbsPath the backend filled (host tier only)', async () => {
    const abs = await resolveAttachmentAbsPath({ localAbsPath: '/data/media/chat/a.png' }, 'c1')
    expect(abs).toBe('/data/media/chat/a.png')
    // 有本机路径时不该再问后端要。
    expect(hoisted.getChatMediaLocalPath).not.toHaveBeenCalled()
  })

  it('still returns a real host path on desktop', async () => {
    const abs = await resolveAttachmentAbsPath({ localAbsPath: '/Users/me/a.png' }, 'c1')
    expect(abs).toBe('/Users/me/a.png')
  })

  it('falls back to the session-aware storage rel resolver', async () => {
    const abs = await resolveAttachmentAbsPath(
      { storageRelPath: 'conv/a.png' },
      'c1'
    )
    expect(hoisted.getChatMediaLocalPath).toHaveBeenCalledWith('conv/a.png', 'c1')
    expect(abs).toBe('/Users/me/media/a.png')
  })

  it('returns null when the storage rel resolver refuses (sandbox conversation)', async () => {
    hoisted.getChatMediaLocalPath.mockRejectedValueOnce(new Error('沙箱里的媒体没有本机文件地址'))
    const abs = await resolveAttachmentAbsPath(
      { storageRelPath: 'conv/a.png' },
      'c1'
    )
    expect(abs).toBeNull()
  })
})
