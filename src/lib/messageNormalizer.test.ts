import { describe, expect, it } from 'vitest'
import {
  cronPromptParts,
  splitCronPromptText,
  splitSkillInjections,
  stripWireAttachmentFields,
  userMessageDisplayContent
} from './messageNormalizer'
import type { ChatMessage, MediaAttachment } from '../types/chat'

function att(over: Partial<MediaAttachment>): MediaAttachment {
  return {
    id: 'a1',
    kind: 'image',
    mimeType: 'image/png',
    fileName: 'x.png',
    sizeBytes: 10,
    ...over
  }
}

function msg(attachments: MediaAttachment[]): ChatMessage {
  return { id: 'm1', role: 'user', content: 'hi', status: 'done', createdAt: 0, attachments }
}

describe('stripWireAttachmentFields', () => {
  it('strips data: previewUrl before disk persist (UI-only base64)', () => {
    const [out] = stripWireAttachmentFields([
      msg([att({ previewUrl: 'data:image/png;base64,QUJD' })])
    ])
    expect(out.attachments?.[0].previewUrl).toBeUndefined()
  })

  it('keeps https previewUrl (OSS remote)', () => {
    const [out] = stripWireAttachmentFields([
      msg([att({ previewUrl: 'https://cdn.example.com/x.png' })])
    ])
    expect(out.attachments?.[0].previewUrl).toBe('https://cdn.example.com/x.png')
  })

  it('keeps audio contentBase64 when no storageRelPath', () => {
    const [out] = stripWireAttachmentFields([
      msg([att({ kind: 'audio', mimeType: 'audio/mpeg', contentBase64: 'QUJD' })])
    ])
    expect(out.attachments?.[0].contentBase64).toBe('QUJD')
  })

  it('strips contentBase64 when storageRelPath is present', () => {
    const [out] = stripWireAttachmentFields([
      msg([att({ contentBase64: 'QUJD', storageRelPath: 'conv/a1.mp3' })])
    ])
    expect(out.attachments?.[0].contentBase64).toBeUndefined()
    expect(out.attachments?.[0].storageRelPath).toBe('conv/a1.mp3')
  })

  it('strips legacy data: previewUrl reloaded from disk on hydration', () => {
    const [out] = stripWireAttachmentFields([
      msg([
        att({
          previewUrl: 'data:image/png;base64,QUJD',
          storageRelPath: 'conv/a1.png'
        })
      ])
    ])
    expect(out.attachments?.[0].previewUrl).toBeUndefined()
    expect(out.attachments?.[0].storageRelPath).toBe('conv/a1.png')
  })
})

describe('userMessageDisplayContent', () => {
  it('prefers uiBindings.bubbleText over full content', () => {
    expect(
      userMessageDisplayContent({
        id: 'p0',
        role: 'user',
        content: '后台任务已完成。\n\nfull body for the model\nalready claimed',
        status: 'done',
        createdAt: 0,
        uiBindings: {
          hostKind: 'idle_job_push',
          bubbleText: '后台任务已完成。',
        },
      })
    ).toBe('后台任务已完成。')
  })

  it('prefers a specific idle-push bubbleText over headings in content', () => {
    expect(
      userMessageDisplayContent({
        id: 'p0b',
        role: 'user',
        content: '后台任务已完成。\n\n### 搜索登录\nkind: subagent\nstatus: completed\njobId: job_a\n',
        status: 'done',
        createdAt: 0,
        uiBindings: {
          hostKind: 'idle_job_push',
          bubbleText: '后台任务已完成：铺线 1',
        },
      })
    ).toBe('后台任务已完成：铺线 1')
  })

  it('enriches a generic idle-push bubble from job headings in content', () => {
    expect(
      userMessageDisplayContent({
        id: 'p0c',
        role: 'user',
        content:
          '后台任务已完成。\n\n### 线 1（约堡都会区）\nkind: subagent\nstatus: completed\njobId: job_a\n\n### 线 2\nkind: subagent\nstatus: failed\njobId: job_b\n',
        status: 'done',
        createdAt: 0,
        uiBindings: {
          hostKind: 'idle_job_push',
          bubbleText: '后台任务已完成。',
        },
      })
    ).toBe('后台任务已完成：线 1（约堡都会区）、线 2')
  })

  it('summarizes more than two idle-push headings and uses failure prefix', () => {
    expect(
      userMessageDisplayContent({
        id: 'p0d',
        role: 'user',
        content:
          '后台任务已完成。\n\n### 线 1\nkind: subagent\nstatus: failed\njobId: a\n\n### 线 2\nkind: subagent\nstatus: failed\njobId: b\n\n### 线 3\nkind: subagent\nstatus: failed\njobId: c\n',
        status: 'done',
        createdAt: 0,
        uiBindings: { hostKind: 'idle_job_push' },
      })
    ).toBe('后台任务失败：线 1、线 2 等 3 个')
  })

  it('falls back to short line when only hostKind is set', () => {
    expect(
      userMessageDisplayContent({
        id: 'p1',
        role: 'user',
        content: '后台任务已完成。\n\nThese finished background results are in this turn.\n',
        status: 'done',
        createdAt: 0,
        uiBindings: { hostKind: 'idle_job_push' },
      })
    ).toBe('后台任务已完成。')
  })

  it('shows full content when uiBindings is absent', () => {
    expect(
      userMessageDisplayContent({
        id: 'p2',
        role: 'user',
        content: '后台任务已完成。\n\nalready claimed\nbody',
        status: 'done',
        createdAt: 0,
      })
    ).toBe('后台任务已完成。\n\nalready claimed\nbody')
  })
})

describe('cronPromptParts', () => {
  const HINT =
    '[IMPORTANT: You are running as a scheduled cron job. DELIVERY: report only.]'

  it('splits the fixed cron hint from the job prompt', () => {
    expect(splitCronPromptText(`${HINT}\n\n检查今天的日报`)).toEqual({
      fixedPrompt: HINT,
      taskPrompt: '检查今天的日报',
    })
  })

  it('hides the fixed hint from the user bubble and keeps the job prompt', () => {
    expect(
      userMessageDisplayContent({
        id: 'c1',
        role: 'user',
        content: `${HINT}\n\n检查今天的日报`,
        status: 'done',
        createdAt: 0,
      })
    ).toBe('检查今天的日报')
  })

  it('returns null for ordinary messages and malformed hints', () => {
    expect(splitCronPromptText('普通消息')).toBeNull()
    expect(splitCronPromptText(`${HINT}`)).toBeNull()
    expect(splitCronPromptText(`${HINT}\nno blank line`)).toBeNull()
    expect(
      cronPromptParts({
        id: 'a1',
        role: 'assistant',
        content: `${HINT}\n\n检查今天的日报`,
        status: 'done',
        createdAt: 0,
      })
    ).toBeNull()
  })

  it('leaves ordinary messages unchanged in the bubble', () => {
    expect(
      userMessageDisplayContent({
        id: 'u9',
        role: 'user',
        content: '普通消息',
        status: 'done',
        createdAt: 0,
      })
    ).toBe('普通消息')
  })
})

describe('splitSkillInjections', () => {
  const block = (name: string, path: string, body: string) =>
    `<skill>\n<name>${name}</name>\n<path>${path}</path>\n${body}\n</skill>`

  it('strips a single trailing skill block and returns the user text', () => {
    const { userText, skills } = splitSkillInjections(
      `帮我处理文档\n\n${block('pdf', '/skills/pdf/SKILL.md', 'BODY')}`
    )
    expect(userText).toBe('帮我处理文档')
    expect(skills).toEqual([{ name: 'pdf', path: '/skills/pdf/SKILL.md', body: 'BODY' }])
  })

  it('strips multiple consecutive trailing skill blocks', () => {
    const content = [
      '两个技能',
      block('a', '/a/SKILL.md', 'BODY A'),
      block('b', '/b/SKILL.md', 'BODY B'),
    ].join('\n\n')
    const { userText, skills } = splitSkillInjections(content)
    expect(userText).toBe('两个技能')
    expect(skills.map(s => s.name)).toEqual(['a', 'b'])
  })

  it('is idempotent when there are no skill blocks', () => {
    const { userText, skills } = splitSkillInjections('普通消息')
    expect(userText).toBe('普通消息')
    expect(skills).toEqual([])
  })

  it('does not strip a <skill> block in the middle of the text', () => {
    const content = `开头\n\n${block('a', '/a/SKILL.md', 'BODY')}\n\n结尾`
    const { userText, skills } = splitSkillInjections(content)
    expect(userText).toBe(content)
    expect(skills).toEqual([])
  })

  it('does not treat plain <skill> tags without name/path as injected blocks', () => {
    const content = '讲讲 <skill> 标签\n\n<skill>plain</skill>'
    const { userText, skills } = splitSkillInjections(content)
    expect(userText).toBe(content)
    expect(skills).toEqual([])
  })

  it('hides trailing skill blocks from userMessageDisplayContent', () => {
    expect(
      userMessageDisplayContent({
        id: 's1',
        role: 'user',
        content: `用户原文\n\n${block('pdf', '/skills/pdf/SKILL.md', 'BODY')}`,
        status: 'done',
        createdAt: 0,
      })
    ).toBe('用户原文')
  })

  it('honours an empty bubbleText instead of falling back to content', () => {
    expect(
      userMessageDisplayContent({
        id: 's2',
        role: 'user',
        content: `用户原文\n\n${block('pdf', '/skills/pdf/SKILL.md', 'BODY')}`,
        status: 'done',
        createdAt: 0,
        uiBindings: { bubbleText: '' },
      })
    ).toBe('')
  })
})
