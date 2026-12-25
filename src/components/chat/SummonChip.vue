<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Sparkles, X } from 'lucide-vue-next'
import { skillAvatarInitial, skillAvatarStyle } from '../../lib/summonAvatars'

const props = defineProps<{
  kind: 'skill' | 'expert'
  label: string
  title?: string
  avatarSrc?: string | null
  /** 只读展示（消息气泡里的技能 chip）：无删除按钮、无点击行为。 */
  readonly?: boolean
}>()

const emit = defineEmits<{
  remove: []
  activate: []
}>()

const { t } = useI18n()

const isDark = ref(
  typeof document !== 'undefined' && document.documentElement.classList.contains('dark')
)
const avatarBroken = ref(false)
let themeObserver: MutationObserver | null = null

function syncTheme() {
  isDark.value = document.documentElement.classList.contains('dark')
}

onMounted(() => {
  syncTheme()
  if (typeof MutationObserver !== 'undefined') {
    themeObserver = new MutationObserver(syncTheme)
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class']
    })
  }
})

onBeforeUnmount(() => {
  themeObserver?.disconnect()
  themeObserver = null
})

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
const skillInitial = computed(() => skillAvatarInitial(props.label))
const skillStyle = computed(() => skillAvatarStyle(props.label, isDark.value))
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
      <span
        class="flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-[4px] text-[9px] font-semibold leading-none"
        :style="skillStyle"
      >
        {{ skillInitial }}
      </span>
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
