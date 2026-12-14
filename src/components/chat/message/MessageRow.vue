<script setup lang="ts">
import type { ChatMessage, ToolCall } from '../../../types/chat'
import type { TurnSpawnPlan } from '../../../lib/subAgentRenderTree'
import { isCompressionSummaryMessage } from '../../../lib/compressionMessage'
import { isTaskBoardTrimMessage } from '../../../lib/taskBoardTrimMessage'
import UserMessageBubble from './UserMessageBubble.vue'
import CompressionSummaryBubble from './CompressionSummaryBubble.vue'
import TaskBoardTrimBubble from './TaskBoardTrimBubble.vue'
import AssistantMessage from './AssistantMessage.vue'
import { isDiscardableEmptyAssistant } from '../../../lib/assistantMessageKind'

defineProps<{
  message: ChatMessage
  compact?: boolean
  trailingToolGroups?: { id: string; toolCalls: ToolCall[]; message: ChatMessage }[]
  /** Collapsed turn: final reply body only (no process chrome). */
  contentOnly?: boolean
  /** Collapsed turn: tail round is an `ask_user` call — keep its card visible. */
  tailAsk?: boolean
  /** Turn-level spawn plan (P1): frames resolve by data ownership, not by this message. */
  spawnPlan?: TurnSpawnPlan | null
}>()
</script>

<template>
  <CompressionSummaryBubble v-if="isCompressionSummaryMessage(message)" :content="message.content" />
  <TaskBoardTrimBubble v-else-if="isTaskBoardTrimMessage(message)" :message="message" />
  <UserMessageBubble v-else-if="message.role === 'user'" :message="message" />
  <AssistantMessage
    v-else-if="message.role === 'assistant' && !isDiscardableEmptyAssistant(message)"
    :message="message"
    :compact="compact"
    :trailing-tool-groups="trailingToolGroups"
    :content-only="contentOnly"
    :tail-ask="tailAsk"
    :spawn-plan="spawnPlan"
  />
  <template v-else-if="message.role === 'tool'" />
  <!-- Cancelled before first token: message may linger briefly; do not show debug fallback. -->
  <template v-else-if="message.role === 'assistant' && isDiscardableEmptyAssistant(message)" />
  <div
    v-else
    class="text-xs text-muted border border-border rounded-lg px-3 py-2"
  >
    [{{ message.role }}] {{ message.content }}
  </div>
</template>
