<script setup lang="ts">
import { computed } from 'vue'
import { Pin, X } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'
import PanelGlyph from '../settings/PanelGlyph.vue'
import type { SkillCard } from './skillCard'
import { skillCategoryLabel } from '../../lib/catalogCategories'
import { parseMarkdown } from '../../lib/markdownConfig'
import type { SkillDetailContent } from '../../types/chat'

const props = defineProps<{
  card: SkillCard
  /** 是否已置顶：头部图钉按钮据此高亮 / 切换文案。 */
  pinned: boolean
  /** 正文读取中。 */
  loading: boolean
  /** 正文读取结果；未读到前为 `null`。 */
  content: SkillDetailContent | null
  /** 正文读取失败（网络 / 后端报错）。 */
  error: boolean
}>()

const emit = defineEmits<{
  (e: 'close'): void
  (e: 'pin', card: SkillCard): void
  (e: 'toggle', card: SkillCard): void
}>()

const { t } = useI18n()

/** 来源徽标：已安装按 `provenance`，可启用一律是「企业提供」。 */
const source = computed<{ label: string; kind: string; className: string }>(() => {
  const skill = props.card.skill
  if (!skill) {
    return {
      label: t('skills.detailOrgProvided'),
      kind: 'org',
      className: 'bg-primary/10 text-primary'
    }
  }
  if (skill.builtin || skill.provenance === 'system') {
    return {
      label: t('skills.sourceSystem'),
      kind: 'system',
      className: 'bg-[#E8F1FF] text-[#1677FF]'
    }
  }
  if (skill.provenance === 'org') {
    return { label: t('skills.sourceOrg'), kind: 'org', className: 'bg-primary/10 text-primary' }
  }
  if (skill.provenance === 'external') {
    return { label: t('skills.sourceExternal'), kind: 'external', className: 'bg-hover text-muted' }
  }
  return { label: t('skills.sourceUser'), kind: 'user', className: 'bg-hover text-muted' }
})

const versionText = computed(() => {
  const version = props.card.item?.version?.trim()
  return version ? `v${version}` : ''
})

const sizeText = computed(() => {
  const bytes = props.card.item?.sizeBytes
  if (!bytes || bytes <= 0) return ''
  if (bytes >= 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`
  return `${Math.max(1, Math.round(bytes / 1024))} KB`
})

const statusLabel = computed(() => {
  if (props.card.busy) return t('skills.downloading')
  return props.card.enabled ? t('skills.enabled') : t('skills.disabled')
})

const toggleLabel = computed(() =>
  props.card.busy
    ? t('skills.downloading')
    : props.card.enabled
      ? t('skills.disable')
      : t('skills.enable')
)

const pinLabel = computed(() => (props.pinned ? t('skills.unpin') : t('skills.pin')))

const categoryLabels = computed(() =>
  props.card.categories.map(id => skillCategoryLabel(id)).filter(Boolean)
)

const tagList = computed(() => (props.card.skill?.tags ?? []).map(tag => tag.trim()).filter(Boolean))

const body = computed(() => (props.content?.body ?? '').trim())

const renderedBody = computed(() => (body.value ? parseMarkdown(body.value) : ''))

const contentPath = computed(() => (props.content?.path ?? '').trim())

const contentFileName = computed(() => {
  const path = contentPath.value
  if (!path) return ''
  const parts = path.replace(/\\/g, '/').split('/').filter(Boolean)
  return parts.pop() ?? path
})

const libraryLabel = computed(() => {
  const library = props.card.item?.library?.trim().toLowerCase()
  if (!library) return ''
  if (library === 'user') return t('skills.detailLibraryUser')
  if (library === 'org') return t('skills.detailLibraryOrg')
  return props.card.item?.library ?? ''
})

interface MetaRow {
  key: string
  label: string
  value: string
}

const metaRows = computed<MetaRow[]>(() => {
  const rows: MetaRow[] = []
  const skill = props.card.skill
  const item = props.card.item
  const id = skill ? skill.id : (item?.slug || props.card.id)
  if (id) rows.push({ key: 'id', label: t('skills.detailId'), value: id })
  if (skill?.name && skill.name !== skill.id) {
    rows.push({ key: 'name', label: t('skills.detailName'), value: skill.name })
  }
  rows.push({ key: 'source', label: t('skills.detailSource'), value: source.value.label })
  if (libraryLabel.value) {
    rows.push({ key: 'library', label: t('skills.detailLibrary'), value: libraryLabel.value })
  }
  if (skill?.pluginId) {
    rows.push({ key: 'plugin', label: t('skills.detailPluginId'), value: skill.pluginId })
  }
  const path = contentPath.value || (skill?.source ?? '').trim()
  if (path) rows.push({ key: 'path', label: t('skills.detailPath'), value: path })
  return rows
})
</script>

<template>
  <Teleport to="body">
    <div
      class="fixed inset-0 z-[80] flex items-center justify-center bg-black/50 p-4"
      data-skill-detail-overlay
      @click.self="emit('close')"
    >
      <div
        class="max-h-[82vh] w-full max-w-[520px] overflow-y-auto rounded-2xl border border-border bg-card shadow-2xl"
        role="dialog"
        aria-modal="true"
        :aria-label="card.label"
        data-skill-detail
      >
        <div class="flex items-start gap-4 p-6 pb-4">
          <PanelGlyph :name="card.label" :seed="card.id" size="lg" :src="card.avatarSrc" />
          <div class="min-w-0 flex-1">
            <h3
              class="truncate text-[18px] font-semibold leading-6 text-foreground"
              :title="card.label"
              data-skill-detail-title
            >
              {{ card.label }}
            </h3>
            <div class="mt-1.5 flex flex-wrap items-center gap-2 text-[11.5px] text-muted">
              <span
                class="inline-flex rounded px-1.5 py-0.5 text-[10.5px] font-medium"
                :class="source.className"
                data-skill-detail-source
              >
                {{ source.label }}
              </span>
              <span v-if="versionText" class="tabular-nums" data-skill-detail-version>
                {{ versionText }}
              </span>
              <span v-if="sizeText" class="tabular-nums" data-skill-detail-size>{{ sizeText }}</span>
              <span
                class="rounded-full px-2 py-0.5 font-medium"
                :class="card.enabled ? 'bg-accent-muted text-accent' : 'bg-hover text-muted'"
                data-skill-detail-status
              >
                {{ statusLabel }}
              </span>
            </div>
          </div>
          <div class="flex shrink-0 items-center gap-1.5">
            <button
              type="button"
              class="inline-flex h-8 items-center rounded-lg bg-foreground px-3 text-[12px] font-medium text-background transition-opacity hover:opacity-90 cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
              :disabled="card.busy"
              data-skill-detail-toggle
              @click="emit('toggle', card)"
            >
              {{ toggleLabel }}
            </button>
            <button
              type="button"
              class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg transition-colors cursor-pointer"
              :class="
                pinned
                  ? 'bg-[#E8F1FF] text-[#1677FF] hover:bg-[#DCEBFF]'
                  : 'text-muted hover:bg-hover hover:text-foreground'
              "
              :aria-pressed="pinned ? 'true' : 'false'"
              :aria-label="pinLabel"
              :title="pinLabel"
              data-skill-detail-pin
              @click="emit('pin', card)"
            >
              <Pin class="h-4 w-4" :fill="pinned ? 'currentColor' : 'none'" aria-hidden="true" />
            </button>
            <button
              type="button"
              class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-lg text-muted transition-colors hover:bg-hover hover:text-foreground cursor-pointer"
              :aria-label="t('common.close')"
              :title="t('common.close')"
              data-skill-detail-close
              @click="emit('close')"
            >
              <X class="h-4 w-4" aria-hidden="true" />
            </button>
          </div>
        </div>

        <div class="px-6 pb-6">
          <p
            v-if="card.description"
            class="whitespace-pre-line text-[13px] leading-5 text-muted"
            data-skill-detail-description
          >
            {{ card.description }}
          </p>

          <div
            v-if="categoryLabels.length || tagList.length"
            class="mt-3 flex flex-wrap gap-1.5"
            data-skill-detail-tags
          >
            <span
              v-for="label in categoryLabels"
              :key="`cat:${label}`"
              class="rounded-md bg-[#E8F1FF] px-2 py-0.5 text-[11px] text-[#1677FF]"
            >
              {{ label }}
            </span>
            <span
              v-for="tag in tagList"
              :key="`tag:${tag}`"
              class="rounded-md bg-hover px-2 py-0.5 text-[11px] text-muted"
            >
              {{ tag }}
            </span>
          </div>

          <div v-if="card.kind === 'installed'" class="mt-4" data-skill-detail-content-section>
            <div class="flex items-center justify-between gap-2">
              <div class="text-[12px] font-medium text-foreground">
                {{ t('skills.detailContent') }}
              </div>
              <span
                v-if="contentPath"
                class="min-w-0 truncate font-mono text-[10.5px] text-muted"
                :title="contentPath"
              >
                {{ contentFileName }}
              </span>
            </div>
            <div class="mt-2 rounded-xl border border-border bg-[hsl(var(--code-bg))]/40 p-3">
              <div
                v-if="loading"
                class="py-4 text-center text-[12px] text-muted"
                data-skill-detail-content-loading
              >
                {{ t('skills.detailContentLoading') }}
              </div>
              <div
                v-else-if="error"
                class="py-4 text-center text-[12px] text-danger"
                data-skill-detail-content-error
              >
                {{ t('skills.detailContentFailed') }}
              </div>
              <div
                v-else-if="body"
                class="skill-detail-md md-body max-h-[280px] overflow-y-auto"
                data-skill-detail-content
                v-html="renderedBody"
              />
              <div
                v-else
                class="py-4 text-center text-[12px] text-muted"
                data-skill-detail-content-empty
              >
                {{ t('skills.detailContentEmpty') }}
              </div>
            </div>
          </div>

          <div
            class="mt-4 rounded-xl border border-border bg-[hsl(var(--code-bg))]/40 p-3 text-[11px] text-muted"
            data-skill-detail-meta
          >
            <div class="text-[11.5px] font-medium text-foreground">
              {{ t('skills.detailMore') }}
            </div>
            <dl class="mt-2 space-y-1.5">
              <div v-for="row in metaRows" :key="row.key" class="flex items-start gap-2">
                <dt class="w-[72px] shrink-0">{{ row.label }}</dt>
                <dd class="min-w-0 flex-1 break-all font-mono text-foreground/80">
                  {{ row.value }}
                </dd>
              </div>
            </dl>
          </div>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
/* `.md-body` 在 utilities 之后落地（默认 15px），这里拉回详情卡片的小字号。 */
.skill-detail-md {
  font-size: 12.5px;
  line-height: 20px;
}
</style>
