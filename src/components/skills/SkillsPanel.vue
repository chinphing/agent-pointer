<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Loader2, Plus, Wrench } from 'lucide-vue-next'
import PanelHeader from '../settings/PanelHeader.vue'
import PanelGlyph from '../settings/PanelGlyph.vue'
import PanelSearch from '../settings/PanelSearch.vue'
import PanelTabs from '../settings/PanelTabs.vue'
import { useSkillsStore } from '../../stores/skills'
import { listPlugins } from '../../lib/api'
import { iconForAgentAvatar } from '../../lib/agentIcons'
import type { AvailableOrgSkill, SkillDef } from '../../types/chat'

const { t } = useI18n()

const AGENT_TAB_IDS = ['general', 'coder', 'computer'] as const

const AGENT_LABEL_KEYS: Record<(typeof AGENT_TAB_IDS)[number], string> = {
  general: 'skills.agentGeneral',
  coder: 'skills.agentCoder',
  computer: 'skills.agentComputer'
}

const skills = useSkillsStore()
const q = ref('')
const importing = ref(false)
const loading = ref(false)
const importMessage = ref('')
const selectedAgentId = ref<string>('general')
/** Source filter: all / user / system / org / external / plugin */
const sourceFilter = ref<string>('all')
/** plugin id → display name for source badges. */
const pluginNames = ref<Record<string, string>>({})

const currentAgentId = computed(() => selectedAgentId.value)

const agentTabs = computed(() =>
  AGENT_TAB_IDS.map(id => ({
    id,
    label: t(AGENT_LABEL_KEYS[id]),
    icon: iconForAgentAvatar(id)
  }))
)

const sourceFilters = computed(() =>
  (
    [
      ['all', 'skills.sourceAll'],
      ['user', 'skills.sourceUser'],
      ['system', 'skills.sourceSystem'],
      ['org', 'skills.sourceOrg'],
      ['external', 'skills.sourceExternal'],
      ['plugin', 'skills.sourcePlugin']
    ] as const
  ).map(([id, key]) => ({ id, label: t(key) }))
)

onMounted(() => {
  void refreshSkills()
  void loadPluginNames()
})

watch(selectedAgentId, agentId => {
  void skills.loadEffectiveIds(agentId)
})

async function loadPluginNames() {
  try {
    const plugins = await listPlugins()
    pluginNames.value = Object.fromEntries(plugins.map(p => [p.pluginId, p.name]))
  } catch {
    pluginNames.value = {}
  }
}

/** Source badge: plugin > built-in > external > user. */
function skillSource(skill: SkillDef): { label: string; kind: string; title: string } {
  if (skill.pluginId) {
    const name = pluginNames.value[skill.pluginId] ?? skill.pluginId
    return {
      label: t('skills.sourcePluginLabel', { name }),
      kind: 'plugin',
      title: t('skills.sourcePluginTitle', { id: skill.pluginId })
    }
  }
  if (skill.builtin || skill.provenance === 'system') {
    return {
      label: t('skills.sourceSystem'),
      kind: 'system',
      title: t('skills.sourceSystemTitle')
    }
  }
  if (skill.provenance === 'org') {
    return {
      label: t('skills.sourceOrg'),
      kind: 'org',
      title: t('skills.sourceOrgTitle')
    }
  }
  if (skill.provenance === 'external') {
    return {
      label: t('skills.sourceExternal'),
      kind: 'external',
      title: t('skills.sourceExternalTitle')
    }
  }
  return {
    label: t('skills.sourceUser'),
    kind: 'user',
    title: t('skills.sourceUserTitle')
  }
}

function sourceClass(kind: string): string {
  switch (kind) {
    case 'plugin':
    case 'org':
      return 'bg-[#EEF5FF] text-[#1677FF]'
    default:
      return 'bg-[#F2F2F5] text-[#6E6E76]'
  }
}

async function refreshSkills() {
  loading.value = true
  try {
    await skills.load({ rescan: true })
    await skills.loadEffectiveIds(currentAgentId.value)
  } finally {
    loading.value = false
  }
}

const filtered = computed(() => {
  const keyword = q.value.trim().toLowerCase()
  return skills.skills.filter(skill => {
    if (sourceFilter.value !== 'all' && skillSource(skill).kind !== sourceFilter.value) return false
    if (!keyword) return true
    return (
      skill.name.toLowerCase().includes(keyword) ||
      skill.description.toLowerCase().includes(keyword) ||
      skill.tags.join(' ').toLowerCase().includes(keyword)
    )
  })
})

function skillEnabled(skillId: string): boolean {
  return skills.enabledIdsForAgent(currentAgentId.value).includes(skillId)
}

function sourceCount(id: string): number {
  if (id === 'all') return skills.skills.length
  return skills.skills.filter(s => skillSource(s).kind === id).length
}

const sourceTabs = computed(() =>
  sourceFilters.value.map(f => ({ id: f.id, label: f.label, count: sourceCount(f.id) }))
)

function isPluginSkill(skill: SkillDef): boolean {
  return !!skill.pluginId
}

function toggleSkill(skill: SkillDef) {
  if (isPluginSkill(skill)) return
  skills.toggleForAgent(currentAgentId.value, skill.id)
}

// ── 可启用（企业目录里有、还没下载）──

/** 未下载的技能没有标签/工具名，只有目录元数据；按来源与搜索词过滤。 */
const filteredAvailable = computed(() => {
  if (sourceFilter.value !== 'all' && sourceFilter.value !== 'org') return []
  const keyword = q.value.trim().toLowerCase()
  return skills.available.filter(item => {
    if (!keyword) return true
    return (
      item.name.toLowerCase().includes(keyword) ||
      item.slug.toLowerCase().includes(keyword) ||
      item.description.toLowerCase().includes(keyword)
    )
  })
})

function availableEnabled(item: AvailableOrgSkill): boolean {
  return skills.availableEnabled(currentAgentId.value, item)
}

function availableBusy(item: AvailableOrgSkill): boolean {
  return skills.isDownloading(item.id)
}

async function toggleAvailable(item: AvailableOrgSkill) {
  if (availableBusy(item)) return
  try {
    await skills.setAvailableEnabled(currentAgentId.value, item, !availableEnabled(item))
  } catch (err: unknown) {
    importMessage.value = err instanceof Error ? err.message : String(err)
  }
}

/** 目录里的 `sizeBytes` → 人类可读；未知（0）不显示。 */
function formatSize(bytes: number): string {
  if (!bytes || bytes <= 0) return ''
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`
  return `${Math.max(1, Math.round(bytes / 1024))} KB`
}

async function onImportFile(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  if (!file) return

  importing.value = true
  importMessage.value = ''
  try {
    const result = await skills.importZip(file)
    const names = result.imported.map(skill => skill.name).join('、')
    importMessage.value = result.imported.length
      ? t('skills.imported', { count: result.imported.length, names })
      : t('skills.importedNone')
    if (result.skipped.length) {
      importMessage.value += t('skills.importedSkipped', { count: result.skipped.length })
      const detail = result.skipped.slice(0, 3).join('；')
      if (detail) importMessage.value += `（${detail}${result.skipped.length > 3 ? '…' : ''}）`
    }
  } catch (err: unknown) {
    importMessage.value = err instanceof Error ? err.message : String(err)
  } finally {
    importing.value = false
    input.value = ''
  }
}
</script>

<template>
  <div class="space-y-5">
    <PanelHeader :title="t('skills.title')" :subtitle="t('skills.subtitle')">
      <PanelSearch v-model="q" :placeholder="t('skills.searchPlaceholder')" />
      <label
        class="relative inline-flex h-9 shrink-0 items-center gap-1.5 overflow-hidden rounded-[10px] bg-[#1677FF] px-3.5 text-[13px] font-medium text-white hover:opacity-90 cursor-pointer transition-opacity"
        :class="importing ? 'opacity-50 pointer-events-none' : ''"
      >
        <input
          type="file"
          accept=".zip,application/zip"
          class="absolute inset-0 h-full w-full cursor-pointer opacity-0"
          :disabled="importing"
          :aria-label="t('skills.importZip')"
          @change="onImportFile"
        />
        <Plus class="h-4 w-4" aria-hidden="true" />
        {{ importing ? t('skills.importing') : t('skills.importZip') }}
      </label>
    </PanelHeader>

    <div
      v-if="importMessage"
      class="rounded-xl border border-border bg-accent-muted/50 px-3 py-2 text-sm text-foreground"
    >
      {{ importMessage }}
    </div>

    <div class="flex flex-wrap items-center justify-between gap-3">
      <div class="min-w-0 flex-1">
        <PanelTabs v-model="sourceFilter" :tabs="sourceTabs" />
      </div>
      <div class="inline-flex shrink-0 items-center gap-1 rounded-xl bg-[hsl(var(--code-bg))] p-1">
        <button
          v-for="tab in agentTabs"
          :key="tab.id"
          type="button"
          class="inline-flex h-8 items-center gap-1.5 rounded-lg px-4 text-[13px] font-medium transition-colors cursor-pointer"
          :class="selectedAgentId === tab.id
            ? 'bg-card text-foreground shadow-sm'
            : 'text-muted hover:text-foreground'"
          :aria-pressed="selectedAgentId === tab.id"
          @click="selectedAgentId = tab.id"
        >
          <component :is="tab.icon" class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span>{{ tab.label }}</span>
        </button>
      </div>
    </div>

    <!-- 企业目录里还没下载的技能：下载即启用（已下载的在下方列表里）。 -->
    <div v-if="filteredAvailable.length" class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <h3 class="text-[13px] font-medium text-muted">{{ t('skills.availableTitle') }}</h3>
          <span class="rounded-md bg-accent/10 px-1.5 py-0.5 text-[11px] font-medium text-accent tabular-nums">
            {{ filteredAvailable.length }}
          </span>
        </div>
        <p class="text-[12px] text-muted">{{ t('skills.availableHint') }}</p>
      </div>
      <div class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
        <div
          v-for="item in filteredAvailable"
          :key="item.id"
          class="flex items-start justify-between gap-3 rounded-2xl border border-border bg-card p-4"
        >
          <div class="flex min-w-0 items-start gap-3">
            <PanelGlyph :name="item.name" :seed="item.id" size="md" />
            <div class="min-w-0">
              <p class="truncate text-[15px] font-semibold text-foreground">{{ item.name }}</p>
              <p class="mt-1 line-clamp-2 text-[12.5px] leading-5 text-muted">
                {{ item.description || item.slug }}
              </p>
              <p v-if="formatSize(item.sizeBytes)" class="mt-1.5 text-[11px] text-muted tabular-nums">
                {{ formatSize(item.sizeBytes) }}
              </p>
            </div>
          </div>
          <button
            type="button"
            class="inline-flex h-7 shrink-0 items-center gap-1 rounded-lg border px-2.5 text-[11.5px] font-medium transition-colors cursor-pointer disabled:cursor-wait disabled:opacity-60"
            :class="availableEnabled(item)
              ? 'border-[#ABEFC6] bg-[#ECFDF3] text-[#067647]'
              : 'border-border bg-card text-foreground hover:bg-hover'"
            :disabled="availableBusy(item)"
            :aria-busy="availableBusy(item)"
            @click="toggleAvailable(item)"
          >
            <Loader2 v-if="availableBusy(item)" class="h-3 w-3 animate-spin" aria-hidden="true" />
            {{
              availableBusy(item)
                ? t('skills.downloading')
                : availableEnabled(item)
                  ? t('skills.enabled')
                  : t('skills.download')
            }}
          </button>
        </div>
      </div>
    </div>

    <div v-if="loading" class="py-12 text-center text-sm text-muted">{{ t('skills.refreshing') }}</div>
    <div v-else class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
      <div
        v-for="skill in filtered"
        :key="skill.id"
        :data-skill-card="skill.id"
        role="button"
        tabindex="0"
        :aria-disabled="isPluginSkill(skill)"
        :title="isPluginSkill(skill) ? t('skills.pluginManaged') : undefined"
        class="flex flex-col rounded-2xl border border-border bg-card p-[18px] text-left transition-colors"
        :class="isPluginSkill(skill) ? 'cursor-default' : 'cursor-pointer hover:bg-hover/40'"
        @click="toggleSkill(skill)"
        @keydown.enter.prevent="toggleSkill(skill)"
      >
        <div class="flex items-start justify-between gap-3">
          <div class="flex min-w-0 items-start gap-3">
            <PanelGlyph :name="skill.name" :seed="skill.id" />
            <div class="min-w-0">
              <p class="truncate text-[16px] font-semibold text-foreground">{{ skill.name }}</p>
              <span
                class="mt-1 inline-flex rounded-md px-1.5 py-0.5 text-[10.5px] font-medium"
                :class="sourceClass(skillSource(skill).kind)"
                :title="skillSource(skill).title"
              >
                {{ skillSource(skill).label }}
              </span>
            </div>
          </div>
          <button
            type="button"
            role="switch"
            class="relative mt-0.5 inline-flex h-[22px] w-[38px] shrink-0 items-center rounded-full transition-colors cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
            :class="skillEnabled(skill.id) ? 'bg-[#1677FF]' : 'bg-[#E5E5EA]'"
            :aria-checked="skillEnabled(skill.id)"
            :aria-label="skill.name"
            :disabled="isPluginSkill(skill)"
            :title="isPluginSkill(skill) ? t('skills.pluginManaged') : undefined"
            @click.stop="toggleSkill(skill)"
          >
            <span
              class="inline-block h-[18px] w-[18px] rounded-full bg-white shadow-sm transition-transform"
              :class="skillEnabled(skill.id) ? 'translate-x-[18px]' : 'translate-x-[2px]'"
            />
          </button>
        </div>
        <p class="mt-3 line-clamp-2 min-h-[40px] text-[12.5px] leading-5 text-muted">{{ skill.description }}</p>
        <div v-if="skill.tags.length" class="mt-2 flex flex-wrap gap-1.5">
          <span
            v-for="tag in skill.tags"
            :key="tag"
            class="rounded-md bg-[#F4F4F7] px-2 py-0.5 text-[10.5px] font-medium text-[#5E5E66]"
          >
            {{ tag }}
          </span>
        </div>
        <div v-if="skill.toolNames.length" class="mt-2 flex min-w-0 items-center gap-1 text-[11px] text-muted">
          <Wrench class="h-3 w-3 shrink-0 text-accent" aria-hidden="true" />
          <span class="truncate">{{ skill.toolNames.join(' · ') }}</span>
        </div>
      </div>
      <div v-if="!filtered.length" class="py-12 text-center text-sm text-muted lg:col-span-3">
        {{ t('skills.noMatch') }}
      </div>
    </div>
  </div>
</template>
