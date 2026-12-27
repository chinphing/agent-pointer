<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import PanelGlyph from '../settings/PanelGlyph.vue'
import type { SlashMenuSkill } from '../../lib/composerSlashMenu'

const props = withDefaults(
  defineProps<{
    /** 已按查询过滤并排序的技能列表。 */
    skills: readonly SlashMenuSkill[]
    /** 高亮项下标。 */
    activeIndex: number
    /** 展开方向：默认向上（聊天输入框在底部）。 */
    placement?: 'up' | 'down'
    /** 技能行头像解析（专家自带技能按所属专家插件取头像）。 */
    resolveAvatar?: (skill: SlashMenuSkill) => string | null
  }>(),
  { placement: 'up' }
)

const emit = defineEmits<{
  'update:activeIndex': [index: number]
  select: [skill: SlashMenuSkill]
}>()

const { t } = useI18n()

function skillAvatar(skill: SlashMenuSkill): string | null {
  return props.resolveAvatar ? props.resolveAvatar(skill) : null
}
</script>

<template>
  <div
    class="composer-dropdown composer-slash-menu flex flex-col"
    :class="placement === 'up' ? 'composer-dropdown--up' : 'composer-dropdown--down'"
    role="listbox"
    :aria-label="t('chat.slashSkills')"
  >
    <div class="px-2 py-1.5 border-b border-border">
      <div class="text-[11px] text-muted font-medium whitespace-nowrap">{{ t('chat.slashSkills') }}</div>
    </div>
    <div class="p-1 space-y-0.5 max-h-60 overflow-y-auto">
      <button
        v-for="(s, idx) in skills"
        :key="s.id"
        type="button"
        class="composer-dropdown-item composer-dropdown-item--compact cursor-pointer"
        :class="idx === activeIndex ? 'composer-dropdown-item-active' : ''"
        role="option"
        :aria-selected="idx === activeIndex"
        @mouseenter="emit('update:activeIndex', idx)"
        @mousedown.prevent
        @click="emit('select', s)"
      >
        <PanelGlyph
          size="xs"
          :name="s.name || s.id"
          :seed="s.id"
          :src="skillAvatar(s)"
        />
        <span class="font-medium whitespace-nowrap">/{{ s.id }}</span>
        <span
          v-if="s.pluginId"
          class="shrink-0 rounded bg-hover px-1 py-0.5 text-[10px] text-muted whitespace-nowrap"
        >{{ t('chat.slashPluginTag') }}</span>
        <span class="min-w-0 flex-1 truncate text-muted">{{ s.description || s.name }}</span>
      </button>
      <div
        v-if="skills.length === 0"
        class="px-2 py-2 text-[11px] text-muted"
      >{{ t('chat.slashNoMatch') }}</div>
    </div>
  </div>
</template>

<style scoped>
.composer-slash-menu {
  left: 0.5rem;
  right: 0.5rem;
}
</style>
