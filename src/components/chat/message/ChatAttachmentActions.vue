<script setup lang="ts">
import { useI18n } from 'vue-i18n'

import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { MoreHorizontal } from 'lucide-vue-next'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'
import type { ChatAttachmentAction } from '../../../lib/attachmentActions'

const { t } = useI18n()

const props = withDefaults(
  defineProps<{
    att: RenderableAttachment
    actions: ChatAttachmentAction[]
    /**
     * overlay：绝对定位在附件右上角，不参与布局。图片 / 视频这种大面积内容用它。
     * inline：不定位，作为行内元素排在紧凑行右侧，不会盖住文件名 / 波形。
     */
    variant?: 'overlay' | 'inline'
  }>(),
  { variant: 'overlay' }
)

const rootClass = computed(() =>
  props.variant === 'inline'
    ? 'relative z-10 flex shrink-0 items-center'
    : 'absolute top-2 right-2 z-10 flex flex-col items-end'
)

/**
 * 只有 overlay 变体还有这层悬停按钮组。行内变体收成一个 ⋯ 菜单按钮：
 * 一排按钮常驻占位（invisible）会吃掉 ~90px，胶囊只能拿到 280 里的一小半。
 */
const hoverLayerClass =
  'hidden group-hover/media-attachment:flex gap-1 bg-background/80 backdrop-blur-sm rounded-lg p-1 shadow border border-border'

/** 行内变体的菜单挂在行下方（绝对定位），不会把整行撑高。 */
const sheetClass = computed(() =>
  props.variant === 'inline'
    ? 'absolute right-0 top-full z-20 mt-1 flex flex-col gap-0.5 rounded-lg border border-border bg-background/95 p-1 shadow'
    : 'mt-1 flex flex-col gap-0.5 rounded-lg border border-border bg-background/95 p-1 shadow'
)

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
  <!-- overlay：定位在附件右上角，不参与布局。inline：排在紧凑行右侧。 -->
  <div
    v-if="actions.length"
    ref="rootRef"
    class="attachment-actions-root"
    :class="rootClass"
    :data-variant="variant"
  >
    <!-- overlay：桌面端悬停浮层（触屏由样式隐藏）。inline 不再摆一排按钮，只留下面的 ⋯。 -->
    <div
      v-if="variant === 'overlay'"
      class="attachment-actions-hover"
      :class="hoverLayerClass"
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

    <!-- inline：常驻 ⋯ 菜单；overlay 只在触屏 / 窄屏显示（样式里切换）。 -->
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
      class="attachment-actions-sheet"
      :class="sheetClass"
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
/* 紧凑行的动作只有 ⋯ 一个入口，桌面也常驻（占位从一排按钮的 ~90px 收到 28px）。 */
.attachment-actions-trigger {
  display: none;
}

.attachment-actions-root[data-variant='inline'] .attachment-actions-trigger {
  display: inline-flex;
}

/* 触屏 / 窄屏没有可靠的 hover：overlay 的悬停浮层会挡住附件本身，改成 ⋯ 触发。 */
@media (hover: none), (pointer: coarse), (max-width: 767px) {
  .attachment-actions-hover {
    display: none !important;
  }

  .attachment-actions-trigger {
    display: inline-flex;
  }
}
</style>
