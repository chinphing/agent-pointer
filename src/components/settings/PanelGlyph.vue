<script setup lang="ts">
import { computed, ref, watch } from 'vue'

const props = withDefaults(
  defineProps<{
    name: string
    seed?: string
    size?: 'lg' | 'md' | 'sm' | 'xs' | 'xxs'
    src?: string | null
  }>(),
  { size: 'lg' }
)

/**
 * 柔和品牌色块：与设计稿的图标底色一致，按名称/ID 稳定取色。
 * 浅色主题用浅底深字；深色主题（`dark` class）用半透明底 + 浅色前景。
 */
const PALETTE = [
  { cls: 'bg-[#EAF3FF] text-[#1677FF] dark:bg-[#1677FF38] dark:text-[#74C0FC]' },
  { cls: 'bg-[#E8F7F0] text-[#0E9F6E] dark:bg-[#0E9F6E38] dark:text-[#63E6BE]' },
  { cls: 'bg-[#EEF2FF] text-[#4F46E5] dark:bg-[#4F46E542] dark:text-[#91A7FF]' },
  { cls: 'bg-[#E6F8FB] text-[#0891B2] dark:bg-[#0891B23D] dark:text-[#66D9E8]' },
  { cls: 'bg-[#F3EEFF] text-[#7C3AED] dark:bg-[#7C3AED42] dark:text-[#B197FC]' },
  { cls: 'bg-[#FFF3E8] text-[#EA580C] dark:bg-[#EA580C3D] dark:text-[#FFC078]' },
  { cls: 'bg-[#EAF7EA] text-[#16A34A] dark:bg-[#16A34A3D] dark:text-[#8CE99A]' },
  { cls: 'bg-[#FFECEC] text-[#DC2626] dark:bg-[#DC26263D] dark:text-[#FFA8A8]' }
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
  if (props.size === 'xxs') return 'h-3.5 w-3.5 rounded-[4px] text-[9px]'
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
    :class="[boxClass, color.cls]"
    aria-hidden="true"
  >
    {{ initial }}
  </span>
</template>
