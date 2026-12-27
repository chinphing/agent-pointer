<script setup lang="ts">
/**
 * Cron job configuration composer: prompt textarea with `/` skill menu,
 * skill/expert/attachment chips, plus the add menu / expert / mode / attach
 * controls. Mirrors the chat composer surface without touching the chat store.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Paperclip, Plus } from 'lucide-vue-next'
import AttachmentChip from '../chat/AttachmentChip.vue'
import ComposerAddMenu from '../chat/ComposerAddMenu.vue'
import ComposerExpertButton from '../chat/ComposerExpertButton.vue'
import ComposerModeButton from '../chat/ComposerModeButton.vue'
import ComposerSlashMenu from '../chat/ComposerSlashMenu.vue'
import SummonChip from '../chat/SummonChip.vue'
import { useComposerSlashMenu } from '../../composables/useComposerSlashMenu'
import { useSummonCatalogs } from '../../composables/useSummonCatalogs'
import { useJobAttachments } from '../../composables/useJobAttachments'
import { composerAgentLabel, composerAgentLabelById, resolveAgentUi } from '../../lib/agentUi'
import { iconForAgent, sortComposerAgents } from '../../lib/agentIcons'
import { CHAT_ATTACHMENT_ACCEPT } from '../../lib/attachmentSupport'
import {
  localizedPrompt,
  normalizeSummonSelection,
  readSummonUsage,
  recordSummonUsage,
  type SummonUsage
} from '../../lib/summonCatalog'
import {
  DEFAULT_LEAD_AGENT_ID,
  type ComposerAttachment,
  type PerformanceMode
} from '../../types/chat'

const props = withDefaults(
  defineProps<{
    promptText: string
    /** Lead agent for runs without an expert. */
    agentId: string
    /** Task-level expert plugin id (null / '' = none). */
    expertId: string | null
    skillIds: string[]
    attachments: ComposerAttachment[]
    /** '' (follow agent default) | 'fast' | 'standard' | 'expert' */
    performanceMode: string
    /** Attachment owner conversation (`cronjob-${jobId}`). */
    conversationId: string
    placeholder?: string
    disabled?: boolean
  }>(),
  { placeholder: '', disabled: false }
)

const emit = defineEmits<{
  'update:promptText': [value: string]
  'update:agentId': [value: string]
  'update:expertId': [value: string | null]
  'update:skillIds': [value: string[]]
  'update:attachments': [value: ComposerAttachment[]]
  'update:performanceMode': [value: string]
}>()

const { t, locale } = useI18n()

const composerShellRef = ref<HTMLDivElement | null>(null)
const textareaRef = ref<HTMLTextAreaElement | null>(null)
const fileInputRef = ref<HTMLInputElement | null>(null)
const expertButtonRef = ref<InstanceType<typeof ComposerExpertButton> | null>(null)
const modeButtonRef = ref<InstanceType<typeof ComposerModeButton> | null>(null)
const addMenuRef = ref<InstanceType<typeof ComposerAddMenu> | null>(null)

const showAddMenu = ref(false)
const addMenuUsage = ref<SummonUsage>(readSummonUsage())
const composing = ref(false)
const catalogHint = ref<string | null>(null)

// ── Attachments (upload into `cronjob-${jobId}`) ──

const jobAttachments = useJobAttachments({
  conversationId: () => props.conversationId,
  initial: props.attachments
})
const {
  attachments: attachmentList,
  hint: attachmentHint,
  addFiles,
  remove: removeAttachment,
  cancel: cancelAttachment,
  retry: retryAttachment,
  replace: replaceAttachments,
  dispose: disposeAttachments
} = jobAttachments

watch(
  () => props.attachments,
  next => {
    if (next !== attachmentList.value) replaceAttachments(next)
  }
)
watch(attachmentList, list => {
  if (list !== props.attachments) emit('update:attachments', list)
})

// ── Summon catalogs (skills / experts / agents) ──

const {
  skillsStore,
  agents,
  expertPlugins,
  orgExpertPlugins,
  orgExpertInstallingSlug,
  ensureSummonCatalogLoaded,
  summonSkillCatalog,
  summonExpertCatalog,
  summonChipSkills,
  summonExpertChip,
  slashSkillAvatar,
  enableAvailableSummonSkill,
  installOrgExpert
} = useSummonCatalogs({
  selectedSkillIds: () => props.skillIds,
  selectedExpertId: () => props.expertId
})

const workers = computed(() =>
  sortComposerAgents(
    agents.value.filter(
      a => !a.pluginId && a.role === 'worker' && a.enabled && resolveAgentUi(a).userSelectable
    )
  )
)
const workerOptions = computed(() =>
  workers.value.map(w => ({ id: w.id, label: composerAgentLabel(w), icon: iconForAgent(w) }))
)
const selectedWorker = computed(
  () =>
    workers.value.find(w => w.id === props.agentId) ??
    workers.value.find(w => w.id === DEFAULT_LEAD_AGENT_ID)
)
const selectedWorkerId = computed(
  () => selectedWorker.value?.id?.trim() || props.agentId?.trim() || DEFAULT_LEAD_AGENT_ID
)
const currentAgentLabel = computed(() =>
  selectedWorker.value
    ? composerAgentLabel(selectedWorker.value)
    : composerAgentLabelById(props.agentId, agents.value)
)
const currentAgentIcon = computed(() => iconForAgent(selectedWorker.value))
const modeForButton = computed<PerformanceMode | ''>(() =>
  props.performanceMode === 'fast' ||
  props.performanceMode === 'standard' ||
  props.performanceMode === 'expert'
    ? props.performanceMode
    : ''
)

const displayHint = computed(() => attachmentHint.value || catalogHint.value)

// ── `/` slash skill menu ──

const slashMenu = useComposerSlashMenu({
  skills: () => skillsStore.skills,
  getTextarea: () => textareaRef.value,
  getText: () => props.promptText,
  setText: text => emit('update:promptText', text),
  onSelectSkill: skill => addSummonSkill(skill.id),
  onOpen: () => {
    showAddMenu.value = false
    ensureSummonCatalogLoaded()
  }
})
const { trigger: slashTrigger, activeIndex: slashActiveIndex, options: slashMenuSkills } = slashMenu

function emitSkillIds(ids: readonly string[]) {
  emit('update:skillIds', normalizeSummonSelection({ expertId: props.expertId, skillIds: ids }).skillIds)
}

function addSummonSkill(id: string) {
  if (!props.skillIds.includes(id)) emitSkillIds([...props.skillIds, id])
  addMenuUsage.value = recordSummonUsage('skill', id)
}

function clearSummonSkill(id: string) {
  emitSkillIds(props.skillIds.filter(x => x !== id))
}

async function selectSummonSkill(id: string) {
  catalogHint.value = null
  if (props.skillIds.includes(id)) {
    clearSummonSkill(id)
    addMenuUsage.value = recordSummonUsage('skill', id)
    showAddMenu.value = false
    return
  }
  const available = skillsStore.available.find(item => item.id === id)
  if (available) {
    const name = summonSkillCatalog.value.find(item => item.id === id)?.name || available.name || id
    try {
      const resolved = await enableAvailableSummonSkill(
        props.agentId?.trim() || DEFAULT_LEAD_AGENT_ID,
        available
      )
      if (!resolved) {
        catalogHint.value = t('chat.addMenuSkillEnableTimeout', { name })
        return
      }
      addSummonSkill(resolved)
      showAddMenu.value = false
    } catch (err) {
      console.error('[cron-composer] enable platform skill failed', id, err)
      catalogHint.value = t('chat.addMenuSkillEnableFailed', { name })
    }
    return
  }
  addSummonSkill(id)
  showAddMenu.value = false
}

function applySummonExpert(id: string) {
  emit('update:expertId', id)
  addMenuUsage.value = recordSummonUsage('expert', id)
  showAddMenu.value = false
  if (!props.promptText.trim()) {
    const expert = summonExpertCatalog.value.find(item => item.id === id)
    const prompt =
      localizedPrompt(expert?.defaultInitPrompt, locale.value) ||
      localizedPrompt(expert?.quickPrompts?.[0], locale.value)
    if (prompt) emit('update:promptText', prompt)
  }
}

function clearSummonExpert() {
  emit('update:expertId', null)
}

async function selectSummonExpert(id: string) {
  catalogHint.value = null
  if (props.expertId === id) {
    emit('update:expertId', null)
    addMenuUsage.value = recordSummonUsage('expert', id)
    showAddMenu.value = false
    return
  }
  if (expertPlugins.value.some(plugin => plugin.pluginId === id)) {
    applySummonExpert(id)
    return
  }
  const org = orgExpertPlugins.value.find(
    plugin => ((plugin.pluginId ?? '').trim() || plugin.slug) === id
  )
  if (org) {
    if (orgExpertInstallingSlug.value) return
    const name = summonExpertCatalog.value.find(item => item.id === id)?.name || org.name || org.slug
    try {
      const installed = await installOrgExpert(org.slug)
      if (!installed) {
        catalogHint.value = t('chat.addMenuExpertInstallFailed', { name })
        return
      }
      applySummonExpert(installed.pluginId)
    } catch (err) {
      console.error('[cron-composer] install org expert failed', org.slug, err)
      catalogHint.value = t('chat.addMenuExpertInstallFailed', { name })
    }
    return
  }
  applySummonExpert(id)
}

// ── Prompt / textarea ──

function onPromptInput(e: Event) {
  const el = e.target as HTMLTextAreaElement
  emit('update:promptText', el.value)
  slashMenu.refresh()
}

function onPromptCursorMove(e: Event) {
  const key = (e as KeyboardEvent).key
  if (key === 'Escape' || key === 'Enter' || key === 'Tab') return
  slashMenu.refresh()
}

function onFocusChange() {
  slashMenu.resetSuppression()
}

function onCompositionStart() {
  composing.value = true
}

function onCompositionEnd() {
  composing.value = false
  slashMenu.refresh()
}

function onKeydown(e: KeyboardEvent) {
  if (e.isComposing || composing.value) return
  if (showAddMenu.value) {
    if (e.key === 'Escape') {
      e.preventDefault()
      showAddMenu.value = false
      return
    }
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault()
      addMenuRef.value?.selectFirstVisible()
      return
    }
  }
  slashMenu.handleKeydown(e)
}

watch(
  () => props.promptText,
  value => {
    const el = textareaRef.value
    if (el && el.value !== value) {
      el.value = value
      slashMenu.close()
    }
  }
)

// ── Add menu / attachments / agent / mode ──

function openAddMenu() {
  showAddMenu.value = true
  expertButtonRef.value?.close()
  modeButtonRef.value?.close()
  slashMenu.close()
  ensureSummonCatalogLoaded()
}

function toggleAddMenu() {
  if (props.disabled) return
  if (showAddMenu.value) showAddMenu.value = false
  else openAddMenu()
}

function openAttachmentPicker() {
  if (props.disabled) return
  fileInputRef.value?.click()
}

function onAddMenuUploadFile() {
  showAddMenu.value = false
  openAttachmentPicker()
}

async function onAttachmentFiles(e: Event) {
  const input = e.target as HTMLInputElement
  const files = input.files ? Array.from(input.files) : []
  input.value = ''
  if (!files.length) return
  await addFiles(files)
}

function onSelectAgent(id: string) {
  emit('update:agentId', id)
}

function onSelectMode(mode: PerformanceMode | '') {
  emit('update:performanceMode', mode)
}

// ── Outside click / Esc ──

function handleClickOutside(e: MouseEvent) {
  const target = e.target as HTMLElement | null
  if (!target) return
  if (slashTrigger.value && composerShellRef.value && !composerShellRef.value.contains(target)) {
    slashMenu.close()
  }
  if (showAddMenu.value && !target.closest?.('[data-composer-add-root]')) {
    showAddMenu.value = false
  }
}

function handleDocumentKeydown(e: KeyboardEvent) {
  if (e.key !== 'Escape') return
  if (showAddMenu.value) {
    e.preventDefault()
    showAddMenu.value = false
  }
  if (modeButtonRef.value?.close()) e.preventDefault()
  if (expertButtonRef.value?.close()) e.preventDefault()
  if (slashTrigger.value) slashMenu.dismiss()
}

onMounted(() => {
  ensureSummonCatalogLoaded()
  document.addEventListener('click', handleClickOutside)
  document.addEventListener('keydown', handleDocumentKeydown)
})

onBeforeUnmount(() => {
  document.removeEventListener('click', handleClickOutside)
  document.removeEventListener('keydown', handleDocumentKeydown)
  disposeAttachments()
})
</script>

<template>
  <div
    ref="composerShellRef"
    class="cron-job-composer composer-shell relative rounded-2xl overflow-visible px-2 transition-colors"
    :class="disabled ? 'opacity-60' : ''"
    data-testid="cron-composer"
  >
    <input
      ref="fileInputRef"
      type="file"
      class="hidden"
      multiple
      :accept="CHAT_ATTACHMENT_ACCEPT"
      data-testid="cron-composer-file-input"
      @change="onAttachmentFiles"
    />
    <ComposerSlashMenu
      v-if="slashTrigger"
      v-model:active-index="slashActiveIndex"
      :skills="slashMenuSkills"
      :resolve-avatar="slashSkillAvatar"
      placement="down"
      @select="slashMenu.applySkill"
    />
    <ComposerAddMenu
      v-if="showAddMenu"
      ref="addMenuRef"
      data-composer-add-root
      :skills="summonSkillCatalog"
      :experts="summonExpertCatalog"
      :connectors="[]"
      :show-connectors="false"
      :usage="addMenuUsage"
      :selected-skill-ids="skillIds"
      :selected-expert-id="expertId || null"
      :container-ref="composerShellRef"
      @upload-file="onAddMenuUploadFile"
      @select-skill="selectSummonSkill"
      @select-expert="selectSummonExpert"
    />

    <div
      v-if="attachmentList.length || summonChipSkills.length"
      class="flex flex-wrap gap-2 px-3 pb-2 pt-2"
    >
      <AttachmentChip
        v-for="att in attachmentList"
        :key="att.id"
        :attachment="att"
        :conversation-id="conversationId"
        @remove="removeAttachment(att.id)"
        @cancel="cancelAttachment(att.id)"
        @retry="retryAttachment(att.id)"
      />
      <SummonChip
        v-for="skill in summonChipSkills"
        :key="`cron-skill-${skill.id}`"
        kind="skill"
        :label="skill.name"
        :title="skill.name"
        :seed="skill.id"
        :avatar-src="skill.avatarSrc"
        @remove="clearSummonSkill(skill.id)"
      />
    </div>

    <p
      v-if="displayHint"
      class="px-3 pb-1 text-[11px] text-warning"
      data-testid="cron-composer-hint"
    >
      {{ displayHint }}
    </p>

    <textarea
      ref="textareaRef"
      class="w-full min-h-[72px] resize-y bg-transparent px-3 py-2 text-sm text-foreground outline-none placeholder:text-muted disabled:cursor-not-allowed"
      :value="promptText"
      :placeholder="placeholder || t('settings.automation.promptPlaceholder')"
      :disabled="disabled"
      rows="3"
      data-testid="cron-composer-prompt"
      @input="onPromptInput"
      @keydown="onKeydown"
      @keyup="onPromptCursorMove"
      @click="onPromptCursorMove"
      @focus="onFocusChange"
      @blur="onFocusChange"
      @compositionstart="onCompositionStart"
      @compositionend="onCompositionEnd"
    />

    <div class="flex flex-wrap items-center gap-1 px-1 pb-1">
      <button
        type="button"
        data-composer-add-root
        class="composer-agent-trigger cursor-pointer"
        :title="t('chat.composerAdd')"
        :aria-expanded="showAddMenu"
        :disabled="disabled"
        data-testid="cron-composer-add"
        @click="toggleAddMenu"
      >
        <Plus class="w-4 h-4 shrink-0 text-muted" />
      </button>
      <ComposerExpertButton
        ref="expertButtonRef"
        :expert="summonExpertChip"
        :agent-icon="currentAgentIcon"
        :agent-label="currentAgentLabel"
        :workers="workerOptions"
        :selected-agent-id="selectedWorkerId"
        placement="inline"
        @select-agent="onSelectAgent"
        @clear-expert="clearSummonExpert"
      />
      <ComposerModeButton
        ref="modeButtonRef"
        :mode="modeForButton"
        :show-settings-link="false"
        include-default
        placement="inline"
        @select="onSelectMode"
      />
      <span class="flex-1" />
      <button
        type="button"
        class="composer-agent-trigger cursor-pointer"
        :title="t('chat.addMenuUploadFile')"
        :aria-label="t('chat.addMenuUploadFile')"
        :disabled="disabled"
        data-testid="cron-composer-attach"
        @click="openAttachmentPicker"
      >
        <Paperclip class="w-4 h-4 shrink-0 text-muted" />
      </button>
    </div>
  </div>
</template>
