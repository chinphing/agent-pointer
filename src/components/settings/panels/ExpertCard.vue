<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import { Loader2, MoreHorizontal, Sparkles } from 'lucide-vue-next'
import type { ExpertCardView } from './expertCard'

const props = defineProps<{
  view: ExpertCardView
  /** 推荐区卡片：不占用列表选择器（`data-plugin-card`），改用 `data-recommended-plugin-card`。 */
  recommended?: boolean
}>()

const emit = defineEmits<{
  (e: 'card'): void
  (e: 'summon'): void
  (e: 'toggle-menu'): void
  (e: 'details'): void
  (e: 'pin'): void
  (e: 'toggle-enabled'): void
  (e: 'uninstall'): void
}>()

const { t } = useI18n()
</script>

<template>
  <!-- 已下载与未下载专家、推荐区与列表共用这一张卡片：召唤 + 三个点菜单（详情 / 置顶 / 卸载）。 -->
  <div
    :data-plugin-card="!recommended && view.card.kind === 'installed' ? view.card.plugin.pluginId : undefined"
    :data-org-plugin-card="!recommended && view.card.kind === 'org' ? view.card.org.slug : undefined"
    :data-recommended-plugin-card="recommended ? view.slug : undefined"
    :data-pinned="view.pinned ? 'true' : undefined"
    class="group relative flex cursor-pointer flex-col rounded-2xl border bg-card p-4 transition-colors hover:bg-hover/20"
    :class="
      view.expanded
        ? 'border-primary/40'
        : view.pinned
          ? 'border-[#1677FF]/40 bg-[#F5F9FF]'
          : 'border-border'
    "
    @click="emit('card')"
  >
    <div class="flex items-center gap-3">
      <img
        v-if="view.avatarSrc"
        :src="view.avatarSrc"
        alt=""
        class="h-9 w-9 shrink-0 rounded-full object-cover"
        draggable="false"
        aria-hidden="true"
      />
      <span
        v-else
        class="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-primary/10 text-primary"
        aria-hidden="true"
      >
        <Sparkles class="h-4 w-4" />
      </span>
      <div class="min-w-0 flex-1">
        <div class="flex min-w-0 items-center gap-1.5">
          <h4 class="truncate text-[15px] font-semibold leading-5 text-foreground">{{ view.name }}</h4>
          <span
            v-if="view.pinned"
            class="inline-flex shrink-0 items-center rounded-md bg-[#E8F1FF] px-1.5 py-0.5 text-[10px] font-medium leading-3 text-[#1677FF]"
          >
            {{ t('settings.plugins.pinnedTag') }}
          </span>
        </div>
        <p v-if="view.categoryLabel" class="mt-1 truncate text-[11.5px] leading-4">
          <span class="text-[#1677FF]">{{ view.categoryLabel }}</span>
          <span class="text-muted"> · {{ view.sourceLabel }}</span>
        </p>
        <span
          v-else-if="view.sourceBadge"
          class="mt-1 inline-flex rounded px-1 py-0.5 text-[10px] font-medium"
          :class="view.sourceBadge.className"
        >
          {{ view.sourceBadge.label }}
        </span>
      </div>
      <div class="flex shrink-0 items-center gap-1">
        <template v-if="view.card.kind === 'installed'">
          <button
            v-if="view.card.plugin.isExpert"
            type="button"
            class="inline-flex h-7 shrink-0 items-center gap-1 rounded-lg bg-primary/10 px-2.5 text-[11.5px] font-medium text-primary opacity-0 pointer-events-none transition-[opacity,background-color] hover:bg-primary/15 group-hover:opacity-100 group-hover:pointer-events-auto group-focus-within:opacity-100 group-focus-within:pointer-events-auto focus-visible:opacity-100 focus-visible:pointer-events-auto cursor-pointer disabled:cursor-not-allowed disabled:bg-primary/5 disabled:text-primary/40"
            :disabled="view.summonDisabled"
            @click.stop="emit('summon')"
          >
            {{ t('common.summon') }}
          </button>
        </template>
        <template v-else>
          <button
            type="button"
            class="inline-flex h-7 shrink-0 items-center gap-1 rounded-lg bg-primary/10 px-2.5 text-[11.5px] font-medium text-primary opacity-0 pointer-events-none transition-[opacity,background-color] hover:bg-primary/15 group-hover:opacity-100 group-hover:pointer-events-auto group-focus-within:opacity-100 group-focus-within:pointer-events-auto focus-visible:opacity-100 focus-visible:pointer-events-auto cursor-pointer disabled:cursor-not-allowed disabled:bg-primary/5 disabled:text-primary/40"
            :class="view.busy ? 'opacity-100 pointer-events-auto' : ''"
            :disabled="view.summonDisabled"
            @click.stop="emit('summon')"
          >
            <Loader2
              v-if="view.busy"
              class="h-3 w-3 animate-spin"
              aria-hidden="true"
            />
            {{ view.busy ? t('common.loading') : t('common.summon') }}
          </button>
        </template>
        <button
          type="button"
          class="plugin-card-menu-trigger inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-muted transition-colors hover:bg-hover hover:text-foreground cursor-pointer"
          :aria-expanded="view.menuOpen"
          :aria-label="t('common.more')"
          :title="t('common.more')"
          @click.stop="emit('toggle-menu')"
        >
          <MoreHorizontal class="h-4 w-4" aria-hidden="true" />
        </button>
      </div>
    </div>

    <div
      v-if="view.card.kind === 'installed' && view.menuOpen"
      class="plugin-card-menu-panel absolute right-3 top-11 z-30 w-36 rounded-xl border border-border bg-card p-1 shadow-xl"
      @click.stop
    >
      <button
        type="button"
        class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
        @click.stop="emit('details')"
      >
        {{ t('settings.plugins.details') }}
      </button>
      <button
        v-if="view.canPin"
        type="button"
        class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
        :data-pin-button="view.slug"
        @click.stop="emit('pin')"
      >
        {{ view.pinLabel }}
      </button>
      <button
        v-if="!view.card.plugin.isExpert"
        type="button"
        class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
        @click.stop="emit('toggle-enabled')"
      >
        {{ view.card.plugin.isEnabled ? t('common.disable') : t('common.enable') }}
      </button>
      <button
        type="button"
        class="flex w-full items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-left text-xs text-danger transition-colors hover:bg-danger/10 cursor-pointer disabled:opacity-50"
        :disabled="view.busy || view.card.plugin.scope === 'server'"
        @click.stop="emit('uninstall')"
      >
        {{ t('settings.plugins.uninstall') }}
      </button>
    </div>

    <div
      v-if="view.card.kind === 'org' && view.menuOpen"
      class="plugin-card-menu-panel absolute right-3 top-11 z-30 w-36 rounded-xl border border-border bg-card p-1 shadow-xl"
      @click.stop
    >
      <button
        type="button"
        class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
        @click.stop="emit('details')"
      >
        {{ t('settings.plugins.details') }}
      </button>
      <button
        v-if="view.canPin"
        type="button"
        class="flex w-full items-center rounded-lg px-2.5 py-1.5 text-left text-xs text-foreground transition-colors hover:bg-hover cursor-pointer"
        :data-pin-button="view.slug"
        @click.stop="emit('pin')"
      >
        {{ view.pinLabel }}
      </button>
    </div>

    <p class="mt-2.5 line-clamp-2 min-h-[36px] text-[12.5px] leading-[18px] text-muted">
      {{ view.description }}
    </p>
    <div class="mt-2 flex min-h-[22px] flex-wrap gap-1.5">
      <span
        v-for="tag in view.tags"
        :key="tag"
        class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted"
      >
        {{ tag }}
      </span>
      <template v-if="!view.tags.length">
        <span v-if="view.card.kind === 'installed'" class="text-[10.5px] text-muted">
          {{ t('settings.plugins.noCapabilities') }}
        </span>
        <template v-else>
          <span class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted">
            v{{ view.card.org.version }}
          </span>
          <span class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted">
            {{ (view.card.org.sizeBytes / 1024 / 1024).toFixed(1) }} MB
          </span>
        </template>
      </template>
    </div>
  </div>
</template>
