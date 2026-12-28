<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Plus } from 'lucide-vue-next'
import PanelHeader from '../settings/PanelHeader.vue'
import PanelSearch from '../settings/PanelSearch.vue'
import SkillCard from './SkillCard.vue'
import SkillDetailDialog from './SkillDetailDialog.vue'
import type { SkillCard as SkillCardModel } from './skillCard'
import { skillMatchesAvailable, useSkillsStore } from '../../stores/skills'
import { getSkillDetailContent, refreshOrgCatalog, skillOrgAvatarPath } from '../../lib/api'
import { isTauriRuntime } from '../../lib/runtime'
import { skillAvatarSrc, skillOrgAvatarSrc } from '../../lib/summonAvatars'
import { skillCategoriesFor, skillCategoryLabel } from '../../lib/catalogCategories'
import { useOrgRecommendationsStore } from '../../stores/orgRecommendations'
import { usePlatformAuthStore } from '../../stores/platformAuth'
import { usePinnedSkills } from '../../lib/pinned'
import type { AvailableOrgSkill, SkillDef, SkillDetailContent } from '../../types/chat'

const { t } = useI18n()
const isDesktop = isTauriRuntime()

const AGENT_TAB_IDS = ['general', 'coder', 'computer'] as const

const AGENT_LABEL_KEYS: Record<(typeof AGENT_TAB_IDS)[number], string> = {
  general: 'skills.agentGeneral',
  coder: 'skills.agentCoder',
  computer: 'skills.agentComputer'
}

type EnabledFilter = 'all' | 'enabled' | 'disabled'

const skills = useSkillsStore()
const orgRecommendations = useOrgRecommendationsStore()
const platformAuth = usePlatformAuthStore()
const pinned = usePinnedSkills()
const q = ref('')
const importing = ref(false)
const loading = ref(false)
const importMessage = ref('')
const selectedAgentId = ref<string>('general')
/** 分类筛选：`all` 或技能规范分类 id。 */
const selectedCategory = ref<string>('all')
/** 启用状态筛选：全部 / 已启用 / 未启用（与分类、搜索叠加）。 */
const enabledFilter = ref<EnabledFilter>('all')

const currentAgentId = computed(() => selectedAgentId.value)

const agentTabs = computed(() =>
  AGENT_TAB_IDS.map(id => ({
    id,
    label: t(AGENT_LABEL_KEYS[id])
  }))
)

const enabledFilterOptions = computed<{ id: EnabledFilter; label: string }[]>(() => [
  { id: 'all', label: t('skills.filterAll') },
  { id: 'enabled', label: t('skills.filterEnabled') },
  { id: 'disabled', label: t('skills.filterDisabled') }
])

onMounted(async () => {
  // 启动时 App.vue 已把本地技能与企业目录拉进内存：进面板直接复用，不再全量刷新。
  if (skills.loaded) {
    if (!skills.effective[currentAgentId.value]) {
      await skills.loadEffectiveIds(currentAgentId.value)
    }
    // 推荐位通常已随启动加载；单测 / 直接挂载时兜底拉一次。
    // standalone 没有控制面：不展示企业推荐位。
    if (!platformAuth.isStandalone) void orgRecommendations.load()
    return
  }
  // 还没走过启动加载（如单测直接挂载）：退回全量刷新。
  // 先拉一次企业目录元数据（只拉元数据，不下载包）；失败不阻断本地列表。
  if (!platformAuth.isStandalone) {
    await refreshOrgCatalog().catch(() => {})
  }
  // 目录刷新后再读推荐位（读本地缓存，不联网）。
  if (!platformAuth.isStandalone) void orgRecommendations.load(true)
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

function skillEnabled(skillId: string): boolean {
  return skills.enabledIdsForAgent(currentAgentId.value).includes(skillId)
}

/**
 * 后端 `available` 可能短暂包含已落盘的技能（下载刚完成的那一帧）：
 * 本地已有同一条目时不再渲染「可启用」卡片，避免同名卡片同时出现、随后网格重排。
 */
const visibleAvailable = computed(() =>
  skills.available.filter(
    item => !visibleSkills.value.some(skill => skillMatchesAvailable(skill, item))
  )
)

function toggleSkill(skill: SkillDef) {
  skills.toggleForAgent(currentAgentId.value, skill.id)
}

// ── 可启用（企业目录里有、还没下载）──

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

// ── 统一列表：已安装 + 可启用（企业目录），按「置顶优先 + 用户可见名称」排序 ──

/** 可见名称排序：自然序 + 忽略大小写/变音，中英文都按用户看到的名称排。 */
const labelCollator = new Intl.Collator('zh-CN', { numeric: true, sensitivity: 'base' })

/** 已安装技能的目录 slug（落盘目录名优先，其次包内 name）；分类与置顶都以它为稳定键。 */
function installedSlug(skill: SkillDef): string {
  const dir = (skill.source ?? '')
    .replace(/\\/g, '/')
    .split('/')
    .filter(Boolean)
    .pop() ?? ''
  return dir.trim() || skill.name.trim() || skill.id
}

/** 已安装技能的分类：后端 `categories` 优先，其次按目录 slug / 包名查兜底表。 */
function installedCategories(skill: SkillDef): string[] {
  const slug = installedSlug(skill)
  const fromSlug = skillCategoriesFor(slug, skill.categories)
  if (fromSlug.length) return fromSlug
  if (slug !== skill.name) return skillCategoriesFor(skill.name, skill.categories)
  return []
}

/** 全部卡片（未按搜索 / 分类 / 启用状态过滤）：分类计数与推荐区都基于它。 */
const allSkillCards = computed<SkillCardModel[]>(() => {
  const cards: SkillCardModel[] = []
  for (const skill of visibleSkills.value) {
    const label = skillLabel(skill)
    cards.push({
      key: `installed:${skill.id}`,
      kind: 'installed',
      id: skill.id,
      pinId: installedSlug(skill),
      label,
      description: skill.description,
      descriptionTitle: `${skillSource(skill).label} · ${skill.description}`,
      categories: installedCategories(skill),
      enabled: skillEnabled(skill.id),
      busy: false,
      avatarSrc: skillAvatarSrc(skill.id, skill.avatar),
      skill
    })
  }
  for (const item of visibleAvailable.value) {
    const label = item.name.trim() || item.slug
    const description = item.description || item.slug
    cards.push({
      key: `available:${item.id}`,
      kind: 'available',
      id: item.id,
      pinId: item.slug.trim() || item.id,
      label,
      description,
      descriptionTitle: description,
      categories: skillCategoriesFor(item.slug, item.categories),
      enabled: availableEnabled(item),
      busy: availableBusy(item),
      avatarSrc: orgSkillAvatarSrc(item),
      item
    })
  }
  return cards
})

// 只为「可启用」卡片解析头像。
watch(
  () => allSkillCards.value.filter(card => card.kind === 'available'),
  items => {
    for (const card of items) {
      if (card.item) void resolveOrgAvatar(card.item.slug)
    }
  },
  { immediate: true }
)

const keyword = computed(() => q.value.trim().toLowerCase())

function matchesKeyword(card: SkillCardModel): boolean {
  const k = keyword.value
  if (!k) return true
  if (card.label.toLowerCase().includes(k) || card.description.toLowerCase().includes(k)) return true
  if (card.skill) {
    const skill = card.skill
    return (
      skill.name.toLowerCase().includes(k) ||
      skill.description.toLowerCase().includes(k) ||
      skill.tags.join(' ').toLowerCase().includes(k)
    )
  }
  if (card.item) return card.item.slug.toLowerCase().includes(k)
  return false
}

function matchesCategory(card: SkillCardModel): boolean {
  return selectedCategory.value === 'all' || card.categories.includes(selectedCategory.value)
}

function matchesEnabled(card: SkillCardModel): boolean {
  if (enabledFilter.value === 'all') return true
  return enabledFilter.value === 'enabled' ? card.enabled : !card.enabled
}

function isCardPinned(card: SkillCardModel): boolean {
  return pinned.isPinned(card.pinId)
}

function compareCards(a: SkillCardModel, b: SkillCardModel): number {
  const aPinned = isCardPinned(a)
  const bPinned = isCardPinned(b)
  if (aPinned !== bPinned) return aPinned ? -1 : 1
  return labelCollator.compare(a.label, b.label) || a.key.localeCompare(b.key)
}

/** 分类芯片：全部 + 有技能的分类（按数量降序）。 */
const categoryChips = computed(() => {
  const counts = new Map<string, number>()
  for (const card of allSkillCards.value) {
    for (const id of card.categories) counts.set(id, (counts.get(id) ?? 0) + 1)
  }
  const rest = [...counts.entries()]
    .map(([id, count]) => ({ id, label: skillCategoryLabel(id), count }))
    .sort((a, b) => b.count - a.count || labelCollator.compare(a.label, b.label))
  return [{ id: 'all', label: t('skills.filterAll'), count: allSkillCards.value.length }, ...rest]
})

// 选中分类不再存在（数据刷新 / 技能被删）时回退「全部」。
watch(
  categoryChips,
  chips => {
    if (selectedCategory.value === 'all') return
    if (!chips.some(chip => chip.id === selectedCategory.value)) selectedCategory.value = 'all'
  },
  { immediate: true }
)

const unifiedSkills = computed<SkillCardModel[]>(() =>
  allSkillCards.value
    .filter(card => matchesKeyword(card) && matchesCategory(card) && matchesEnabled(card))
    .sort(compareCards)
)

/** 推荐池：按管理端配置顺序匹配当前可见卡片（配置几项就展示几项）。 */
const recommendedPool = computed<SkillCardModel[]>(() => {
  const bySlug = new Map<string, SkillCardModel>()
  for (const card of allSkillCards.value) {
    if (!bySlug.has(card.pinId)) bySlug.set(card.pinId, card)
  }
  const seen = new Set<string>()
  const out: SkillCardModel[] = []
  for (const slug of orgRecommendations.skills) {
    const card = bySlug.get(slug)
    if (card && !seen.has(card.pinId)) {
      seen.add(card.pinId)
      out.push(card)
    }
  }
  return out
})

/** 推荐区只在「无搜索、分类=全部、启用=全部」且池非空时展示。 */
const showRecommended = computed(
  () =>
    !keyword.value &&
    selectedCategory.value === 'all' &&
    enabledFilter.value === 'all' &&
    recommendedPool.value.length > 0
)

/** 整卡点击：打开技能详情（已安装与可启用一致）；启用 / 下载仍只走 switch。 */
function onCardClick(card: SkillCardModel) {
  openDetail(card)
}

function onSwitchClick(card: SkillCardModel) {
  if (card.kind === 'installed') {
    if (card.skill) toggleSkill(card.skill)
    return
  }
  if (card.item) void toggleAvailable(card.item)
}

// ── 详情弹窗 ──

/** 当前打开详情的卡片；关闭为 `null`。 */
const detailTarget = ref<SkillCardModel | null>(null)

/**
 * 弹窗展示的卡片：优先按 key 找当前卡片，其次按 `pinId` 匹配——
 * 可启用技能启用后落盘成已安装卡片，弹窗跟着切到新卡片（正文 / 状态刷新）。
 */
const detailCard = computed<SkillCardModel | null>(() => {
  const target = detailTarget.value
  if (!target) return null
  return (
    allSkillCards.value.find(card => card.key === target.key) ??
    allSkillCards.value.find(card => card.pinId === target.pinId) ??
    null
  )
})

const detailContent = ref<SkillDetailContent | null>(null)
const detailLoading = ref(false)
const detailError = ref(false)
let detailRequestId = 0

watch(
  () => detailCard.value?.key ?? '',
  async key => {
    const requestId = ++detailRequestId
    detailContent.value = null
    detailError.value = false
    detailLoading.value = false
    if (!key) return
    const card = detailCard.value
    if (!card) return
    // 可启用卡片未下载，不读正文也不显示技能内容区块；落盘成已安装卡片后 key 变化会重新拉取。
    if (card.kind !== 'installed') return
    detailLoading.value = true
    try {
      const result = await getSkillDetailContent(card.id)
      if (requestId !== detailRequestId) return
      detailContent.value = result
    } catch {
      if (requestId !== detailRequestId) return
      detailError.value = true
    } finally {
      if (requestId === detailRequestId) detailLoading.value = false
    }
  },
  { immediate: true }
)

function openDetail(card: SkillCardModel) {
  detailTarget.value = card
}

function closeDetail() {
  detailTarget.value = null
}

function onPinClick(card: SkillCardModel) {
  pinned.togglePin(card.pinId)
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
      <div class="inline-flex shrink-0 items-center gap-1 rounded-xl bg-[hsl(var(--code-bg))] p-1">
        <button
          v-for="tab in agentTabs"
          :key="tab.id"
          type="button"
          class="inline-flex h-8 items-center rounded-lg px-4 text-[13px] font-medium transition-colors cursor-pointer"
          :class="selectedAgentId === tab.id
            ? 'bg-card text-foreground shadow-sm'
            : 'text-muted hover:text-foreground'"
          :aria-pressed="selectedAgentId === tab.id"
          @click="selectedAgentId = tab.id"
        >
          <span>{{ tab.label }}</span>
        </button>
      </div>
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

    <!-- 分类芯片（横向滚动）+ 右侧固定启用筛选 -->
    <div class="flex items-center gap-3">
      <div class="scrollbar-hide flex min-w-0 flex-1 items-center gap-2 overflow-x-auto">
        <button
          v-for="chip in categoryChips"
          :key="chip.id"
          type="button"
          class="inline-flex h-8 shrink-0 items-center gap-1.5 rounded-full px-3 text-[12.5px] font-medium transition-colors cursor-pointer"
          :class="selectedCategory === chip.id
            ? 'bg-[#1677FF] text-white'
            : 'bg-[hsl(var(--code-bg))] text-muted hover:text-foreground'"
          :aria-pressed="selectedCategory === chip.id"
          :data-category-chip="chip.id"
          @click="selectedCategory = chip.id"
        >
          <span>{{ chip.label }}</span>
          <span class="tabular-nums text-[11.5px] opacity-70">{{ chip.count }}</span>
        </button>
      </div>
      <div class="inline-flex shrink-0 items-center gap-1 rounded-xl bg-[hsl(var(--code-bg))] p-1">
        <button
          v-for="opt in enabledFilterOptions"
          :key="opt.id"
          type="button"
          class="inline-flex h-8 items-center rounded-lg px-3 text-[12.5px] font-medium transition-colors cursor-pointer"
          :class="enabledFilter === opt.id
            ? 'bg-card text-foreground shadow-sm'
            : 'text-muted hover:text-foreground'"
          :aria-pressed="enabledFilter === opt.id"
          :data-enabled-filter="opt.id"
          @click="enabledFilter = opt.id"
        >
          {{ opt.label }}
        </button>
      </div>
    </div>

    <!-- 推荐技能：仅无搜索 / 分类=全部 / 启用=全部时展示；复用列表卡片（开关一致） -->
    <div v-if="showRecommended" class="space-y-3" data-recommended-skills>
      <div class="flex items-center justify-between gap-3">
        <h3 class="text-[13px] font-semibold text-foreground">{{ t('skills.recommendedTitle') }}</h3>
      </div>
      <div class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
        <SkillCard
          v-for="card in recommendedPool"
          :key="`recommended:${card.key}`"
          :card="card"
          :pinned="isCardPinned(card)"
          recommended
          @card="onCardClick"
          @toggle="onSwitchClick"
        />
      </div>
    </div>

    <!-- 列表分区标题：左侧「全部技能」，右侧置顶排序说明 -->
    <div class="flex items-center justify-between gap-3" data-skills-list-header>
      <h3 class="text-[13px] font-semibold text-foreground">{{ t('skills.allTitle') }}</h3>
      <span class="text-[12px] text-muted">{{ t('skills.pinnedFirst') }}</span>
    </div>

    <div v-if="loading" class="py-12 text-center text-sm text-muted">{{ t('skills.refreshing') }}</div>
    <!-- 已安装 + 企业目录可启用合并为一张列表：同一排序键（置顶优先 + 可见名称）、同一种滑块开关。 -->
    <div v-else class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
      <SkillCard
        v-for="card in unifiedSkills"
        :key="card.key"
        :card="card"
        :pinned="isCardPinned(card)"
        @card="onCardClick"
        @toggle="onSwitchClick"
      />
      <div v-if="!unifiedSkills.length" class="py-12 text-center text-sm text-muted lg:col-span-3">
        {{ t('skills.noMatch') }}
      </div>
    </div>

    <SkillDetailDialog
      v-if="detailCard"
      :card="detailCard"
      :pinned="isCardPinned(detailCard)"
      :loading="detailLoading"
      :content="detailContent"
      :error="detailError"
      @close="closeDetail"
      @toggle="onSwitchClick"
      @pin="onPinClick"
    />
  </div>
</template>
