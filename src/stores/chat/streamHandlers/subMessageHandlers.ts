import { ensureScopedChildMessage } from '../../../lib/subAgentMessages'
import { ensureSubTrace } from '../../../lib/subAgentSession'
import { resolveTraceAgentId } from '../../../lib/subAgentStats'
import { closeAbandonedEmptyAssistantShells } from '../helpers'
import type { StreamEvent } from '../../../types/chat'
import type { StreamHandlerContext } from './types'

type SubMessageStart = Extract<StreamEvent, { kind: 'sub_message_start' }>

export function handleSubMessageStart(ctx: StreamHandlerContext, e: SubMessageStart) {
  ctx.ensureImConversation(e.conversationId)
  const found = ctx.findMessage(e.anchorMessageId, e.conversationId)
  const conv = found?.conv ?? ctx.conversations.value.find(c => c.id === e.conversationId)
  const anchor = found?.msg
  if (!conv || !anchor) {
    console.warn('[stream] sub_message_start: anchor message missing', e.anchorMessageId)
    return
  }
  const trace = ensureSubTrace(anchor, e.agentInstanceId.trim() || e.traceId, {
    depth: e.spawnDepth,
    agentInstanceId: e.agentInstanceId,
    taskId: e.taskId,
    // 身份键：`findSubTrace` 的 legacy 分支靠 task + agent 认帧。这里不写 agentId，
    // 后续那些拿不到 scoped 行的流事件会走 `ensureSubTrace(msg, traceId)`（无 patch），
    // 认不出这帧，于是在同一条消息上再建一条 `task:agent` 的裸 trace —— 同屏两份，
    // 其中一份没有宿主行，挂出「未关联的子 agent · 宿主行不在本回合」。
    agentId: resolveTraceAgentId({ id: e.traceId }) || undefined,
    // Backend-stamped host row. Without it the frame is `unbound` until a later
    // `agent_step` (or a reload) supplies the link — the banner users saw.
    parentToolCallId: e.parentToolCallId
  })
  if (trace.session) {
    delete trace.session.thoughts
    delete trace.session.reasoning
    delete trace.session.toolNamePreview
    delete trace.session.responseTextDraft
    trace.session.contentStreaming = true
  }
  const child = ensureScopedChildMessage(conv, e.anchorMessageId, e.scopedMessageId, {
    traceId: e.traceId,
    taskId: e.taskId,
    spawnDepth: e.spawnDepth,
    agentInstanceId: e.agentInstanceId
  })
  ctx.notifyScopedStreamWrite(conv, anchor, child, e.traceId)
  closeAbandonedEmptyAssistantShells(conv, e.scopedMessageId, {
    agentInstanceId: e.agentInstanceId,
    anchorMessageId: e.anchorMessageId,
    traceId: e.traceId
  })
  anchor.status = 'streaming'
  conv.updatedAt = Date.now()
}
