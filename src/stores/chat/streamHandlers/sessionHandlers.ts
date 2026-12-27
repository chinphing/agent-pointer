import { isImConversation } from '../../../lib/channel-labels'
import { maybeUpdateConversationTitle } from '../../../lib/conversationTitle'
import { dedupeImInboundUserMessages } from '../../../lib/imMessageDedupe'
import {
  isDiscardableEmptyAssistantOnCancel,
  isEphemeralDesktopNoticeMessage
} from '../../../lib/assistantMessageKind'
import { flushStreamDeltaBuffers } from '../../../lib/reasoningDeltaBatch'
import { isRealUserTaskMessage } from '../../../lib/threadLayoutGlue'
import { isScopedSubMessage } from '../../../lib/subAgentMessages'
import { notifyChannelPairingPending } from '../../../lib/channelPairingPendingBus'
import {
  disarmTaskCompleteAudio,
  playTaskCompleteSoundIfEnabled
} from '../../../lib/taskCompleteSound'
import {
  hasActiveTurn,
  peekActiveTurn,
  recordTurnDone,
  recordTurnDoneWithSpan
} from '../../../lib/turnElapsed'
import { recordTurnStatus } from '../../../lib/turnStatus'
import { useSkillsStore } from '../../skills'
import { useSettingsStore } from '../../settings'
import type { ChatMessage, StreamEvent } from '../../../types/chat'
import {
  markTrailingAssistantCancelled,
  normalizeInterruptedAssistantStatuses,
  removeAssistantMessage,
  removeTrailingDiscardableEmptyAssistant
} from '../helpers'
import type { StreamHandlerContext } from './types'

type UiToast = Extract<StreamEvent, { kind: 'ui_toast' }>
type ChannelPairingPending = Extract<StreamEvent, { kind: 'channel_pairing_pending' }>
type ToolRoundsExhausted = Extract<StreamEvent, { kind: 'tool_rounds_exhausted' }>
type WorkspaceUpdated = Extract<StreamEvent, { kind: 'workspace_updated' }>
type ComputerMonitorPickRequired = Extract<StreamEvent, { kind: 'computer_monitor_pick_required' }>
type ComputerMonitorUpdated = Extract<StreamEvent, { kind: 'computer_monitor_updated' }>
type SkillsUpdated = Extract<StreamEvent, { kind: 'skills_updated' }>
type ImSessionForked = Extract<StreamEvent, { kind: 'im_session_forked' }>
type ImSessionAgentChanged = Extract<StreamEvent, { kind: 'im_session_agent_changed' }>
type UserMessageAttachmentsUpdated = Extract<StreamEvent, { kind: 'user_message_attachments_updated' }>
type UserMessageContentUpdated = Extract<StreamEvent, { kind: 'user_message_content_updated' }>
type InjectedUserMessage = Extract<StreamEvent, { kind: 'injected_user_message' }>
type InjectedAssistantMessage = Extract<StreamEvent, { kind: 'injected_assistant_message' }>
type InjectedAssistantMessageUpdate = Extract<StreamEvent, { kind: 'injected_assistant_message_update' }>
type AssistantRoundScreen = Extract<StreamEvent, { kind: 'assistant_round_screen' }>
type StreamError = Extract<StreamEvent, { kind: 'error' }>
type StreamCancelled = Extract<StreamEvent, { kind: 'cancelled' }>
type Done = Extract<StreamEvent, { kind: 'done' }>
type BackgroundJobs = Extract<StreamEvent, { kind: 'background_jobs' }>

export function handleUiToast(ctx: StreamHandlerContext, e: UiToast) {
  if (e.conversationId && e.conversationId !== ctx.currentId.value) return
  const lv = e.level
  const level: 'success' | 'warning' | 'error' =
    lv === 'error' ? 'error' : lv === 'warning' ? 'warning' : 'success'
  ctx.showUiToast(e.message, level)
}

export function handleChannelPairingPending(e: ChannelPairingPending) {
  notifyChannelPairingPending({
    channel: e.channel,
    accountId: e.accountId,
    code: e.code,
    senderId: e.senderId,
    issuedAt: e.issuedAt
  })
}

export function handleToolRoundsExhausted(_ctx: StreamHandlerContext, _e: ToolRoundsExhausted) {
  // Kept for older streams. Tool-round cap is shown once as StreamEvent.Error
  // on the assistant row; do not insert a second 【提示】 bubble.
}

function isLegacySandboxWorkspace(path: string): boolean {
  const normalized = path.replace(/\\/g, '/')
  return normalized.includes('/session-sandboxes/') || normalized.includes('/coder-sandboxes/')
}

export function handleWorkspaceUpdated(ctx: StreamHandlerContext, e: WorkspaceUpdated) {
  // 临时工作区（本次回落到默认目录）不提示、也不改会话状态：
  // 项目工作区是配置一次就固定的，没有「让用户去换一个」的动作可做。
  if (e.isEphemeralSandbox) {
    return
  }
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (!conv || isImConversation(e.conversationId)) {
    return
  }
  // 非空工作区是权威值，不随后端事件改写；旧 sandbox 路径例外，
  // 它需要接收后端回落的默认工作区。
  const current = conv.workspaceRoot?.trim() ?? ''
  if (current && !isLegacySandboxWorkspace(current)) {
    return
  }
  conv.workspaceRoot = e.workspaceRoot
  conv.updatedAt = Date.now()
  ctx.markMetaDirty(e.conversationId)
}

export function handleComputerMonitorPickRequired(
  ctx: StreamHandlerContext,
  e: ComputerMonitorPickRequired
) {
  ctx.computerMonitorPickRequest.value = {
    conversationId: e.conversationId,
    messageId: e.messageId,
    toolCallId: e.toolCallId,
    monitors: e.monitors
  }
}

export function handleComputerMonitorUpdated(ctx: StreamHandlerContext, e: ComputerMonitorUpdated) {
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (conv) {
    conv.computerMonitorId = e.monitorId ?? undefined
    conv.updatedAt = Date.now()
    ctx.markMetaDirty(e.conversationId)
  }
}

export function handleSkillsUpdated(_ctx: StreamHandlerContext, _e: SkillsUpdated) {
  // Backend already persisted agentSkillState[lead]; refresh catalog + settings.
  void useSkillsStore().load({ rescan: true })
  void useSettingsStore().load()
}

export function handleImSessionForked(ctx: StreamHandlerContext, e: ImSessionForked) {
  ctx.ensureImConversation(e.conversationId, e.title)
  const forked = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (forked) {
    ctx.applySessionAgentToConversation(forked, e.leadAgentId)
  }
  ctx.currentId.value = e.conversationId
  ctx.loadActiveComposerDraft(e.conversationId)
  ctx.markMetaDirty(e.conversationId)
}

export function handleImSessionAgentChanged(ctx: StreamHandlerContext, e: ImSessionAgentChanged) {
  ctx.ensureImConversation(e.conversationId)
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (conv) {
    ctx.applySessionAgentToConversation(conv, e.leadAgentId)
    ctx.markMetaDirty(e.conversationId)
  }
}

export function handleUserMessageAttachmentsUpdated(
  ctx: StreamHandlerContext,
  e: UserMessageAttachmentsUpdated
) {
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (!conv) return
  const msg = conv.messages.find(m => m.id === e.messageId)
  if (!msg) return
  msg.attachments = e.attachments
  if (e.content !== undefined) msg.content = e.content
  conv.updatedAt = Date.now()
}

/**
 * 用户消息正文更新（本轮注入 `<skill>` 块 / 写入 bubbleText）。
 * 只更新已有消息的 content / uiBindings，不触发 IM dedupe、标题或列表副作用。
 */
export function handleUserMessageContentUpdated(
  ctx: StreamHandlerContext,
  e: UserMessageContentUpdated
) {
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (!conv) return
  const msg = conv.messages.find(m => m.id === e.messageId)
  if (!msg) return
  msg.content = e.content
  if (e.uiBindings !== undefined) msg.uiBindings = e.uiBindings
}

export function handleInjectedUserMessage(ctx: StreamHandlerContext, e: InjectedUserMessage) {
  ctx.ensureImConversation(e.conversationId)
  ctx.ensureCronStreamConversation(e.conversationId)
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (!conv) return
  const existing = conv.messages.find(m => m.id === e.messageId)
  if (existing) {
    existing.content = e.content
    if (e.attachments?.length) existing.attachments = e.attachments
    if (e.uiBindings) existing.uiBindings = e.uiBindings
  } else {
    conv.messages.push({
      id: e.messageId,
      role: 'user',
      content: e.content,
      status: 'done',
      createdAt: Date.now(),
      ...(e.attachments?.length ? { attachments: e.attachments } : {}),
      ...(e.uiBindings ? { uiBindings: e.uiBindings } : {})
    })
  }
  conv.messages = dedupeImInboundUserMessages(e.conversationId, conv.messages)
  maybeUpdateConversationTitle(conv)
  conv.updatedAt = Date.now()
  // IM / injected user rows enter memory outside hydrate — stamp creation time.
  ctx.markUserMessageViewed(e.conversationId, e.messageId, Date.now())
}

export function handleInjectedAssistantMessage(
  ctx: StreamHandlerContext,
  e: InjectedAssistantMessage
) {
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (!conv) return
  const existingRow = conv.messages.find(m => m.id === e.messageId)
  if (
    existingRow &&
    existingRow.role === 'assistant' &&
    isEphemeralDesktopNoticeMessage(existingRow)
  ) {
    existingRow.content = e.content
    conv.updatedAt = Date.now()
    ctx.scheduleDesktopNoticeRemoval(e.conversationId, e.messageId)
    return
  }
  if (existingRow) return
  const row: ChatMessage = {
    id: e.messageId,
    role: 'assistant',
    content: e.content,
    status: 'done',
    createdAt: Date.now(),
    toolCalls: []
  }
  const last = conv.messages[conv.messages.length - 1]
  if (last?.role === 'assistant' && last.status === 'streaming') {
    conv.messages.splice(conv.messages.length - 1, 0, row)
  } else {
    conv.messages.push(row)
  }
  conv.updatedAt = Date.now()
  ctx.scheduleDesktopNoticeRemoval(e.conversationId, e.messageId)
}

export function handleInjectedAssistantMessageUpdate(
  ctx: StreamHandlerContext,
  e: InjectedAssistantMessageUpdate
) {
  const conv = ctx.conversations.value.find(c => c.id === e.conversationId)
  if (!conv) return
  const msg = conv.messages.find(m => m.id === e.messageId)
  if (msg && msg.role === 'assistant' && isEphemeralDesktopNoticeMessage(msg)) {
    msg.content = e.content
    conv.updatedAt = Date.now()
    ctx.scheduleDesktopNoticeRemoval(e.conversationId, e.messageId)
  }
}

export function handleAssistantRoundScreen(ctx: StreamHandlerContext, e: AssistantRoundScreen) {
  const r = ctx.findMessage(e.messageId)
  if (!r || r.conv.id !== e.conversationId) return
  if (r.msg.role !== 'assistant') return
  r.msg.computerRoundScreenRelPath = e.annotatedRelPath
  r.conv.updatedAt = Date.now()
}

/**
 * The user turn a failure belongs to.
 *
 * The active turn tracker is authoritative (it records the real turn start),
 * with a transcript scan as fallback for runs that never registered one.
 * Synthetic rows — backend-injected retry notices like「【环境反馈】…」— are
 * skipped: they are `role: user` on the wire but are not a user turn.
 */
function resolveFailedTurnUserId(
  conv: { messages: readonly ChatMessage[] },
  conversationId: string
): string {
  const activeTurnId = peekActiveTurn(conversationId)?.turnId
  if (activeTurnId) return activeTurnId
  for (let i = conv.messages.length - 1; i >= 0; i -= 1) {
    const candidate = conv.messages[i]
    if (candidate?.role !== 'user') continue
    // Same boundary the transcript uses to open a turn (see
    // `splitMessageTurnSegments`): synthetic rows and scoped sub-agent rows are
    // not turn anchors, so anchoring on one would hide the strip entirely.
    if (!isRealUserTaskMessage(candidate)) continue
    if (isScopedSubMessage(candidate)) continue
    return candidate.id
  }
  // No user anchor at all (e.g. cron / webhook run): the strip still shows,
  // anchored to an empty id, because there is no later turn to confuse it with.
  return ''
}

export function handleStreamCancelled(ctx: StreamHandlerContext, e: StreamCancelled) {
  flushStreamDeltaBuffers(e.messageId ?? undefined)
  const eventConvId = e.conversationId?.trim() || ''
  const fallbackConvId = eventConvId || ctx.currentId.value?.trim() || ''
  // Force-send already started the next turn; this cancel must not finalize
  // that new turn at ~0s or clear its generating flag.
  if (fallbackConvId && ctx.isStaleStreamAfterInterrupt(fallbackConvId)) {
    console.info('[chat] ignore stale Cancelled after interrupt', {
      conversationId: fallbackConvId
    })
    return
  }
  let affectedId: string | null = null
  if (e.messageId) {
    const r = ctx.findMessage(e.messageId, eventConvId || undefined)
    if (r) {
      // Cancellation is a turn outcome, not a message state. Stamping the row
      // made the stop caption ride on whichever assistant row happened to be
      // last, and an empty shell then replayed to the model as an empty
      // assistant turn. Record it on the turn instead: the reply the model
      // already produced stays as a normal reply, an empty shell is dropped.
      const turnId = resolveFailedTurnUserId(r.conv, r.conv.id)
      if (turnId) recordTurnStatus(r.conv.id, turnId, 'cancelled')
      if (isDiscardableEmptyAssistantOnCancel(r.msg)) {
        removeAssistantMessage(r.conv, r.msg.id)
      } else {
        r.msg.status = 'done'
        r.msg.contentStreaming = false
      }
      ctx.clearRunState(r.conv.id)
      affectedId = r.conv.id
    } else if (fallbackConvId) {
      if (ctx.isConversationGenerating(fallbackConvId)) {
        ctx.clearRunState(fallbackConvId)
      }
      affectedId = fallbackConvId
    }
  } else {
    const conv = ctx.conversations.value.find(c => c.id === fallbackConvId)
    if (conv) {
      markTrailingAssistantCancelled(conv, resolveFailedTurnUserId(conv, conv.id))
      ctx.clearRunState(conv.id)
      affectedId = conv.id
    } else {
      affectedId = fallbackConvId || null
    }
  }
  if (affectedId) {
    // Close turn timing here so a trailing StreamEvent::Done does not chime
    // after cancel (docs: no sound on stop).
    if (hasActiveTurn(affectedId)) {
      recordTurnDone(affectedId)
    }
    disarmTaskCompleteAudio()
    ctx.markMetaDirty(affectedId)
  }
}

export function handleStreamError(ctx: StreamHandlerContext, e: StreamError) {
  flushStreamDeltaBuffers(e.messageId ?? undefined)
  const eventConvId = e.conversationId?.trim() || ''
  const fallbackConvId = eventConvId || ctx.currentId.value?.trim() || ''
  // Force-send already started the next turn; this Error must not finalize
  // that new turn at ~0s or clear its generating flag.
  if (fallbackConvId && ctx.isStaleStreamAfterInterrupt(fallbackConvId)) {
    console.info('[chat] ignore stale Error after interrupt', { conversationId: fallbackConvId })
    return
  }
  let affectedId: string | null = null
  if (e.messageId) {
    const r = ctx.findMessage(e.messageId, eventConvId || undefined)
    if (r) {
      // Failure never becomes a transcript row of its own. Body the model
      // already produced stays as a normal reply; an empty shell is dropped.
      const hasBody = r.msg.content.trim().length > 0
      if (hasBody) {
        r.msg.status = 'done'
        r.msg.contentStreaming = false
      } else {
        removeAssistantMessage(r.conv, r.msg.id)
      }
      ctx.setRunError(r.conv.id, {
        text: e.message,
        userMessageId: resolveFailedTurnUserId(r.conv, r.conv.id)
      })
      ctx.clearRunState(r.conv.id)
      affectedId = r.conv.id
    } else if (fallbackConvId) {
      const conv = ctx.conversations.value.find(c => c.id === fallbackConvId)
      if (conv) {
        ctx.setRunError(conv.id, {
          text: e.message,
          userMessageId: resolveFailedTurnUserId(conv, fallbackConvId)
        })
      }
      if (ctx.isConversationGenerating(fallbackConvId)) {
        ctx.clearRunState(fallbackConvId)
      }
      affectedId = fallbackConvId
    }
  } else {
    const conv = ctx.conversations.value.find(c => c.id === fallbackConvId)
    if (conv) {
      // No row to fail on: the run died before any assistant message existed.
      // Record it as run state only — pushing a card here is what stacked three
      // identical「助手消息异常」cards above the next turn.
      ctx.setRunError(conv.id, {
        text: e.message,
        userMessageId: resolveFailedTurnUserId(conv, conv.id)
      })
      affectedId = conv.id
    }
    if (fallbackConvId) ctx.clearRunState(fallbackConvId)
    else ctx.clearAllRunStates()
  }
  if (affectedId) {
    // Close turn timing here so a trailing StreamEvent::Done does not chime
    // after error (docs: no sound on failure).
    if (hasActiveTurn(affectedId)) {
      recordTurnDone(affectedId)
    }
    disarmTaskCompleteAudio()
    ctx.markMetaDirty(affectedId)
  }
}

export function handleDone(ctx: StreamHandlerContext, e: Done) {
  const convId = e.conversationId?.trim() || ctx.currentId.value?.trim() || ''
  // Capture before clearRunState / recordTurnDone.
  // Poll/resync may clear `generating` before Done arrives; turn timing still marks
  // a real user turn so the chime is not skipped after a few minutes of streaming.
  const wasGenerating = !!convId && ctx.isConversationGenerating(convId)
  const activeTurn = convId ? peekActiveTurn(convId) : null
  const hadActiveTurn = !!activeTurn
  const turnId = activeTurn?.turnId ?? null

  // Force-send / interrupt: cancelled run's Done can arrive after the next turn started.
  if (convId && ctx.consumeStaleDoneAfterInterrupt(convId, e.startedAtMs)) {
    console.info('[chat] ignore stale Done after interrupt', { conversationId: convId })
    // Turn bookkeeping belongs to the newer run, but the stopped run's rows are
    // still ours to write. Skipping the append left a cancelled partial reply
    // memory-only — no `position` — so the next hydrate dropped it and the turn
    // rendered as nothing at all (no reply, no elapsed chip).
    const staleConv = ctx.conversations.value.find(c => c.id === convId)
    if (staleConv) ctx.persistAppend(convId)
    return
  }

  if (convId && e.backgroundRunningCount != null) {
    ctx.setBackgroundJobCount(convId, e.backgroundRunningCount)
    if (e.backgroundRunningCount <= 0) {
      ctx.reconcileBackgroundHostsWhenOccupancyEmpty(convId)
    }
  }

  try {
    if (convId) {
      // Backend run_chat timestamps are the authoritative work span (excludes
      // frontend queue / network). Missing or rejected span → local dispatch clock.
      if (e.startedAtMs != null && e.finishedAtMs != null && turnId) {
        const span = recordTurnDoneWithSpan(convId, turnId, e.startedAtMs, e.finishedAtMs)
        if (span == null) recordTurnDone(convId)
      } else {
        recordTurnDone(convId)
      }
    }
    if (convId) ctx.clearRunState(convId)
    flushStreamDeltaBuffers()
    if (convId) ctx.ensureImConversation(convId)
    const conv = convId ? ctx.conversations.value.find(c => c.id === convId) : undefined
    if (conv) {
      normalizeInterruptedAssistantStatuses([conv])
      removeTrailingDiscardableEmptyAssistant(conv)
      // A completed run proves the failure was transient: earlier error cards
      // are noise now, so drop them before the append pass can re-persist them.
      ctx.pruneStaleErrorMessages(convId)
      // Deliberately NOT clearing runError here: the backend emits Done even
      // when the run failed (`run_outcome=Err`), so clearing on Done would hide
      // the strip the moment it appears. It lives until the next turn starts.
      if (e.toolRoundsUsedTotal != null) conv.toolRoundsUsed = e.toolRoundsUsedTotal
      ctx.persistAppend(convId)
      if (
        (convId.startsWith('cron:') || convId.startsWith('webhook:')) &&
        !convId.startsWith('cronjob-')
      ) {
        ctx.refreshConversationMessages(convId)
      }
    }
    if (convId) ctx.markMetaDirty(convId)
  } finally {
    // Chime must not depend on persist/normalize succeeding.
    if (wasGenerating || hadActiveTurn) {
      const jobsStillRunning = !!convId && ctx.hasBackgroundJobs(convId)
      if (!jobsStillRunning) {
        playTaskCompleteSoundIfEnabled(convId, turnId)
      } else {
        console.info('[sound] skip task-complete chime (background jobs still running)', {
          conversationId: convId || null
        })
      }
      // Background finish: solid-dot on sidebar until the user opens this conversation.
      if (convId && convId !== (ctx.currentId.value?.trim() || '')) {
        ctx.markConversationAwaitingView(convId)
      }
    } else {
      console.info('[sound] skip task-complete chime (no generating / active turn)', {
        conversationId: convId || null
      })
    }
  }
}

export function handleBackgroundJobs(ctx: StreamHandlerContext, e: BackgroundJobs) {
  const convId = e.conversationId?.trim()
  if (!convId) return
  ctx.setBackgroundJobCount(convId, e.runningCount, e.jobs ?? (e.runningCount <= 0 ? [] : undefined))
  if (e.runningCount <= 0) {
    ctx.reconcileBackgroundHostsWhenOccupancyEmpty(convId)
  }
}
