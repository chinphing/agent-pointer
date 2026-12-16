<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Download, Loader2, Search, Wrench, Upload } from 'lucide-vue-next'
import { useSkillsStore } from '../../stores/skills'
import { listPlugins } from '../../lib/api'
import type { AvailableOrgSkill, SkillDef } from '../../types/chat'

const { t } = useI18n()

const AGENT_TAB_IDS = ['general', 'coder', 'computer'] as const

const skills = useSkillsStore()
const q = ref('')
const importing = ref(false)
const loading = ref(false)
const importMessage = ref('')
const fileInput = ref<HTMLInputElement | null>(null)
const selectedAgentId = ref<string>('general')
/** Source filter: all / user / system / external / plugin */
const sourceFilter = ref<string>('all')
/** plugin id → display name for source badges. */
const pluginNames = ref<Record<string, string>>({})

const currentAgentId = computed(() => selectedAgentId.value)

const agentTabs = computed(() =>
  AGENT_TAB_IDS.map(id => ({
    id,
    label: t(`agents.${id === 'general' ? 'general' : id}`)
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
      return 'bg-accent/15 text-accent'
    case 'system':
      return 'bg-[hsl(var(--code-bg))] text-muted'
    case 'external':
      return 'bg-[hsl(var(--code-bg))] text-foreground/80'
    case 'org':
      return 'bg-accent/15 text-accent'
    default:
      return 'bg-[hsl(var(--code-bg))] text-accent'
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

const enabledCount = computed(() => filtered.value.filter(skill => skillEnabled(skill.id)).length)

function sourceCount(id: string): number {
  if (id === 'all') return skills.skills.length
  return skills.skills.filter(s => skillSource(s).kind === id).length
}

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
    <div class="flex items-start justify-end gap-4">
      <input ref="fileInput" type="file" accept=".zip,application/zip" class="hidden" @change="onImportFile" />
      <button
        type="button"
        class="h-9 shrink-0 rounded-lg border border-border bg-card px-3 text-sm text-foreground hover:bg-hover cursor-pointer transition-colors disabled:opacity-50"
        :disabled="importing"
        @click="fileInput?.click()"
      >
        <span class="inline-flex items-center gap-1.5">
          <Upload class="h-3.5 w-3.5 text-accent" aria-hidden="true" />
          {{ importing ? t('skills.importing') : t('skills.importZip') }}
        </span>
      </button>
    </div>

    <div
      v-if="importMessage"
      class="rounded-xl border border-border bg-accent-muted/50 px-3 py-2 text-sm text-foreground"
    >
      {{ importMessage }}
    </div>

    <div class="rounded-2xl border border-border panel p-5">
      <div class="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
        <div class="w-full sm:max-w-md">
          <p class="mb-2 text-xs font-medium uppercase tracking-wide text-muted">{{ t('skills.scope') }}</p>
          <div class="flex items-center gap-1 rounded-xl bg-[hsl(var(--code-bg))] p-0.5">
            <button
              v-for="tab in agentTabs"
              :key="tab.id"
              type="button"
              class="h-9 flex-1 rounded-lg text-sm font-medium transition-colors"
              :class="selectedAgentId === tab.id
                ? 'bg-card text-foreground shadow-sm'
                : 'text-muted hover:text-foreground'"
              @click="selectedAgentId = tab.id"
            >
              {{ tab.label }}
            </button>
          </div>
        </div>
        <p class="text-sm text-muted tabular-nums">{{ t('skills.enabledCount', { enabled: enabledCount, total: filtered.length }) }}</p>
      </div>

      <div class="mt-3 flex flex-wrap items-center gap-2">
        <button
          v-for="f in sourceFilters"
          :key="f.id"
          type="button"
          class="inline-flex items-center gap-1.5 rounded-lg px-2 py-1 text-[11px] transition-colors cursor-pointer"
          :class="sourceFilter === f.id
            ? 'bg-accent/15 text-accent'
            : 'text-muted hover:bg-hover hover:text-foreground'"
          @click="sourceFilter = f.id"
        >
          {{ f.label }}
          <span class="tabular-nums">{{ sourceCount(f.id) }}</span>
        </button>
      </div>

      <div class="mt-4 flex h-10 items-center gap-2 rounded-xl border border-border bg-card px-3">
        <Search class="h-4 w-4 shrink-0 text-muted" aria-hidden="true" />
        <input
          v-model="q"
          type="text"
          :placeholder="t('skills.searchPlaceholder')"
          class="flex-1 border-0 bg-transparent text-sm text-foreground outline-none placeholder:text-muted"
        />
      </div>
    </div>

    <!-- 企业目录里还没下载的技能：勾选即下载并启用（已下载的在下方列表里）。 -->
    <div v-if="filteredAvailable.length" class="rounded-2xl border border-border panel p-5">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <p class="inline-flex items-center gap-1.5 text-sm font-semibold text-foreground">
          <Download class="h-3.5 w-3.5 text-accent" aria-hidden="true" />
          {{ t('skills.availableTitle') }}
          <span class="rounded-full bg-accent/15 px-1.5 py-0.5 text-[10px] font-medium text-accent tabular-nums">
            {{ filteredAvailable.length }}
          </span>
        </p>
        <p class="text-xs text-muted">{{ t('skills.availableHint') }}</p>
      </div>
      <div class="mt-3 grid grid-cols-1 gap-3 xl:grid-cols-2">
        <button
          v-for="item in filteredAvailable"
          :key="item.id"
          type="button"
          class="rounded-xl border p-4 text-left transition-all"
          :class="[
            availableBusy(item) ? 'cursor-wait' : 'cursor-pointer',
            availableEnabled(item)
              ? 'border-accent/30 bg-accent/5'
              : 'border-dashed border-border bg-card hover:bg-hover'
          ]"
          :aria-busy="availableBusy(item)"
          @click="toggleAvailable(item)"
        >
          <div class="flex items-center gap-2 min-w-0">
            <span class="truncate text-[15px] font-semibold text-foreground">{{ item.name }}</span>
            <span class="shrink-0 rounded px-1.5 py-0.5 text-[10px] bg-accent/15 text-accent">
              {{ t('skills.sourceOrg') }}
            </span>
            <span v-if="formatSize(item.sizeBytes)" class="shrink-0 text-[10px] text-muted tabular-nums">
              {{ formatSize(item.sizeBytes) }}
            </span>
            <span
              class="ml-auto inline-flex shrink-0 items-center gap-1 rounded-full px-2 py-0.5 text-[10px]"
              :class="availableEnabled(item) ? 'bg-accent/15 text-accent' : 'bg-[hsl(var(--code-bg))] text-muted'"
            >
              <Loader2 v-if="availableBusy(item)" class="h-3 w-3 animate-spin" aria-hidden="true" />
              {{
                availableBusy(item)
                  ? t('skills.downloading')
                  : availableEnabled(item)
                    ? t('skills.enabled')
                    : t('skills.notDownloaded')
              }}
            </span>
          </div>
          <p class="mt-1.5 line-clamp-3 text-[12px] leading-5 text-muted">
            {{ item.description || item.slug }}
          </p>
        </button>
      </div>
    </div>

    <div v-if="loading" class="py-12 text-center text-sm text-muted">{{ t('skills.refreshing') }}</div>
    <div v-else class="grid grid-cols-1 gap-3 xl:grid-cols-2">
      <button
        v-for="skill in filtered"
        :key="skill.id"
        type="button"
        :aria-disabled="isPluginSkill(skill)"
        :title="isPluginSkill(skill) ? t('skills.pluginManaged') : undefined"
        class="rounded-xl border p-4 text-left transition-all"
        :class="[
          isPluginSkill(skill) ? 'cursor-default' : 'cursor-pointer',
          skillEnabled(skill.id)
            ? 'border-accent/30 bg-accent/5'
            : 'border-border bg-card hover:bg-hover'
        ]"
        @click="toggleSkill(skill)"
      >
        <div class="flex items-center gap-2 min-w-0">
          <span class="truncate text-[15px] font-semibold text-foreground">{{ skill.name }}</span>
          <span
            class="shrink-0 rounded px-1.5 py-0.5 text-[10px]"
            :class="sourceClass(skillSource(skill).kind)"
            :title="skillSource(skill).title"
          >
            {{ skillSource(skill).label }}
          </span>
          <span
            class="ml-auto shrink-0 rounded-full px-2 py-0.5 text-[10px]"
            :class="skillEnabled(skill.id) ? 'bg-accent/15 text-accent' : 'bg-[hsl(var(--code-bg))] text-muted'"
          >
            {{ skillEnabled(skill.id) ? t('skills.enabled') : t('skills.disabled') }}
          </span>
        </div>
        <p class="mt-1.5 line-clamp-3 text-[12px] leading-5 text-muted">{{ skill.description }}</p>
        <div v-if="skill.tags.length" class="mt-2 flex flex-wrap gap-1.5">
          <span
            v-for="tag in skill.tags"
            :key="tag"
            class="rounded bg-[hsl(var(--code-bg))] px-1.5 py-0.5 text-[10px] text-foreground/80"
          >
            {{ tag }}
          </span>
        </div>
        <div v-if="skill.toolNames.length" class="mt-2 flex min-w-0 items-center gap-1 text-[11px] text-muted">
          <Wrench class="h-3 w-3 shrink-0 text-accent" aria-hidden="true" />
          <span class="truncate">{{ skill.toolNames.join(' · ') }}</span>
        </div>
      </button>
      <div v-if="!filtered.length" class="py-12 text-center text-sm text-muted xl:col-span-2">
        {{ t('skills.noMatch') }}
      </div>
    </div>
  </div>
</template>
