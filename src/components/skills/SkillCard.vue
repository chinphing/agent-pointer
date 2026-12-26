<script setup lang="ts">
import { computed } from 'vue'
import { Loader2, Pin } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'
import PanelGlyph from '../settings/PanelGlyph.vue'
import { skillCategoryLabel } from '../../lib/catalogCategories'
import type { SkillCard } from './skillCard'

const props = defineProps<{
  card: SkillCard
  pinned: boolean
  /** 推荐区卡片：不占用列表选择器（`data-skill-card`），改用 `data-recommended-skill-card`。 */
  recommended?: boolean
}>()

const emit = defineEmits<{
  (e: 'card', card: SkillCard): void
  (e: 'toggle', card: SkillCard): void
  (e: 'pin', card: SkillCard): void
}>()

const { t } = useI18n()

const firstCategory = computed(() =>
  props.card.categories.length ? skillCategoryLabel(props.card.categories[0]) : ''
)

function pinLabel(): string {
  return props.pinned ? t('skills.unpin') : t('skills.pin')
}
</script>

<template>
  <!-- 推荐卡：头像 + 标题 + 推荐徽标 + 右上角图钉；两行描述；底部分类 + 查看 →；无 switch。 -->
  <div
    v-if="recommended"
    :data-recommended-skill-card="card.id"
    :data-pinned="pinned ? 'true' : undefined"
    role="button"
    tabindex="0"
    class="group relative flex cursor-pointer items-start gap-2.5 rounded-[14px] border bg-card p-5 text-left transition-colors hover:bg-hover/20"
    :class="pinned ? 'border-[#1677FF]/40 bg-[#F5F9FF]' : 'border-border'"
    @click="emit('toggle', card)"
    @keydown.enter.prevent="emit('toggle', card)"
  >
    <div class="shrink-0 [&>*]:rounded-full">
      <PanelGlyph :name="card.label" :seed="card.id" size="sm" :src="card.avatarSrc" />
    </div>
    <div class="min-w-0 flex-1">
      <div class="flex min-w-0 items-center justify-between gap-2 pr-6">
        <p class="truncate text-[13.5px] font-semibold leading-5 text-foreground" :title="card.label">
          {{ card.label }}
        </p>
        <span
          class="inline-flex h-[18px] shrink-0 items-center rounded-[9px] bg-[#FFF4E5] px-1.5 text-[10px] font-medium text-[#B45309]"
        >
          {{ t('skills.recommendedBadge') }}
        </span>
      </div>
      <p
        class="mt-1 line-clamp-2 text-[11.5px] leading-4 text-[#6B6B76]"
        :title="card.descriptionTitle"
      >
        {{ card.description }}
      </p>
      <div class="mt-1.5 flex items-center justify-between gap-2">
        <span v-if="firstCategory" class="truncate text-[11px] text-[#1677FF]">{{ firstCategory }}</span>
        <span v-else class="flex-1"></span>
        <button
          type="button"
          class="inline-flex shrink-0 items-center gap-0.5 text-[11px] font-medium text-[#6B6B76] cursor-pointer transition-opacity hover:opacity-80"
          @click.stop="emit('toggle', card)"
        >
          {{ t('skills.view') }} →
        </button>
      </div>
    </div>
    <button
      type="button"
      class="absolute right-3 top-3 inline-flex h-6 w-6 items-center justify-center rounded-lg transition-colors cursor-pointer"
      :class="pinned
        ? 'text-[#1677FF] opacity-100'
        : 'text-muted opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-hover hover:text-foreground'"
      :aria-label="pinLabel()"
      :aria-pressed="pinned"
      :title="pinLabel()"
      :data-pin-button="card.pinId"
      @click.stop="emit('pin', card)"
    >
      <Pin class="h-4 w-4" :class="pinned ? 'fill-current' : ''" aria-hidden="true" />
    </button>
  </div>

  <!-- 列表卡：图钉与 switch 同一行，图钉在 switch 左侧；hover 显示、已置顶常显。 -->
  <div
    v-else
    :data-skill-card="card.kind === 'installed' ? card.id : undefined"
    :data-available-skill-card="card.kind === 'available' ? card.id : undefined"
    :data-pinned="pinned ? 'true' : undefined"
    :role="card.kind === 'installed' ? 'button' : undefined"
    :tabindex="card.kind === 'installed' ? 0 : undefined"
    class="group relative flex items-center gap-3 rounded-xl border bg-card px-3.5 py-3 text-left transition-colors hover:bg-hover/40"
    :class="[
      card.kind === 'installed' ? 'cursor-pointer' : '',
      pinned ? 'border-[#1677FF]/40 bg-[#F5F9FF]' : 'border-border'
    ]"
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
        class="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-lg transition-colors cursor-pointer"
        :class="pinned
          ? 'text-[#1677FF] opacity-100'
          : 'text-muted opacity-0 group-hover:opacity-100 focus-visible:opacity-100 hover:bg-hover hover:text-foreground'"
        :aria-label="pinLabel()"
        :aria-pressed="pinned"
        :title="pinLabel()"
        :data-pin-button="card.pinId"
        @click.stop="emit('pin', card)"
      >
        <Pin class="h-3.5 w-3.5" :class="pinned ? 'fill-current' : ''" aria-hidden="true" />
      </button>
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
