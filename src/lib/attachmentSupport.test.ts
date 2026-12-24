import { describe, expect, it } from 'vitest'
import {
  collectPastedImageFiles,
  isEmptyImageAttachmentFile,
  isComposerAttachmentSendable
} from './attachmentSupport'

describe('isComposerAttachmentSendable', () => {
  it('allows a web video after multipart upload', () => {
    expect(
      isComposerAttachmentSendable({
        kind: 'video',
        uploadState: 'done',
        storageRelPath: 'conv/video.mp4'
      })
    ).toBe(true)
  })

  it('allows a desktop video with a local source path', () => {
    expect(
      isComposerAttachmentSendable({
        kind: 'video',
        uploadState: 'done',
        localSourcePath: '/Users/me/video.mp4'
      })
    ).toBe(true)
  })

  it('still allows a legacy OSS video', () => {
    expect(
      isComposerAttachmentSendable({
        kind: 'video',
        uploadState: 'done',
        remoteUrl: 'https://oss.example/video.mp4'
      })
    ).toBe(true)
  })

  it('blocks a video with no persisted source', () => {
    expect(
      isComposerAttachmentSendable({
        kind: 'video',
        uploadState: 'done'
      })
    ).toBe(false)
  })

  it('blocks a video while it is uploading', () => {
    expect(
      isComposerAttachmentSendable({
        kind: 'video',
        uploadState: 'uploading',
        storageRelPath: 'conv/video.mp4'
      })
    ).toBe(false)
  })

  it('still requires storageRelPath for non-video attachments', () => {
    expect(
      isComposerAttachmentSendable({
        kind: 'image',
        uploadState: 'done',
        localSourcePath: '/Users/me/a.png'
      })
    ).toBe(false)
    expect(
      isComposerAttachmentSendable({
        kind: 'image',
        uploadState: 'done',
        storageRelPath: 'conv/a.png'
      })
    ).toBe(true)
  })
})

describe('isEmptyImageAttachmentFile', () => {
  it('flags zero-byte pasted images', () => {
    expect(
      isEmptyImageAttachmentFile({ name: 'image.png', type: 'image/png', size: 0 })
    ).toBe(true)
  })

  it('keeps non-empty images and zero-byte non-images', () => {
    expect(
      isEmptyImageAttachmentFile({ name: 'image.png', type: 'image/png', size: 42 })
    ).toBe(false)
    expect(
      isEmptyImageAttachmentFile({ name: 'empty.txt', type: 'text/plain', size: 0 })
    ).toBe(false)
  })
})

describe('collectPastedImageFiles', () => {
  const image = (size: number) =>
    ({ name: 'image.png', type: 'image/png', size }) as File

  it('drops a zero-byte clipboard image placeholder', () => {
    const result = collectPastedImageFiles([
      { kind: 'file', type: 'image/png', getAsFile: () => image(0) }
    ])
    expect(result.files).toEqual([])
    expect(result.sawEmptyImage).toBe(true)
  })

  it('keeps a readable pasted image and ignores non-image items', () => {
    const readable = image(42)
    const result = collectPastedImageFiles([
      { kind: 'string', type: 'text/plain', getAsFile: () => null },
      { kind: 'file', type: 'image/png', getAsFile: () => readable }
    ])
    expect(result.files).toEqual([readable])
    expect(result.sawEmptyImage).toBe(false)
  })
})
