import { describe, expect, it } from 'vitest'
import { isComposerAttachmentSendable } from './attachmentSupport'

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
