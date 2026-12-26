<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Sparkles, X } from 'lucide-vue-next'
import PanelGlyph from '../settings/PanelGlyph.vue'

const props = defineProps<{
  kind: 'skill' | 'expert'
  label: string
  title?: string
  /** 技能色块/首字的稳定取色键（通常是技能 id）；缺省回退 label。 */
  seed?: string
  avatarSrc?: string | null
  /** 只读展示（消息气泡里的技能 chip）：无删除按钮、无点击行为。 */
  readonly?: boolean
}>()

const emit = defineEmits<{
  remove: []
  activate: []
}>()

const { t } = useI18n()

const avatarBroken = ref(false)

watch(
  () => props.avatarSrc,
  () => {
    avatarBroken.value = false
  }
)

const showExpertAvatar = computed(
  () => props.kind === 'expert' && !!props.avatarSrc && !avatarBroken.value
)
const displayTitle = computed(() => props.title || props.label)
</script>

<template>
  <div
    class="inline-flex max-w-[220px] items-center gap-1.5 rounded-lg border border-border bg-muted/40 px-2 py-1 text-xs text-foreground"
  >
    <span
      v-if="kind === 'expert' && readonly"
      class="inline-flex min-w-0 items-center gap-1.5"
      :title="displayTitle"
    >
      <img
        v-if="showExpertAvatar"
        :src="avatarSrc!"
        alt=""
        class="h-3.5 w-3.5 shrink-0 rounded-full object-cover"
        draggable="false"
        @error="avatarBroken = true"
      />
      <Sparkles v-else class="h-3.5 w-3.5 shrink-0 text-muted" />
      <span class="min-w-0 truncate">{{ label }}</span>
    </span>
    <button
      v-else-if="kind === 'expert'"
      type="button"
      data-composer-add-root
      class="inline-flex min-w-0 items-center gap-1.5 text-left cursor-pointer hover:text-foreground"
      :title="displayTitle"
      @click="emit('activate')"
    >
      <img
        v-if="showExpertAvatar"
        :src="avatarSrc!"
        alt=""
        class="h-3.5 w-3.5 shrink-0 rounded-full object-cover"
        draggable="false"
        @error="avatarBroken = true"
      />
      <Sparkles v-else class="h-3.5 w-3.5 shrink-0 text-muted" />
      <span class="min-w-0 truncate">{{ label }}</span>
    </button>
    <span
      v-else
      class="inline-flex min-w-0 items-center gap-1.5"
      :title="displayTitle"
    >
      <PanelGlyph size="xxs" :name="label" :seed="seed || label" :src="avatarSrc" />
      <span class="min-w-0 truncate">{{ label }}</span>
    </span>
    <button
      v-if="!readonly"
      type="button"
      class="shrink-0 rounded p-0.5 text-muted hover:bg-muted hover:text-foreground cursor-pointer"
      :aria-label="t('chat.addMenuRemove')"
      :title="t('chat.addMenuRemove')"
      @click="emit('remove')"
    >
      <X class="h-3.5 w-3.5" />
    </button>
  </div>
</template>
