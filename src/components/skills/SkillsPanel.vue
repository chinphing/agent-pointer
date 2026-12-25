<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Loader2, Plus } from 'lucide-vue-next'
import PanelHeader from '../settings/PanelHeader.vue'
import PanelGlyph from '../settings/PanelGlyph.vue'
import PanelSearch from '../settings/PanelSearch.vue'
import PanelTabs from '../settings/PanelTabs.vue'
import { skillMatchesAvailable, useSkillsStore } from '../../stores/skills'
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
  // 启动时 App.vue 已把本地技能与企业目录拉进内存：进面板直接复用，不再全量刷新。
  if (skills.loaded) {
    if (!skills.effective[currentAgentId.value]) {
      await skills.loadEffectiveIds(currentAgentId.value)
    }
    return
  }
  // 还没走过启动加载（如单测直接挂载）：退回全量刷新。
  // 先拉一次企业目录元数据（只拉元数据，不下载包）；失败不阻断本地列表。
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

function skillLabel(skill: SkillDef): string {
  return skill.displayName?.trim() || skill.name
}

const filtered = computed(() => {
  const keyword = q.value.trim().toLowerCase()
  return visibleSkills.value.filter(skill => {
    if (sourceFilter.value !== 'all' && skillSource(skill).kind !== sourceFilter.value) return false
    if (!keyword) return true
    return (
      skillLabel(skill).toLowerCase().includes(keyword) ||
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

/**
 * 后端 `available` 可能短暂包含已落盘的技能（下载刚完成的那一帧）：
 * 本地已有同一条目时不再渲染「可启用」卡片，避免同名卡片同时出现、随后网格重排。
 */
const visibleAvailable = computed(() =>
  skills.available.filter(
    item => !visibleSkills.value.some(skill => skillMatchesAvailable(skill, item))
  )
)

/** 企业「可启用」（目录里还没下载）的技能只在「全部 / 企业」页签下渲染，计数与渲染保持一致。 */
function sourceCount(id: string): number {
  const availableCount = visibleAvailable.value.length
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
  return visibleAvailable.value.filter(item => {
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

// ── 统一列表：已安装 + 可启用（企业目录），按「用户可见名称」稳定排序 ──

interface SkillCard {
  /** 稳定 key：`kind:id`，同名的排序兜底，也用作 v-for key。 */
  key: string
  kind: 'installed' | 'available'
  id: string
  /** 用户可见名称（已安装 = displayName/name；可启用 = 目录显示名/slug）。 */
  label: string
  description: string
  descriptionTitle: string
  enabled: boolean
  /** 可启用项正在下载：switch 禁用并显示旋转指示。 */
  busy: boolean
  avatarSrc: string | null
  skill?: SkillDef
  item?: AvailableOrgSkill
}

/** 可见名称排序：自然序 + 忽略大小写/变音，中英文都按用户看到的名称排。 */
const labelCollator = new Intl.Collator('zh-CN', { numeric: true, sensitivity: 'base' })

function compareCards(a: SkillCard, b: SkillCard): number {
  return labelCollator.compare(a.label, b.label) || a.key.localeCompare(b.key)
}

/**
 * 已安装与可启用合并成一张列表：两边的排序键都是「可见名称」，
 * 所以启用/下载完成后条目从可启用变成已安装，位置保持不变。
 */
const unifiedSkills = computed<SkillCard[]>(() => {
  const cards: SkillCard[] = []
  for (const skill of filtered.value) {
    const label = skillLabel(skill)
    cards.push({
      key: `installed:${skill.id}`,
      kind: 'installed',
      id: skill.id,
      label,
      description: skill.description,
      descriptionTitle: `${skillSource(skill).label} · ${skill.description}`,
      enabled: skillEnabled(skill.id),
      busy: false,
      avatarSrc: skillAvatarSrc(skill.id, skill.avatar),
      skill
    })
  }
  for (const item of filteredAvailable.value) {
    const label = item.name.trim() || item.slug
    const description = item.description || item.slug
    cards.push({
      key: `available:${item.id}`,
      kind: 'available',
      id: item.id,
      label,
      description,
      descriptionTitle: description,
      enabled: availableEnabled(item),
      busy: availableBusy(item),
      avatarSrc: orgSkillAvatarSrc(item),
      item
    })
  }
  return cards.sort(compareCards)
})

/** 已安装卡片整卡可点（切换启用）；可启用卡片要下载安装包，只允许点 switch，避免误触。 */
function onCardClick(card: SkillCard) {
  if (card.kind !== 'installed') return
  if (card.skill) toggleSkill(card.skill)
}

function onSwitchClick(card: SkillCard) {
  if (card.kind === 'installed') {
    if (card.skill) toggleSkill(card.skill)
    return
  }
  if (card.item) void toggleAvailable(card.item)
}

async function onImportFile(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  if (!file) return

  importing.value = true
  importMessage.value = ''
  try {
    const result = await skills.importZip(file)
    const names = result.imported.map(skill => skillLabel(skill)).join('、')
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

    <div v-if="loading" class="py-12 text-center text-sm text-muted">{{ t('skills.refreshing') }}</div>
    <!-- 已安装 + 企业目录可启用合并为一张列表：同一排序键（可见名称）、同一种滑块开关。 -->
    <div v-else class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
      <div
        v-for="card in unifiedSkills"
        :key="card.key"
        :data-skill-card="card.kind === 'installed' ? card.id : undefined"
        :data-available-skill-card="card.kind === 'available' ? card.id : undefined"
        :role="card.kind === 'installed' ? 'button' : undefined"
        :tabindex="card.kind === 'installed' ? 0 : undefined"
        class="flex items-center gap-3 rounded-xl border border-border bg-card px-3.5 py-3 text-left transition-colors hover:bg-hover/40"
        :class="card.kind === 'installed' ? 'cursor-pointer' : ''"
        @click="onCardClick(card)"
        @keydown.enter.prevent="onCardClick(card)"
      >
        <PanelGlyph :name="card.label" :seed="card.id" size="sm" :src="card.avatarSrc" />
        <div class="min-w-0 flex-1">
          <p class="truncate text-[13.5px] font-semibold leading-5 text-foreground" :title="card.label">{{ card.label }}</p>
          <p class="mt-0.5 truncate text-[11.5px] leading-4 text-muted" :title="card.descriptionTitle">
            {{ card.description }}
          </p>
        </div>
        <button
          type="button"
          role="switch"
          class="relative inline-flex h-[22px] w-[38px] shrink-0 items-center rounded-full transition-colors cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
          :class="card.enabled ? 'bg-[#1677FF]' : 'bg-[#E5E5EA]'"
          :aria-checked="card.enabled"
          :aria-busy="card.busy ? 'true' : undefined"
          :aria-label="card.label"
          :disabled="card.busy"
          @click.stop="onSwitchClick(card)"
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
      <div v-if="!unifiedSkills.length" class="py-12 text-center text-sm text-muted lg:col-span-3">
        {{ t('skills.noMatch') }}
      </div>
    </div>
  </div>
</template>
