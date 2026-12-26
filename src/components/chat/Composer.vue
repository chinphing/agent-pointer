<script setup lang="ts">
import { ref, computed, inject, onMounted, onUnmounted, nextTick, reactive, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { Component } from 'vue'
import { storeToRefs } from 'pinia'
import { Check, ChevronDown, Gauge, Plus, Rocket, Send, Settings2, Sparkles, Square, X, Zap } from 'lucide-vue-next'
import { useChatStore } from '../../stores/chat'
import { usePlatformAuthStore } from '../../stores/platformAuth'
import { useSettingsStore } from '../../stores/settings'
import { useSkillsStore } from '../../stores/skills'
import PlatformLoginActions from '../auth/PlatformLoginActions.vue'
import { resolveAgentUi, resolveLeadAgentUi, composerAgentLabel } from '../../lib/agentUi'
import { iconForAgent, sortComposerAgents } from '../../lib/agentIcons'
import { hasAnyProviderKey } from '../../lib/providerKeys'
import { sessionSummonsRevision } from '../../lib/sessionSummonsSync'
import { ensureAgentsCatalog, refreshAgentsCatalog, useAgentsCatalog } from '../../composables/useAgentUi'
import type { AgentDef, AvailableOrgSkill, ComputerMonitor, ComputerMonitorPickRequest, ComposerAttachment, PerformanceMode, SessionSummons } from '../../types/chat'
import type { OrgPluginView, PluginView } from '../../types/plugin'
import { DEFAULT_LEAD_AGENT_ID, PERFORMANCE_MODE_OPTIONS } from '../../types/chat'
import {
  authorizeConnector,
  connectorCliAuth,
  connectorCliInstall,
  connectorCliStatus,
  disableConnector,
  enableConnector,
  getConversationSummons,
  getMacosComputerPermissions,
  listComputerMonitors,
  listConnectorMarket,
  listConnectors,
  installConnectorFromMarket,
  listPlugins,
  listOrgPlugins,
  installOrgPlugin,
  orgPluginAvatarPath,
  skillOrgAvatarPath,
  saveChatAttachment,
  setComputerConversationMonitor,
  setConversationSummons,
  confirmComputerMonitorPick,
  cancelComputerMonitorPick
} from '../../lib/api'
import type { ConnectorMarketItem, ConnectorView } from '../../types/connector'
import { mergeConnectorsWithMarket } from '../../lib/connectorAddMenu'
import { createConnectorAuthRunner, type ConnectorAuthPhase } from '../../lib/connectorAddMenuAuth'
import { openExternalUrl } from '../../lib/openExternalUrl'
import { getLocalFileSize } from '../../lib/tauri'
import { detectDesktopOs } from '../../lib/desktopOs'
import {
  clearMacosComputerPermissionsUserAck,
  hasMacosComputerPermissionsUserAck
} from '../../lib/macosPermissionsSession'
import { isTauriRuntime } from '../../lib/runtime'
import {
  acquireComposerTauriDragDrop,
  normalizeComposerDropPath
} from '../../lib/composerTauriDragDrop'
import { openPlatformBillingPage } from '../../lib/platformUrls'
import {
  CHAT_ATTACHMENT_ACCEPT,
  composerVideoCompressConfirmMessage,
  composerVideoCompressHint,
  composerAttachmentTooLargeMessage,
  composerAttachmentUploadMaxBytes,
  collectPastedImageFiles,
  dataUrlToBase64,
  isComposerAttachmentSendable,
  isEmptyImageAttachmentFile,
  isLargeComposerVideo,
  isSupportedChatAttachmentFile,
  isVideoAttachmentFile,
  mediaKindFromFile,
  mimeTypeFromFileName
} from '../../lib/attachmentSupport'
import {
  cloneComposerAttachmentsForSend,
  getComposerAttachmentContentBase64,
  getComposerAttachmentFile,
  registerComposerAttachmentFile,
  releaseComposerAttachment
} from '../../lib/attachmentPayloadStore'
import { maybeCompressImageFile } from '../../lib/imageCompress'
import {
  isUploadAbortedError,
  UPLOAD_ABORTED_MESSAGE,
  uploadAbortedMessage
} from '../../lib/multipartUpload'
import { withRetries } from '../../lib/retry'
import OutboundQueuePanel from './OutboundQueuePanel.vue'
import AskUserBanner from './AskUserBanner.vue'
import BackgroundJobsPanel from './BackgroundJobsPanel.vue'
import { videoPreviewUrlFromLocalPath, videoPreviewUrlFromStorage } from '../../lib/chatMediaPreview'
import type { MacosComputerPermissionsStatus } from '../../types/macosPermissions'
import ComputerScreenPickerModal from './ComputerScreenPickerModal.vue'
import { resolveSendMonitorId } from '../../lib/computerMonitorLayout'
import AttachmentChip from './AttachmentChip.vue'
import ComposerAddMenu from './ComposerAddMenu.vue'
import SummonChip from './SummonChip.vue'
import MacosComputerPermissionsModal from './MacosComputerPermissionsModal.vue'
import { OpenSettingsKey } from '../../lib/settingsDialogKey'
import { resolveComposerPlaceholder } from '../../lib/webBranding'
import { randomUuid } from '../../lib/randomUuid'
import {
  COMPOSER_TEXTAREA_MAX_HEIGHT_PX,
  COMPOSER_TEXTAREA_MIN_HEIGHT_PX,
  COMPOSER_TEXTAREA_MOBILE_MIN_HEIGHT_PX,
  createComposerTextareaResizeState,
  resizeComposerTextarea
} from '../../lib/composerTextareaResize'
import {
  createComposerTextareaMirror,
  type ComposerTextareaMirror
} from '../../lib/composerTextareaMirror'
import {
  COMPOSER_TEXTAREA_FRAME_CLASS,
  applyComposerTextareaFramePaint,
  composerTextareaFrameHtml,
  readComposerTextareaFramePaint
} from '../../lib/composerTextareaFrame'
import {
  clampSlashMenuIndex,
  detectSlashTrigger,
  filterSlashSkills,
  moveSlashMenuIndex,
  type SlashMenuSkill,
  type SlashTrigger
} from '../../lib/composerSlashMenu'
import {
  fromSessionSummons,
  localizedPrompt,
  normalizeSummonSelection,
  readSummonUsage,
  recordSummonUsage,
  summonExpertsFromOrgPlugins,
  summonExpertsFromPlugins,
  summonSkillsFromCatalog,
  toSessionSummons,
  type SummonUsage
} from '../../lib/summonCatalog'
import { expertAvatarSrc, skillAvatarInitial, skillAvatarStyle } from '../../lib/summonAvatars'
import {
  PERF_ACTIVITY_COMPOSER_INPUT,
  PERF_ACTIVITY_COMPOSER_RESIZE,
  PERF_MS_COMPOSER_INPUT,
  PERF_MS_COMPOSER_RESIZE,
  beginPerfActivity,
  endPerfActivity,
  markPerfInput,
  record,
  renderPerfEnabled,
  type PerfInputSample
} from '../../lib/renderPerf'

const props = withDefaults(
  defineProps<{
    /** footer: fixed bottom bar; inline: embedded in welcome hero */
    placement?: 'footer' | 'inline'
  }>(),
  { placement: 'footer' }
)

const { t, locale } = useI18n()
const chat = useChatStore()
const platformAuth = usePlatformAuthStore()
const settings = useSettingsStore()
const skillsStore = useSkillsStore()
const { composerPrefill, composerText, composerAttachments, generating, currentOutboundQueue } = storeToRefs(chat)

const tokenQuotaBlocked = computed(() => platformAuth.tokenQuotaExhausted)
// Standalone installs (no control plane) chat with local model keys — no login.
const needsPlatformLogin = computed(() => platformAuth.needsSignIn)
// A turn resolves its provider from the selected agent + tier, so a missing key on
// the merged default provider must not block the composer: any configured key will do.
const hasAnyKey = computed(() => hasAnyProviderKey(settings.settings))
const showLoginBanner = computed(
  () => needsPlatformLogin.value && (chat.current?.messages.length ?? 0) > 0
)
const composerPlaceholder = computed(() => {
  if (needsPlatformLogin.value) {
    return platformAuth.loginHint()
  }
  if (tokenQuotaBlocked.value) {
    return t('chat.balanceExhausted')
  }
  return hasAnyKey.value ? resolveComposerPlaceholder() : t('chat.configureApiKey')
})

const composing = ref(false)
const showAgentPicker = ref(false)
const textareaFrameRef = ref<HTMLIFrameElement | null>(null)
const textareaRef = ref<HTMLTextAreaElement | null>(null)
const agentBtnRef = ref<HTMLButtonElement | null>(null)
const agentPickerRef = ref<HTMLDivElement | null>(null)
const fileInputRef = ref<HTMLInputElement | null>(null)
const composerDropZoneRef = ref<HTMLDivElement | null>(null)
const attachmentHint = ref<string | null>(null)

function attachmentUploadLimitBytes(): number {
  return composerAttachmentUploadMaxBytes(settings.settings.attachmentUploadMaxBytes)
}

function rejectOversizedNonVideo(fileName: string, sizeBytes: number): boolean {
  if (isVideoAttachmentFile({ name: fileName, type: '' })) return false
  const limit = attachmentUploadLimitBytes()
  if (sizeBytes > limit) {
    attachmentHint.value = composerAttachmentTooLargeMessage(fileName, limit)
    return true
  }
  return false
}
const composerDragDepth = ref(0)
const isComposerDragOver = computed(() => composerDragDepth.value > 0)
/** Disposer for the shared Tauri window drop listener (see composerTauriDragDrop). */
let releaseTauriDragDrop: (() => void) | null = null
/** Guard async acquire against unmount mid-setup (avoids leaking a handler on the stack). */
let composerDragDropMounted = false

const agents = useAgentsCatalog()

const sessionLeadAgentId = computed(() => chat.effectiveConversationLeadAgentId(chat.current))

const sessionAgentSettings = computed(() => ({
  ...settings.settings,
  leadAgentId: sessionLeadAgentId.value
}))

const leadUi = computed(() => resolveLeadAgentUi(sessionAgentSettings.value, agents.value))

const workers = computed(() => {
  const list = agents.value.filter(a => {
    // 专家插件自带的 agent 走会话级召唤（显示在智能体按钮位），不混进执行智能体选择器。
    if (a.pluginId) return false
    if (a.role !== 'worker' || !a.enabled) return false
    return resolveAgentUi(a, settings.settings).userSelectable
  })
  return sortComposerAgents(list)
})

const selectedWorker = computed(() => {
  const id = sessionLeadAgentId.value
  return workers.value.find(w => w.id === id) ?? workers.value.find(w => w.id === DEFAULT_LEAD_AGENT_ID)
})

const selectedWorkerId = computed(() => selectedWorker.value?.id?.trim() || DEFAULT_LEAD_AGENT_ID)

function isLeadAgentSelected(agentId: string): boolean {
  return sessionLeadAgentId.value === agentId
}

const showComputerMonitorPicker = computed(
  () => leadUi.value.showComputerMonitorPicker
)

const computerAutoSwitchMonitor = computed(
  () => settings.settings.computerAutoSwitchMonitor !== false
)

const isMacDesktop = computed(
  () => isTauriRuntime() && detectDesktopOs() === 'macos'
)

/** Shortcut labels: prefer OS (incl. web), not only Tauri desktop. */
const isMacOs = computed(() => detectDesktopOs() === 'macos')

const currentAgentLabel = computed(() => composerAgentLabel(selectedWorker.value, sessionAgentSettings.value))

const currentAgentIcon = computed(() => iconForAgent(selectedWorker.value, sessionAgentSettings.value))

const canSend = computed(() => {
  const attachments = composerAttachments.value
  const uploadBlocked = attachments.some(a => !isComposerAttachmentSendable(a))
  return (
    ((composerText.value.length > 0 && composerText.value.trim().length > 0) ||
      attachments.length > 0) &&
    !needsPlatformLogin.value &&
    !tokenQuotaBlocked.value &&
    hasAnyKey.value &&
    !uploadBlocked
  )
})

const outboundQueueList = currentOutboundQueue

const isComposerBusy = computed(() =>
  !!generating.value ||
  chat.isConversationQueued(chat.current?.id ?? '') ||
  chat.hasBackgroundJobs(chat.current?.id ?? '')
)

async function onPlatformLogin() {
  try {
    await platformAuth.login()
    chat.clearPlatformLoginErrorMessages()
  } catch {
    /* error in store */
  }
}

function onLocalLoginSuccess() {
  chat.clearPlatformLoginErrorMessages()
}

function onPlatformLoginCancel() {
  void platformAuth.cancelLogin()
}

async function onOpenBilling() {
  try {
    await openPlatformBillingPage()
  } catch (e) {
    console.warn('[composer] open billing page failed', e)
  }
}


// ── 模式设置（快速/标准/高级）──
const openSettings = inject(OpenSettingsKey, undefined)
const modePickerOpen = ref(false)
const modePickerButtonRef = ref<HTMLButtonElement | null>(null)
const modePickerRef = ref<HTMLDivElement | null>(null)

const performanceMode = computed(() => {
  const convMode = chat.current?.performanceMode
  if (convMode === 'fast' || convMode === 'standard' || convMode === 'expert') return convMode
  return settings.getAgentPerformanceMode(sessionLeadAgentId.value)
})

/** 模式档位图标：快速 ⚡ / 标准 仪表 / 高级 火箭 */
const PERFORMANCE_MODE_ICONS: Record<PerformanceMode, Component> = {
  fast: Zap,
  standard: Gauge,
  expert: Rocket
}

const performanceModeIcon = computed(() => PERFORMANCE_MODE_ICONS[performanceMode.value])

const performanceModeLabel = computed(
  () => t(`chat.mode${performanceMode.value === 'fast' ? 'Fast' : performanceMode.value === 'expert' ? 'Expert' : 'Standard'}`)
)

function selectMode(mode: PerformanceMode) {
  chat.setConversationPerformanceMode(mode)
  modePickerOpen.value = false
}

/** 移动端加号菜单里的执行智能体选项（与底部工具栏同一个 workers 列表）。 */
const addMenuAgentOptions = computed(() =>
  workers.value.map(w => ({
    id: w.id,
    label: composerAgentLabel(w, settings.settings),
    icon: iconForAgent(w, settings.settings)
  }))
)

/** 移动端加号菜单里的模式档位选项（与底部工具栏同一组档位）。 */
const addMenuModeOptions = computed(() =>
  PERFORMANCE_MODE_OPTIONS.map(m => ({
    value: m.value,
    label: t(m.value === 'fast' ? 'chat.modeFast' : m.value === 'expert' ? 'chat.modeExpert' : 'chat.modeStandard'),
    icon: PERFORMANCE_MODE_ICONS[m.value]
  }))
)

function openAgentSettings() {
  modePickerOpen.value = false
  openSettings?.('assistant')
}

function send() {
  if (!canSend.value) return
  void sendWithOptionalComputerScreenPick()
}

function onPrimaryAction() {
  if (isComposerBusy.value) {
    void stopAndSendNow()
    return
  }
  send()
}

function hasComposerDraft(): boolean {
  return (
    (composerText.value.length > 0 && composerText.value.trim().length > 0) ||
    composerAttachments.value.length > 0
  )
}

/**
 * Cursor-style stop & send: interrupt the active turn and dispatch immediately.
 * - With draft text/attachments: enqueue then force-send that item.
 * - Empty draft + non-empty queue: force-send the first queued item.
 */
async function stopAndSendNow() {
  const conv = chat.current || chat.newConversation()
  const convId = conv.id
  const wasGenerating = !!generating.value || chat.isConversationGenerating(convId)
  const queueBefore = chat.outboundQueueItems(convId)

  if (hasComposerDraft()) {
    if (!canSend.value) return
    await ensureSummonsSavedForSend()
    // Bypass screen-pick flow: stop-and-send must interrupt immediately like Cursor.
    const text = composerText.value
    const attachments = cloneComposerAttachmentsForSend(composerAttachments.value)
    const skillIds = consumeSummonSkillSelectionForSend()
    chat.clearActiveComposer()
    await chat.sendUserMessage(text, attachments, skillIds)
    if (!wasGenerating) return
    const queue = chat.outboundQueueItems(convId)
    const newlyQueued =
      queue.find(item => !queueBefore.some(prev => prev.id === item.id)) ??
      queue[queue.length - 1]
    if (newlyQueued) {
      await chat.forceSendOutbound(convId, newlyQueued.id)
    }
    return
  }

  if (queueBefore.length > 0) {
    await chat.forceSendOutbound(convId, queueBefore[0]!.id)
  }
}

// ── 输入框 `/` 技能菜单 ──

const slashTrigger = ref<SlashTrigger | null>(null)
const slashActiveIndex = ref(0)
const slashMenuSkills = computed(() =>
  filterSlashSkills(skillsStore.skills, slashTrigger.value?.query ?? '')
)

function slashTriggerKey(trigger: SlashTrigger | null): string {
  return trigger ? `${trigger.start}:${trigger.end}:${trigger.query}` : ''
}

function refreshSlashTrigger() {
  const el = textareaRef.value
  const next = el ? detectSlashTrigger(el.value, el.selectionStart ?? el.value.length) : null
  if (slashTriggerKey(next) !== slashTriggerKey(slashTrigger.value)) {
    slashActiveIndex.value = 0
  }
  slashTrigger.value = next
  if (next) showAddMenu.value = false
  if (next && !skillsStore.loaded) void skillsStore.load()
  if (next) void ensureExpertsLoaded()
}

function closeSlashMenu() {
  slashTrigger.value = null
  slashActiveIndex.value = 0
}

function applySlashSkill(skill: SlashMenuSkill) {
  const trigger = slashTrigger.value
  if (!trigger) return
  const el = textareaRef.value
  const current = el?.value ?? composerText.value
  const before = current.slice(0, trigger.start)
  const after = current.slice(trigger.end)
  const nextText = before + after
  const caret = before.length
  composerText.value = nextText
  if (el) {
    el.value = nextText
    el.focus()
    el.setSelectionRange(caret, caret)
  }
  closeSlashMenu()
  addSummonSkill(skill.id)
  nextTick(() => autoResize())
}

// ── 输入框加号菜单：技能 / 专家召唤 ──

const showAddMenu = ref(false)
const addMenuRef = ref<InstanceType<typeof ComposerAddMenu> | null>(null)
const addMenuUsage = ref<SummonUsage>(readSummonUsage())
const expertPlugins = ref<PluginView[]>([])
/** 平台目录里还没安装的企业专家插件。 */
const orgExpertPlugins = ref<OrgPluginView[]>([])
/** 企业专家插件头像本地缓存（slug → 本地路径）。 */
const orgExpertAvatars = ref<Record<string, string>>({})
const orgExpertAvatarPending = new Set<string>()
/** 正在安装的企业专家 slug（加号菜单显示 loading）。 */
const orgExpertInstallingSlug = ref<string | null>(null)
/** 平台未启用技能头像本地缓存（slug → 本地路径）。 */
const orgSkillAvatars = ref<Record<string, string>>({})
const orgSkillAvatarPending = new Set<string>()
const expertsLoaded = ref(false)
const connectors = ref<ConnectorView[]>([])
/** 本地已安装连接器（合并市场目录前的原始列表）。 */
const localConnectors = ref<ConnectorView[]>([])
/** 市场目录里的连接器（未安装项会合并进加号菜单）。 */
const marketConnectorItems = ref<ConnectorMarketItem[]>([])
const connectorsLoading = ref(false)
const connectorBusyId = ref<string | null>(null)
/** 加号菜单里「需授权」连接器的一键授权进行中状态（按连接器 id 独立，互不阻塞）。 */
const connectorAuthPending = reactive<Record<string, boolean>>({})
const connectorAuthPhase = reactive<Record<string, ConnectorAuthPhase>>({})
const connectorAuthRunner = createConnectorAuthRunner({
  authorizeConnector,
  listConnectors,
  enableConnector,
  connectorCliStatus,
  connectorCliInstall,
  connectorCliAuth,
  openExternalUrl,
  onConnectors: list => {
    setLocalConnectors(list)
  },
  onConnectorUpdated: updated => {
    upsertLocalConnector(updated)
  },
  onPendingChange: (id, pending) => {
    if (pending) connectorAuthPending[id] = true
    else delete connectorAuthPending[id]
  },
  onPhaseChange: (id, phase) => {
    if (phase) connectorAuthPhase[id] = phase
    else delete connectorAuthPhase[id]
  }
})
const summonSkillIds = ref<string[]>([])
const summonExpertId = ref<string | null>(null)
const summonsDirty = ref(false)
const summonsSavedConversationId = ref<string | null>(null)
let summonsLoadSeq = 0
let summonsEditSeq = 0
let summonsWriteChain: Promise<unknown> = Promise.resolve()
let summonsWriteTargetId: string | null = null

const slashAvatarDark = ref(
  typeof document !== 'undefined' && document.documentElement.classList.contains('dark')
)
const slashAvatarBroken = ref<Record<string, boolean>>({})
let slashThemeObserver: MutationObserver | null = null

function slashSkillAvatar(s: SlashMenuSkill): string | null {
  if (!s.pluginId || slashAvatarBroken.value[s.id]) return null
  const plugin = expertPlugins.value.find(p => p.pluginId === s.pluginId)
  return expertAvatarSrc(s.pluginId, plugin?.avatar ?? null)
}

function slashSkillInitial(s: SlashMenuSkill): string {
  return skillAvatarInitial(s.name || s.id)
}

function slashSkillAvatarStyle(s: SlashMenuSkill): Record<string, string> {
  return skillAvatarStyle(s.name || s.id, slashAvatarDark.value)
}

function onSlashAvatarError(id: string) {
  slashAvatarBroken.value = { ...slashAvatarBroken.value, [id]: true }
}

onMounted(() => {
  slashAvatarDark.value = document.documentElement.classList.contains('dark')
  if (typeof MutationObserver !== 'undefined') {
    slashThemeObserver = new MutationObserver(() => {
      slashAvatarDark.value = document.documentElement.classList.contains('dark')
    })
    slashThemeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class']
    })
  }
})

onUnmounted(() => {
  slashThemeObserver?.disconnect()
  slashThemeObserver = null
})

const summonSkillCatalog = computed(() => {
  const items = summonSkillsFromCatalog(skillsStore.skills, skillsStore.available)
  return items.map(item => {
    const pending = item.needsEnable ? skillsStore.isDownloading(item.id) : item.pending
    if (!item.orgSlug || !item.avatarUrl) return pending === item.pending ? item : { ...item, pending }
    return {
      ...item,
      avatar: orgSkillAvatars.value[item.orgSlug] ?? item.avatar,
      pending
    }
  })
})
const summonExpertCatalog = computed(() => {
  const local = summonExpertsFromPlugins(expertPlugins.value)
  const pending = new Set<string>()
  if (orgExpertInstallingSlug.value) pending.add(orgExpertInstallingSlug.value)
  const remote = summonExpertsFromOrgPlugins(orgExpertPlugins.value, pending).map(item => ({
    ...item,
    avatar: item.orgSlug ? orgExpertAvatars.value[item.orgSlug] : item.avatar
  }))
  const seen = new Set(local.map(item => item.id))
  return [...local, ...remote.filter(item => !seen.has(item.id))]
})
const summonChipSkills = computed(() =>
  summonSkillIds.value.map(id => {
    const local = skillsStore.skills.find(s => s.id === id)
    return {
      id,
      name:
        local?.displayName?.trim() ||
        local?.name ||
        skillsStore.available.find(item => item.id === id)?.name ||
        id
    }
  })
)
const summonExpertChip = computed(() => {
  const id = summonExpertId.value
  if (!id) return null
  const found = expertPlugins.value.find(p => p.pluginId === id)
  const agent = agents.value.find(a => a.pluginId === id)
  return { id, name: found?.name || agent?.name || id, avatar: found?.avatar ?? null }
})
/** 附件行 chip：专家已移到智能体按钮位，这里只反映技能 chip。 */
const hasSummonChips = computed(() => summonChipSkills.value.length > 0)
/** 发送前是否需要落库召唤状态（技能或专家）。 */
const hasSummonSelection = computed(
  () => summonChipSkills.value.length > 0 || summonExpertChip.value !== null
)

const expertButtonAvatarBroken = ref(false)
watch(
  () => summonExpertChip.value?.id,
  () => {
    expertButtonAvatarBroken.value = false
  }
)
const expertButtonAvatarSrc = computed(() => {
  const chip = summonExpertChip.value
  if (!chip || expertButtonAvatarBroken.value) return null
  return expertAvatarSrc(chip.id, chip.avatar)
})

let expertsLoadPromise: Promise<void> | null = null

async function resolveOrgExpertAvatar(item: OrgPluginView) {
  if (!isTauriRuntime() || !(item.avatarUrl ?? '').trim()) return
  if (orgExpertAvatars.value[item.slug] || orgExpertAvatarPending.has(item.slug)) return
  orgExpertAvatarPending.add(item.slug)
  try {
    const path = await orgPluginAvatarPath(item.slug)
    if (path) orgExpertAvatars.value = { ...orgExpertAvatars.value, [item.slug]: path }
  } catch {
    // 失败回退 Sparkles，下次打开面板再试。
  } finally {
    orgExpertAvatarPending.delete(item.slug)
  }
}

async function resolveOrgSkillAvatar(item: AvailableOrgSkill) {
  if (!isTauriRuntime() || !(item.avatarUrl ?? '').trim()) return
  if (orgSkillAvatars.value[item.slug] || orgSkillAvatarPending.has(item.slug)) return
  orgSkillAvatarPending.add(item.slug)
  try {
    const path = await skillOrgAvatarPath(item.slug)
    if (path) orgSkillAvatars.value = { ...orgSkillAvatars.value, [item.slug]: path }
  } catch {
    // 失败回退首字占位，下次目录刷新再试。
  } finally {
    orgSkillAvatarPending.delete(item.slug)
  }
}

watch(
  orgExpertPlugins,
  items => {
    orgExpertAvatars.value = {}
    for (const item of items) void resolveOrgExpertAvatar(item)
  },
  { immediate: true }
)

watch(
  () => skillsStore.available.map(item => `${item.slug}@${item.version}@${item.avatarUrl ?? ''}`).join('|'),
  () => {
    orgSkillAvatars.value = {}
    for (const item of skillsStore.available) void resolveOrgSkillAvatar(item)
  },
  { immediate: true }
)

function ensureExpertsLoaded(): Promise<void> {
  if (expertsLoaded.value) return Promise.resolve()
  // 预热与打开菜单可能同时触发：复用在途请求，避免重复打 /api/plugins。
  if (expertsLoadPromise) return expertsLoadPromise
  expertsLoadPromise = (async () => {
    try {
      const [local, org] = await Promise.all([
        listPlugins(),
        listOrgPlugins().catch(() => [] as OrgPluginView[])
      ])
      expertPlugins.value = local
      orgExpertPlugins.value = org.filter(p => !p.installed)
      // 只在成功时置位：失败（如登录前的 401）后下次仍可重试。
      expertsLoaded.value = true
    } catch (e) {
      console.error('[composer] load expert plugins failed', e)
    } finally {
      expertsLoadPromise = null
    }
  })()
  return expertsLoadPromise
}

function syncConnectors() {
  connectors.value = mergeConnectorsWithMarket(
    localConnectors.value,
    marketConnectorItems.value
  )
}

function setLocalConnectors(list: ConnectorView[]) {
  localConnectors.value = list
  syncConnectors()
}

function upsertLocalConnector(updated: ConnectorView) {
  const exists = localConnectors.value.some(c => c.connectorId === updated.connectorId)
  setLocalConnectors(
    exists
      ? localConnectors.value.map(c =>
          c.connectorId === updated.connectorId ? updated : c
        )
      : [...localConnectors.value, updated]
  )
}

let connectorsLoadPromise: Promise<void> | null = null

/**
 * 拉取本地连接器与市场目录并合并：市场未安装项也会出现在加号菜单里。
 * 任一侧失败保留上一次结果；在途请求复用，避免打开菜单时重复打接口。
 */
function ensureConnectorsLoaded(): Promise<void> {
  if (connectorsLoadPromise) return connectorsLoadPromise
  connectorsLoadPromise = (async () => {
    connectorsLoading.value = true
    try {
      const [local, market] = await Promise.all([
        listConnectors().catch(e => {
          console.error('[composer] load connectors failed', e)
          return null
        }),
        listConnectorMarket().catch(e => {
          console.error('[composer] load connector market failed', e)
          return null
        })
      ])
      if (market) marketConnectorItems.value = market.connectors ?? []
      if (local) localConnectors.value = local
      if (local || market) syncConnectors()
    } finally {
      connectorsLoading.value = false
      connectorsLoadPromise = null
    }
  })()
  return connectorsLoadPromise
}

function ensureSummonCatalogLoaded() {
  if (!skillsStore.loaded) void skillsStore.load()
  void ensureExpertsLoaded()
  void ensureConnectorsLoaded()
}

// 预热专家目录：加号菜单的「最近使用」依赖专家目录，挂载后即加载，避免首次打开才请求。
// 登录前（needsPlatformLogin）不发请求，登录态就绪后再补；失败不置 loaded，后续仍会重试。
watch(
  needsPlatformLogin,
  needsLogin => {
    if (!needsLogin) void ensureExpertsLoaded()
  },
  { immediate: true }
)

function openAddMenu() {
  showAddMenu.value = true
  showAgentPicker.value = false
  modePickerOpen.value = false
  closeSlashMenu()
  ensureSummonCatalogLoaded()
}

function toggleAddMenu() {
  if (showAddMenu.value) showAddMenu.value = false
  else openAddMenu()
}

function clearSummonSelection() {
  summonSkillIds.value = []
  summonExpertId.value = null
  summonsDirty.value = false
  summonsSavedConversationId.value = null
  summonsWriteTargetId = null
}

async function loadSummonsForConversation(conversationId: string) {
  const seq = ++summonsLoadSeq
  try {
    const summons = await getConversationSummons(conversationId)
    if (seq !== summonsLoadSeq) return
    if ((chat.current?.id?.trim() ?? '') !== conversationId) return
    const selection = fromSessionSummons(summons)
    summonSkillIds.value = selection.skillIds
    summonExpertId.value = selection.expertId
    summonsDirty.value = false
    summonsSavedConversationId.value = conversationId
    if (selection.skillIds.length > 0 && !skillsStore.loaded) void skillsStore.load()
    if (selection.expertId) {
      void ensureExpertsLoaded()
      void syncSummonExpertBaseAgent(conversationId, selection.expertId)
    }
  } catch (e) {
    console.error('[composer] load summons failed', conversationId, e)
    if (seq !== summonsLoadSeq) return
    if ((chat.current?.id?.trim() ?? '') !== conversationId) return
    clearSummonSelection()
  }
}

function persistSummons(): Promise<boolean> {
  const conversationId = chat.current?.id?.trim() ?? ''
  if (!conversationId) {
    // 还没有会话：先记为待保存，首个会话创建后由 watch / 发送前补写。
    summonsEditSeq++
    summonsDirty.value = true
    return Promise.resolve(false)
  }
  const payload: SessionSummons = toSessionSummons({
    expertId: summonExpertId.value,
    skillIds: summonSkillIds.value
  })
  const seq = ++summonsEditSeq
  summonsDirty.value = true
  summonsWriteTargetId = conversationId
  const run = async (): Promise<boolean> => {
    try {
      await setConversationSummons(conversationId, payload)
      if (seq === summonsEditSeq) {
        summonsDirty.value = false
        summonsSavedConversationId.value = conversationId
      }
      return true
    } catch (e) {
      console.error('[composer] save summons failed', conversationId, e)
      if (seq === summonsEditSeq) summonsDirty.value = true
      return false
    }
  }
  const next = summonsWriteChain.then(run, run)
  summonsWriteChain = next.catch(() => false)
  return next
}

async function ensureSummonsSavedForSend() {
  const conversationId = chat.current?.id?.trim() ?? ''
  if (!conversationId) return
  if (!summonsDirty.value && summonsSavedConversationId.value === conversationId) return
  if (!summonsDirty.value && !hasSummonSelection.value) return
  await persistSummons()
}

function addSummonSkill(id: string) {
  const next = summonSkillIds.value.includes(id)
    ? summonSkillIds.value
    : [...summonSkillIds.value, id]
  summonSkillIds.value = normalizeSummonSelection({
    expertId: summonExpertId.value,
    skillIds: next
  }).skillIds
  addMenuUsage.value = recordSummonUsage('skill', id)
  void persistSummons()
}

async function selectSummonSkill(id: string) {
  if (summonSkillIds.value.includes(id)) {
    summonSkillIds.value = normalizeSummonSelection({
      expertId: summonExpertId.value,
      skillIds: summonSkillIds.value.filter(x => x !== id)
    }).skillIds
    addMenuUsage.value = recordSummonUsage('skill', id)
    void persistSummons()
    showAddMenu.value = false
    return
  }
  const available = skillsStore.available.find(item => item.id === id)
  if (available) {
    try {
      const resolved = await skillsStore.enableAvailableAndWait(selectedWorkerId.value, available)
      if (!resolved) {
        console.error('[composer] platform skill download timed out', id)
        return
      }
      addSummonSkill(resolved)
    } catch (e) {
      console.error('[composer] enable platform skill failed', id, e)
      return
    }
    showAddMenu.value = false
    return
  }
  addSummonSkill(id)
  showAddMenu.value = false
}

function removeSummonSkill(id: string) {
  summonSkillIds.value = summonSkillIds.value.filter(x => x !== id)
  void persistSummons()
}

function findExpertBaseAgentId(expertId: string, list: AgentDef[] = agents.value): string {
  return list.find(a => a.pluginId === expertId)?.baseAgentId?.trim() || ''
}

/**
 * 解析专家继承的 base agent：先查已加载的 agents 目录，未命中再强制刷新一次。
 * 目录不可用或专家没有 `baseAgentId` 时返回 null，由调用方决定回落策略。
 */
async function resolveExpertBaseAgentId(expertId: string): Promise<string | null> {
  const cached = findExpertBaseAgentId(expertId)
  if (cached) return cached
  try {
    await ensureAgentsCatalog()
  } catch (e) {
    console.warn('[composer] load agents catalog failed', e)
  }
  const loaded = findExpertBaseAgentId(expertId)
  if (loaded) return loaded
  try {
    const list = await refreshAgentsCatalog()
    return findExpertBaseAgentId(expertId, list) || null
  } catch (e) {
    console.warn('[composer] refresh agents catalog failed', e)
    return null
  }
}

function syncConversationLeadAgent(baseId: string) {
  if (chat.effectiveConversationLeadAgentId(chat.current) === baseId) return
  chat.setConversationAgent(baseId)
}

/** 旧数据修正：会话有专家召唤时把 lead 同步为专家的 base agent（查不到 base 则不动）。 */
async function syncSummonExpertBaseAgent(conversationId: string, expertId: string) {
  const baseId = await resolveExpertBaseAgentId(expertId)
  if (!baseId) return
  if (summonExpertId.value !== expertId) return
  if ((chat.current?.id?.trim() ?? '') !== conversationId) return
  syncConversationLeadAgent(baseId)
}

async function applySummonExpert(id: string) {
  summonExpertId.value = id
  addMenuUsage.value = recordSummonUsage('expert', id)
  void persistSummons()
  showAddMenu.value = false
  // 只在输入框为空时预填专家提示词，避免覆盖正在写的草稿。
  const next = id
  if (next && !composerText.value.trim()) {
    const expert = summonExpertCatalog.value.find(e => e.id === next)
    const prompt =
      localizedPrompt(expert?.defaultInitPrompt, locale.value) ||
      localizedPrompt(expert?.quickPrompts?.[0], locale.value)
    if (prompt) chat.composerPrefill = prompt
  }
  const baseId = await resolveExpertBaseAgentId(id)
  // 等目录刷新期间可能已取消/切换专家，避免把 lead 改回旧专家的 base。
  if (summonExpertId.value !== id) return
  syncConversationLeadAgent(baseId || 'general')
}

async function selectSummonExpert(id: string) {
  if (summonExpertId.value === id) {
    summonExpertId.value = null
    addMenuUsage.value = recordSummonUsage('expert', id)
    void persistSummons()
    showAddMenu.value = false
    return
  }
  const org = orgExpertPlugins.value.find(
    plugin => ((plugin.pluginId ?? '').trim() || plugin.slug) === id
  )
  if (org) {
    if (orgExpertInstallingSlug.value) return
    orgExpertInstallingSlug.value = org.slug
    try {
      const before = new Set(expertPlugins.value.map(plugin => plugin.pluginId))
      await installOrgPlugin(org.slug)
      const [local, orgList] = await Promise.all([
        listPlugins(),
        listOrgPlugins().catch(() => [] as OrgPluginView[])
      ])
      expertPlugins.value = local
      orgExpertPlugins.value = orgList.filter(plugin => !plugin.installed)
      const installed =
        local.find(plugin => plugin.pluginId === id) ||
        local.find(plugin => plugin.isExpert && !before.has(plugin.pluginId)) ||
        local.find(plugin => plugin.name === org.name)
      if (!installed) {
        console.error('[composer] installed org expert not found', org.slug)
        return
      }
      void applySummonExpert(installed.pluginId)
    } catch (e) {
      console.error('[composer] install org expert failed', org.slug, e)
    } finally {
      orgExpertInstallingSlug.value = null
    }
    return
  }
  void applySummonExpert(id)
}

function removeSummonExpert() {
  summonExpertId.value = null
  void persistSummons()
}

function onAddMenuUploadFile() {
  showAddMenu.value = false
  void openAttachmentPicker()
}

function onAddMenuSelectAgent(id: string) {
  const agent = workers.value.find(w => w.id === id)
  if (agent) selectWorkerAgent(agent)
  showAddMenu.value = false
}

function onAddMenuSelectMode(mode: PerformanceMode) {
  selectMode(mode)
  showAddMenu.value = false
}

function onAddMenuOpenConnectors() {
  showAddMenu.value = false
  openSettings?.('connectors')
}

/** 菜单里点击需授权连接器：直接发起授权并打开授权页，不跳设置页。 */
function onAddMenuAuthorizeConnector(id: string) {
  const target = connectors.value.find(c => c.connectorId === id)
  if (!target) return
  void connectorAuthRunner.start(target)
}

/** 菜单里点击市场未安装连接器：先下载安装，未启用再交给授权 / 启用流程。 */
async function onAddMenuInstallConnector(id: string) {
  if (connectorBusyId.value) return
  connectorBusyId.value = id
  connectorAuthPending[id] = true
  connectorAuthPhase[id] = 'installing'
  let installed: ConnectorView | null = null
  try {
    installed = await installConnectorFromMarket(id)
    marketConnectorItems.value = marketConnectorItems.value.map(item =>
      item.slug === id ? { ...item, installed: true } : item
    )
    upsertLocalConnector(installed)
  } catch (e) {
    console.error('[composer] install connector from market failed', e)
  } finally {
    delete connectorAuthPending[id]
    delete connectorAuthPhase[id]
    connectorBusyId.value = null
  }
  if (installed && !installed.enabled) void connectorAuthRunner.start(installed)
}

onUnmounted(() => {
  connectorAuthRunner.dispose()
})

async function onAddMenuToggleConnector(id: string) {
  if (connectorBusyId.value) return
  const target = connectors.value.find(c => c.connectorId === id)
  if (!target) return
  connectorBusyId.value = id
  try {
    const updated = target.enabled ? await disableConnector(id) : await enableConnector(id)
    upsertLocalConnector(updated)
  } catch (e) {
    console.error('[composer] toggle connector failed', e)
  } finally {
    connectorBusyId.value = null
  }
}

watch(
  () => chat.current?.id,
  (newId, oldId) => {
    showAddMenu.value = false
    const id = newId?.trim() ?? ''
    if (!id) {
      summonsLoadSeq++
      clearSummonSelection()
      return
    }
    if (summonsDirty.value && !oldId) {
      // 没有会话时就已选中技能/专家：首个会话创建后把它写进该会话。
      summonsLoadSeq++
      if (summonsWriteTargetId !== id) void persistSummons()
      return
    }
    clearSummonSelection()
    void loadSummonsForConversation(id)
  },
  { immediate: true }
)

// 其它入口（如 ChatTopBar 选技能目录切 coder）已写好会话 summons：只重新加载同步本地状态，不再 persist。
watch(sessionSummonsRevision, () => {
  const id = chat.current?.id?.trim() ?? ''
  if (!id) return
  void loadSummonsForConversation(id)
})

function onKeydown(e: KeyboardEvent) {
  // Dev-only input-latency probe (see `markPerfInput`): one boolean read while
  // the HUD is off, and the reader is a module-level function — no closure.
  if (renderPerfEnabled()) markPerfInput('keydown', readComposerInputPerfSample)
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
  if (slashTrigger.value) {
    if (e.key === 'Escape') {
      e.preventDefault()
      closeSlashMenu()
      return
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault()
      const count = slashMenuSkills.value.length
      if (count > 0) {
        slashActiveIndex.value = moveSlashMenuIndex(
          slashActiveIndex.value,
          e.key === 'ArrowDown' ? 1 : -1,
          count
        )
      }
      return
    }
    if ((e.key === 'Enter' || e.key === 'Tab') && !e.shiftKey) {
      const options = slashMenuSkills.value
      const chosen = options[clampSlashMenuIndex(slashActiveIndex.value, options.length)]
      if (chosen) {
        e.preventDefault()
        applySlashSkill(chosen)
        return
      }
    }
  }
  if (e.key !== 'Enter' || e.shiftKey) return

  // Cursor: Cmd/Ctrl+Enter → stop current turn and send immediately.
  if (e.metaKey || e.ctrlKey) {
    e.preventDefault()
    void stopAndSendNow()
    return
  }

  e.preventDefault()

  // Cursor: plain Enter with empty input while queue has items → send queue head now.
  if (!hasComposerDraft() && outboundQueueList.value.length > 0) {
    void stopAndSendNow()
    return
  }

  send()
}

const showScreenPicker = ref(false)
const showPermissionsModal = ref(false)
const screenPickerLoading = ref(false)
const screenPickerError = ref<string | null>(null)
const screenPickerMonitors = ref<ComputerMonitor[]>([])
const pendingSendText = ref<string | null>(null)
const subagentPickPending = ref<ComputerMonitorPickRequest | null>(null)
const subagentPickResolved = ref(false)
const pendingSubagentMonitorPick = ref<ComputerMonitorPickRequest | null>(null)

function macosComputerPermissionsAllowSend(perms: MacosComputerPermissionsStatus): boolean {
  if (perms.screenRecording && perms.accessibility) {
    clearMacosComputerPermissionsUserAck()
    return true
  }
  return hasMacosComputerPermissionsUserAck()
}

function uid() {
  return randomUuid()
}

async function readFileAsDataUrl(file: File): Promise<string> {
  return await new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result ?? ''))
    reader.onerror = () => reject(reader.error ?? new Error('read failed'))
    reader.readAsDataURL(file)
  })
}

function updateComposerAttachment(id: string, patch: Partial<ComposerAttachment>) {
  composerAttachments.value = composerAttachments.value.map(a =>
    a.id === id ? { ...a, ...patch } : a
  )
}

/** In-flight upload abort + video compress choice for retry. */
const attachmentUploadControllers = new Map<string, AbortController>()
const videoCompressByAttachmentId = new Map<string, boolean>()

function beginAttachmentUpload(attachmentId: string): AbortSignal {
  attachmentUploadControllers.get(attachmentId)?.abort()
  const controller = new AbortController()
  attachmentUploadControllers.set(attachmentId, controller)
  return controller.signal
}

function endAttachmentUpload(attachmentId: string, signal?: AbortSignal) {
  const current = attachmentUploadControllers.get(attachmentId)
  if (!current) return
  if (signal && current.signal !== signal) return
  attachmentUploadControllers.delete(attachmentId)
}

function isActiveAttachmentUpload(attachmentId: string, signal: AbortSignal): boolean {
  const current = attachmentUploadControllers.get(attachmentId)
  // No controller: cancelled via abortAttachmentUpload (still apply terminal error).
  if (!current) return true
  return current.signal === signal
}

function abortAttachmentUpload(attachmentId: string) {
  const controller = attachmentUploadControllers.get(attachmentId)
  if (!controller) return
  controller.abort()
  attachmentUploadControllers.delete(attachmentId)
}

function ensureComposerConversationId(): string {
  if (!chat.current) chat.newConversation()
  const id = chat.current?.id?.trim()
  if (!id) throw new Error(t('chat.cannotCreateConversation'))
  return id
}

function formatAttachmentPersistError(err: unknown): string {
  if (isUploadAbortedError(err)) return uploadAbortedMessage()
  const mapped = platformAuth.formatLoginGateError(err, 'attachment')
  return mapped || t('chat.uploadFailed')
}

/** Persist non-video attachment (multipart on web; path copy or base64 on desktop). */
async function persistComposerAttachment(
  attachmentId: string,
  source: { file?: File; contentBase64?: string; sourcePath?: string }
) {
  const row = composerAttachments.value.find(a => a.id === attachmentId)
  if (!row || (row.kind === 'video' && isTauriRuntime())) return
  const signal = beginAttachmentUpload(attachmentId)
  updateComposerAttachment(attachmentId, {
    uploadState: 'pending',
    uploadProgress: 0,
    uploadError: undefined
  })
  try {
    // Multi-file attach: reuse a fresh session for ~60s instead of refresh+settings per file.
    await platformAuth.requireSession({
      purpose: 'attachment',
      onTransient: 'allow',
      maxAgeMs: 60_000
    })
    if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
    const conversationId = ensureComposerConversationId()
    let uploadFile = source.file
    let contentBase64 = source.contentBase64
    const sourcePath = source.sourcePath?.trim() || row.localSourcePath?.trim()
    if (row.kind === 'image' && uploadFile && !isTauriRuntime()) {
      updateComposerAttachment(attachmentId, { uploadState: 'compressing', uploadProgress: 0 })
      uploadFile = await maybeCompressImageFile(uploadFile)
      if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
      if (uploadFile.type === 'image/jpeg' && uploadFile.name.endsWith('.jpg')) {
        updateComposerAttachment(attachmentId, {
          mimeType: uploadFile.type,
          fileName: uploadFile.name,
          sizeBytes: uploadFile.size
        })
      }
    }
    updateComposerAttachment(attachmentId, { uploadState: 'uploading', uploadProgress: 0 })
    if (!isTauriRuntime()) {
      if (!uploadFile) throw new Error(t('chat.missingUploadFile'))
      const fileForUpload = uploadFile
      const storageRelPath = await withRetries(
        async () =>
          await saveChatAttachment(
            {
              conversationId,
              attachmentId,
              fileName: fileForUpload.name || row.fileName,
              file: fileForUpload
            },
            p => {
              if (signal.aborted) return
              updateComposerAttachment(attachmentId, {
                uploadProgress: p.percent,
                uploadState: 'uploading',
                uploadError: undefined
              })
            },
            {
              signal,
              onRetry: nextAttempt => {
                if (signal.aborted) return
                updateComposerAttachment(attachmentId, {
                  uploadState: 'uploading',
                  uploadError: t('chat.retryingUpload', { attempt: nextAttempt })
                })
              }
            }
          ),
        {
          maxAttempts: 5,
          baseDelayMs: 1000,
          jitterRatio: 0.25,
          onRetry: (_err, nextAttempt, _delayMs) => {
            if (signal.aborted) return
            updateComposerAttachment(attachmentId, {
              uploadState: 'uploading',
              uploadProgress: 0,
              uploadError: t('chat.retryingUpload', { attempt: nextAttempt })
            })
          }
        }
      )
      if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
      if (!isActiveAttachmentUpload(attachmentId, signal)) return
      updateComposerAttachment(attachmentId, {
        storageRelPath,
        uploadState: 'done',
        uploadProgress: 100,
        uploadError: undefined
      })
      return
    }
    // Desktop path pick/drop: stream copy into sandbox (no base64 round-trip).
    if (sourcePath) {
      const storageRelPath = await withRetries(
        async () =>
          await saveChatAttachment(
            {
              conversationId,
              attachmentId,
              fileName: row.fileName,
              sourcePath
            },
            p => {
              if (signal.aborted) return
              updateComposerAttachment(attachmentId, {
                uploadProgress: p.percent,
                uploadState: 'uploading',
                uploadError: undefined
              })
            },
            { signal }
          ),
        {
          onRetry: (_err, nextAttempt) => {
            if (signal.aborted) return
            updateComposerAttachment(attachmentId, {
              uploadState: 'uploading',
              uploadProgress: 0,
              uploadError: t('chat.retryingUpload', { attempt: nextAttempt })
            })
          }
        }
      )
      if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
      if (!isActiveAttachmentUpload(attachmentId, signal)) return
      updateComposerAttachment(attachmentId, {
        storageRelPath,
        uploadState: 'done',
        uploadProgress: 100,
        uploadError: undefined
      })
      return
    }
    if (!contentBase64?.trim()) {
      if (!uploadFile) throw new Error(t('chat.missingAttachmentContent'))
      const dataUrl = await readFileAsDataUrl(uploadFile)
      contentBase64 = dataUrlToBase64(dataUrl)
      if (!contentBase64.trim()) throw new Error(t('chat.emptyAttachmentContent'))
    }
    if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
    const b64 = contentBase64
    const storageRelPath = await withRetries(
      async () =>
        await saveChatAttachment(
          {
            conversationId,
            attachmentId,
            fileName: row.fileName,
            contentBase64: b64
          },
          p => {
            if (signal.aborted) return
            updateComposerAttachment(attachmentId, {
              uploadProgress: p.percent,
              uploadState: 'uploading',
              uploadError: undefined
            })
          },
          { signal }
        ),
      {
        onRetry: (_err, nextAttempt) => {
          if (signal.aborted) return
          updateComposerAttachment(attachmentId, {
            uploadState: 'uploading',
            uploadProgress: 0,
            uploadError: t('chat.retryingUpload', { attempt: nextAttempt })
          })
        }
      }
    )
    if (signal.aborted) throw new Error(UPLOAD_ABORTED_MESSAGE)
    if (!isActiveAttachmentUpload(attachmentId, signal)) return
    updateComposerAttachment(attachmentId, {
      storageRelPath,
      uploadState: 'done',
      uploadProgress: 100,
      uploadError: undefined
    })
  } catch (err) {
    if (isUploadAbortedError(err)) {
      console.info('[composer] attachment upload cancelled', attachmentId)
    } else {
      console.error('[composer] attachment persist failed', err)
    }
    if (!composerAttachments.value.some(a => a.id === attachmentId)) return
    if (!isActiveAttachmentUpload(attachmentId, signal)) return
    updateComposerAttachment(attachmentId, {
      uploadState: 'error',
      uploadError: formatAttachmentPersistError(err)
    })
  } finally {
    endAttachmentUpload(attachmentId, signal)
  }
}

async function addNonVideoFileOptimistic(file: File) {
  const kind = mediaKindFromFile(file)
  const attachment: ComposerAttachment = {
    id: uid(),
    kind,
    mimeType: file.type || 'application/octet-stream',
    fileName: file.name,
    sizeBytes: file.size,
    uploadState: 'pending',
    uploadProgress: 0
  }
  composerAttachments.value.push(registerComposerAttachmentFile({ attachment, file }))
  void persistComposerAttachment(attachment.id, { file })
}

async function addAttachmentFile(file: File) {
  attachmentHint.value = null
  if (!isSupportedChatAttachmentFile(file)) {
    attachmentHint.value = t('chat.cannotAddAttachment', { name: file.name })
    console.warn('unsupported attachment', file.name, file.type)
    return
  }
  if (isEmptyImageAttachmentFile(file)) {
    attachmentHint.value = t('chat.emptyAttachmentContent')
    console.warn('empty image attachment', file.name, file.type)
    return
  }
  if (isVideoAttachmentFile(file)) {
    if (isTauriRuntime()) {
      attachmentHint.value = t('chat.videoViaPaperclip')
      return
    }
    await addVideoAttachment(file)
    return
  }
  if (rejectOversizedNonVideo(file.name, file.size)) return
  // Instant chip via object URL; persist in background (multipart on web).
  await addNonVideoFileOptimistic(file)
}

async function addAttachmentFromLocalPath(path: string) {
  attachmentHint.value = null
  const name = path.split(/[/\\]/).pop() || 'attachment'
  const normalizedPath = normalizeComposerDropPath(path)
  if (
    composerAttachments.value.some(
      a => a.localSourcePath && normalizeComposerDropPath(a.localSourcePath) === normalizedPath
    )
  ) {
    console.info('[composer] skip duplicate local attachment path', path)
    return
  }
  const mime = mimeTypeFromFileName(name)
  const fileLike = { name, type: mime, size: 0 }
  if (!isSupportedChatAttachmentFile(fileLike)) {
    attachmentHint.value = t('chat.cannotAddAttachment', { name })
    return
  }
  if (isVideoAttachmentFile(fileLike)) {
    const placeholder = new File([], name)
    await addVideoAttachment(placeholder, path)
    return
  }
  let sizeBytes = 0
  try {
    sizeBytes = await getLocalFileSize(path)
    if (rejectOversizedNonVideo(name, sizeBytes)) return
  } catch (err) {
    console.warn('[composer] getLocalFileSize failed', path, err)
  }
  const kind = mediaKindFromFile(fileLike)
  const attachmentId = uid()
  const pending: ComposerAttachment = {
    id: attachmentId,
    kind,
    mimeType: mime,
    fileName: name,
    sizeBytes,
    uploadState: 'pending',
    uploadProgress: 0,
    localSourcePath: path
  }
  // Raster preview via asset protocol — avoid loading the whole file as base64.
  let previewUrl: string | undefined
  if (kind === 'image') {
    previewUrl = (await videoPreviewUrlFromLocalPath(path)) ?? undefined
  }
  composerAttachments.value.push({
    ...pending,
    ...(previewUrl ? { previewUrl } : {})
  })
  try {
    await persistComposerAttachment(attachmentId, { sourcePath: path })
  } catch (err) {
    console.error('attachment from path failed', path, err)
    updateComposerAttachment(attachmentId, {
      uploadState: 'error',
      uploadError: formatAttachmentPersistError(err)
    })
  }
}

async function onAttachmentFiles(e: Event) {
  const input = e.target as HTMLInputElement
  const files = input.files ? Array.from(input.files) : []
  input.value = ''
  await Promise.all(
    files.map(async file => {
      try {
        await addAttachmentFile(file)
      } catch (err) {
        console.error('attachment add failed', err)
      }
    })
  )
}

async function resolveComposerVideoPreviewUrl(
  storageRelPath?: string,
  localSourcePath?: string
): Promise<string | undefined> {
  if (storageRelPath?.trim()) {
    const fromStorage = await videoPreviewUrlFromStorage(storageRelPath)
    if (fromStorage) return fromStorage
  }
  if (localSourcePath?.trim()) {
    const fromLocal = await videoPreviewUrlFromLocalPath(localSourcePath)
    if (fromLocal) return fromLocal
  }
  return undefined
}

async function addVideoAttachment(file: File, localPath?: string) {
  // 视频不再上传 OSS：附件只带本地路径，抽帧/理解由后端在环境内完成。
  const fileName = file.name?.trim() || localPath?.split(/[/\\]/).pop() || 'video.mp4'
  let sizeBytes = file.size
  if (sizeBytes <= 0 && localPath?.trim() && isTauriRuntime()) {
    try {
      sizeBytes = await getLocalFileSize(localPath)
    } catch (err) {
      console.warn('video attachment: stat local file failed', err)
    }
  }

  attachmentHint.value = null

  const uploadFile = file.size > 0 ? file : new File([], fileName)
  const needsUpload = !isTauriRuntime()
  const attachment: ComposerAttachment = {
    id: uid(),
    kind: 'video',
    mimeType: file.type || 'video/mp4',
    fileName,
    sizeBytes,
    uploadState: needsUpload ? 'pending' : 'done',
    uploadProgress: needsUpload ? 0 : 100,
    ...(localPath?.trim() ? { localSourcePath: localPath.trim() } : {})
  }
  const previewFromPath = await resolveComposerVideoPreviewUrl(undefined, localPath)
  const registered = registerComposerAttachmentFile({ attachment, file: uploadFile })
  composerAttachments.value.push({
    ...registered,
    ...(previewFromPath ? { previewUrl: previewFromPath } : {})
  })
  if (needsUpload) {
    void persistComposerAttachment(attachment.id, { file: uploadFile })
  }
}

function cancelComposerAttachmentUpload(attachmentId: string) {
  const row = composerAttachments.value.find(a => a.id === attachmentId)
  if (!row) return
  if (
    row.uploadState !== 'pending' &&
    row.uploadState !== 'compressing' &&
    row.uploadState !== 'uploading'
  ) {
    return
  }
  abortAttachmentUpload(attachmentId)
  updateComposerAttachment(attachmentId, {
    uploadState: 'error',
    uploadError: uploadAbortedMessage()
  })
  console.info('[composer] user cancelled attachment upload', attachmentId)
}

async function retryComposerAttachmentUpload(attachmentId: string) {
  const row = composerAttachments.value.find(a => a.id === attachmentId)
  if (!row || row.uploadState !== 'error') return
  const file = getComposerAttachmentFile(row) ?? undefined
  const contentBase64 = getComposerAttachmentContentBase64(row) ?? undefined
  const sourcePath = row.localSourcePath?.trim() || undefined
  if (!file && !contentBase64?.trim() && !sourcePath) {
    updateComposerAttachment(attachmentId, {
      uploadState: 'error',
      uploadError: t('chat.cannotRetryMissingFile')
    })
    console.warn('[composer] retry missing payload', attachmentId)
    return
  }
  console.info('[composer] user retry attachment upload', attachmentId)
  await persistComposerAttachment(attachmentId, { file, contentBase64, sourcePath })
}

function canAcceptComposerAttachments(): boolean {
  return !needsPlatformLogin.value && !tokenQuotaBlocked.value && hasAnyKey.value
}

function composerAttachmentBlockedHint(): string {
  if (needsPlatformLogin.value) {
    return platformAuth.loginHint('attachment')
  }
  if (tokenQuotaBlocked.value) return t('chat.cannotAttachBalance')
  if (!hasAnyKey.value) return t('chat.cannotAttachNoKey')
  return t('chat.cannotAttach')
}

/*
 * Composer file drag-and-drop (Web + Tauri)
 *
 * Two mutually exclusive paths — do not merge into one handler:
 *
 * - Web: HTML5 `@drop` on `composerDropZoneRef` (below in template). Uses `File` API.
 * - Desktop (Tauri): shared `acquireComposerTauriDragDrop` (`lib/composerTauriDragDrop.ts`).
 *   Tauri intercepts OS file drags; HTML5 `drop` does NOT fire for Finder/Explorer files.
 *   Payload gives filesystem paths (`ingestDroppedPaths`), not bytes.
 *   Listener is module-singleton (not per Composer mount) + short-window path dedupe —
 *   remount races / duplicate native events previously added the same file multiple times
 *   into the shared `composerAttachments` store.
 *
 * Common regressions (see docs/zh-CN/contributing/web-media-and-desktop-snapshot.md):
 * - Setting `dragDropEnabled: false` in tauri.conf.json — breaks native drops on macOS;
 *   HTML5 fallback is unreliable in Tauri WebView. Keep default `true`.
 * - DOMRect / `getBoundingClientRect` hit tests on `event.payload.position` — coords are
 *   window-outer relative; frameless + macOS overlay title bar ≠ viewport (tauri#10744).
 *   Accept window-level drops instead of coordinate targeting.
 * - Registering `onDragDropEvent` inside each Composer instance — leaks / multiplies drops.
 * - Removing `if (isTauriRuntime()) return` from HTML5 handlers — dead on desktop but documents
 *   intent; do not wire desktop file intake only through `@drop`.
 * - Calling `webview.scaleFactor()` — not on Webview type; use `getCurrentWindow().scaleFactor()`
 *   if physical→logical conversion is ever needed again.
 * - Changing `canAcceptComposerAttachments` without UI hint — blocked drops look like "no response".
 */

function isLikelyFileDrag(dt: DataTransfer | null | undefined): boolean {
  if (!dt) return false
  if (dt.files?.length) return true
  const types = Array.from(dt.types || [])
  if (types.includes('Files')) return true
  if (types.some(t => /file|url|uri-list/i.test(t))) return true
  return Array.from(dt.items || []).some(item => item.kind === 'file')
}

async function ingestDroppedPaths(paths: string[]) {
  // Desktop native drop only — paths from Tauri, not from HTML5 `dataTransfer`.
  if (!paths.length) return
  if (!canAcceptComposerAttachments()) {
    attachmentHint.value = composerAttachmentBlockedHint()
    return
  }
  attachmentHint.value = null
  await Promise.all(
    paths.map(async path => {
      try {
        await addAttachmentFromLocalPath(path)
      } catch (err) {
        console.error('drop attachment from path failed', path, err)
        attachmentHint.value = t('chat.cannotReadFile', { path })
      }
    })
  )
  nextTick(() => textareaRef.value?.focus())
}

async function ingestDroppedFiles(files: File[]) {
  if (!files.length) return
  if (!canAcceptComposerAttachments()) {
    attachmentHint.value = composerAttachmentBlockedHint()
    return
  }
  attachmentHint.value = null
  await Promise.all(
    files.map(async file => {
      try {
        await addDroppedAttachmentFile(file)
      } catch (err) {
        console.error('drop attachment failed', err)
      }
    })
  )
  nextTick(() => textareaRef.value?.focus())
}

function droppedFileLocalPath(file: File): string | undefined {
  const path = (file as File & { path?: string }).path?.trim()
  return path || undefined
}

async function addDroppedAttachmentFile(file: File) {
  if (isTauriRuntime()) {
    const localPath = droppedFileLocalPath(file)
    if (localPath) {
      try {
        await addAttachmentFromLocalPath(localPath)
        return
      } catch (err) {
        console.warn('dropped file path attach failed, falling back to file read', localPath, err)
      }
    }
  }
  await addAttachmentFile(file)
}

function onComposerDragEnter(e: DragEvent) {
  // Web only — see block comment above; Tauri uses `onDragDropEvent`.
  if (isTauriRuntime()) return
  if (!isLikelyFileDrag(e.dataTransfer)) return
  e.preventDefault()
  e.stopPropagation()
  if (canAcceptComposerAttachments()) {
    composerDragDepth.value += 1
  }
}

function onComposerDragOver(e: DragEvent) {
  if (isTauriRuntime()) return
  if (!isLikelyFileDrag(e.dataTransfer)) return
  e.preventDefault()
  e.stopPropagation()
  if (!canAcceptComposerAttachments()) {
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'none'
    return
  }
  if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy'
}

function onComposerDragLeave(e: DragEvent) {
  if (isTauriRuntime()) return
  const el = e.currentTarget as HTMLElement
  const related = e.relatedTarget as Node | null
  if (related && el.contains(related)) return
  composerDragDepth.value = Math.max(0, composerDragDepth.value - 1)
}

async function onComposerDrop(e: DragEvent) {
  if (isTauriRuntime()) return
  composerDragDepth.value = 0
  e.preventDefault()
  e.stopPropagation()
  const files = e.dataTransfer?.files
  if (!files?.length) return
  if (!canAcceptComposerAttachments()) {
    attachmentHint.value = composerAttachmentBlockedHint()
    return
  }
  await ingestDroppedFiles(Array.from(files))
}

async function setupTauriComposerDragDrop() {
  // Shared window listener — see lib/composerTauriDragDrop.ts (do not re-register per instance).
  releaseTauriDragDrop?.()
  releaseTauriDragDrop = null
  const release = await acquireComposerTauriDragDrop({
    onHover: active => {
      composerDragDepth.value = active && canAcceptComposerAttachments() ? 1 : 0
    },
    onDrop: async paths => {
      if (!canAcceptComposerAttachments()) {
        attachmentHint.value = composerAttachmentBlockedHint()
        console.warn('[composer-drag-drop] drop blocked:', composerAttachmentBlockedHint())
        return
      }
      await ingestDroppedPaths(paths)
    }
  })
  if (!composerDragDropMounted) {
    release()
    return
  }
  releaseTauriDragDrop = release
}

function removePendingAttachment(id: string) {
  abortAttachmentUpload(id)
  videoCompressByAttachmentId.delete(id)
  const row = composerAttachments.value.find(a => a.id === id)
  if (row?.previewUrl?.startsWith('blob:')) URL.revokeObjectURL(row.previewUrl)
  composerAttachments.value = composerAttachments.value.filter(a => a.id !== id)
  releaseComposerAttachment(id)
}

async function openAttachmentPicker() {
  if (!canAcceptComposerAttachments()) {
    attachmentHint.value = composerAttachmentBlockedHint()
    return
  }
  if (isTauriRuntime()) {
    try {
      const { open } = await import('@tauri-apps/plugin-dialog')
      const selected = await open({ multiple: true })
      if (!selected) return
      const paths = typeof selected === 'string' ? [selected] : selected
      for (const path of paths) {
        try {
          await addAttachmentFromLocalPath(path)
        } catch (err) {
          console.error('attachment from path failed', path, err)
          attachmentHint.value = t('chat.cannotReadFile', { path })
        }
      }
      return
    } catch (e) {
      console.warn('tauri file dialog failed, falling back to input', e)
    }
  }
  fileInputRef.value?.click()
}

async function onPasteAttachments(e: ClipboardEvent) {
  const items = e.clipboardData?.items
  if (!items?.length) return
  const { files, sawEmptyImage } = collectPastedImageFiles(items)
  if (!files.length) {
    if (sawEmptyImage) {
      console.warn('paste image has no bytes')
      e.preventDefault()
      attachmentHint.value = t('chat.emptyPastedImage')
    }
    return
  }
  if (!canAcceptComposerAttachments()) {
    e.preventDefault()
    attachmentHint.value = composerAttachmentBlockedHint()
    return
  }
  e.preventDefault()
  await Promise.all(
    files.map(async file => {
      try {
        await addAttachmentFile(file)
      } catch (err) {
        console.error('paste attachment failed', err)
      }
    })
  )
}

/**
 * 取出并清掉输入框里的技能 chip；引用随本条用户消息展示，
 * 后端在本回合开始时一次性消费，下一轮不再带。
 */
function consumeSummonSkillSelectionForSend(): string[] {
  const ids = [...summonSkillIds.value]
  if (ids.length === 0) return ids
  summonSkillIds.value = []
  summonsDirty.value = false
  summonsSavedConversationId.value = chat.current?.id?.trim() ?? null
  return ids
}

function dispatchSend(textValue: string) {
  const attachments = cloneComposerAttachmentsForSend(composerAttachments.value)
  const skillIds = consumeSummonSkillSelectionForSend()
  chat.clearActiveComposer()
  chat.sendUserMessage(textValue, attachments, skillIds)
}

async function sendWithOptionalComputerScreenPick() {
  const conv = chat.current || chat.newConversation()
  const v = composerText.value
  if (!v.trim() && composerAttachments.value.length === 0) return

  await ensureSummonsSavedForSend()

  if (showComputerMonitorPicker.value && isMacDesktop.value) {
    try {
      const perms = await getMacosComputerPermissions()
      if (!macosComputerPermissionsAllowSend(perms)) {
        pendingSendText.value = v
        showPermissionsModal.value = true
        return
      }
    } catch (e: unknown) {
      pendingSendText.value = v
      showPermissionsModal.value = true
      return
    }
  }

  if (showComputerMonitorPicker.value) {
    try {
      screenPickerError.value = null
      screenPickerLoading.value = true
      const monitors = await listComputerMonitors()
      screenPickerMonitors.value = monitors
      screenPickerLoading.value = false

      if (computerAutoSwitchMonitor.value) {
        conv.computerMonitorId = resolveSendMonitorId(
          conv.computerMonitorId,
          monitors,
          true
        )
        await setComputerConversationMonitor(conv.id, conv.computerMonitorId || null)
      } else if (!conv.computerMonitorId) {
        if (monitors.length > 1) {
          pendingSendText.value = v
          showScreenPicker.value = true
          return
        }
        if (monitors.length === 1) {
          conv.computerMonitorId = monitors[0].id
        }
        await setComputerConversationMonitor(conv.id, conv.computerMonitorId || null)
      } else {
        await setComputerConversationMonitor(conv.id, conv.computerMonitorId)
      }
    } catch (e: any) {
      screenPickerLoading.value = false
      screenPickerError.value = String(e?.message || e)
      pendingSendText.value = v
      showScreenPicker.value = true
      return
    }
  }

  dispatchSend(v)
  nextTick(() => autoResize())
}

async function onPermissionsReady() {
  const subReq = pendingSubagentMonitorPick.value
  if (subReq) {
    pendingSubagentMonitorPick.value = null
    void beginSubagentMonitorPickFlow(subReq)
    return
  }
  const v = pendingSendText.value
  if (!v) return
  pendingSendText.value = null
  composerText.value = v
  send()
}

async function confirmSubagentMonitorPick(
  req: ComputerMonitorPickRequest,
  conv: { id: string; computerMonitorId?: string },
  monitorId: string
) {
  conv.computerMonitorId = monitorId
  await setComputerConversationMonitor(conv.id, monitorId)
  await confirmComputerMonitorPick(req.conversationId)
  chat.clearComputerMonitorPickRequest()
}

async function beginSubagentMonitorPickFlow(req: ComputerMonitorPickRequest) {
  const conv = chat.conversations.find(c => c.id === req.conversationId) ?? chat.current
  if (!conv) {
    chat.clearComputerMonitorPickRequest()
    return
  }

  if (isMacDesktop.value) {
    try {
      const perms = await getMacosComputerPermissions()
      if (!macosComputerPermissionsAllowSend(perms)) {
        pendingSubagentMonitorPick.value = req
        showPermissionsModal.value = true
        return
      }
    } catch {
      pendingSubagentMonitorPick.value = req
      showPermissionsModal.value = true
      return
    }
  }

  try {
    // Same rule as the lead send path: keep the stored display while it is
    // still connected, only fall back to primary when there is nothing to reuse.
    const resolved = resolveSendMonitorId(
      conv.computerMonitorId,
      req.monitors,
      computerAutoSwitchMonitor.value
    )
    if (resolved) {
      await confirmSubagentMonitorPick(req, conv, resolved)
      return
    }
    if (req.monitors.length === 1) {
      await confirmSubagentMonitorPick(req, conv, req.monitors[0].id)
      return
    } else if (req.monitors.length > 1) {
      screenPickerError.value = null
      screenPickerLoading.value = false
      screenPickerMonitors.value = req.monitors
      subagentPickPending.value = req
      showScreenPicker.value = true
      return
    }
    throw new Error(t('chat.noMonitors'))
  } catch (e: unknown) {
    screenPickerError.value = String((e as { message?: string })?.message || e)
    screenPickerMonitors.value = req.monitors
    subagentPickPending.value = req
    showScreenPicker.value = true
  }
}

watch(
  () => chat.computerMonitorPickRequest,
  req => {
    if (req) void beginSubagentMonitorPickFlow(req)
  }
)

watch(showScreenPicker, (open, wasOpen) => {
  if (open || !wasOpen) return
  const req = subagentPickPending.value
  if (!req) return
  if (subagentPickResolved.value) {
    subagentPickResolved.value = false
    subagentPickPending.value = null
    return
  }
  subagentPickPending.value = null
  chat.clearComputerMonitorPickRequest()
  void cancelComputerMonitorPick(req.conversationId)
})

async function onPickScreen(monitorId: string) {
  const subReq = subagentPickPending.value
  const conv = subReq
    ? (chat.conversations.find(c => c.id === subReq.conversationId) ?? chat.current)
    : (chat.current || chat.newConversation())
  if (!conv) return
  conv.computerMonitorId = monitorId
  try {
    await setComputerConversationMonitor(conv.id, monitorId)
  } catch (e) {
    screenPickerError.value = String((e as { message?: string })?.message || e)
    return
  }
  if (subReq) {
    try {
      await confirmComputerMonitorPick(subReq.conversationId)
    } catch (e) {
      screenPickerError.value = String((e as { message?: string })?.message || e)
      return
    }
    subagentPickResolved.value = true
    showScreenPicker.value = false
    chat.clearComputerMonitorPickRequest()
    return
  }
  showScreenPicker.value = false
  const v = pendingSendText.value
  pendingSendText.value = null
  if (!v) return
  dispatchSend(v)
  nextTick(() => autoResize())
}

function onCompositionEnd() {
  if (renderPerfEnabled()) markPerfInput('compositionend', readComposerInputPerfSample)
  setTimeout(() => {
    composing.value = false
    autoResize()
  }, 50)
}

function selectWorkerAgent(agent: AgentDef) {
  chat.setConversationAgent(agent.id)
  showAgentPicker.value = false
  // 手动切换执行智能体：清掉专家召唤（显式选的技能 chip 保留）。
  if (summonExpertId.value) removeSummonExpert()
}

let composerResizeRaf: number | null = null
let textareaResizeObserver: ResizeObserver | null = null
let textareaBoxObserver: ResizeObserver | null = null
/**
 * In-flow height of `.composer-textarea-slot`. The textarea is out of flow, so
 * this is the only number that can change the composer’s box and therefore the
 * transcript viewport. It stays at the minimum until a measurement says the
 * text actually needs more.
 */
function composerTextareaMinHeightPx(): number {
  const desktop =
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(min-width: 768px)').matches
  return desktop
    ? COMPOSER_TEXTAREA_MIN_HEIGHT_PX
    : COMPOSER_TEXTAREA_MOBILE_MIN_HEIGHT_PX
}

const composerSlotHeightPx = ref(composerTextareaMinHeightPx())
let warnedIgnoredSlotHeight = false

function publishComposerSlotHeight(height: number): void {
  const next = Math.round(height)
  // 0 is the box before the first layout, not a bad measurement.
  if (!Number.isFinite(next) || next <= 0) return
  if (next < composerTextareaMinHeightPx()) {
    if (!warnedIgnoredSlotHeight) {
      warnedIgnoredSlotHeight = true
      console.warn('[composer] textarea slot height ignored', height)
    }
    return
  }
  if (next === composerSlotHeightPx.value) return
  composerSlotHeightPx.value = next
}

/** Border-box height from a resize observation, without a second layout read when the entry already has it. */
function observedTextareaBlockSize(entry: ResizeObserverEntry): number {
  const block = entry.borderBoxSize?.[0]?.blockSize
  if (typeof block === 'number' && Number.isFinite(block) && block > 0) return block
  // The textarea lives in the frame document, so it is not this window's HTMLElement.
  const target = entry.target as HTMLElement
  if (typeof target.offsetHeight === 'number' && target.offsetHeight > 0) return target.offsetHeight
  return 0
}
/** Inline style values the fallback auto-grow has written on the textarea. */
let composerTextareaResize = createComposerTextareaResizeState()
/**
 * Hidden mirror that measures content height without touching the textarea
 * (see `composerTextareaMirror`). Created on the first fallback pass, so
 * engines with native `field-sizing` never pay for it.
 */
let composerTextareaMirror: ComposerTextareaMirror | null = null

/**
 * Input-latency sample for the render-perf probe, read by `markPerfInput` at
 * settle time (the next frame), never at the event: `scrollHeight` forces
 * layout and the HUD is the only consumer. Length only — never the draft text.
 */
function readComposerInputPerfSample(): PerfInputSample | null {
  const el = textareaRef.value
  if (!el) return null
  const text = composerText.value
  // Length only. `scrollHeight` / `clientHeight` force layout of the transcript
  // on the frame that is already late (~1s on a long conversation), so the
  // probe would add a second stall and blame it on `composerResize`.
  return {
    textLength: text.length,
    scrollHeight: 0,
    clientHeight: 0,
    hasNewline: text.includes('\n'),
    composing: composing.value
  }
}

/** `beforeinput` has no behavior of its own here — only the latency probe. */
function onComposerBeforeInput() {
  if (renderPerfEnabled()) markPerfInput('beforeinput', readComposerInputPerfSample)
}

function onCompositionStart() {
  composing.value = true
  if (renderPerfEnabled()) markPerfInput('compositionstart', readComposerInputPerfSample)
}

/**
 * Textarea `@input` handler. It is a named function rather than an inline
 * `autoResize()` call so the render-perf HUD can mark the whole keystroke pass:
 * `composerInput` covers the synchronous part of the handler (up to and including
 * the `autoResize()` call), and the frame it schedules is marked `composerResize`
 * inside `autoResize` itself. Both markers are dev-only; while the HUD is off this
 * is one boolean read and the call.
 */
function onComposerInput() {
  const el = textareaRef.value
  if (el && composerText.value !== el.value) composerText.value = el.value
  const perf = renderPerfEnabled()
  const startedAt = perf ? performance.now() : 0
  if (perf) {
    markPerfInput('input', readComposerInputPerfSample)
    beginPerfActivity(PERF_ACTIVITY_COMPOSER_INPUT)
  }
  try {
    autoResize()
    refreshSlashTrigger()
  } finally {
    if (perf) {
      endPerfActivity(PERF_ACTIVITY_COMPOSER_INPUT)
      record(PERF_MS_COMPOSER_INPUT, performance.now() - startedAt)
    }
  }
}

function onComposerCursorMove(event: Event) {
  const key = (event as KeyboardEvent).key
  if (key === 'Escape' || key === 'Enter' || key === 'Tab') return
  if (composing.value) return
  refreshSlashTrigger()
}

/**
 * Grow/shrink the textarea with content up to COMPOSER_TEXTAREA_MAX_HEIGHT_PX.
 *
 * Important: on `md:flex-col`, do not use `flex-1` on the textarea — `flex: 1 1 0%`
 * makes the flex algorithm ignore the JS `height` on the main axis, so the box
 * never appears to grow. Use `md:flex-none` (see template).
 *
 * `force` bypasses the unchanged-text fast path (used when the textarea width
 * changes and soft-wraps may have appeared). A newline-free value is still
 * measured: a long run wraps without a newline.
 *
 * The measure/write decisions live in `lib/composerTextareaResize` (unit-tested);
 * every style write there is guarded so a keystroke that leaves the height
 * unchanged never marks the textarea style-dirty.
 *
 * The frame body is wrapped in the `composerResize` marker (dev-only, a no-op
 * while the HUD is off) — the pass that measures the textarea is the one that can
 * force layout mid-stream, so a frame gap it causes must name it instead of
 * reading `@ idle`.
 */
function autoResize(force = false) {
  if (composerResizeRaf != null) cancelAnimationFrame(composerResizeRaf)
  composerResizeRaf = requestAnimationFrame(() => {
    composerResizeRaf = null
    const el = textareaRef.value
    if (!el) return
    const perf = renderPerfEnabled()
    const startedAt = perf ? performance.now() : 0
    if (perf) beginPerfActivity(PERF_ACTIVITY_COMPOSER_RESIZE)
    try {
      resizeTextareaForContent(el, force)
    } finally {
      if (perf) {
        endPerfActivity(PERF_ACTIVITY_COMPOSER_RESIZE)
        record(PERF_MS_COMPOSER_RESIZE, performance.now() - startedAt)
      }
    }
  })
}

/** The measure/write pass of one `autoResize` frame (see `autoResize`). */
function resizeTextareaForContent(el: HTMLTextAreaElement, force: boolean) {
  const max = COMPOSER_TEXTAREA_MAX_HEIGHT_PX
  const min = composerTextareaMinHeightPx()

  // Native path (Chromium / recent WebKit): let the engine size to content.
  // CSS already declares field-sizing: content (globals.css), so only apply
  // the inline styles once. Rewriting identical styles on EVERY keystroke
  // marks the textarea style-dirty and forces a layout pass, which can flush
  // pending virtualizer row measurements mid-stream → visible list jump.
  if (typeof CSS !== 'undefined' && CSS.supports?.('field-sizing', 'content')) {
    if (
      el.dataset.fieldSizingApplied !== '1' ||
      el.dataset.fieldSizingMin !== String(min)
    ) {
      el.style.setProperty('field-sizing', 'content')
      el.style.height = 'auto'
      el.style.minHeight = `${min}px`
      el.style.maxHeight = `${max}px`
      el.style.overflowY = 'auto'
      el.dataset.fieldSizingApplied = '1'
      el.dataset.fieldSizingMin = String(min)
    }
    return
  }

  // Only clear the native inline styles if this element ever got them — the
  // fallback path runs on every keystroke and must not write styles it does
  // not need to change.
  if (el.dataset.fieldSizingApplied === '1') {
    el.style.setProperty('field-sizing', '')
    delete el.dataset.fieldSizingApplied
  }
  composerTextareaResize = resizeComposerTextarea(el, composerTextareaResize, {
    force,
    min,
    // Measure the content in the hidden mirror instead of the destructive
    // shrink probe: a delete that leaves the height unchanged then writes no
    // style at all (and no style write means no style recalc + no second layout
    // of the composer → pane → transcript chain).
    measureContentHeight: (value) => {
      composerTextareaMirror ??= createComposerTextareaMirror(el)
      return composerTextareaMirror.measure(value, force)
    }
  })
  // The textarea is out of flow. Only this write can resize the composer, and
  // only when the measured height changed — an empty draft that stays at the
  // minimum must not touch it.
  publishComposerSlotHeight(composerTextareaResize.height)
}

function setupTextareaResizeObserver() {
  textareaResizeObserver?.disconnect()
  textareaResizeObserver = null
  const el = textareaRef.value
  if (!el) return
  const view = el.ownerDocument?.defaultView
  if (!view || typeof view.ResizeObserver !== 'function') {
    console.warn('[composer] ResizeObserver missing; textarea width will not remeasure')
    return
  }
  let lastWidth = el.clientWidth
  textareaResizeObserver = new view.ResizeObserver(() => {
    const node = textareaRef.value
    if (!node) return
    if (node.clientWidth === lastWidth) return
    lastWidth = node.clientWidth
    // Sidebar collapse / window resize changes wrap → re-measure height.
    // force: the text is unchanged, so the "already measured" path would skip
    // a width change that introduces soft wraps.
    autoResize(true)
  })
  textareaResizeObserver.observe(el)
}

/**
 * Engines with `field-sizing: content` size the textarea themselves and never
 * go through `publishComposerSlotHeight`. Mirror that used height onto the
 * slot so the in-flow box still grows. A keystroke that does not change the
 * border box does not write.
 */
function setupTextareaBoxObserver() {
  textareaBoxObserver?.disconnect()
  textareaBoxObserver = null
  const el = textareaRef.value
  if (!el) {
    console.warn('[composer] textarea missing; slot height observer not attached')
    return
  }
  const view = el.ownerDocument?.defaultView
  if (!view || typeof view.ResizeObserver !== 'function') {
    console.warn('[composer] ResizeObserver missing; textarea slot will not track native field-sizing')
    return
  }
  textareaBoxObserver = new view.ResizeObserver(entries => {
    const entry = entries[0]
    if (!entry) return
    publishComposerSlotHeight(observedTextareaBlockSize(entry))
  })
  textareaBoxObserver.observe(el)
  console.info('[composer] textarea slot tracks control height')
}

function handleClickOutside(e: MouseEvent) {
  const target = e.target as HTMLElement
  if (showAgentPicker.value && agentBtnRef.value && agentPickerRef.value) {
    if (!agentBtnRef.value.contains(target) && !agentPickerRef.value.contains(target)) {
      showAgentPicker.value = false
    }
  }
  if (modePickerOpen.value && modePickerButtonRef.value && modePickerRef.value) {
    if (
      !modePickerButtonRef.value.contains(target) &&
      !modePickerRef.value.contains(target)
    ) {
      modePickerOpen.value = false
    }
  }
  if (
    slashTrigger.value &&
    composerDropZoneRef.value &&
    !composerDropZoneRef.value.contains(target)
  ) {
    closeSlashMenu()
  }
  const inComposerInput =
    target === textareaFrameRef.value || textareaFrameRef.value?.contains(target)
  if (
    showAddMenu.value &&
    !target.closest?.('[data-composer-add-root]') &&
    !inComposerInput
  ) {
    showAddMenu.value = false
  }
}

function handleDocumentKeydown(e: KeyboardEvent) {
  if (e.key !== 'Escape') return
  if (showAddMenu.value) {
    e.preventDefault()
    showAddMenu.value = false
  }
  if (modePickerOpen.value) {
    e.preventDefault()
    modePickerOpen.value = false
  }
  if (slashTrigger.value) closeSlashMenu()
}

let textareaFrameReady = false
let textareaFrameWriting = false
let textareaFramePaint: { disconnect(): void } | null = null
const textareaFrameListeners: Array<{ target: EventTarget; type: string; handler: EventListener }> = []
let loggedTextareaFrame = false

function listenOnTextareaFrame(target: EventTarget, type: string, handler: EventListener) {
  target.addEventListener(type, handler)
  textareaFrameListeners.push({ target, type, handler })
}

function clearTextareaFrameListeners() {
  for (const row of textareaFrameListeners) {
    row.target.removeEventListener(row.type, row.handler)
  }
  textareaFrameListeners.length = 0
}

/** Placeholder, disabled, and store-owned text. Does not emit input. */
function syncTextareaFrameChrome() {
  const el = textareaRef.value
  if (!el) return
  el.placeholder = composerPlaceholder.value
  el.disabled = needsPlatformLogin.value || tokenQuotaBlocked.value
  if (el.value !== composerText.value) el.value = composerText.value
}

function onFramePaste(event: Event) {
  void onPasteAttachments(event as ClipboardEvent)
}

function onFrameDragEnter(event: Event) {
  onComposerDragEnter(event as DragEvent)
}

function onFrameDragOver(event: Event) {
  onComposerDragOver(event as DragEvent)
}

function onFrameDrop(event: Event) {
  void onComposerDrop(event as DragEvent)
}

function onFramePointerDown() {
  showAgentPicker.value = false
  modePickerOpen.value = false
  // Keep the add menu open while the user types in the composer: the menu
  // reuses the composer text as its search query.
}

/** Leaving the frame document clears the web drop highlight. Desktop drops do not use this path. */
function onFrameDragLeave(event: Event) {
  if (isTauriRuntime()) return
  if ((event as DragEvent).relatedTarget) return
  composerDragDepth.value = Math.max(0, composerDragDepth.value - 1)
}

function watchTextareaFramePaint() {
  textareaFramePaint?.disconnect()
  const apply = () => {
    const live = textareaFrameRef.value?.contentDocument
    if (!live) {
      console.warn('[composer] textarea frame document gone before paint')
      return
    }
    applyComposerTextareaFramePaint(live, readComposerTextareaFramePaint())
  }
  apply()
  const classObserver = new MutationObserver(apply)
  classObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['class']
  })
  const media = window.matchMedia('(min-width: 768px)')
  const onMediaChange = () => {
    apply()
    autoResize(true)
  }
  media.addEventListener('change', onMediaChange)
  textareaFramePaint = {
    disconnect() {
      classObserver.disconnect()
      media.removeEventListener('change', onMediaChange)
    }
  }
}

/**
 * Write the textarea into the frame and attach the parent handlers.
 *
 * `document.close()` fires `load` again. `textareaFrameWriting` ignores that
 * re-entry so the document is not rewritten out from under the caret.
 */
function openComposerTextareaFrame() {
  if (textareaFrameWriting || textareaFrameReady) return
  const frame = textareaFrameRef.value
  const doc = frame?.contentDocument
  if (!frame || !doc) {
    console.warn('[composer] textarea frame has no document')
    return
  }
  textareaFrameWriting = true
  try {
    doc.open()
    doc.write(composerTextareaFrameHtml())
    doc.close()
  } finally {
    textareaFrameWriting = false
  }
  const live = frame.contentDocument
  const textarea = live?.querySelector('textarea.composer-textarea')
  if (!live || !textarea || textarea.tagName !== 'TEXTAREA') {
    console.warn('[composer] textarea frame did not create a textarea')
    return
  }
  textareaFrameReady = true
  textareaRef.value = textarea as HTMLTextAreaElement
  const el = textareaRef.value
  syncTextareaFrameChrome()
  listenOnTextareaFrame(el, 'keydown', onKeydown as EventListener)
  listenOnTextareaFrame(el, 'beforeinput', onComposerBeforeInput as EventListener)
  listenOnTextareaFrame(el, 'input', onComposerInput as EventListener)
  listenOnTextareaFrame(el, 'paste', onFramePaste)
  listenOnTextareaFrame(el, 'compositionstart', onCompositionStart as EventListener)
  listenOnTextareaFrame(el, 'compositionend', onCompositionEnd as EventListener)
  listenOnTextareaFrame(el, 'pointerdown', onFramePointerDown)
  listenOnTextareaFrame(el, 'keyup', onComposerCursorMove)
  listenOnTextareaFrame(el, 'click', onComposerCursorMove)
  const frameDoc = el.ownerDocument
  listenOnTextareaFrame(frameDoc, 'dragenter', onFrameDragEnter)
  listenOnTextareaFrame(frameDoc, 'dragover', onFrameDragOver)
  listenOnTextareaFrame(frameDoc, 'dragleave', onFrameDragLeave)
  listenOnTextareaFrame(frameDoc, 'drop', onFrameDrop)
  watchTextareaFramePaint()
  autoResize()
  setupTextareaResizeObserver()
  setupTextareaBoxObserver()
  if (!loggedTextareaFrame) {
    loggedTextareaFrame = true
    console.info('[composer] textarea lives in its own document')
  }
}

watch(composerPrefill, (draft) => {
  if (!draft?.trim()) return
  composerText.value = draft
  chat.consumeComposerPrefill()
  nextTick(() => {
    autoResize()
    textareaRef.value?.focus()
  })
}, { immediate: true })

// Draft restore / clear from the store does not always emit textarea input.
watch(composerText, (value) => {
  const el = textareaRef.value
  if (el && el.value !== value) {
    el.value = value
    closeSlashMenu()
  }
  nextTick(autoResize)
})

watch([composerPlaceholder, needsPlatformLogin, tokenQuotaBlocked], () => {
  syncTextareaFrameChrome()
})

onMounted(() => {
  composerDragDropMounted = true
  nextTick(() => {
    openComposerTextareaFrame()
  })
  document.addEventListener('click', handleClickOutside)
  document.addEventListener('keydown', handleDocumentKeydown)
  void setupTauriComposerDragDrop() // no-op on Web; required on desktop — see drag-and-drop comment block
})

onUnmounted(() => {
  composerDragDropMounted = false
  if (composerResizeRaf != null) cancelAnimationFrame(composerResizeRaf)
  clearTextareaFrameListeners()
  textareaFramePaint?.disconnect()
  textareaFramePaint = null
  textareaFrameReady = false
  textareaRef.value = null
  textareaResizeObserver?.disconnect()
  textareaResizeObserver = null
  textareaBoxObserver?.disconnect()
  textareaBoxObserver = null
  composerTextareaMirror?.dispose()
  composerTextareaMirror = null
  document.removeEventListener('click', handleClickOutside)
  document.removeEventListener('keydown', handleDocumentKeydown)
  releaseTauriDragDrop?.()
  releaseTauriDragDrop = null
})
</script>

<template>
  <MacosComputerPermissionsModal
    v-if="isMacDesktop"
    v-model:open="showPermissionsModal"
    @ready="onPermissionsReady"
  />

  <ComputerScreenPickerModal
    v-model:open="showScreenPicker"
    :monitors="screenPickerMonitors"
    :loading="screenPickerLoading"
    :error="screenPickerError"
    @pick="onPickScreen"
  />

  <div
    :class="props.placement === 'inline'
      ? 'composer-dock w-full'
      : 'composer-dock chat-shell shell-chat shrink-0 pt-2 pb-5'"
  >
    <div :class="props.placement === 'inline' ? 'w-full' : 'chat-column'">
      <div v-if="showLoginBanner" class="mb-2 flex w-fit max-w-full flex-col gap-1.5">
        <div
          class="inline-flex max-w-full flex-wrap items-center gap-3 rounded-xl border border-accent/20 bg-accent-muted/40 px-3.5 py-2.5"
        >
          <p class="shrink-0 text-xs leading-snug text-foreground">
            {{ platformAuth.error || t('chat.notLoggedInContinue') }}
          </p>
          <PlatformLoginActions
            variant="compact"
            :loading="platformAuth.loading"
            :error="null"
            @login="onPlatformLogin"
            @cancel="onPlatformLoginCancel"
            @local-success="onLocalLoginSuccess"
          />
        </div>
      </div>

      <div
        v-else-if="tokenQuotaBlocked && !platformAuth.isStandalone"
        class="mb-2 flex w-fit max-w-full flex-col gap-1.5"
      >
        <div
          class="inline-flex max-w-full flex-wrap items-center gap-3 rounded-xl border border-danger/30 bg-danger/10 px-3.5 py-2.5"
        >
          <p class="shrink-0 text-xs leading-snug text-foreground">
            {{ t('chat.balanceExhaustedContinue') }}
          </p>
          <button
            type="button"
            class="shrink-0 rounded-lg bg-accent px-2.5 py-1 text-xs font-medium text-accent-foreground hover:opacity-90 cursor-pointer"
            @click="onOpenBilling"
          >
            {{ t('chat.goRecharge') }}
          </button>
        </div>
      </div>

      <!-- Pending ask_user question: same stack as the job / queue bars, above the input box. -->
      <AskUserBanner />

      <BackgroundJobsPanel
        v-if="chat.current?.id"
        :conversation-id="chat.current.id"
      />

      <OutboundQueuePanel
        v-if="chat.current?.id"
        :conversation-id="chat.current.id"
        :items="outboundQueueList"
      />

      <!-- Web: HTML5 file drop on this zone. Desktop: drag highlight only; file intake is setupTauriComposerDragDrop. -->
      <div
        ref="composerDropZoneRef"
        class="composer-shell relative rounded-2xl overflow-visible px-2 transition-colors"
        :class="isComposerDragOver ? 'border-accent/50 bg-accent-muted/15' : ''"
        @dragenter.capture="onComposerDragEnter"
        @dragover.capture="onComposerDragOver"
        @dragleave.capture="onComposerDragLeave"
        @drop.capture="onComposerDrop"
      >
        <input
          ref="fileInputRef"
          type="file"
          class="hidden"
          multiple
          :accept="CHAT_ATTACHMENT_ACCEPT"
          @change="onAttachmentFiles"
        />
        <div
          v-if="slashTrigger"
          class="composer-dropdown composer-dropdown--up composer-slash-menu flex flex-col"
          role="listbox"
          :aria-label="t('chat.slashSkills')"
        >
          <div class="px-2 py-1.5 border-b border-border">
            <div class="text-[11px] text-muted font-medium whitespace-nowrap">{{ t('chat.slashSkills') }}</div>
          </div>
          <div class="p-1 space-y-0.5 max-h-60 overflow-y-auto">
            <button
              v-for="(s, idx) in slashMenuSkills"
              :key="s.id"
              type="button"
              class="composer-dropdown-item composer-dropdown-item--compact cursor-pointer"
              :class="idx === slashActiveIndex ? 'composer-dropdown-item-active' : ''"
              role="option"
              :aria-selected="idx === slashActiveIndex"
              @mouseenter="slashActiveIndex = idx"
              @mousedown.prevent
              @click="applySlashSkill(s)"
            >
              <img
                v-if="slashSkillAvatar(s)"
                :src="slashSkillAvatar(s)!"
                alt=""
                class="h-5 w-5 shrink-0 rounded-full object-cover"
                draggable="false"
                @error="onSlashAvatarError(s.id)"
              />
              <span
                v-else
                class="flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-[10px] font-semibold"
                :style="slashSkillAvatarStyle(s)"
                aria-hidden="true"
              >
                {{ slashSkillInitial(s) }}
              </span>
              <span class="font-medium whitespace-nowrap">/{{ s.id }}</span>
              <span
                v-if="s.pluginId"
                class="shrink-0 rounded bg-hover px-1 py-0.5 text-[10px] text-muted whitespace-nowrap"
              >{{ t('chat.slashPluginTag') }}</span>
              <span class="min-w-0 flex-1 truncate text-muted">{{ s.description || s.name }}</span>
            </button>
            <div
              v-if="slashMenuSkills.length === 0"
              class="px-2 py-2 text-[11px] text-muted"
            >{{ t('chat.slashNoMatch') }}</div>
          </div>
        </div>
        <ComposerAddMenu
          v-if="showAddMenu"
          ref="addMenuRef"
          data-composer-add-root
          :skills="summonSkillCatalog"
          :experts="summonExpertCatalog"
          :connectors="connectors"
          :connectors-loading="connectorsLoading"
          :connector-busy-id="connectorBusyId"
          :connector-auth-pending="connectorAuthPending"
          :connector-auth-phase="connectorAuthPhase"
          :usage="addMenuUsage"
          :selected-skill-ids="summonSkillIds"
          :selected-expert-id="summonExpertId"
          :agent-options="addMenuAgentOptions"
          :selected-agent-id="selectedWorkerId"
          :mode-options="addMenuModeOptions"
          :selected-mode="performanceMode"
          @upload-file="onAddMenuUploadFile"
          @select-skill="selectSummonSkill"
          @select-expert="selectSummonExpert"
          @select-agent="onAddMenuSelectAgent"
          @select-mode="onAddMenuSelectMode"
          @toggle-connector="onAddMenuToggleConnector"
          @authorize-connector="onAddMenuAuthorizeConnector"
          @install-connector="onAddMenuInstallConnector"
          @open-connectors="onAddMenuOpenConnectors"
        />
        <div
          v-if="composerAttachments.length || hasSummonChips"
          class="flex flex-wrap gap-2 px-3 pb-2 pt-2 md:pt-0"
        >
          <AttachmentChip
            v-for="att in composerAttachments"
            :key="att.id"
            :attachment="att"
            @remove="removePendingAttachment(att.id)"
            @cancel="cancelComposerAttachmentUpload(att.id)"
            @retry="retryComposerAttachmentUpload(att.id)"
          />
          <SummonChip
            v-for="skill in summonChipSkills"
            :key="`summon-skill-${skill.id}`"
            kind="skill"
            :label="skill.name"
            :title="skill.name"
            @remove="removeSummonSkill(skill.id)"
          />
        </div>
        <p
          v-if="attachmentHint"
          class="hidden md:block px-3 pb-2 text-[11px] text-warning"
        >
          {{ attachmentHint }}
        </p>
        <div class="composer-body flex items-end gap-1 md:flex-col md:items-stretch md:gap-0">
          <button
            type="button"
            data-composer-add-root
            class="composer-agent-trigger mb-0.5 shrink-0 self-end cursor-pointer md:hidden"
            :title="t('chat.composerAdd')"
            :aria-expanded="showAddMenu"
            @click="toggleAddMenu"
          >
            <Plus class="w-4 h-4 shrink-0 text-muted" />
          </button>
          <div
            class="composer-textarea-slot min-w-0 flex-1 md:w-full md:flex-none"
            :style="{ height: `${composerSlotHeightPx}px` }"
          >
            <iframe
              ref="textareaFrameRef"
              :class="COMPOSER_TEXTAREA_FRAME_CLASS"
              src="about:blank"
              :title="composerPlaceholder"
              @load="openComposerTextareaFrame"
            />
          </div>
          <div class="flex shrink-0 items-end gap-2 self-end md:w-full md:items-center md:self-auto">
            <div class="relative hidden min-w-0 flex-1 items-center gap-x-1.5 px-1 md:flex md:flex-nowrap">
              <button
                type="button"
                data-composer-add-root
                class="composer-agent-trigger cursor-pointer"
                :title="t('chat.composerAdd')"
                :aria-expanded="showAddMenu"
                @click="toggleAddMenu"
              >
                <Plus class="w-4 h-4 shrink-0 text-muted" />
              </button>
              <div class="relative">
                <div class="group relative inline-flex items-center">
                  <button
                    ref="agentBtnRef"
                    type="button"
                    class="composer-agent-trigger cursor-pointer"
                    :title="summonExpertChip?.name"
                    @click="showAgentPicker = !showAgentPicker"
                  >
                    <template v-if="summonExpertChip">
                      <img
                        v-if="expertButtonAvatarSrc"
                        :src="expertButtonAvatarSrc"
                        alt=""
                        class="w-4 h-4 shrink-0 rounded-full object-cover"
                        draggable="false"
                        @error="expertButtonAvatarBroken = true"
                      />
                      <Sparkles v-else class="w-4 h-4 shrink-0 text-muted" />
                      <span class="whitespace-nowrap">{{ summonExpertChip.name }}</span>
                    </template>
                    <template v-else>
                      <component :is="currentAgentIcon" class="w-4 h-4 shrink-0 text-muted" />
                      <span class="whitespace-nowrap">{{ currentAgentLabel }}</span>
                    </template>
                    <ChevronDown
                      class="w-3.5 h-3.5 shrink-0 text-muted transition-opacity"
                      :class="summonExpertChip ? 'group-hover:opacity-0' : ''"
                    />
                  </button>
                  <button
                    v-if="summonExpertChip"
                    type="button"
                    class="absolute right-1 top-1/2 inline-flex h-4 w-4 -translate-y-1/2 items-center justify-center rounded text-muted opacity-0 pointer-events-none transition-opacity hover:bg-hover hover:text-foreground group-hover:opacity-100 group-hover:pointer-events-auto cursor-pointer"
                    :aria-label="t('chat.addMenuRemove')"
                    :title="t('chat.addMenuRemove')"
                    @click.stop="removeSummonExpert"
                  >
                    <X class="h-3.5 w-3.5" />
                  </button>
                </div>

                <div
                  v-if="showAgentPicker"
                  ref="agentPickerRef"
                  class="composer-dropdown composer-dropdown--fit"
                  :class="props.placement === 'inline' ? 'composer-dropdown--down' : 'composer-dropdown--up'"
                >
                  <div class="px-2 py-1.5 border-b border-border">
                    <div class="text-[11px] text-muted font-medium whitespace-nowrap">{{ t('chat.executionAgent') }}</div>
                  </div>
                  <div class="p-1 space-y-0.5 max-h-60 overflow-y-auto">
                    <button
                      v-for="w in workers"
                      :key="w.id"
                      type="button"
                      class="composer-dropdown-item composer-dropdown-item--compact cursor-pointer"
                      :class="isLeadAgentSelected(w.id) ? 'composer-dropdown-item-active' : ''"
                      @click="selectWorkerAgent(w)"
                    >
                      <component :is="iconForAgent(w, settings.settings)" class="w-3.5 h-3.5 shrink-0" />
                      <span class="whitespace-nowrap">{{ composerAgentLabel(w, settings.settings) }}</span>
                    </button>
                  </div>
                </div>
              </div>

              <div class="relative flex min-w-0 items-center">
                <button
                  ref="modePickerButtonRef"
                  type="button"
                  class="composer-agent-trigger"
                  :title="t('chat.modeSettingsTitle')"
                  @click="modePickerOpen = !modePickerOpen"
                >
                  <component :is="performanceModeIcon" class="w-4 h-4 shrink-0 text-muted" />
                  <span class="whitespace-nowrap">{{ performanceModeLabel }}</span>
                  <ChevronDown class="w-3.5 h-3.5 shrink-0 text-muted" />
                </button>
                <div
                  v-if="modePickerOpen"
                  ref="modePickerRef"
                  class="composer-dropdown composer-mode-dropdown flex flex-col"
                  :class="props.placement === 'inline' ? 'composer-dropdown--down' : 'composer-dropdown--up'"
                >
                  <!-- 右上角快速入口：进入智能体设置页设置模型 -->
                  <div class="flex items-center justify-between gap-2 px-2 py-1.5 border-b border-border">
                    <div class="text-[11px] text-muted font-medium whitespace-nowrap">{{ t('chat.mode') }}</div>
                    <button
                      type="button"
                      class="inline-flex items-center gap-1 rounded p-1 text-muted hover:bg-hover hover:text-foreground cursor-pointer transition-colors"
                      :title="t('chat.modelSettings')"
                      @click="openAgentSettings"
                    >
                      <Settings2 class="w-3.5 h-3.5" />
                    </button>
                  </div>
                  <div class="p-1 space-y-0.5">
                    <button
                      v-for="m in PERFORMANCE_MODE_OPTIONS"
                      :key="m.value"
                      type="button"
                      class="composer-dropdown-item composer-dropdown-item--compact cursor-pointer"
                      :class="m.value === performanceMode ? 'composer-dropdown-item-active' : ''"
                      @click="selectMode(m.value)"
                    >
                      <component :is="PERFORMANCE_MODE_ICONS[m.value]" class="w-3.5 h-3.5 shrink-0" />
                      <span class="flex-1 whitespace-nowrap">{{ t(m.value === 'fast' ? 'chat.modeFast' : m.value === 'expert' ? 'chat.modeExpert' : 'chat.modeStandard') }}</span>
                      <Check v-if="m.value === performanceMode" class="h-3.5 w-3.5 shrink-0 text-muted" />
                    </button>
                  </div>
                </div>
              </div>
            </div>

            <button
              v-if="isComposerBusy && !canSend"
              class="h-10 w-10 shrink-0 rounded-xl bg-danger/20 hover:bg-danger/30 text-danger flex items-center justify-center cursor-pointer transition"
              @click="chat.stop()"
              :title="t('chat.stopTurn')"
            ><Square class="h-[18px] w-[18px]" /></button>
            <button
              v-else
              class="h-10 w-10 shrink-0 rounded-xl flex items-center justify-center transition"
              :class="canSend
                ? 'bg-accent text-accent-foreground hover:opacity-90 cursor-pointer'
                : 'bg-hover text-muted cursor-not-allowed'"
              :disabled="!canSend"
              :title="isComposerBusy
                ? (isMacOs ? t('chat.stopAndSendMac') : t('chat.stopAndSendWin'))
                : (isMacOs ? t('chat.sendMac') : t('chat.sendWin'))"
              @click="onPrimaryAction"
            ><Send class="h-[18px] w-[18px]" /></button>
          </div>
        </div>
      </div>



      <div
        v-if="!hasAnyKey"
        class="flex flex-wrap items-center gap-2 mt-2"
      >
        <div class="flex-1" />

        <span v-if="!hasAnyKey" class="text-[10px] text-muted">{{ t('chat.noKeyConfigured') }}</span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.composer-project-dropdown {
  width: min(200px, calc(100vw - 2rem));
}
.composer-slash-menu {
  left: 0.5rem;
  right: 0.5rem;
}
</style>
