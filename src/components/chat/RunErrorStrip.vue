<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { AlertCircle, Loader2, RotateCcw } from 'lucide-vue-next'
import { isBalanceExhaustedMessage, openPlatformBillingPage } from '../../lib/platformUrls'
import { usePlatformAuthStore } from '../../stores/platformAuth'
import { useChatStore } from '../../stores/chat'

const { t } = useI18n()

const props = defineProps<{
  /** Failure text reported by the run. */
  text: string
  /** The user turn that failed — retry replays exactly this one. */
  userMessageId: string
}>()

const platformAuth = usePlatformAuthStore()
const chat = useChatStore()

const showRecharge = computed(
  () => !platformAuth.isStandalone && isBalanceExhaustedMessage(props.text)
)

const canRetry = computed(() => props.userMessageId.trim().length > 0)

const retrying = ref(false)
const retryBlocked = computed(() => retrying.value || chat.generating)

async function onRetry() {
  if (!canRetry.value || retryBlocked.value) return
  retrying.value = true
  try {
    await chat.retryUserTurn(props.userMessageId)
  } catch (e) {
    console.warn('[chat] retry user turn error', e)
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
  <!--
    Turn failure lives here, not in the transcript: a failed run must not leave
    a message row behind, or it outlives its turn and stacks up on every retry.
    This strip sits at the end of the turn that failed and dies with it.
  -->
  <div
    class="chat-column w-full shrink-0 py-1"
    role="alert"
    data-testid="run-error-strip"
  >
    <div class="rounded-xl border border-danger/40 bg-danger/10 px-3 py-2 text-[13px] leading-relaxed text-foreground">
      <div class="flex gap-2 items-start min-w-0">
        <AlertCircle class="w-4 h-4 shrink-0 mt-0.5 text-danger" />
        <div class="min-w-0 flex-1">
          <div class="mb-0.5 flex flex-wrap items-center gap-x-2 gap-y-1">
            <div class="text-[11px] uppercase tracking-wide text-danger/90">
              {{ t('chat.assistantError') }}
            </div>
            <button
              v-if="canRetry"
              type="button"
              data-testid="run-error-retry"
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
            {{ showRecharge ? t('chat.balanceExhaustedContinue') : text }}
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
    </div>
  </div>
</template>
