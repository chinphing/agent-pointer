<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Loader2, Plus } from 'lucide-vue-next'
import PanelHeader from '../settings/PanelHeader.vue'
import PanelGlyph from '../settings/PanelGlyph.vue'
import PanelSearch from '../settings/PanelSearch.vue'
import PanelTabs from '../settings/PanelTabs.vue'
import { useSkillsStore } from '../../stores/skills'
import { iconForAgentAvatar } from '../../lib/agentIcons'
import { refreshOrgCatalog, skillOrgAvatarPath } from '../../lib/api'
import { isTauriRuntime } from '../../lib/runtime'
import { skillAvatarSrc, skillOrgAvatarSrc } from '../../lib/summonAvatars'
import type { AvailableOrgSkill, SkillDef } from '../../types/chat'

const { t } = useI18n()
const isDesktop = isTauriRuntime()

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
/** Source filter: all / user / system / org / external */
const sourceFilter = ref<string>('all')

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
      ['external', 'skills.sourceExternal']
    ] as const
  ).map(([id, key]) => ({ id, label: t(key) }))
)

onMounted(async () => {
  // 打开面板先拉一次企业目录元数据（只拉元数据，不下载包）；失败不阻断本地列表。
  await refreshOrgCatalog().catch(() => {})
  await refreshSkills()
})

watch(selectedAgentId, agentId => {
  void skills.loadEffectiveIds(agentId)
})

/** Source badge: built-in > external > user. */
function skillSource(skill: SkillDef): { label: string; kind: string; title: string } {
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

/** 常规技能列表不包含专家插件自带的技能；那些技能在专家详情里展示。 */
const visibleSkills = computed(() => skills.skills.filter(skill => !skill.pluginId))

const filtered = computed(() => {
  const keyword = q.value.trim().toLowerCase()
  return visibleSkills.value.filter(skill => {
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

/** 本地已安装的企业技能数（下方列表）；企业页签总数 = 已安装 + 可启用。 */
const installedOrgCount = computed(
  () => visibleSkills.value.filter(s => skillSource(s).kind === 'org').length
)

/** 企业「可启用」（目录里还没下载）的技能只在「全部 / 企业」页签下渲染，计数与渲染保持一致。 */
function sourceCount(id: string): number {
  const availableCount = skills.available.length
  if (id === 'all') return visibleSkills.value.length + availableCount
  if (id === 'org') return installedOrgCount.value + availableCount
  return visibleSkills.value.filter(s => skillSource(s).kind === id).length
}

const sourceTabs = computed(() =>
  sourceFilters.value.map(f => ({ id: f.id, label: f.label, count: sourceCount(f.id) }))
)

function toggleSkill(skill: SkillDef) {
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

/** 企业技能头像本地缓存路径（桌面端按需解析；slug → 本地路径）。 */
const orgAvatars = ref<Record<string, string>>({})
/** 正在解析头像的 slug（避免重复请求）。 */
const orgAvatarPending = new Set<string>()
/** 目录里带 avatarUrl 的「可启用」技能：没有头像的条目不发起头像请求，直接回退首字占位。 */
const orgAvatarSlugs = computed<Set<string>>(() => {
  const out = new Set<string>()
  for (const item of skills.available) {
    if ((item.avatarUrl ?? '').trim()) out.add(item.slug)
  }
  return out
})

/** 桌面端解析企业技能头像：核心层带 Bearer 拉取并缓存，返回本地路径；失败 / 404 不记负缓存。 */
async function resolveOrgAvatar(slug: string) {
  if (!isDesktop || !orgAvatarSlugs.value.has(slug) || orgAvatars.value[slug]) return
  if (orgAvatarPending.has(slug)) return
  orgAvatarPending.add(slug)
  try {
    const path = await skillOrgAvatarPath(slug)
    if (path) orgAvatars.value = { ...orgAvatars.value, [slug]: path }
  } catch {
    // 失败回退首字占位；下次打开面板再试。
  } finally {
    orgAvatarPending.delete(slug)
  }
}

/** 「可启用」技能头像地址：目录没头像 → null；桌面端用已解析的本地缓存路径，Web 走本地路由。 */
function orgSkillAvatarSrc(item: AvailableOrgSkill): string | null {
  if (!(item.avatarUrl ?? '').trim()) return null
  return skillOrgAvatarSrc(item.slug, orgAvatars.value[item.slug])
}

// 目录刷新后版本可能变化：清掉旧的本地头像映射，按新 avatarUrl 重新解析（核心层有磁盘缓存）。
watch(
  () => skills.available.map(item => `${item.slug}@${item.version}@${item.avatarUrl ?? ''}`).join('|'),
  () => {
    orgAvatars.value = {}
  }
)

// 只为当前可见的「可启用」卡片解析头像。
watch(
  filteredAvailable,
  items => {
    for (const item of items) void resolveOrgAvatar(item.slug)
  },
  { immediate: true }
)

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
        <div class="flex flex-wrap items-center gap-2">
          <h3 class="text-[13px] font-medium text-muted">{{ t('skills.availableTitle') }}</h3>
          <span class="rounded-md bg-accent/10 px-1.5 py-0.5 text-[11px] font-medium text-accent tabular-nums">
            {{ filteredAvailable.length }}
          </span>
          <span
            v-if="installedOrgCount"
            class="text-[11px] text-muted tabular-nums"
          >
            {{ t('skills.availableInstalled', { count: installedOrgCount }) }}
          </span>
        </div>
        <p class="text-[12px] text-muted">{{ t('skills.availableHint') }}</p>
      </div>
      <div class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
        <div
          v-for="item in filteredAvailable"
          :key="item.id"
          :data-available-skill-card="item.id"
          class="flex items-center gap-3 rounded-xl border border-border bg-card px-3.5 py-3 text-left transition-colors hover:bg-hover/40"
        >
          <PanelGlyph :name="item.name" :seed="item.id" size="sm" :src="orgSkillAvatarSrc(item)" />
          <div class="min-w-0 flex-1">
            <p class="truncate text-[13.5px] font-semibold leading-5 text-foreground" :title="item.name">
              {{ item.name }}
            </p>
            <p
              class="mt-0.5 truncate text-[11.5px] leading-4 text-muted"
              :title="item.description || item.slug"
            >
              {{ item.description || item.slug }}
            </p>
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
        class="flex cursor-pointer items-center gap-3 rounded-xl border border-border bg-card px-3.5 py-3 text-left transition-colors hover:bg-hover/40"
        @click="toggleSkill(skill)"
        @keydown.enter.prevent="toggleSkill(skill)"
      >
        <PanelGlyph :name="skill.name" :seed="skill.id" size="sm" :src="skillAvatarSrc(skill.id, skill.avatar)" />
        <div class="min-w-0 flex-1">
          <p class="truncate text-[13.5px] font-semibold leading-5 text-foreground" :title="skill.name">{{ skill.name }}</p>
          <p class="mt-0.5 truncate text-[11.5px] leading-4 text-muted" :title="`${skillSource(skill).label} · ${skill.description}`">
            {{ skill.description }}
          </p>
        </div>
        <button
          type="button"
          role="switch"
          class="relative inline-flex h-[22px] w-[38px] shrink-0 items-center rounded-full transition-colors cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
          :class="skillEnabled(skill.id) ? 'bg-[#1677FF]' : 'bg-[#E5E5EA]'"
          :aria-checked="skillEnabled(skill.id)"
          :aria-label="skill.name"
          @click.stop="toggleSkill(skill)"
        >
          <span
            class="inline-block h-[18px] w-[18px] rounded-full bg-white shadow-sm transition-transform"
            :class="skillEnabled(skill.id) ? 'translate-x-[18px]' : 'translate-x-[2px]'"
          />
        </button>
      </div>
      <div v-if="!filtered.length" class="py-12 text-center text-sm text-muted lg:col-span-3">
        {{ t('skills.noMatch') }}
      </div>
    </div>
  </div>
</template>
