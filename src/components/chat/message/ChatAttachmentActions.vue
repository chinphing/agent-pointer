<script lang="ts">
import type { Component } from 'vue'

/**
 * 一个附件动作：图标 + 文案 + 回调。
 *
 * 文案分两份：`label` 是触屏菜单里的短标签（「打开」「复制文件路径」），
 * `title` 带文件名，给桌面端的悬停浮层做 tooltip —— 那层只有图标。
 */
export interface ChatAttachmentAction {
  key: string
  label: string
  title: string
  icon: Component
  run: () => void | Promise<void>
}
</script>

<script setup lang="ts">
import { useI18n } from 'vue-i18n'

import { onBeforeUnmount, ref, watch } from 'vue'
import { MoreHorizontal } from 'lucide-vue-next'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'

const { t } = useI18n()

defineProps<{
  att: RenderableAttachment
  actions: ChatAttachmentAction[]
}>()

const open = ref(false)
const rootRef = ref<HTMLElement | null>(null)

function toggle() {
  open.value = !open.value
}

async function run(action: ChatAttachmentAction) {
  open.value = false
  await action.run()
}

function onDocumentPointerDown(e: Event) {
  if (!rootRef.value?.contains(e.target as Node)) open.value = false
}

watch(open, value => {
  if (value) document.addEventListener('pointerdown', onDocumentPointerDown, true)
  else document.removeEventListener('pointerdown', onDocumentPointerDown, true)
})

onBeforeUnmount(() => {
  document.removeEventListener('pointerdown', onDocumentPointerDown, true)
})
</script>

<template>
  <!-- 动作浮层定位在附件右上角：绝对定位，不参与布局。 -->
  <div
    ref="rootRef"
    class="absolute top-2 right-2 z-10 flex flex-col items-end"
  >
    <!-- 桌面端：悬停浮层（与图片 / 视频原有的那层一致，触屏由样式隐藏）。 -->
    <div
      class="attachment-actions-hover hidden group-hover/media-attachment:flex gap-1 bg-background/80 backdrop-blur-sm rounded-lg p-1 shadow border border-border"
    >
      <button
        v-for="action in actions"
        :key="action.key"
        type="button"
        class="p-1 rounded-md hover:bg-muted transition-colors"
        :title="action.title"
        :aria-label="action.title"
        @click.stop="run(action)"
      >
        <component :is="action.icon" class="h-3.5 w-3.5" />
      </button>
    </div>

    <!-- 触屏 / 窄屏：没有可靠 hover，常驻 ⋯ 触发同一组动作。 -->
    <button
      type="button"
      class="attachment-actions-trigger h-7 w-7 items-center justify-center rounded-lg border border-border bg-background/80 backdrop-blur-sm text-muted shadow transition-colors hover:text-foreground"
      :title="t('chat.attachmentActions', { name: att.fileName })"
      :aria-label="t('chat.attachmentActions', { name: att.fileName })"
      :aria-expanded="open"
      @click.stop="toggle"
    >
      <MoreHorizontal class="h-4 w-4" />
    </button>
    <div
      v-if="open"
      class="attachment-actions-sheet mt-1 flex flex-col gap-0.5 rounded-lg border border-border bg-background/95 p-1 shadow"
    >
      <button
        v-for="action in actions"
        :key="action.key"
        type="button"
        class="flex items-center gap-2 whitespace-nowrap rounded-md px-2 py-1 text-xs text-foreground transition-colors hover:bg-muted"
        @click.stop="run(action)"
      >
        <component :is="action.icon" class="h-3.5 w-3.5 shrink-0 text-muted" />
        <span>{{ action.label }}</span>
      </button>
    </div>
  </div>
</template>

<style scoped>
/* 触屏 / 窄屏没有可靠的 hover：常驻悬停浮层会挡住附件本身，改成 ⋯ 触发。 */
.attachment-actions-trigger {
  display: none;
}

@media (hover: none), (pointer: coarse), (max-width: 767px) {
  .attachment-actions-hover {
    display: none !important;
  }

  .attachment-actions-trigger {
    display: inline-flex;
  }
}
</style>
