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
  isGuestContainerPath,
  isLocalAbsPath,
  isUserFilesystemPath,
  resolveAttachmentAbsPath
} from './attachmentLocalPath'

beforeEach(() => {
  hoisted.tauri = true
  hoisted.getChatMediaLocalPath.mockClear()
})

describe('isGuestContainerPath', () => {
  it('recognises the container mount roots from env/mounts.rs', () => {
    // GUEST_DATA / GUEST_HOME：容器内坐标，宿主上没有。
    expect(isGuestContainerPath('/data')).toBe(true)
    expect(isGuestContainerPath('/data/media/chat/a.png')).toBe(true)
    expect(isGuestContainerPath('/home/pointer')).toBe(true)
    expect(isGuestContainerPath('/home/pointer/work/x.mp4')).toBe(true)
  })

  it('leaves host paths and lookalike prefixes alone', () => {
    expect(isGuestContainerPath('/Users/me/a.png')).toBe(false)
    expect(isGuestContainerPath('/home/star/notes.md')).toBe(false)
    expect(isGuestContainerPath('/datax/a.png')).toBe(false)
    expect(isGuestContainerPath('/data-archive/a.png')).toBe(false)
    expect(isGuestContainerPath('relative/a.png')).toBe(false)
  })
})

describe('isLocalAbsPath', () => {
  it('treats guest coordinates as "no local path" on desktop', () => {
    expect(isLocalAbsPath('/data/media/chat/a.png')).toBe(false)
    expect(isLocalAbsPath('/home/pointer/work/x.mp4')).toBe(false)
    expect(isLocalAbsPath('/Users/me/a.png')).toBe(true)
  })

  it('keeps the previous rule off desktop (no guest filtering there)', () => {
    hoisted.tauri = false
    expect(isLocalAbsPath('/data/media/chat/a.png')).toBe(isUserFilesystemPath('/data/media/chat/a.png'))
    expect(isLocalAbsPath('/Users/me/a.png')).toBe(true)
    expect(isLocalAbsPath('relative/a.png')).toBe(false)
  })
})

describe('resolveAttachmentAbsPath', () => {
  it('returns null for a guest localAbsPath on desktop (menu stays hidden)', async () => {
    const abs = await resolveAttachmentAbsPath({ localAbsPath: '/data/media/chat/a.png' }, 'c1')
    expect(abs).toBeNull()
    // 没有 storage rel 时也不该去问后端要本机路径。
    expect(hoisted.getChatMediaLocalPath).not.toHaveBeenCalled()
  })

  it('still returns a real host path on desktop', async () => {
    const abs = await resolveAttachmentAbsPath({ localAbsPath: '/Users/me/a.png' }, 'c1')
    expect(abs).toBe('/Users/me/a.png')
  })

  it('falls back to the session-aware storage rel resolver', async () => {
    const abs = await resolveAttachmentAbsPath(
      { localAbsPath: '/data/media/chat/a.png', storageRelPath: 'conv/a.png' },
      'c1'
    )
    expect(hoisted.getChatMediaLocalPath).toHaveBeenCalledWith('conv/a.png', 'c1')
    expect(abs).toBe('/Users/me/media/a.png')
  })

  it('returns null when the storage rel resolver refuses (sandbox conversation)', async () => {
    hoisted.getChatMediaLocalPath.mockRejectedValueOnce(new Error('沙箱里的媒体没有本机文件地址'))
    const abs = await resolveAttachmentAbsPath(
      { localAbsPath: '/data/media/chat/a.png', storageRelPath: 'conv/a.png' },
      'c1'
    )
    expect(abs).toBeNull()
  })
})
