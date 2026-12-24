<script setup lang="ts">
import { computed, ref, watch } from 'vue'

const props = withDefaults(
  defineProps<{
    name: string
    seed?: string
    size?: 'lg' | 'md' | 'sm' | 'xs'
    src?: string | null
  }>(),
  { size: 'lg' }
)

/** 柔和品牌色块：与设计稿的图标底色一致，按名称/ID 稳定取色。 */
const PALETTE = [
  { bg: '#EAF3FF', fg: '#1677FF' },
  { bg: '#E8F7F0', fg: '#0E9F6E' },
  { bg: '#EEF2FF', fg: '#4F46E5' },
  { bg: '#E6F8FB', fg: '#0891B2' },
  { bg: '#F3EEFF', fg: '#7C3AED' },
  { bg: '#FFF3E8', fg: '#EA580C' },
  { bg: '#EAF7EA', fg: '#16A34A' },
  { bg: '#FFECEC', fg: '#DC2626' }
] as const

function hashKey(value: string): number {
  let hash = 0
  for (let i = 0; i < value.length; i += 1) {
    hash = (hash * 31 + value.charCodeAt(i)) >>> 0
  }
  return hash
}

const color = computed(() => PALETTE[hashKey(props.seed || props.name) % PALETTE.length])

const imageSrc = computed(() => (props.src ?? '').trim())
/** 图片加载失败时回退首字母色块；src 变化后重试。 */
const imageFailed = ref(false)
watch(imageSrc, () => {
  imageFailed.value = false
})
const showImage = computed(() => !!imageSrc.value && !imageFailed.value)

const initial = computed(() => {
  const ch = [...props.name.trim()][0]
  return ch ? ch.toUpperCase() : '?'
})

const boxClass = computed(() => {
  if (props.size === 'md') return 'h-10 w-10 rounded-[11px] text-[16px]'
  if (props.size === 'sm') return 'h-8 w-8 rounded-[9px] text-[14px]'
  if (props.size === 'xs') return 'h-5 w-5 rounded-[6px] text-[10px]'
  return 'h-12 w-12 rounded-[14px] text-[20px]'
})
</script>

<template>
  <img
    v-if="showImage"
    :src="imageSrc"
    alt=""
    class="shrink-0 object-cover"
    :class="boxClass"
    draggable="false"
    aria-hidden="true"
    @error="imageFailed = true"
  />
  <span
    v-else
    class="inline-flex shrink-0 select-none items-center justify-center font-semibold leading-none"
    :class="boxClass"
    :style="{ backgroundColor: color.bg, color: color.fg }"
    aria-hidden="true"
  >
    {{ initial }}
  </span>
</template>
