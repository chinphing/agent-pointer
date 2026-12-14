<script setup lang="ts">
import { useI18n } from 'vue-i18n'

import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'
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

/** 行内变体的 ⋯ 嵌在胶囊内部，不再自带边框 / 底色 / 阴影；overlay 仍独立悬浮。 */
const triggerClass = computed(() =>
  props.variant === 'inline'
    ? 'h-7 w-7 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-foreground'
    : 'h-7 w-7 items-center justify-center rounded-lg border border-border bg-background/80 backdrop-blur-sm text-muted shadow transition-colors hover:text-foreground'
)

/**
 * 只有 overlay 变体还有这层悬停按钮组。行内变体收成一个 ⋯ 菜单按钮：
 * 一排按钮常驻占位（invisible）会吃掉 ~90px，胶囊只能拿到 280 里的一小半。
 */
const hoverLayerClass =
  'hidden group-hover/media-attachment:flex gap-1 bg-background/80 backdrop-blur-sm rounded-lg p-1 shadow border border-border'

const sheetClass =
  'flex flex-col gap-0.5 rounded-lg border border-border bg-background/95 p-1 shadow'

const open = ref(false)
const rootRef = ref<HTMLElement | null>(null)
const triggerRef = ref<HTMLElement | null>(null)
const menuRef = ref<HTMLElement | null>(null)
/** 菜单 Teleport 到 body 并 fixed 定位：消息容器 overflow 裁不到它。 */
const menuStyle = ref<Record<string, string>>({
  position: 'fixed',
  top: '0px',
  left: '0px',
  visibility: 'hidden'
})

function positionMenu() {
  const trigger = triggerRef.value
  const menu = menuRef.value
  if (!trigger || !menu) return
  const rect = trigger.getBoundingClientRect()
  const menuW = menu.offsetWidth
  const menuH = menu.offsetHeight
  const gap = 4
  const edge = 8
  let top = rect.bottom + gap
  if (top + menuH > window.innerHeight - edge) {
    top = Math.max(edge, rect.top - gap - menuH)
  }
  let left = rect.right - menuW
  if (left < edge) left = edge
  if (left + menuW > window.innerWidth - edge) {
    left = Math.max(edge, window.innerWidth - edge - menuW)
  }
  menuStyle.value = {
    position: 'fixed',
    top: `${Math.round(top)}px`,
    left: `${Math.round(left)}px`
  }
}

async function toggle() {
  if (open.value) {
    open.value = false
    return
  }
  menuStyle.value = { position: 'fixed', top: '0px', left: '0px', visibility: 'hidden' }
  open.value = true
  await nextTick()
  positionMenu()
}

async function run(action: ChatAttachmentAction) {
  open.value = false
  await action.run()
}

function onDocumentPointerDown(e: Event) {
  const target = e.target as Node
  if (rootRef.value?.contains(target) || menuRef.value?.contains(target)) return
  open.value = false
}

function onDocumentKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') open.value = false
}

function onViewportChange() {
  open.value = false
}

watch(open, value => {
  if (value) {
    document.addEventListener('pointerdown', onDocumentPointerDown, true)
    document.addEventListener('keydown', onDocumentKeydown, true)
    window.addEventListener('scroll', onViewportChange, true)
    window.addEventListener('resize', onViewportChange)
  } else {
    document.removeEventListener('pointerdown', onDocumentPointerDown, true)
    document.removeEventListener('keydown', onDocumentKeydown, true)
    window.removeEventListener('scroll', onViewportChange, true)
    window.removeEventListener('resize', onViewportChange)
  }
})

onBeforeUnmount(() => {
  document.removeEventListener('pointerdown', onDocumentPointerDown, true)
  document.removeEventListener('keydown', onDocumentKeydown, true)
  window.removeEventListener('scroll', onViewportChange, true)
  window.removeEventListener('resize', onViewportChange)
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

    <!-- inline：悬停胶囊 / 聚焦 / 菜单展开时才出现 ⋯；overlay 只在触屏 / 窄屏显示（样式里切换）。 -->
    <button
      ref="triggerRef"
      type="button"
      class="attachment-actions-trigger"
      :class="triggerClass"
      :title="t('chat.attachmentActions', { name: att.fileName })"
      :aria-label="t('chat.attachmentActions', { name: att.fileName })"
      :aria-expanded="open"
      @click.stop="toggle"
    >
      <MoreHorizontal class="h-4 w-4" />
    </button>
    <Teleport to="body">
      <div
        v-if="open"
        ref="menuRef"
        class="attachment-actions-sheet"
        :class="sheetClass"
        :style="menuStyle"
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
    </Teleport>
  </div>
</template>

<style scoped>
.attachment-actions-trigger {
  display: none;
}

/* 行内变体：⋯ 默认隐藏，悬停 / 键盘聚焦 / 菜单展开时才出现。 */
.attachment-actions-root[data-variant='inline'] .attachment-actions-trigger {
  display: none;
}

.attachment-compact-row:hover .attachment-actions-trigger,
.attachment-compact-row:focus-within .attachment-actions-trigger,
.attachment-actions-root .attachment-actions-trigger[aria-expanded='true'] {
  display: inline-flex;
}

/* 触屏 / 窄屏没有可靠的 hover：overlay 的悬停浮层会挡住附件本身，改成 ⋯ 触发。 */
@media (hover: none), (pointer: coarse), (max-width: 767px) {
  .attachment-actions-hover {
    display: none !important;
  }

  .attachment-actions-trigger,
  .attachment-actions-root[data-variant='inline'] .attachment-actions-trigger {
    display: inline-flex;
  }
}
</style>
