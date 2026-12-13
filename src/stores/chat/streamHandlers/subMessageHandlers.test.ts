// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest'
import { handleSubMessageStart } from './subMessageHandlers'
import { ensureSubTrace } from '../../../lib/subAgentSession'
import {
  createMockStreamHandlerContext,
  sampleAssistantMessage,
  sampleConversation
} from './testUtils'
import type { AgentTrace, StreamEvent } from '../../../types/chat'

type SubMessageStart = Extract<StreamEvent, { kind: 'sub_message_start' }>

/**
 * The host row is what nests a sub-agent frame. `sub_message_start` is the event
 * that creates the frame, and it used to carry no parent id — so a run whose first
 * `agent_step` was missed (conversation switch, reconnect; that event is never
 * replayed) rendered under 「未关联的子 agent · 宿主行不在本回合」 for the whole run.
 */
function setup() {
  const conv = sampleConversation()
  const lead = sampleAssistantMessage('lead')
  lead.toolCalls = [
    { id: 'call-sub', name: 'run_subagent', arguments: '{}', status: 'running' }
  ]
  conv.messages.push(lead)
  return { conv, lead, ctx: createMockStreamHandlerContext([conv]) }
}

function event(over: Partial<SubMessageStart> = {}): SubMessageStart {
  return {
    kind: 'sub_message_start',
    conversationId: 'conv1',
    anchorMessageId: 'lead',
    scopedMessageId: 'child-1',
    traceId: 'task:coder',
    taskId: 'task',
    spawnDepth: 1,
    agentInstanceId: 'instance-1',
    ...over
  } as SubMessageStart
}

describe('handleSubMessageStart · host row linkage', () => {
  it('nests the frame under the host row the backend stamped', () => {
    const { lead, ctx } = setup()

    handleSubMessageStart(ctx, event({ parentToolCallId: 'call-sub' }))

    expect(lead.agentTrace?.[0]?.parentToolCallId).toBe('call-sub')
  })

  it('同一 spawn 的无 patch 建帧复用已存在那条，不再多出裸 trace', () => {
    const { lead, ctx } = setup()

    handleSubMessageStart(ctx, event({ parentToolCallId: 'call-sub' }))
    // 之后某个流事件拿不到 scoped 行，只会带着 traceId 回来 —— 不许再建一条。
    ensureSubTrace(lead, 'task:coder')

    expect(lead.agentTrace).toHaveLength(1)
    expect(lead.agentTrace?.[0]?.agentId).toBe('coder')
  })

  it('keeps an existing link when the event omits the parent', () => {
    const { lead, ctx } = setup()
    lead.agentTrace = [
      {
        id: 'instance-1',
        name: '氛围编程',
        role: 'worker',
        status: 'running',
        depth: 1,
        agentInstanceId: 'instance-1',
        parentToolCallId: 'call-sub'
      } as AgentTrace
    ]

    handleSubMessageStart(ctx, event())

    expect(lead.agentTrace?.[0]?.parentToolCallId).toBe('call-sub')
  })

  it('leaves the frame unlinked when neither the event nor an earlier step has it', () => {
    const { lead, ctx } = setup()

    handleSubMessageStart(ctx, event())

    expect(lead.agentTrace?.[0]?.parentToolCallId).toBeUndefined()
  })
})
