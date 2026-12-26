<script setup lang="ts">
import { Loader2 } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'
import PanelGlyph from '../settings/PanelGlyph.vue'
import type { SkillCard } from './skillCard'

defineProps<{
  card: SkillCard
  pinned: boolean
  /** 推荐区卡片：不占用列表选择器（`data-skill-card`），改用 `data-recommended-skill-card`。 */
  recommended?: boolean
}>()

const emit = defineEmits<{
  (e: 'card', card: SkillCard): void
  (e: 'toggle', card: SkillCard): void
}>()

const { t } = useI18n()
</script>

<template>
  <!-- 推荐区与列表共用同一张卡片：头像 + 标题（+ 置顶标签）/ 描述 + 启用 switch。 -->
  <div
    :data-skill-card="!recommended && card.kind === 'installed' ? card.id : undefined"
    :data-available-skill-card="!recommended && card.kind === 'available' ? card.id : undefined"
    :data-recommended-skill-card="recommended ? card.id : undefined"
    :data-pinned="pinned ? 'true' : undefined"
    role="button"
    tabindex="0"
    class="group relative flex cursor-pointer items-center gap-3 rounded-xl border bg-card px-3.5 py-3 text-left transition-colors hover:bg-hover/40"
    :class="pinned ? 'border-[#1677FF]/40 bg-[#F5F9FF]' : 'border-border'"
    @click="emit('card', card)"
    @keydown.enter.prevent="emit('card', card)"
  >
    <PanelGlyph :name="card.label" :seed="card.id" size="sm" :src="card.avatarSrc" />
    <div class="min-w-0 flex-1">
      <div class="flex min-w-0 items-center gap-1.5">
        <p class="truncate text-[13.5px] font-semibold leading-5 text-foreground" :title="card.label">
          {{ card.label }}
        </p>
        <span
          v-if="card.busy"
          data-skill-card-downloading
          class="inline-flex shrink-0 items-center rounded-md bg-[#E8F1FF] px-1.5 py-0.5 text-[10px] font-medium leading-3 text-[#1677FF]"
        >
          {{ t('skills.downloading') }}
        </span>
        <span
          v-if="pinned"
          class="inline-flex shrink-0 items-center rounded-md bg-[#E8F1FF] px-1.5 py-0.5 text-[10px] font-medium leading-3 text-[#1677FF]"
        >
          {{ t('skills.pinnedTag') }}
        </span>
      </div>
      <p class="mt-0.5 truncate text-[11.5px] leading-4 text-muted" :title="card.descriptionTitle">
        {{ card.description }}
      </p>
    </div>
    <div class="flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        role="switch"
        class="relative inline-flex h-[22px] w-[38px] shrink-0 items-center rounded-full transition-colors cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
        :class="card.enabled ? 'bg-[#1677FF]' : 'bg-[#E5E5EA]'"
        :aria-checked="card.enabled"
        :aria-busy="card.busy ? 'true' : undefined"
        :aria-label="card.label"
        :disabled="card.busy"
        @click.stop="emit('toggle', card)"
      >
        <Loader2
          v-if="card.busy"
          class="absolute inset-0 m-auto h-3 w-3 animate-spin text-white"
          aria-hidden="true"
        />
        <span
          v-else
          class="inline-block h-[18px] w-[18px] rounded-full bg-white shadow-sm transition-transform"
          :class="card.enabled ? 'translate-x-[18px]' : 'translate-x-[2px]'"
        />
      </button>
    </div>
  </div>
</template>
