import { describe, expect, it } from 'vitest'
import type { ChatMessage, MediaAttachment } from '../types/chat'
import { chatRetryPayload, retrySourceUserMessage } from './chatRetry'

function userMessage(id: string, content: string, attachments?: MediaAttachment[]): ChatMessage {
  return {
    id,
    role: 'user',
    content,
    status: 'done',
    createdAt: 1,
    ...(attachments ? { attachments } : {})
  }
}

function errorMessage(id: string): ChatMessage {
  return {
    id,
    role: 'assistant',
    content: '',
    status: 'error',
    createdAt: 2,
    errorMessage: '容器创建超时'
  }
}

const zip: MediaAttachment = {
  id: 'att-1',
  kind: 'file',
  mimeType: 'application/zip',
  fileName: '报销材料.zip',
  sizeBytes: 2048,
  storageRelPath: 'chat-attachments/c1/att-1/报销材料.zip'
}

describe('retrySourceUserMessage', () => {
  it('取失败消息前面最近的一条 user 消息', () => {
    const messages = [
      userMessage('u1', '第一轮'),
      { ...errorMessage('a1') },
      userMessage('u2', '第二轮'),
      errorMessage('a2')
    ]
    expect(retrySourceUserMessage(messages, 'a2')?.id).toBe('u2')
  })

  it('中间夹着其它行也仍然往前找', () => {
    const messages = [
      userMessage('u1', '原文'),
      { id: 'n1', role: 'assistant', content: '【提示】注入行', status: 'done', createdAt: 1 } as ChatMessage,
      errorMessage('a1')
    ]
    expect(retrySourceUserMessage(messages, 'a1')?.id).toBe('u1')
  })

  it('失败消息前面没有 user 消息时返回 null', () => {
    expect(retrySourceUserMessage([errorMessage('a1')], 'a1')).toBeNull()
    // 前面只有别的助手行（历史被裁剪）同样不可重试。
    expect(
      retrySourceUserMessage(
        [{ id: 'a0', role: 'assistant', content: '旧回复', status: 'done', createdAt: 1 }, errorMessage('a1')],
        'a1'
      )
    ).toBeNull()
  })

  it('消息不在列表里（未加载）时返回 null', () => {
    expect(retrySourceUserMessage([userMessage('u1', '原文')], 'missing')).toBeNull()
  })
})

describe('chatRetryPayload', () => {
  it('原样带出原文与附件引用（不复制实体、不改 id）', () => {
    const messages = [userMessage('u1', '把这份报销材料过一遍', [zip]), errorMessage('a1')]
    const payload = chatRetryPayload(messages, 'a1')
    expect(payload).not.toBeNull()
    expect(payload!.content).toBe('把这份报销材料过一遍')
    expect(payload!.attachments).toEqual([zip])
    expect(payload!.attachments[0]!.id).toBe('att-1')
    expect(payload!.attachments[0]!.storageRelPath).toBe(zip.storageRelPath)
  })

  it('只有附件没有文字时仍然可以重试', () => {
    const payload = chatRetryPayload([userMessage('u1', '', [zip]), errorMessage('a1')], 'a1')
    expect(payload?.attachments).toHaveLength(1)
    expect(payload?.content).toBe('')
  })

  it('既无文字也无附件时不给出重试入口', () => {
    expect(chatRetryPayload([userMessage('u1', '   '), errorMessage('a1')], 'a1')).toBeNull()
  })

  it('没有前置 user 消息时返回 null', () => {
    expect(chatRetryPayload([errorMessage('a1')], 'a1')).toBeNull()
  })
})
