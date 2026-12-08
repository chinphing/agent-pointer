<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { AlertCircle, Loader2, RotateCcw } from 'lucide-vue-next'
import type { ChatMessage } from '../../../../types/chat'
import MessageFooterActions from '../MessageFooterActions.vue'
import { isBalanceExhaustedMessage, openPlatformBillingPage } from '../../../../lib/platformUrls'
import { usePlatformAuthStore } from '../../../../stores/platformAuth'
import { useChatStore } from '../../../../stores/chat'
import { chatRetryPayload } from '../../../../lib/chatRetry'

const { t } = useI18n()


const props = defineProps<{ message: ChatMessage }>()
const platformAuth = usePlatformAuthStore()
const chat = useChatStore()

const showRecharge = computed(
  () =>
    !platformAuth.isStandalone &&
    isBalanceExhaustedMessage(props.message.errorMessage)
)

/**
 * Retry replays the user turn this row failed on. Resolved from the live
 * message list, so a failure whose user turn is no longer loaded (older
 * trimmed history) gets no button instead of a dead entry.
 */
const retryPayload = computed(() =>
  chat.current ? chatRetryPayload(chat.current.messages, props.message.id) : null
)
const canRetry = computed(() => retryPayload.value != null)

const retrying = ref(false)
/** One turn at a time: a running turn (or this click already in flight) blocks the entry. */
const retryBlocked = computed(() => retrying.value || chat.generating)

async function onRetry() {
  if (!canRetry.value || retryBlocked.value) return
  retrying.value = true
  try {
    await chat.retryFailedTurn(props.message.id)
  } catch (e) {
    console.warn('[chat] retry failed turn error', e)
  } finally {
    retrying.value = false
  }
}

async function onOpenBilling() {
  try {
    await openPlatformBillingPage()
  } catch (e) {
    console.warn('[chat] open billing page failed', e)
  }
}
</script>

<template>
  <div
    class="message-stamp-host w-full rounded-2xl border border-danger/40 bg-danger/10 px-3 text-[14px] leading-relaxed text-foreground"
    role="alert"
  >
    <div class="flex gap-2 items-start min-w-0">
      <AlertCircle class="w-4 h-4 shrink-0 mt-0.5 text-danger" />
      <div class="min-w-0 flex-1">
        <!-- 标题行：标题左、重试按钮右上角。flex-wrap 让窄屏下按钮换行到标题下方，
             ml-auto 保证换行后仍靠右，不溢出卡片。 -->
        <div class="mb-1 flex flex-wrap items-center gap-x-2 gap-y-1">
          <div class="text-[11px] uppercase tracking-wide text-danger/90">{{ t('chat.assistantError') }}</div>
          <button
            v-if="canRetry"
            type="button"
            data-testid="assistant-error-retry"
            class="ml-auto inline-flex shrink-0 items-center gap-1 rounded-lg border border-danger/40 bg-background/60 px-2.5 py-1 text-xs font-medium text-foreground hover:bg-danger/10 disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer"
            :disabled="retryBlocked"
            @click="onRetry"
          >
            <Loader2 v-if="retrying" class="w-3 h-3 animate-spin" />
            <RotateCcw v-else class="w-3 h-3" />
            {{ retrying ? t('chat.retryingTurn') : t('chat.retryTurn') }}
          </button>
        </div>
        <div class="whitespace-pre-wrap break-words">
          {{
            showRecharge
              ? t('chat.balanceExhaustedContinue')
              : message.errorMessage || t('chat.generateFailed')
          }}
        </div>
        <div v-if="showRecharge" class="mt-2 flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="inline-flex rounded-lg bg-accent px-2.5 py-1 text-xs font-medium text-accent-foreground hover:opacity-90 cursor-pointer"
            @click="onOpenBilling"
          >
            {{ t('chat.goRecharge') }}
          </button>
        </div>
      </div>
    </div>
    <MessageFooterActions
      :created-at="message.createdAt"
      :copy-text="message.errorMessage || t('chat.generateFailed')"
      :show-copy="true"
    />
  </div>
</template>
