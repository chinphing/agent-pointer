// @vitest-environment happy-dom

import { beforeEach, describe, expect, it, vi } from 'vitest'

const hoisted = vi.hoisted(() => ({
  tauri: true,
  previewChatMedia: vi.fn(async (_rel: string, _conv?: string | null) => ({
    dataBase64: 'QQ==',
    mimeType: 'image/png',
    fileName: 'image.png'
  })),
  previewMediaRef: vi.fn(async (_ref: string, _conv?: string | null) => ({
    dataBase64: 'QQ==',
    mimeType: 'image/png',
    fileName: 'image.png'
  }))
}))

vi.mock('./runtime', () => ({ isTauriRuntime: () => hoisted.tauri }))

vi.mock('./api', () => ({
  previewChatMedia: (rel: string, conv?: string | null) => hoisted.previewChatMedia(rel, conv),
  previewMediaRef: (ref: string, conv?: string | null) => hoisted.previewMediaRef(ref, conv)
}))

vi.mock('./chatMediaPreview', () => ({
  resolveVideoPreviewUrl: vi.fn(async () => null),
  videoPreviewUrlFromLocalPath: vi.fn(async () => null),
  videoPreviewUrlFromStorage: vi.fn(async () => null)
}))

import { resolveImagePreviewDataUrl } from './chatAttachmentLoad'
import type { RenderableAttachment } from './messageNormalizer'

function image(overrides: Partial<RenderableAttachment>): RenderableAttachment {
  return {
    id: 'a1',
    kind: 'image',
    fileName: 'image.png',
    mimeType: 'image/png',
    ...overrides
  } as RenderableAttachment
}

beforeEach(() => {
  hoisted.tauri = true
  hoisted.previewChatMedia.mockClear()
  hoisted.previewMediaRef.mockClear()
})

describe('resolveImagePreviewDataUrl', () => {
  it('reads a sandboxed attachment through storageRelPath, not the host path', async () => {
    // Sandboxed conversations record BOTH fields. The host absolute path is
    // invisible inside the environment, so resolving it there fails and the
    // bubble degrades to a file chip. storageRelPath is the readable one.
    const url = await resolveImagePreviewDataUrl(
      image({
        storageRelPath: 'data:attachments/conv/abc_image.png',
        localAbsPath: '/Users/me/.pointer/attachments/conv/abc_image.png',
        mediaRef: '/Users/me/.pointer/attachments/conv/abc_image.png'
      }),
      'conv'
    )

    expect(url).toBe('data:image/png;base64,QQ==')
    expect(hoisted.previewChatMedia).toHaveBeenCalledWith(
      'data:attachments/conv/abc_image.png',
      'conv'
    )
    expect(hoisted.previewMediaRef).not.toHaveBeenCalled()
  })

  it('falls back to the host path when storageRelPath preview fails', async () => {
    hoisted.previewChatMedia.mockRejectedValueOnce(new Error('storage preview failed'))
    const url = await resolveImagePreviewDataUrl(
      image({
        storageRelPath: 'data:attachments/conv/abc_image.png',
        localAbsPath: '/Users/me/.pointer/attachments/conv/abc_image.png',
        mediaRef: '/Users/me/.pointer/attachments/conv/abc_image.png'
      }),
      'conv'
    )

    expect(url).toBe('data:image/png;base64,QQ==')
    expect(hoisted.previewChatMedia).toHaveBeenCalledWith(
      'data:attachments/conv/abc_image.png',
      'conv'
    )
    expect(hoisted.previewMediaRef).toHaveBeenCalledWith(
      '/Users/me/.pointer/attachments/conv/abc_image.png',
      'conv'
    )
    expect(hoisted.previewMediaRef).toHaveBeenCalledTimes(1)
  })

  it('does not retry a container attachment through mediaRef when it equals storageRelPath', async () => {
    hoisted.previewChatMedia.mockRejectedValueOnce(new Error('storage preview failed'))
    await expect(
      resolveImagePreviewDataUrl(
        image({ storageRelPath: 'data:attachments/conv/abc_image.png' }),
        'conv'
      )
    ).rejects.toThrow('storage preview failed')

    expect(hoisted.previewChatMedia).toHaveBeenCalledTimes(1)
    expect(hoisted.previewMediaRef).not.toHaveBeenCalled()
  })

  it('still reads a host-only attachment by absolute path', async () => {
    const url = await resolveImagePreviewDataUrl(
      image({ localAbsPath: '/Users/me/Pictures/a.png', mediaRef: '/Users/me/Pictures/a.png' }),
      null
    )

    expect(url).toBe('data:image/png;base64,QQ==')
    expect(hoisted.previewMediaRef).toHaveBeenCalledWith('/Users/me/Pictures/a.png', null)
    expect(hoisted.previewChatMedia).not.toHaveBeenCalled()
  })

  it('returns null when the attachment has no locator at all', async () => {
    expect(await resolveImagePreviewDataUrl(image({}), 'conv')).toBeNull()
    expect(hoisted.previewChatMedia).not.toHaveBeenCalled()
    expect(hoisted.previewMediaRef).not.toHaveBeenCalled()
  })
})
