<script setup lang="ts">
import { useI18n } from 'vue-i18n'
const { t } = useI18n()

import { computed, ref, watch } from 'vue'
import { Check, ChevronRight, Cloud, Copy, Cpu, Plus, Trash2, Wrench, X } from 'lucide-vue-next'
import type { SettingsDialogForm } from '../../composables/useSettingsDialogForm'
import type { ModelRuntimeOverrides, ProviderConfig } from '../../types/chat'
import {
  detectProviderTemplateId,
  firstPresetTemplate,
  PROVIDER_TEMPLATE_OPTIONS,
  providerDraftForTemplate,
  providerTemplateMeta,
  stripProviderExtensionFields,
  type ProviderTemplateId
} from '../../lib/providerParams'
import {
  buildCustomModelEntryFromProvider,
  DEFAULT_CONTEXT_BUDGET_TOKENS,
  DEFAULT_MODEL_MAX_TOKENS,
  DEFAULT_MODEL_TEMPERATURE,
  patchProviderModelCapability,
  pruneInheritedModelConfigs,
  sanitizeProviderModelConfigs,
  useRuntimeParams
} from '../../composables/useRuntimeParams'
import { resolvedModelCapabilities } from '../../lib/modelCapabilities'
import { normalizeModelId } from '../../lib/modelCatalog'
import { writeClipboardText } from '../../lib/clipboardText'
import RuntimeParamsForm from './RuntimeParamsForm.vue'
import ModelCapabilityForm from './ModelCapabilityForm.vue'
import { useSettingsStore } from '../../stores/settings'
import { usePlatformAuthStore } from '../../stores/platformAuth'

defineProps<{
  form: SettingsDialogForm
}>()

const s = useSettingsStore()
const platformAuth = usePlatformAuthStore()
const isStandalone = computed(() => platformAuth.isStandalone)
// 分组只看 source：platform 归「平台服务」，其余（含缺 source、用户 fork）为自定义。
const isPlatformProvider = (provider: ProviderConfig) => provider.source === 'platform'
const platformProviders = computed(() => {
  if (isStandalone.value) return []
  // 用户编辑平台注入项 = fork 到 user 层（同 id）。此时平台那条要被**遮蔽**，
  // 否则同一个服务商会在列表里出现两次（一条带 key、一条没有）。
  const userIds = new Set(
    s.settings.providers.filter(provider => provider.source !== 'platform').map(p => p.id)
  )
  return s.settings.providers.filter(p => isPlatformProvider(p) && !userIds.has(p.id))
})
const customProviders = computed(() =>
  isStandalone.value
    ? s.settings.providers
    : s.settings.providers.filter(provider => !isPlatformProvider(provider))
)
/** 常用的四个直接露出来，其余收进「更多服务商」里，避免一次铺满 15 个。 */
const PRIMARY_TEMPLATE_IDS: ReadonlySet<ProviderTemplateId> = new Set<ProviderTemplateId>([
  'zhipu',
  'kimi',
  'openai',
  'openai_compatible'
])

/** 添加服务时可选的模板（已占用 id 的排除掉）。 */
const availableTemplateOptions = computed(() => {
  const occupiedIds = new Set(s.settings.providers.map(p => p.id))
  return PROVIDER_TEMPLATE_OPTIONS.filter(
    option => !option.defaultId || !occupiedIds.has(option.defaultId)
  )
})

const moreTemplatesOpen = ref(false)


/** 「更多服务商」里还剩几个，用来决定要不要显示展开按钮。 */
const hiddenTemplateCount = computed(
  () => availableTemplateOptions.value.filter(o => !PRIMARY_TEMPLATE_IDS.has(o.id)).length
)

const editableTemplateOptions = computed(() => {
  if (showAddProvider.value) {
    const all = availableTemplateOptions.value
    const primary = all.filter(option => PRIMARY_TEMPLATE_IDS.has(option.id))
    const rest = all.filter(option => !PRIMARY_TEMPLATE_IDS.has(option.id))
    if (moreTemplatesOpen.value) return [...primary, ...rest]
    // 收起时把当前选中的也留在外面，否则从「更多」里选完就看不见选中态了
    const selected = rest.find(o => o.id === providerTemplate.value)
    return selected ? [...primary, selected] : primary
  }
  // 编辑已有服务：类型锁定为当前服务的类型，只显示一个按钮，
  // 避免把所有模板（看起来像所有 provider）都列出来。
  const matched = PROVIDER_TEMPLATE_OPTIONS.filter(option => option.id === providerTemplate.value)
  if (matched.length) return matched
  const meta = providerTemplateMeta(providerTemplate.value)
  return [{ ...meta, id: providerTemplate.value, label: providerTemplate.value }]
})

const copiedKey = ref(false)
const copyFailedKey = ref(false)
const editingProvider = ref<ProviderConfig | null>(null)
const pendingProviderDeletion = ref<ProviderConfig | null>(null)
const showAddProvider = ref(false)
const editingModelsText = ref('')
const originalApiKey = ref('')
const editingApiKey = ref('')

const modelConfigModalId = ref<string | null>(null)
const modelConfigModalError = ref('')
const providerSaveError = ref('')
const providerScopeModelId = ref<string | null>(null)
const providerTemplate = ref<ProviderTemplateId>('deepseek')
// 打开「添加服务」时如果当前类型不可用（比如平台已注入 deepseek），
// 落到第一个常用类型上，避免表单里显示着 deepseek 却没有对应按钮。
watch(showAddProvider, open => {
  if (!open) {
    moreTemplatesOpen.value = false
    return
  }
  const all = availableTemplateOptions.value
  const current = all.find(o => o.id === providerTemplate.value)
  if (current && PRIMARY_TEMPLATE_IDS.has(current.id)) return
  // 收起的列表里只有常用四项，默认值也得落在其中，否则表单显示的和按钮对不上
  const fallback = all.find(o => PRIMARY_TEMPLATE_IDS.has(o.id)) ?? all[0]
  if (fallback) setProviderTemplate(fallback.id)
})

const showAdvanced = ref(false)

const globalGenFallback = {
  temperature: () => s.settings.temperature,
  maxTokens: () => s.settings.maxTokens,
  contextBudgetTokens: () => s.settings.contextBudgetTokens
}

const providerRuntimeApi = useRuntimeParams(editingProvider, providerScopeModelId, globalGenFallback)
const modelRuntimeApi = useRuntimeParams(editingProvider, modelConfigModalId, globalGenFallback)

function templateLabel(opt: { id: ProviderTemplateId; label: string; short: string }): string {
  if (opt.id === 'openai_compatible') return t('settings.models.otherService')
  return opt.short || opt.label
}

function presetNeedsAdvanced(template: ProviderTemplateId): boolean {
  return !providerTemplateMeta(template).defaultId
}

watch(
  () =>
    editingProvider.value
      ? ([editingProvider.value.id, editingProvider.value.baseUrl] as const)
      : null,
  ids => {
    if (!ids || !editingProvider.value) return
    providerTemplate.value = detectProviderTemplateId(editingProvider.value)
  }
)

function maskKey(key: unknown): string {
  if (typeof key !== 'string' || !key) return ''
  if (key.length <= 8) return '••••••••'
  return key.slice(0, 4) + '••••••••' + key.slice(-4)
}

const displayKey = computed(() => {
  if (!editingProvider.value) return ''
  if (showAddProvider.value) return editingApiKey.value
  if (editingApiKey.value) return editingApiKey.value
  return maskKey(originalApiKey.value)
})

const inputPlaceholder = computed(() => {
  if (showAddProvider.value) return t('settings.msg_cef801')
  return t('settings.s_7fd163')
})

function providerKeyDisplay(key: unknown): string {
  return typeof key === 'string' && key ? maskKey(key) : t('settings.s_71dc8f')
}

function cloneModelConfigs(p?: ProviderConfig['modelConfigs']): NonNullable<ProviderConfig['modelConfigs']> {
  const src = p ?? {}
  const out: Record<string, ModelRuntimeOverrides> = {}
  for (const [k, v] of Object.entries(src)) {
    out[k] = { ...v }
  }
  return out
}

const editingParsedModelIds = computed(() =>
  editingModelsText.value
    .split(',')
    .map(m => m.trim())
    .filter(m => m.length > 0)
)

function modelConfigMode(modelId: string): 'same' | 'custom' {
  const p = editingProvider.value
  if (!p) return 'same'
  return p.modelConfigs?.[modelId] ? 'custom' : 'same'
}

function modelCapabilitySummary(modelId: string): string {
  const p = editingProvider.value
  if (!p) return ''
  const caps = resolvedModelCapabilities([p], p.id, modelId)
  const parts: string[] = []
  if (caps.supportsVision) parts.push(t('settings.s_7992ac'))
  if (caps.supportsAudio) parts.push(t('settings.mediaKinds.audioShort'))
  if (caps.canGenerateImage) parts.push(t('settings.s_19a9bc'))
  if (caps.canGenerateVideo) parts.push(t('settings.s_81383f'))
  return parts.join(' · ')
}

function patchEditingModelCapability(
  flag: 'supportsVision' | 'supportsAudio' | 'canGenerateImage' | 'canGenerateVideo',
  value: boolean
) {
  const p = editingProvider.value
  const modelId = modelConfigModalId.value
  if (!p || !modelId) return
  // Replace the draft object so Vue/Pinia see the modelConfigs change (do not mutate props).
  editingProvider.value = patchProviderModelCapability(p, modelId, flag, value)
}

function setModelConfigMode(modelId: string, mode: 'same' | 'custom') {
  if (!editingProvider.value) return
  if (mode === 'same') {
    const next = { ...(editingProvider.value.modelConfigs ?? {}) }
    delete next[modelId]
    editingProvider.value.modelConfigs = next
    if (modelConfigModalId.value === modelId) {
      closeModelConfigModal()
    }
    return
  }
  if (!editingProvider.value.modelConfigs?.[modelId]) {
    const entry = buildCustomModelEntryFromProvider(editingProvider.value, globalGenFallback)
    // 目录里的模型 id 不是用户参数：切成「自定义」也要留着，否则引用查不到表。
    const keepId = normalizeModelId(editingProvider.value.modelConfigs?.[modelId]?.modelId)
    if (keepId) entry.modelId = keepId
    editingProvider.value.modelConfigs = {
      ...(editingProvider.value.modelConfigs ?? {}),
      [modelId]: entry
    }
  }
}

function openModelConfigModal(modelId: string) {
  if (!editingProvider.value) return
  modelConfigModalError.value = ''
  if (!editingProvider.value.modelConfigs?.[modelId]) {
    setModelConfigMode(modelId, 'custom')
  }
  modelConfigModalId.value = modelId
}

function closeModelConfigModal() {
  modelConfigModalId.value = null
  modelConfigModalError.value = ''
}

function confirmModelConfigModal() {
  modelConfigModalError.value = ''
  modelConfigModalId.value = null
}

function clearMaskedInput(e: Event) {
  if (showAddProvider.value || editingApiKey.value) return
  ;(e.target as HTMLInputElement).value = ''
}

async function copyOriginalKey() {
  const key = originalApiKey.value
  if (!key) return
  if (!(await writeClipboardText(key))) {
    copyFailedKey.value = true
    setTimeout(() => { copyFailedKey.value = false }, 2000)
    return
  }
  copiedKey.value = true
  setTimeout(() => { copiedKey.value = false }, 2000)
}

function globalGenDefaults() {
  const t = s.settings.temperature
  const n = s.settings.maxTokens
  return {
    temperature: Number.isFinite(t) && t >= 0 ? t : DEFAULT_MODEL_TEMPERATURE,
    maxTokens: n && n >= 64 ? n : DEFAULT_MODEL_MAX_TOKENS,
    // New custom providers always start at 256K; do not copy a leftover global.
    contextBudgetTokens: DEFAULT_CONTEXT_BUDGET_TOKENS
  }
}

function setProviderTemplate(template: ProviderTemplateId) {
  providerTemplate.value = template
  if (presetNeedsAdvanced(template)) {
    showAdvanced.value = true
    console.info('[settings] custom endpoint has no preset id; showing advanced fields')
  }
  const ep = editingProvider.value
  if (!ep) return
  const g = globalGenDefaults()
  if (showAddProvider.value) {
    const draft = providerDraftForTemplate(template, g)
    editingProvider.value = stripProviderExtensionFields(
      {
        ...draft,
        apiKey: ep.apiKey || draft.apiKey,
        modelConfigs: cloneModelConfigs(ep.modelConfigs)
      },
      template
    )
    editingModelsText.value = (editingProvider.value.models ?? []).join(', ')
    return
  }
  const meta = providerTemplateMeta(template)
  editingProvider.value = stripProviderExtensionFields(
    {
      ...ep,
      id: ep.id.trim() || meta.defaultId,
      name: ep.name.trim() || meta.defaultName,
      baseUrl: ep.baseUrl.trim() || meta.defaultBaseUrl
    },
    template
  )
}

function canEditProvider(provider: ProviderConfig) {
  return !isPlatformProvider(provider) || isStandalone.value
}

function startEditProvider(provider: ProviderConfig) {
  if (!canEditProvider(provider)) return
  const pruned = pruneInheritedModelConfigs(provider, provider.modelConfigs, globalGenFallback)
  const template = detectProviderTemplateId(provider)
  providerTemplate.value = template
  editingProvider.value = stripProviderExtensionFields(
    {
      ...provider,
      models: [...(provider.models ?? [])],
      modelConfigs: cloneModelConfigs(pruned)
    },
    template
  )
  originalApiKey.value = provider.apiKey
  editingApiKey.value = ''
  editingModelsText.value = (provider.models ?? []).join(', ')
  showAddProvider.value = false
  showAdvanced.value = false
}

function startAddProvider() {
  const occupied = new Set(s.settings.providers.map(p => p.id))
  const template = firstPresetTemplate(occupied)
  if (template === 'openai_compatible') {
    console.info('[settings] every preset provider id is in use; opening a blank custom endpoint')
  }
  providerTemplate.value = template
  const draft = providerDraftForTemplate(template, globalGenDefaults())
  editingProvider.value = draft
  originalApiKey.value = ''
  editingApiKey.value = ''
  editingModelsText.value = (draft.models ?? []).join(', ')
  showAddProvider.value = true
  showAdvanced.value = presetNeedsAdvanced(template)
}

function cancelEditProvider() {
  editingProvider.value = null
  showAddProvider.value = false
  showAdvanced.value = false
  modelConfigModalId.value = null
  modelConfigModalError.value = ''
  providerSaveError.value = ''
}

function buildProviderSnapshotFromEditor(): ProviderConfig | null {
  const draft = editingProvider.value
  if (!draft?.id || !draft.name || !draft.baseUrl) return null

  const models = editingModelsText.value
    .split(',')
    .map(m => m.trim())
    .filter(m => m.length > 0)

  const snapshot: ProviderConfig = {
    ...draft,
    id: draft.id.trim(),
    name: draft.name.trim(),
    baseUrl: draft.baseUrl.trim(),
    models,
    // 只有用户本次显式输入的 key 才提交。未编辑 key 时提交空串：
    // 后端 update_user_settings 会用内存里的 key 回填（空则保持空）。
    // 平台注入的 key（OAuth / 登录）不进入 user 层，不会落盘。
    apiKey: editingApiKey.value ? editingApiKey.value : '',
    // 编辑保存 = 用户接管该 provider：无论原来来自哪层，保存后都属于
    // user 层（platform 注入项编辑保存 = fork 到 user 层）。
    source: 'user',
    modelConfigs: { ...(draft.modelConfigs ?? {}) }
  }

  if (snapshot.enableThinking !== true) {
    delete snapshot.thinkingBudget
  }
  // Keep thinkingIntensity / thinkingProtocol / reasoningEffort for strategy translation.

  const nextMc = sanitizeProviderModelConfigs(
    snapshot,
    models,
    snapshot.modelConfigs,
    globalGenFallback
  )
  snapshot.modelConfigs = nextMc
  return snapshot
}

function applyProviderSnapshotToStore(
  snapshot: ProviderConfig,
  wasAdd: boolean,
  reopenEdit = true
): boolean {
  const id = snapshot.id.trim()
  const originalSource = (editingProvider.value?.source ?? 'user') as 'user' | 'platform'
  // 同一 source 内唯一：用户可以有一个和平台同名的服务商（source=user），
  // 但不能和自己已有的同名。
  // 与 `isPlatformProvider`（`source === 'platform'`）保持一致：
  // 老数据没有 `source` 字段 → 展示上算「自定义」，编辑判定也必须算自定义，
  // 否则会出现"卡片能点开、保存却报找不到服务商"。
  const sameSource = (p: ProviderConfig) => (p.source ?? 'user') === 'user'
  if (wasAdd && s.settings.providers.some(p => p.id === id && sameSource(p))) {
    providerSaveError.value = t('settings.msg_0225b7')
    return false
  }
  // 编辑保存 = 用户接管：只要这个 id 存在（无论原来来自 platform 还是老数据无 source），
  // 就更新它；snapshot 已带 `source: 'user'`，等于 fork 到 user 层。
  if (!wasAdd && !s.settings.providers.some(p => p.id === id)) {
    providerSaveError.value = t('settings.s_1df86f')
    return false
  }

  if (wasAdd) {
    s.addProvider(snapshot)
  } else {
    // 身份是 (source, id)：平台注入项和用户 fork 同 id 并存时，必须更新用户点开的那一条。
    s.updateProvider(id, snapshot, originalSource)
  }

  modelConfigModalId.value = null
  modelConfigModalError.value = ''

  if (reopenEdit) {
    const saved = s.settings.providers.find(p => p.id === id)
    if (saved) {
      startEditProvider(saved)
    } else {
      editingProvider.value = null
      showAddProvider.value = false
    }
  } else {
    editingProvider.value = null
    showAddProvider.value = false
  }
  return true
}

function flushEditingProviderToStore(reopenEdit = false): boolean {
  if (!editingProvider.value) return true
  const snapshot = buildProviderSnapshotFromEditor()
  if (!snapshot) {
    providerSaveError.value = t('settings.msg_1d1c79')
    return false
  }
  return applyProviderSnapshotToStore(snapshot, showAddProvider.value, reopenEdit)
}

async function saveProvider() {
  if (
    editingProvider.value
    && !showAddProvider.value
    && !canEditProvider(editingProvider.value)
  ) return
  providerSaveError.value = ''
  const snapshot = buildProviderSnapshotFromEditor()
  if (!snapshot) {
    providerSaveError.value = t('settings.msg_1d1c79')
    showAdvanced.value = true
    console.warn('[settings] provider save missing id, name, or url')
    return
  }

  const wasAdd = showAddProvider.value
  // Add / Save → collapse to the list; reopen via the wrench if more edits are needed.
  if (!applyProviderSnapshotToStore(snapshot, wasAdd, false)) return

  try {
    // 提交 providers 时，只有本次编辑的 provider 保留显式输入的 key；
    // 其余统一置空，由后端用「内存里的 key」回填，避免把平台注入的 key
    // （OAuth / 登录）误存进 user 层。
    // source 标记：编辑项已是 'user'（fork），非编辑的平台注入项标记
    // 'platform'，后端据此过滤不落盘。
    // 只按 id 判定会把同 id 的平台孪生条目一起标成 user 并落盘，
    // 下次加载就多出一行（且没有 key）。身份必须是 (source, id)。
    const isEdited = (p: ProviderConfig) => p.id === snapshot.id && (p.source ?? 'user') === 'user'
    const providersForSave = s.settings.providers.map(p => ({
      ...p,
      apiKey: isEdited(p) ? p.apiKey : '',
      source: isEdited(p) ? 'user' : (p.source ?? 'user')
    }))
    await s.saveModelService({
      providers: providersForSave,
      activeProviderId: s.settings.activeProviderId,
      model: s.settings.model,
      temperature: s.settings.temperature,
      maxTokens: s.settings.maxTokens
    })
    providerSaveError.value = ''
  } catch (e) {
    console.error('[settings] save provider failed', e)
    providerSaveError.value = t('settings.s_d20cf1')
  }
}

function requestCustomProviderDeletion(provider: ProviderConfig) {
  if (isPlatformProvider(provider)) return
  pendingProviderDeletion.value = provider
}

function cancelCustomProviderDeletion() {
  pendingProviderDeletion.value = null
}

async function confirmCustomProviderDeletion() {
  const provider = pendingProviderDeletion.value
  if (!provider) return
  pendingProviderDeletion.value = null
  await removeCustomProvider(provider)
}

async function removeCustomProvider(provider: ProviderConfig) {
  if (isPlatformProvider(provider)) return

  const id = provider.id
  const before = {
    providers: s.settings.providers,
    activeProviderId: s.settings.activeProviderId,
    model: s.settings.model
  }
  s.removeProvider(id)
  if (s.settings.providers.some(entry => entry.id === id)) return

  try {
    // 删除仅适用于自定义服务。提交时清空其他服务的显式 key，
    // 由后端以内存 key 池回填，避免把平台注入密钥写入 user 层。
    await s.saveModelService({
      providers: s.settings.providers.map(entry => ({
        ...entry,
        apiKey: '',
        source: isPlatformProvider(entry) ? 'platform' : 'user'
      })),
      activeProviderId: s.settings.activeProviderId,
      model: s.settings.model,
      temperature: s.settings.temperature,
      maxTokens: s.settings.maxTokens
    })
    providerSaveError.value = ''
  } catch (e) {
    console.error('[settings] remove provider failed', e)
    s.settings.providers = before.providers
    s.settings.activeProviderId = before.activeProviderId
    s.settings.model = before.model
    providerSaveError.value = t('settings.s_d1a0bd')
    return
  }

  if (editingProvider.value?.id === id) {
    editingProvider.value = null
    showAddProvider.value = false
    modelConfigModalId.value = null
    modelConfigModalError.value = ''
  }
}

function hasUnsavedEdits(): boolean {
  return editingProvider.value !== null
}

function isModelConfigOpen(): boolean {
  return modelConfigModalId.value !== null
}

defineExpose({
  flushEditingProviderToStore,
  hasUnsavedEdits,
  isModelConfigOpen,
  closeModelConfigModal
})
</script>

<template>
  <div class="space-y-4">
    <!-- 自定义服务（上）：自行接入的服务优先展示 -->
    <section class="rounded-xl border border-border bg-card p-5 space-y-3">
      <div class="flex items-center justify-between gap-3">
        <div>
          <h4 class="text-sm font-medium text-foreground flex items-center gap-2">
            <Wrench class="w-4 h-4 text-accent" />{{ t('settings.models.customServices') }}
          </h4>
          <p class="mt-1 text-[11px] text-muted">
            {{ isStandalone ? t('settings.models.standaloneHint') : t('settings.models.customServicesHint') }}
          </p>
        </div>
        <button
          type="button"
          class="inline-flex items-center gap-1.5 h-8 px-3 rounded-lg bg-accent/10 hover:bg-accent/20 text-[12px] text-accent cursor-pointer transition-colors shrink-0"
          @click="startAddProvider"
        >
          <Plus class="w-3.5 h-3.5" />
          {{ t('settings.mcp.add') }}
        </button>
      </div>
      <div class="space-y-2">
        <div
          v-for="p in customProviders"
          :key="p.id"
          class="group relative rounded-xl border p-4 transition-all"
          :class="s.settings.activeProviderId === p.id ? 'border-accent/40 bg-accent/5' : 'border-border bg-[hsl(var(--card-elevated))] hover:border-border'"
        >
          <div class="flex items-start gap-3">
            <div class="mt-0.5 w-2 h-2 rounded-full shrink-0" :class="p.apiKey ? 'bg-success' : 'bg-warning'" />
            <div class="flex-1 min-w-0">
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-sm font-medium text-foreground truncate">{{ p.name }}</span>
                <span class="text-[11px] text-muted shrink-0">{{ (p.models?.length ?? 0) > 0 ? t('settings.models.modelCount', { count: p.models!.length }) : t('settings.models.noModels') }}</span>
                <span v-if="s.settings.activeProviderId === p.id" class="px-1.5 py-0.5 rounded bg-hover text-[10px] font-medium text-foreground shrink-0">{{ t('settings.models.defaultGlobal') }}</span>
              </div>
              <p class="mt-0.5 text-[11px] text-muted truncate font-mono">{{ p.baseUrl }}</p>
              <p class="mt-1 text-[11px] text-muted">{{ t('settings.models.keyLabel', { key: providerKeyDisplay(p.apiKey) }) }}</p>
            </div>
            <div class="flex items-center gap-1 opacity-0 group-hover:opacity-100 transition-opacity">
              <button
                type="button"
                class="p-1.5 rounded-lg hover:bg-hover cursor-pointer transition-colors"
                :title="t('settings.models.editNamed', { name: p.name })"
                :aria-label="t('settings.models.editNamed', { name: p.name })"
                @click="startEditProvider(p)"
              >
                <Wrench class="w-3.5 h-3.5 text-accent" />
              </button>
              <button
                v-if="!isPlatformProvider(p) || isStandalone"
                type="button"
                class="p-1.5 rounded-lg hover:bg-hover cursor-pointer transition-colors"
                :title="t('settings.models.deleteNamed', { name: p.name })"
                :aria-label="t('settings.models.deleteNamed', { name: p.name })"
                @click="requestCustomProviderDeletion(p)"
              >
                <Trash2 class="w-3.5 h-3.5 text-danger" />
              </button>
              <button
                v-if="s.settings.activeProviderId !== p.id"
                type="button"
                class="ml-1 h-7 px-2.5 rounded-lg bg-accent/10 text-[11px] font-medium text-accent hover:bg-accent/20 cursor-pointer transition-colors"
                @click="s.setActiveProvider(p.id)"
              >
                {{ t('settings.models.setDefault') }}
              </button>
            </div>
          </div>
        </div>

        <p v-if="providerSaveError" class="text-[12px] text-danger" role="alert">{{ providerSaveError }}</p>
        <div v-if="customProviders.length === 0" class="rounded-xl border border-dashed border-border p-8 text-center">
          <Cpu class="w-8 h-8 text-muted/80 mx-auto mb-2" />
          <p class="text-sm text-muted">{{ t('settings.models.noCustom') }}</p>
          <p class="text-xs text-muted/80 mt-1">{{ t('settings.models.noCustomHint') }}</p>
        </div>
      </div>
    </section>

    <!-- 平台服务（下）：连官网时只读。standalone 全部列在上方自定义服务。 -->
    <section v-if="!isStandalone" class="rounded-xl border border-border bg-card p-5 space-y-3">
      <div class="flex items-center justify-between gap-3">
        <div>
          <h4 class="text-sm font-medium text-foreground flex items-center gap-2">
            <Cloud class="w-4 h-4 text-accent" />{{ t('settings.models.platformServices') }}
          </h4>
          <p class="mt-1 text-[11px] text-muted">{{ t('settings.models.platformHint') }}</p>
        </div>
        <span class="shrink-0 px-2 py-0.5 rounded-full bg-muted/50 text-[10px] text-muted font-medium">{{ t('settings.models.readonly') }}</span>
      </div>
      <div class="space-y-2">
        <div
          v-for="p in platformProviders"
          :key="p.id"
          class="group relative rounded-xl border p-4 transition-all"
          :class="s.settings.activeProviderId === p.id ? 'border-accent/40 bg-accent/5' : 'border-border bg-[hsl(var(--card-elevated))] hover:border-border'"
        >
          <div class="flex items-start gap-3">
            <div class="mt-0.5 w-2 h-2 rounded-full shrink-0 bg-accent/50" />
            <div class="flex-1 min-w-0">
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-sm font-medium text-foreground truncate">{{ p.name }}</span>
                <span class="text-[11px] text-muted shrink-0">{{ (p.models?.length ?? 0) > 0 ? t('settings.models.modelCount', { count: p.models!.length }) : t('settings.models.noModels') }}</span>
                <span v-if="s.settings.activeProviderId === p.id" class="px-1.5 py-0.5 rounded bg-hover text-[10px] font-medium text-foreground shrink-0">{{ t('settings.models.defaultGlobal') }}</span>
              </div>
              <p class="mt-0.5 text-[11px] text-muted truncate font-mono">{{ p.baseUrl }}</p>
            </div>
            <div class="flex items-center gap-1 opacity-0 group-hover:opacity-100 transition-opacity">
              <button
                v-if="s.settings.activeProviderId !== p.id"
                type="button"
                class="h-7 px-2.5 rounded-lg bg-accent/10 text-[11px] font-medium text-accent hover:bg-accent/20 cursor-pointer transition-colors"
                @click="s.setActiveProvider(p.id)"
              >
                {{ t('settings.models.setDefault') }}
              </button>
            </div>
          </div>
        </div>
        <div v-if="platformProviders.length === 0" class="rounded-xl border border-dashed border-border p-8 text-center">
          <Cloud class="w-8 h-8 text-muted/80 mx-auto mb-2" />
          <p class="text-sm text-muted">{{ t('settings.models.noPlatform') }}</p>
          <p class="text-xs text-muted/80 mt-1">{{ t('settings.models.noPlatformHint') }}</p>
        </div>
      </div>
    </section>

  <Teleport to="body">
    <div
      v-if="editingProvider"
      class="pointer-events-auto fixed inset-0 z-[10002] flex items-center justify-center bg-foreground/32 p-4"
      role="presentation"
      @click.self="cancelEditProvider"
    >
      <div class="w-full max-w-xl max-h-[85vh] flex flex-col overflow-hidden rounded-xl border border-border bg-card shadow-2xl" @click.stop>
        <div class="flex items-start justify-between gap-2 border-b border-border px-5 py-4 shrink-0">
          <div>
            <h4 class="text-sm font-semibold text-foreground flex items-center gap-2">
              <ChevronRight class="w-4 h-4 text-accent" />
              {{ showAddProvider ? t('settings.models.addTitle') : t('settings.models.editTitle') }}
            </h4>
            <p class="mt-0.5 text-[11px] text-muted">{{ t('settings.models.editHint') }}</p>
          </div>
          <button
            type="button"
            class="p-1.5 rounded-lg hover:bg-hover text-muted cursor-pointer transition-colors shrink-0"
            :aria-label="t('workspace.closeTab')"
            @click="cancelEditProvider"
          >
            <X class="w-4 h-4" />
          </button>
        </div>
        <div class="p-5 space-y-4 overflow-y-auto">

      <div class="space-y-2">
        <label class="block text-[12px] text-muted">{{ t('settings.models.serviceType') }}</label>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="opt in editableTemplateOptions"
            :key="opt.id"
            type="button"
            class="h-8 px-3 rounded-lg border text-[12px] cursor-pointer transition-colors"
            :class="providerTemplate === opt.id ? 'border-accent/50 bg-accent/10 text-foreground' : 'border-border bg-card text-muted hover:text-foreground'"
            :disabled="!showAddProvider"
            @click="setProviderTemplate(opt.id)"
          >
            {{ templateLabel(opt) }}
          </button>
          <button
            v-if="showAddProvider && hiddenTemplateCount > 0"
            type="button"
            class="h-8 px-3 rounded-lg border border-dashed text-[12px] cursor-pointer text-muted hover:text-foreground"
            @click="moreTemplatesOpen = !moreTemplatesOpen"
          >
            {{
              moreTemplatesOpen
                ? t('settings.models.fewerServices')
                : t('settings.models.moreServices', { n: hiddenTemplateCount })
            }}
          </button>
        </div>
      </div>

      <div>
        <label class="block text-[12px] font-medium text-foreground mb-1.5" for="provider-api-key">{{ t('settings.models.apiKey') }}</label>
        <div class="flex items-center gap-2 h-10 px-3 rounded-lg bg-card border border-border transition-colors focus-within:border-accent/50">
          <input id="provider-api-key" :value="displayKey" :type="editingApiKey || showAddProvider ? 'password' : 'text'" class="flex-1 bg-transparent border-0 outline-none text-sm text-foreground placeholder:text-muted font-mono" :placeholder="inputPlaceholder" autofocus @focus="clearMaskedInput" @input="e => { editingApiKey = (e.target as HTMLInputElement).value }" />
          <button v-if="!showAddProvider && originalApiKey" type="button" class="p-1 rounded hover:bg-hover cursor-pointer transition" :class="copiedKey ? 'text-success' : copyFailedKey ? 'text-danger' : 'text-muted hover:text-foreground'" :title="copiedKey ? t('common.copied') : copyFailedKey ? t('common.copyFailed') : t('settings.models.copyRawKey')" @click="copyOriginalKey">
            <Check v-if="copiedKey" class="w-4 h-4" />
            <Copy v-else class="w-4 h-4" />
          </button>
        </div>
        <p class="mt-1.5 text-[11px] text-muted font-mono break-all">{{ editingProvider.baseUrl }}<template v-if="editingModelsText.trim()"> · {{ editingModelsText }}</template></p>
      </div>

      <div>
        <button
          type="button"
          class="inline-flex items-center gap-1.5 h-8 px-2 -ml-2 rounded-lg text-[12px] text-muted hover:text-foreground hover:bg-hover cursor-pointer transition-colors"
          :aria-expanded="showAdvanced"
          @click="showAdvanced = !showAdvanced"
        >
          <ChevronRight class="w-3.5 h-3.5 transition-transform" :class="showAdvanced ? 'rotate-90' : ''" />
          {{ t('settings.models.advanced') }}
        </button>
        <div v-if="showAdvanced" class="mt-3 grid grid-cols-2 gap-3">
          <div>
            <label class="block text-[12px] text-muted mb-1.5">{{ t('settings.models.serviceId') }}</label>
            <input v-model="editingProvider.id" :disabled="!showAddProvider" type="text" class="w-full h-9 px-3 rounded-lg bg-card border border-border text-sm text-foreground outline-none focus:border-accent/50 disabled:opacity-50 transition-colors" :placeholder="t('settings.qwenOpenai_2a5d5b')" />
          </div>
          <div>
            <label class="block text-[12px] text-muted mb-1.5">{{ t('settings.mcp.name') }}</label>
            <input v-model="editingProvider.name" type="text" class="w-full h-9 px-3 rounded-lg bg-card border border-border text-sm text-foreground outline-none focus:border-accent/50 transition-colors" :placeholder="t('settings.s_fc0574')" />
          </div>
          <div class="col-span-2">
            <label class="block text-[12px] text-muted mb-1.5">{{ t('settings.models.apiUrl') }}</label>
            <input v-model="editingProvider.baseUrl" type="text" class="w-full h-9 px-3 rounded-lg bg-card border border-border text-sm text-foreground outline-none focus:border-accent/50 transition-colors" placeholder="https://api.example.com/v1" />
          </div>
          <div class="col-span-2">
            <label class="block text-[12px] text-muted mb-1.5">{{ t('settings.models.modelList') }}</label>
            <input v-model="editingModelsText" type="text" class="w-full h-9 px-3 rounded-lg bg-card border border-border text-sm text-foreground outline-none focus:border-accent/50 transition-colors" placeholder="model-1, model-2, model-3" />
          </div>
          <div class="col-span-2 rounded-lg border border-border bg-[hsl(var(--card-elevated))] p-4 space-y-3">
            <h5 class="text-[12px] font-medium text-foreground">{{ t('settings.models.modelParams') }}</h5>
            <p class="text-[11px] text-muted">{{ t('settings.models.modelParamsHint') }}</p>
            <RuntimeParamsForm :api="providerRuntimeApi" />
            <div v-if="editingParsedModelIds.length" class="pt-2 border-t border-border space-y-1.5">
              <div class="text-[11px] text-muted">{{ t('settings.models.perModel') }}</div>
              <ul class="rounded-lg border border-border bg-hover divide-y divide-border overflow-hidden">
                <li
                  v-for="mid in editingParsedModelIds"
                  :key="mid"
                  class="flex items-center gap-2 px-3 py-2 min-h-10"
                >
                  <div class="flex-1 min-w-0">
                    <span class="block font-mono text-[12px] text-foreground truncate" :title="mid">{{ mid }}</span>
                    <span
                      v-if="modelConfigMode(mid) === 'custom'"
                      class="block text-[10px] text-accent truncate mt-0.5"
                    >{{ t('settings.models.customized') }}<template v-if="modelCapabilitySummary(mid)"> · {{ modelCapabilitySummary(mid) }}</template></span>
                    <span v-else class="block text-[10px] text-muted truncate mt-0.5">{{ t('settings.models.followProvider') }}</span>
                  </div>
                  <button
                    type="button"
                    class="shrink-0 h-7 px-3 rounded-lg text-[11px] cursor-pointer transition-colors"
                    :class="modelConfigMode(mid) === 'custom' ? 'bg-hover text-foreground' : 'bg-hover/60 text-muted hover:bg-hover hover:text-foreground'"
                    @click="openModelConfigModal(mid)"
                  >
                    {{ modelConfigMode(mid) === 'custom' ? t('settings.models.edit') : t('settings.models.configure') }}
                  </button>
                </li>
              </ul>
            </div>
          </div>
        </div>
      </div>

        </div>
        <div class="flex items-center justify-end gap-2 border-t border-border px-5 py-3 shrink-0">
          <p v-if="providerSaveError" class="mr-auto text-[12px] text-danger">{{ providerSaveError }}</p>
          <button type="button" class="h-8 px-4 rounded-lg bg-hover hover:bg-hover text-sm text-foreground cursor-pointer transition-colors" @click="cancelEditProvider">{{ t('common.cancel') }}</button>
          <button type="button" class="h-8 px-4 rounded-lg bg-accent text-accent-foreground text-sm font-medium cursor-pointer hover:opacity-95 disabled:opacity-50 transition-opacity" :disabled="!editingProvider.id?.trim() || !editingProvider.name?.trim() || !editingProvider.baseUrl?.trim()" @click="saveProvider">
            {{ showAddProvider ? t('settings.models.add') : t('common.save') }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
  </div>

  <Teleport to="body">
    <div
      v-if="pendingProviderDeletion"
      class="pointer-events-auto fixed inset-0 z-[10003] flex items-center justify-center bg-foreground/32 p-4"
      role="presentation"
      @click.self="cancelCustomProviderDeletion"
    >
      <div class="w-full max-w-md rounded-xl border border-border bg-card shadow-2xl p-5 space-y-4" role="alertdialog" aria-modal="true" aria-labelledby="delete-provider-title" @click.stop>
        <div class="space-y-1">
          <h5 id="delete-provider-title" class="text-sm font-semibold text-foreground">{{ t('settings.models.confirmDeleteTitle') }}</h5>
          <p class="text-sm text-muted">{{ t('settings.models.confirmDeleteBody', { name: pendingProviderDeletion.name }) }}</p>
        </div>
        <div class="flex items-center justify-end gap-2">
          <button type="button" class="h-8 px-4 rounded-lg bg-hover hover:bg-hover text-sm text-foreground cursor-pointer transition-colors" @click="cancelCustomProviderDeletion">{{ t('common.cancel') }}</button>
          <button type="button" class="h-8 px-4 rounded-lg bg-danger text-white text-sm font-medium cursor-pointer hover:opacity-95 transition-opacity" @click="confirmCustomProviderDeletion">{{ t('settings.models.confirmDelete') }}</button>
        </div>
      </div>
    </div>
  </Teleport>

  <Teleport to="body">
    <div
      v-if="modelConfigModalId && editingProvider"
      class="pointer-events-auto fixed inset-0 z-[10003] flex items-center justify-center bg-foreground/32 p-4"
      role="presentation"
      @click.self="closeModelConfigModal"
    >
      <div class="w-full max-w-md rounded-xl border border-border bg-card shadow-2xl p-4 space-y-3" @click.stop>
        <div class="flex items-start justify-between gap-2">
          <div class="min-w-0">
            <h5 class="text-sm font-medium text-foreground">{{ t('settings.models.modelParamsCapability') }}</h5>
            <p class="mt-0.5 text-[11px] text-muted font-mono truncate" :title="modelConfigModalId">{{ modelConfigModalId }}</p>
          </div>
          <button type="button" class="p-1.5 rounded-lg hover:bg-hover text-muted cursor-pointer transition-colors shrink-0" :aria-label="t('common.close')" @click="closeModelConfigModal">
            <X class="w-4 h-4" />
          </button>
        </div>
        <ModelCapabilityForm
          v-if="modelConfigModalId && editingProvider"
          :provider="editingProvider"
          :model-id="modelConfigModalId"
          @patch="patchEditingModelCapability"
        />
        <RuntimeParamsForm v-if="modelConfigModalId" :api="modelRuntimeApi" />
        <div class="flex items-center justify-end gap-2 pt-1">
          <button
            v-if="modelConfigModalId && modelConfigMode(modelConfigModalId) === 'custom'"
            type="button"
            class="h-8 px-4 mr-auto rounded-lg bg-hover hover:bg-hover text-sm text-foreground cursor-pointer transition-colors"
            @click="setModelConfigMode(modelConfigModalId, 'same')"
          >{{ t('settings.models.restoreDefault') }}</button>
          <button type="button" class="h-8 px-4 rounded-lg bg-hover hover:bg-hover text-sm text-foreground cursor-pointer transition-colors" @click="closeModelConfigModal">{{ t('common.cancel') }}</button>
          <button type="button" class="h-8 px-4 rounded-lg bg-accent text-accent-foreground text-sm font-medium cursor-pointer hover:opacity-95 transition-opacity" @click="confirmModelConfigModal">{{ t('settings.models.done') }}</button>
        </div>
      </div>
    </div>
  </Teleport>
</template>
