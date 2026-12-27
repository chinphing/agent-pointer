<script setup lang="ts">
import { useI18n } from 'vue-i18n'
const { t } = useI18n()

import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import { Clock, Plus, Trash2, Webhook, ShieldCheck, AlertTriangle, AlertCircle, RefreshCw, MessagesSquare, CircleHelp, X, Copy, Check, Pencil, ChevronDown } from 'lucide-vue-next'
import { useChatStore } from '../../../stores/chat'
import {
  listCronJobs,
  listCronDeliveryTargets,
  createCronJob,
  updateCronJob,
  deleteCronJob,
  getWebhookConfig,
  setWebhookSourceToken,
  patchWebhookSource,
  clearWebhookSourceToken,
  clearWebhookLegacyToken,
  revealWebhookSourceToken
} from '../../../lib/api'
import { isTauriRuntime } from '../../../lib/runtime'
import { writeClipboardText } from '../../../lib/clipboardText'
import { composerAgentLabelById } from '../../../lib/agentUi'
import { describeCronJob, parseCron, resolveCronViewSessionId } from '../../../lib/cronSchedule'
import { resolveWebhookViewSessionId } from '../../../lib/webhookIngress'
import { WEBHOOK_URL_TEMPLATE, generateWebhookToken, webhookIngressCurl, webhookIngressUrl } from '../../../lib/webhookIngress'
import { normalizeSummonSelection } from '../../../lib/summonCatalog'
import { useSummonCatalogs } from '../../../composables/useSummonCatalogs'
import { useAgentsCatalog } from '../../../composables/useAgentUi'
import {
  attachmentsHaveBlockingUploads,
  hydrateAttachments,
  toMediaAttachments
} from '../../../composables/useJobAttachments'
import { DEFAULT_LEAD_AGENT_ID } from '../../../types/chat'
import type { ComposerAttachment } from '../../../types/chat'
import type {
  CronJob,
  CreateCronJobInput,
  UpdateCronJobInput,
  CronDeliveryTarget,
  WebhookConfig,
  WebhookSource,
  WebhookSessionMode
} from '../../../types/automation'
import CronSchedulePicker from './CronSchedulePicker.vue'
import CronJobComposer from '../../automation/CronJobComposer.vue'

const emit = defineEmits<{ (e: 'view-session'): void }>()

const chat = useChatStore()
// 专家/技能目录（任务摘要显示专家名、CronJobComposer 的召唤目录）。
const { expertPlugins, orgExpertPlugins, ensureSummonCatalogLoaded } = useSummonCatalogs()

const jobs = ref<CronJob[]>([])
const loadingJobs = ref(false)
const jobsError = ref<string | null>(null)
const deliveryTargets = ref<CronDeliveryTarget[]>([])

const webhook = ref<WebhookConfig | null>(null)
const loadingWebhook = ref(false)
const webhookError = ref<string | null>(null)
const webhookInfo = ref<string | null>(null)
const webhookSrcInput = ref('')
const tokenInput = ref('')
const authHeaderInput = ref('')
const sessionModeInput = ref<WebhookSessionMode>('per_delivery')
const updatingSessionModeSrc = ref<string | null>(null)
const settingToken = ref(false)
const showWebhookForm = ref(false)
const webhookFormError = ref<string | null>(null)
const clearingLegacy = ref(false)
const pendingDeleteWebhookSrc = ref<string | null>(null)
const clearingWebhookSrc = ref<string | null>(null)
const pendingDeleteJobId = ref<string | null>(null)
const copiedWebhookCurlSrc = ref<string | null>(null)
const copiedWebhookTokenSrc = ref<string | null>(null)
const revealingWebhookTokenSrc = ref<string | null>(null)

// Agent list used to resolve the lead-agent label in the job list summary.
// Shared catalog (also loaded by useSummonCatalogs) — one listAgents call app-wide.
const agents = useAgentsCatalog()

// Create-form state. Origin binding is opt-in (unchecked by default); when
// enabled it defaults to the active chat conversation. Otherwise the job uses
// its dedicated isolated `cron:{id}` session, created lazily on first fire.
const showForm = ref(false)
const form = ref({
  id: '',
  label: '',
  cronExpr: '0 0 9 * * *',
  promptText: '',
  agentId: DEFAULT_LEAD_AGENT_ID,
  enabled: true,
  continueOrigin: false,
  originConversationId: '',
  pushIm: false,
  deliverChannels: [] as string[],
  /** '' = follow the agent default tier. */
  performanceMode: '',
  /** What to do when the previous run is still active (`skip` default). */
  overlapPolicy: 'skip' as OverlapPolicy,
  /** Task-level expert plugin id ('' = none). */
  expertId: '' as string | null,
  /** Task-level skill ids. */
  skillIds: [] as string[],
  /** Task attachments (uploaded into `cronjob-${form.id}`). */
  attachments: [] as ComposerAttachment[]
})
const creating = ref(false)
const formError = ref<string | null>(null)

/** Inline detail/edit panel for an existing job. */
const editingJobId = ref<string | null>(null)
const editForm = ref({
  label: '',
  cronExpr: '',
  promptText: '',
  agentId: DEFAULT_LEAD_AGENT_ID,
  continueOrigin: false,
  originConversationId: '',
  pushIm: false,
  deliverChannels: [] as string[],
  performanceMode: '',
  overlapPolicy: 'skip' as OverlapPolicy,
  expertId: '' as string | null,
  skillIds: [] as string[],
  attachments: [] as ComposerAttachment[]
})
const editError = ref<string | null>(null)
const savingEdit = ref(false)
/** Job whose tier select is mid-PATCH (disables that one dropdown). */
const savingPerformanceJobId = ref<string | null>(null)

const isDesktop = isTauriRuntime()

/** Internal automation conversations (incl. `cronjob-` attachment owners) are never origin chats. */
function isInternalAutomationConversationId(id: string): boolean {
  return id.startsWith('cron:') || id.startsWith('webhook:') || id.startsWith('cronjob-')
}

/** Active chat conversation that a new job can bind to as its origin. */
const originChatId = computed(() => {
  const id = (chat.currentId ?? '').trim()
  return id && !isInternalAutomationConversationId(id) ? id : ''
})

function conversationTitle(id: string | null | undefined): string {
  const key = (id ?? '').trim()
  if (!key) return ''
  if (chat.current?.id === key) {
    const title = (chat.current.title ?? '').trim()
    if (title) return title
  }
  const conv = (chat.conversations ?? []).find(c => c.id === key)
  return (conv?.title ?? '').trim() || key
}

function conversationUpdatedAt(id: string): number {
  const key = (id ?? '').trim()
  if (!key) return 0
  const conv = (chat.conversations ?? []).find(c => c.id === key)
  if (conv) return conv.updatedAt ?? 0
  if (chat.current?.id === key) return chat.current.updatedAt ?? 0
  return 0
}

interface OriginOption {
  id: string
  title: string
  updatedAt: number
}

const sortOriginOptions = (options: OriginOption[]) =>
  [...options].sort((a, b) => b.updatedAt - a.updatedAt || b.id.localeCompare(a.id))

/** Recent user conversations selectable as the origin chat. */
const selectableOriginOptions = computed(() => {
  const list: OriginOption[] = []
  const seen = new Set<string>()
  const add = (id: string | null | undefined) => {
    const key = (id ?? '').trim()
    if (!key || isInternalAutomationConversationId(key) || seen.has(key)) return
    seen.add(key)
    list.push({ id: key, title: conversationTitle(key), updatedAt: conversationUpdatedAt(key) })
  }
  add(originChatId.value)
  for (const conv of chat.conversations ?? []) add(conv.id)
  return sortOriginOptions(list)
})

function withSelectedOrigin(
  options: OriginOption[],
  selected: string | null | undefined
): OriginOption[] {
  const key = (selected ?? '').trim()
  if (!key || options.some(o => o.id === key)) return options
  return sortOriginOptions([
    { id: key, title: conversationTitle(key), updatedAt: conversationUpdatedAt(key) },
    ...options
  ])
}

/** Target options shown inline after the origin checkbox (create form). */
const createOriginOptions = computed(() =>
  withSelectedOrigin(
    selectableOriginOptions.value,
    form.value.originConversationId || originChatId.value
  )
)
/** Target options shown inline after the origin checkbox (edit form). */
const editOriginOptions = computed(() =>
  withSelectedOrigin(
    selectableOriginOptions.value,
    editForm.value.originConversationId || originChatId.value
  )
)
const originBindAvailable = computed(() => createOriginOptions.value.length > 0)

const originPicker = ref<'create' | 'edit' | null>(null)
const originQuery = ref('')
const originSearchInput = ref<HTMLInputElement | null>(null)

function filterOriginOptions(options: OriginOption[], query: string): OriginOption[] {
  const q = query.trim().toLowerCase()
  if (!q) return options
  return options.filter(
    o => o.title.toLowerCase().includes(q) || o.id.toLowerCase().includes(q)
  )
}
const createFilteredOriginOptions = computed(() =>
  filterOriginOptions(createOriginOptions.value, originQuery.value)
)
const editFilteredOriginOptions = computed(() =>
  filterOriginOptions(editOriginOptions.value, originQuery.value)
)

const createSelectedOriginTitle = computed(() => {
  const id = (form.value.originConversationId || originChatId.value).trim()
  return id ? conversationTitle(id) : t('settings.automation.originUnavailableShort')
})
const editSelectedOriginTitle = computed(() => {
  const id = (editForm.value.originConversationId || originChatId.value).trim()
  return id ? conversationTitle(id) : t('settings.automation.originUnavailableShort')
})

function toggleOriginPicker(kind: 'create' | 'edit') {
  originPicker.value = originPicker.value === kind ? null : kind
  originQuery.value = ''
  if (originPicker.value) {
    void nextTick(() => originSearchInput.value?.focus())
  }
}
function closeOriginPicker() {
  originPicker.value = null
  originQuery.value = ''
}
function pickCreateOrigin(id: string) {
  form.value.originConversationId = id
  closeOriginPicker()
}
function pickEditOrigin(id: string) {
  editForm.value.originConversationId = id
  closeOriginPicker()
}
function loadMoreOriginOptions() {
  if (!chat.hasMoreConversations || chat.loadingMoreConversations) return
  void chat.loadMoreConversations()
}
const ORIGIN_HINT = computed(() => t('settings.automation.originHint'))
const ORIGIN_UNAVAILABLE = computed(() => t('settings.automation.originUnavailable'))

const CRON_SECTION_DESC = computed(() => t('settings.automation.cronDesc'))
const WEBHOOK_SECTION_DESC = computed(() => t('settings.automation.webhookDesc'))
const DELIVER_HINT = computed(() => t('settings.automation.deliverHint'))
const PERFORMANCE_MODE_HINT = computed(() => t('settings.automation.performanceModeHint'))
/** Tier dropdown options; '' = follow the agent default chain. */
const PERFORMANCE_MODE_CHOICES = computed(() => [
  { value: '', label: t('settings.automation.performanceModeDefault') },
  { value: 'fast', label: t('settings.tiers.fast') },
  { value: 'standard', label: t('settings.tiers.standard') },
  { value: 'expert', label: t('settings.tiers.expert') }
])
const WEBHOOK_REF_BLOCKING = computed(() => t('settings.automation.blockingHint'))
const SESSION_MODE_HINT = computed(() => t('settings.automation.sessionModeHint'))
const LEGACY_TOKEN_DESC = computed(() => t('settings.automation.legacyTokenDesc'))
const AUTH_HEADER_HINT = computed(() => t('settings.automation.authHeaderHint'))
const TOKEN_HINT = computed(() => t('settings.automation.tokenHint'))
const WEBHOOK_TOKEN_COPY_UNAVAILABLE = computed(() => t('settings.automation.tokenUnavailable'))

function fmtMs(ms?: number | null): string {
  if (!ms) return '—'
  return new Date(ms).toLocaleString()
}

function genId(): string {
  return 'cron-' + Math.random().toString(36).slice(2, 8) + Date.now().toString(36).slice(-4)
}

const CHANNEL_LABEL = computed((): Record<string, string> => ({
  feishu: t('settings.channels.brands.feishu'),
  dingtalk: t('settings.channels.brands.dingtalk'),
  wecom: t('settings.automation.brandWecom'),
  weixin: t('settings.channels.brands.weixin')
}))

function channelLabel(channel: string): string {
  return CHANNEL_LABEL.value[channel] || channel
}

/**
 * Canonical tier for a stored job value. Anything unrecognised (and NULL from
 * jobs created before tiers existed) reads as '' = follow the default chain.
 */
function performanceModeValue(mode?: string | null): string {
  const m = (mode ?? '').trim().toLowerCase()
  return m === 'fast' || m === 'standard' || m === 'expert' ? m : ''
}

/** Inline tier edit on an existing job; saved immediately (PATCH). */
async function updatePerformanceMode(job: CronJob, raw: string) {
  const mode = performanceModeValue(raw)
  if (mode === performanceModeValue(job.performanceMode)) return
  savingPerformanceJobId.value = job.id
  jobsError.value = null
  try {
    await updateCronJob(job.id, { performanceMode: mode })
    await refreshJobs()
  } catch (e) {
    jobsError.value = (e as Error).message
    await refreshJobs()
  } finally {
    savingPerformanceJobId.value = null
  }
}

type OverlapPolicy = 'skip' | 'coalesce'

/** Stored policy → canonical value; NULL / legacy rows read as `skip`. */
function overlapPolicyValue(policy?: string | null): OverlapPolicy {
  return (policy ?? '').trim().toLowerCase() === 'coalesce' ? 'coalesce' : 'skip'
}

/** One-shot schedules (relative `30m` / absolute ISO) always coalesce. */
function isOneShotSchedule(expr: string): boolean {
  const mode = parseCron(expr.trim()).mode
  return mode === 'onceIn' || mode === 'onceAt'
}

const editingJob = computed<CronJob | null>(
  () => jobs.value.find(j => j.id === editingJobId.value) ?? null
)

/** One-shot schedules can't skip: the dropdown is disabled and pinned to coalesce. */
const createOverlapLocked = computed(() => isOneShotSchedule(form.value.cronExpr))
const editOverlapLocked = computed(
  () => editingJob.value?.scheduleKind === 'once' || isOneShotSchedule(editForm.value.cronExpr)
)

/** Effective create-form policy: a one-shot schedule is locked to `coalesce`. */
const createOverlapPolicy = computed<OverlapPolicy>(() =>
  createOverlapLocked.value ? 'coalesce' : overlapPolicyValue(form.value.overlapPolicy)
)

/** Effective edit-form policy: a stored one-shot job is locked to `coalesce`. */
const editOverlapPolicy = computed<OverlapPolicy>(() =>
  editOverlapLocked.value ? 'coalesce' : overlapPolicyValue(editForm.value.overlapPolicy)
)

const OVERLAP_POLICY_HINT = computed(() => t('settings.automation.overlapPolicyHint'))
const OVERLAP_POLICY_ONCE = computed(() => t('settings.automation.overlapPolicyOnceForced'))
/** "When the previous run is still active" dropdown options. */
const OVERLAP_POLICY_CHOICES = computed(() => [
  { value: 'skip', label: t('settings.automation.overlapPolicySkip') },
  { value: 'coalesce', label: t('settings.automation.overlapPolicyCoalesce') }
])

/** Bound channels first; used by create/edit multi-select. */
const boundDeliveryTargets = computed(() =>
  deliveryTargets.value.filter(t => t.bound)
)

function defaultDeliverChannels(): string[] {
  const bound = boundDeliveryTargets.value.map(t => t.channel)
  if (bound.length === 1) return [...bound]
  return []
}

function deliverToChannels(deliver: string | null | undefined): string[] {
  const tokens = (deliver ?? '')
    .split(',')
    .map(s => s.trim().toLowerCase())
    .filter(Boolean)
  if (!tokens.length) return []
  const channels = new Set<string>()
  if (tokens.includes('all')) {
    for (const t of boundDeliveryTargets.value) channels.add(t.channel)
  }
  for (const token of tokens) {
    if (['feishu', 'dingtalk', 'wecom', 'weixin'].includes(token)) channels.add(token)
  }
  return [...channels]
}

function channelsToDeliver(pushIm: boolean, channels: string[]): string | null {
  if (!pushIm) return null
  const unique = [...new Set(channels.map(c => c.trim().toLowerCase()).filter(Boolean))]
  if (unique.length === 0) return null
  const boundSet = new Set(boundDeliveryTargets.value.map(t => t.channel))
  if (unique.length === boundSet.size && unique.every(c => boundSet.has(c)) && boundSet.size > 1) {
    return 'all'
  }
  return unique.join(',')
}

function composeDeliver(
  continueOrigin: boolean,
  pushIm: boolean,
  channels: string[]
): string | null {
  const im = channelsToDeliver(pushIm, channels)
  const parts: string[] = []
  if (continueOrigin) parts.push('origin')
  if (im === 'all') parts.push('all')
  else if (im) parts.push(...im.split(','))
  return parts.length ? parts.join(',') : null
}

function formatDeliverLabel(deliver: string | null | undefined): string {
  const d = (deliver ?? '').trim()
  if (!d) return ''
  const tokens = d.split(',').map(s => s.trim().toLowerCase()).filter(Boolean)
  const parts: string[] = []
  if (tokens.includes('origin')) parts.push(t('settings.automation.originShort'))
  const channels = deliverToChannels(d)
  if (channels.length) parts.push(...channels.map(channelLabel))
  return parts.length ? parts.join('、') : d
}

function toggleFormChannel(channel: string, checked: boolean) {
  const set = new Set(form.value.deliverChannels)
  if (checked) set.add(channel)
  else set.delete(channel)
  form.value.deliverChannels = [...set]
}

function toggleEditChannel(channel: string, checked: boolean) {
  const set = new Set(editForm.value.deliverChannels)
  if (checked) set.add(channel)
  else set.delete(channel)
  editForm.value.deliverChannels = [...set]
}

async function refreshJobs() {
  loadingJobs.value = true
  jobsError.value = null
  try {
    jobs.value = await listCronJobs()
  } catch (e) {
    jobsError.value = (e as Error).message
  } finally {
    loadingJobs.value = false
  }
}

async function refreshDeliveryTargets() {
  try {
    deliveryTargets.value = await listCronDeliveryTargets()
  } catch (e) {
    console.warn('[automation] listCronDeliveryTargets failed', e)
    deliveryTargets.value = []
  }
}

async function refreshWebhook() {
  loadingWebhook.value = true
  webhookError.value = null
  try {
    webhook.value = await getWebhookConfig()
  } catch (e) {
    webhookError.value = (e as Error).message
  } finally {
    loadingWebhook.value = false
  }
}

function openCreateForm() {
  const originId = originChatId.value
  form.value = {
    id: genId(),
    label: '',
    cronExpr: '0 * * * * *',
    promptText: '',
    agentId: DEFAULT_LEAD_AGENT_ID,
    enabled: true,
    continueOrigin: false,
    originConversationId: originId,
    pushIm: false,
    deliverChannels: [],
    performanceMode: '',
    overlapPolicy: 'skip',
    expertId: '',
    skillIds: [],
    attachments: []
  }
  formError.value = null
  showForm.value = true
  editingJobId.value = null
  editError.value = null
}

async function submitCreate() {
  if (!form.value.label.trim()) { formError.value = t('settings.automation.nameRequired'); return }
  if (!form.value.cronExpr.trim()) { formError.value = t('settings.automation.cronRequired'); return }
  if (!form.value.promptText.trim()) { formError.value = t('settings.automation.promptRequired'); return }
  if (attachmentsHaveBlockingUploads(form.value.attachments)) {
    formError.value = t('settings.automation.attachmentsNotReady')
    return
  }
  if (form.value.pushIm && form.value.deliverChannels.length === 0) {
    formError.value = t('settings.automation.channelRequired')
    return
  }
  const originId = form.value.continueOrigin
    ? (form.value.originConversationId.trim() || originChatId.value)
    : ''
  if (form.value.continueOrigin && !originId) {
    formError.value = t('settings.automation.originRequired')
    return
  }
  creating.value = true
  formError.value = null
  try {
    const schedule = form.value.cronExpr.trim()
    const summons = normalizeSummonSelection({
      expertId: form.value.expertId,
      skillIds: form.value.skillIds
    })
    const input: CreateCronJobInput = {
      id: form.value.id,
      label: form.value.label.trim(),
      schedule,
      cronExpr: schedule,
      promptText: form.value.promptText.trim(),
      leadAgentId: form.value.agentId || DEFAULT_LEAD_AGENT_ID,
      enabled: form.value.enabled,
      deliver: composeDeliver(!!originId, form.value.pushIm, form.value.deliverChannels),
      originConversationId: originId || null,
      performanceMode: performanceModeValue(form.value.performanceMode) || null,
      overlapPolicy: createOverlapPolicy.value,
      expertId: summons.expertId || '',
      skillIds: summons.skillIds,
      attachments: toMediaAttachments(form.value.attachments)
    }
    await createCronJob(input)
    // Drop local form state (and release preview blobs) — stored files are never deleted.
    form.value = {
      ...form.value,
      label: '',
      promptText: '',
      expertId: '',
      skillIds: [],
      attachments: []
    }
    showForm.value = false
    await refreshJobs()
  } catch (e) {
    formError.value = (e as Error).message
  } finally {
    creating.value = false
  }
}

async function toggleEnabled(job: CronJob, enabled: boolean) {
  if (enabled && job.scheduleKind === 'once') {
    jobsError.value = t('settings.automation.onceNoReenable')
    return
  }
  try {
    await updateCronJob(job.id, { enabled })
    await refreshJobs()
  } catch (e) {
    jobsError.value = (e as Error).message
    await refreshJobs()
  }
}

function isCompletedOnce(job: CronJob): boolean {
  return job.scheduleKind === 'once' && !job.enabled && !job.nextRunAtMs && !!job.lastRunAtMs
}

/** Schedule string to seed the editor: friendly raw for one-shot, cron otherwise. */
function scheduleValue(job: CronJob): string {
  if (job.scheduleKind === 'once') {
    return (job.scheduleRaw ?? '').trim() || job.cronExpr
  }
  return job.cronExpr || (job.scheduleRaw ?? '')
}

function openEditJob(job: CronJob) {
  showForm.value = false
  editError.value = null
  const channels = deliverToChannels(job.deliver)
  editingJobId.value = job.id
  editForm.value = {
    label: job.label,
    cronExpr: scheduleValue(job),
    promptText: job.promptText,
    agentId: job.leadAgentId || DEFAULT_LEAD_AGENT_ID,
    continueOrigin: !!job.originConversationId?.trim(),
    originConversationId: job.originConversationId?.trim() ?? '',
    pushIm: channels.length > 0,
    deliverChannels: channels.length ? channels : defaultDeliverChannels(),
    performanceMode: performanceModeValue(job.performanceMode),
    overlapPolicy: overlapPolicyValue(job.overlapPolicy),
    expertId: job.expertId?.trim() || '',
    skillIds: [...(job.skillIds ?? [])],
    attachments: hydrateAttachments(job.attachments ?? [])
  }
}

function toggleEditContinueOrigin(checked: boolean) {
  editForm.value.continueOrigin = checked
  if (checked && !editForm.value.originConversationId.trim()) {
    editForm.value.originConversationId = originChatId.value
  }
}

function editOriginAvailable(job: CronJob): boolean {
  return !!(job.originConversationId?.trim() || editOriginOptions.value.length > 0)
}

function cancelEditJob() {
  editingJobId.value = null
  editError.value = null
}

async function submitEdit(job: CronJob) {
  const label = editForm.value.label.trim()
  const promptText = editForm.value.promptText.trim()
  if (!label) { editError.value = t('settings.automation.nameRequired'); return }
  if (!promptText) { editError.value = t('settings.automation.promptRequired'); return }
  if (attachmentsHaveBlockingUploads(editForm.value.attachments)) {
    editError.value = t('settings.automation.attachmentsNotReady')
    return
  }
  if (editForm.value.pushIm && editForm.value.deliverChannels.length === 0) {
    editError.value = t('settings.automation.channelRequired')
    return
  }
  const originId = editForm.value.continueOrigin
    ? (editForm.value.originConversationId.trim() ||
      job.originConversationId?.trim() ||
      originChatId.value)
    : ''
  if (editForm.value.continueOrigin && !originId) {
    editError.value = t('settings.automation.originRequired')
    return
  }
  const scheduleLocked = isCompletedOnce(job)
  const nextSchedule = editForm.value.cronExpr.trim()
  if (!scheduleLocked && !nextSchedule) {
    editError.value = t('settings.automation.cronRequired')
    return
  }
  const summons = normalizeSummonSelection({
    expertId: editForm.value.expertId,
    skillIds: editForm.value.skillIds
  })
  const input: UpdateCronJobInput = {
    label,
    promptText,
    leadAgentId: editForm.value.agentId || DEFAULT_LEAD_AGENT_ID,
    deliver: composeDeliver(!!originId, editForm.value.pushIm, editForm.value.deliverChannels) ?? '',
    originConversationId: originId || '',
    performanceMode: performanceModeValue(editForm.value.performanceMode),
    overlapPolicy: editOverlapPolicy.value,
    // Always sent so clearing expert / skills / attachments persists (`''` / `[]`).
    expertId: summons.expertId || '',
    skillIds: summons.skillIds,
    attachments: toMediaAttachments(editForm.value.attachments)
  }
  if (!scheduleLocked && nextSchedule !== scheduleValue(job).trim()) {
    input.schedule = nextSchedule
    input.cronExpr = nextSchedule
  }
  savingEdit.value = true
  editError.value = null
  try {
    await updateCronJob(job.id, input)
    cancelEditJob()
    await refreshJobs()
  } catch (e) {
    editError.value = (e as Error).message
  } finally {
    savingEdit.value = false
  }
}

async function removeJob(job: CronJob) {
  if (pendingDeleteJobId.value !== job.id) {
    pendingDeleteJobId.value = job.id
    return
  }
  pendingDeleteJobId.value = null
  try {
    await deleteCronJob(job.id)
    await refreshJobs()
  } catch (e) {
    jobsError.value = (e as Error).message
  }
}

function cancelDeleteJob() {
  pendingDeleteJobId.value = null
}

function cronViewSessionId(job: CronJob): string | null {
  return resolveCronViewSessionId(job)
}

function cronExpertName(job: CronJob): string {
  const id = (job.expertId ?? '').trim()
  if (!id) return ''
  const local = expertPlugins.value.find(p => p.pluginId === id)
  if ((local?.name ?? '').trim()) return local!.name.trim()
  const org = orgExpertPlugins.value.find(
    p => ((p.pluginId ?? '').trim() || p.slug) === id
  )
  return (org?.name ?? '').trim()
}

function cronAgentLabel(job: CronJob): string {
  // Prefer the task-level expert name; fall back to the lead agent label.
  return cronExpertName(job) || composerAgentLabelById(job.leadAgentId, agents.value)
}

function cronJobTitle(job: CronJob): string {
  const deliver = formatDeliverLabel(job.deliver)
  const deliverPart = deliver ? t('settings.automation.deliverSep', { label: deliver }) : ''
  const err = job.lastDeliveryError
    ? t('settings.automation.deliveryFailSep', { error: job.lastDeliveryError })
    : ''
  return t('settings.automation.jobTitleFull', {
    label: job.label,
    agent: cronAgentLabel(job),
    schedule: describeCronJob(job),
    next: fmtMs(job.nextRunAtMs),
    last: fmtMs(job.lastRunAtMs),
    deliver: deliverPart,
    error: err
  })
}

// Open the job's conversation: the origin chat when bound, else its isolated
// active cron session.
function viewSession(job: CronJob) {
  const sessionId = cronViewSessionId(job)
  if (!sessionId) {
    jobsError.value = t('settings.automation.noSessionJob')
    return
  }
  jobsError.value = null
  const originId = job.originConversationId?.trim()
  if (originId) {
    chat.selectConversation(originId)
  } else {
    chat.openCronConversation(sessionId, job.label, job.leadAgentId)
  }
  // Close the settings dialog so the user actually sees the conversation they
  // just opened — otherwise the dialog stays on top and the click appears to
  // do nothing.
  emit('view-session')
}

async function submitWebhookSource() {
  const src = webhookSrcInput.value.trim()
  if (!src) { webhookFormError.value = t('settings.automation.sourceIdRequired'); return }
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]*$/.test(src)) {
    webhookFormError.value = t('settings.automation.sourceIdInvalid')
    return
  }
  if (!tokenInput.value.trim()) { webhookFormError.value = t('settings.automation.tokenRequired'); return }
  const token = tokenInput.value.trim()
  const authHeaderName = authHeaderInput.value.trim() || null
  settingToken.value = true
  webhookFormError.value = null
  webhookError.value = null
  webhookInfo.value = null
  try {
    webhook.value = await setWebhookSourceToken(src, token, authHeaderName, sessionModeInput.value)
    if (!isDesktop) {
      // 复制失败就退回「已添加」提示，不假装已经复制成功。
      const copied = await writeClipboardText(token)
      webhookInfo.value = t(copied ? 'settings.automation.tokenCopied' : 'settings.automation.sourceAdded')
    }
    webhookSrcInput.value = ''
    tokenInput.value = ''
    authHeaderInput.value = ''
    sessionModeInput.value = 'per_delivery'
    showWebhookForm.value = false
    await refreshWebhook()
  } catch (e) {
    webhookFormError.value = (e as Error).message
  } finally {
    settingToken.value = false
  }
}

function openWebhookCreateForm() {
  webhookSrcInput.value = ''
  tokenInput.value = generateWebhookToken()
  authHeaderInput.value = ''
  sessionModeInput.value = 'daily'
  webhookFormError.value = null
  showWebhookForm.value = true
}

async function removeWebhookSource(src: string) {
  if (pendingDeleteWebhookSrc.value !== src) {
    pendingDeleteWebhookSrc.value = src
    return
  }
  pendingDeleteWebhookSrc.value = null
  clearingWebhookSrc.value = src
  webhookError.value = null
  try {
    await clearWebhookSourceToken(src)
    await refreshWebhook()
  } catch (e) {
    webhookError.value = (e as Error).message
  } finally {
    clearingWebhookSrc.value = null
  }
}

function cancelDeleteWebhookSource() {
  pendingDeleteWebhookSrc.value = null
}

async function updateWebhookSessionMode(source: WebhookSource, mode: WebhookSessionMode) {
  if (source.sessionMode === mode) return
  updatingSessionModeSrc.value = source.src
  webhookError.value = null
  try {
    webhook.value = await patchWebhookSource(source.src, { sessionMode: mode })
  } catch (e) {
    webhookError.value = (e as Error).message
  } finally {
    updatingSessionModeSrc.value = null
  }
}

function webhookSessionModeLabel(mode?: WebhookSessionMode): string {
  return mode === 'per_delivery'
    ? t('settings.automation.modePerDelivery')
    : t('settings.automation.modeDaily')
}

function webhookViewSessionId(source: WebhookSource): string | null {
  return resolveWebhookViewSessionId(source)
}

function viewWebhookSession(source: WebhookSource) {
  const sessionId = webhookViewSessionId(source)
  if (!sessionId) {
    webhookError.value = t('settings.automation.noSessionSrcDetail')
    return
  }
  webhookError.value = null
  chat.openWebhookConversation(sessionId, source.src)
  emit('view-session')
}

async function resolveWebhookToken(source: WebhookSource): Promise<string | null> {
  const cached = source.token?.trim()
  if (cached) return cached
  revealingWebhookTokenSrc.value = source.src
  webhookError.value = null
  try {
    const revealed = await revealWebhookSourceToken(source.src)
    return revealed.token?.trim() || null
  } catch (e) {
    webhookError.value = (e as Error).message || WEBHOOK_TOKEN_COPY_UNAVAILABLE.value
    return null
  } finally {
    if (revealingWebhookTokenSrc.value === source.src) {
      revealingWebhookTokenSrc.value = null
    }
  }
}

async function copyWebhookCurl(source: WebhookSource) {
  const token = await resolveWebhookToken(source)
  if (!token) {
    if (!webhookError.value) webhookError.value = WEBHOOK_TOKEN_COPY_UNAVAILABLE.value
    return
  }
  webhookError.value = null
  const text = webhookIngressCurl(source.src, token, source.authHeaderName)
  if (!(await writeClipboardText(text))) {
    webhookError.value = t('common.copyFailed')
    return
  }
  copiedWebhookCurlSrc.value = source.src
  setTimeout(() => {
    if (copiedWebhookCurlSrc.value === source.src) copiedWebhookCurlSrc.value = null
  }, 2000)
}

async function copyWebhookToken(source: WebhookSource) {
  const token = await resolveWebhookToken(source)
  if (!token) {
    if (!webhookError.value) webhookError.value = WEBHOOK_TOKEN_COPY_UNAVAILABLE.value
    return
  }
  webhookError.value = null
  if (!(await writeClipboardText(token))) {
    webhookError.value = t('common.copyFailed')
    return
  }
  copiedWebhookTokenSrc.value = source.src
  setTimeout(() => {
    if (copiedWebhookTokenSrc.value === source.src) copiedWebhookTokenSrc.value = null
  }, 2000)
}

async function clearLegacyToken() {
  clearingLegacy.value = true
  webhookError.value = null
  try {
    await clearWebhookLegacyToken()
    await refreshWebhook()
  } catch (e) {
    webhookError.value = (e as Error).message
  } finally {
    clearingLegacy.value = false
  }
}

onMounted(() => {
  document.addEventListener('click', closeOriginPicker)
  refreshJobs()
  refreshDeliveryTargets()
  ensureSummonCatalogLoaded()
  // Webhook 仅 web/server 端可用；桌面端无 HTTP 入口，跳过状态加载。
  if (!isDesktop) refreshWebhook()
})
onBeforeUnmount(() => {
  document.removeEventListener('click', closeOriginPicker)
})
</script>

<template>
  <div class="space-y-5">
    <!-- ============ Cron jobs ============ -->
    <section class="rounded-xl border border-border panel p-5">
      <div class="flex items-center justify-between gap-3 mb-3">
        <div class="flex items-center gap-2 min-w-0">
          <Clock class="w-4 h-4 text-accent shrink-0" />
          <span class="text-sm font-medium text-foreground whitespace-nowrap">{{ t('settings.automation.cronJobs') }}</span>
          <button
            type="button"
            class="inline-flex items-center text-muted hover:text-foreground transition-colors shrink-0"
            :title="CRON_SECTION_DESC"
            :aria-label="t('settings.s_2a438d')"
            @click.stop
          >
            <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
          </button>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <button
            class="h-7 w-7 rounded-md border border-border hover:bg-hover inline-flex items-center justify-center cursor-pointer shrink-0"
            :title="t('workspace.refresh')"
            :disabled="loadingJobs"
            @click="refreshJobs"
          >
            <RefreshCw class="w-3.5 h-3.5" :class="loadingJobs ? 'animate-spin text-muted' : 'text-muted'" />
          </button>
          <button
            class="h-7 px-3 rounded-md bg-accent text-accent-foreground text-xs font-medium hover:opacity-95 inline-flex items-center gap-1 cursor-pointer whitespace-nowrap shrink-0"
            @click="openCreateForm"
          >
            <Plus class="w-3.5 h-3.5 shrink-0" />{{ t('settings.automation.new') }}
          </button>
        </div>
      </div>

      <p v-if="jobsError" class="text-xs text-danger mb-2">{{ jobsError }}</p>

      <div v-if="!loadingJobs && jobs.length === 0" class="text-xs text-muted py-4 text-center">
        {{ t('settings.automation.empty') }}
      </div>

      <div v-else class="space-y-2">
        <div
          v-for="job in jobs"
          :key="job.id"
          class="rounded-lg border border-border bg-card/40 px-3 py-2 min-w-0 space-y-1.5"
        >
          <div class="flex items-center gap-2 min-w-0">
            <button
              class="relative h-5 w-9 rounded-full transition-colors shrink-0 cursor-pointer"
              :class="job.enabled ? 'bg-accent' : 'bg-hover'"
              :title="job.enabled ? t('settings.automation.enabledClickDisable') : t('settings.automation.disabledClickEnable')"
              @click="toggleEnabled(job, !job.enabled)"
            >
              <span
                class="absolute top-0.5 h-4 w-4 rounded-full bg-white transition-all"
                :class="job.enabled ? 'left-[18px]' : 'left-0.5'"
              />
            </button>
            <div
              class="min-w-0 flex-1 flex items-center gap-1.5 text-[12px] truncate"
              :title="cronJobTitle(job)"
            >
              <span class="font-medium text-foreground truncate">{{ job.label }}</span>
              <span class="text-muted/50 shrink-0">·</span>
              <span class="text-muted truncate">{{ cronAgentLabel(job) }}</span>
              <span class="text-muted/50 shrink-0">·</span>
              <span class="text-muted truncate">{{ describeCronJob(job) }}</span>
              <template v-if="formatDeliverLabel(job.deliver)">
                <span class="text-muted/50 shrink-0">·</span>
                <span class="text-accent/80 truncate text-[11px]" :title="t('settings.automation.deliverPrefix', { label: formatDeliverLabel(job.deliver) })">{{ formatDeliverLabel(job.deliver) }}</span>
              </template>
            </div>
            <div
              class="text-[11px] text-muted shrink-0 whitespace-nowrap"
              :title="t('settings.automation.nextLast', { next: fmtMs(job.nextRunAtMs), last: fmtMs(job.lastRunAtMs) })"
            >
              {{ t('settings.automation.nextRunShort', { when: fmtMs(job.nextRunAtMs) }) }}
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <select
                class="h-7 max-w-[6.5rem] rounded-md border border-border bg-card px-1.5 text-[10px] text-muted cursor-pointer disabled:opacity-50 shrink-0"
                :value="performanceModeValue(job.performanceMode)"
                :disabled="savingPerformanceJobId === job.id"
                :title="PERFORMANCE_MODE_HINT"
                :aria-label="t('settings.automation.performanceMode')"
                @change="updatePerformanceMode(job, ($event.target as HTMLSelectElement).value)"
              >
                <option v-for="opt in PERFORMANCE_MODE_CHOICES" :key="opt.value" :value="opt.value">{{ opt.label }}</option>
              </select>
              <button
                class="h-7 w-7 rounded-md border border-border hover:bg-hover inline-flex items-center justify-center text-muted cursor-pointer shrink-0"
                :title="t('settings.automation.editJob')"
                :aria-label="t('settings.automation.editJob')"
                @click="openEditJob(job)"
              >
                <Pencil class="w-3.5 h-3.5" />
              </button>
              <button
                class="h-7 w-7 rounded-md inline-flex items-center justify-center shrink-0 disabled:opacity-40 disabled:cursor-not-allowed"
                :class="cronViewSessionId(job)
                  ? 'border border-border bg-hover text-foreground hover:bg-hover cursor-pointer'
                  : 'border border-border text-muted cursor-not-allowed'"
                :title="cronViewSessionId(job) ? t('settings.automation.viewSession') : t('settings.automation.noSessionYet')"
                :disabled="!cronViewSessionId(job)"
                @click="viewSession(job)"
              >
                <MessagesSquare class="w-3.5 h-3.5" />
              </button>
              <button
                class="h-7 w-7 rounded-md border inline-flex items-center justify-center shrink-0 cursor-pointer"
                :class="pendingDeleteJobId === job.id
                  ? 'border-danger/40 bg-danger/10 text-danger hover:bg-danger/15'
                  : 'border-border hover:bg-hover text-muted'"
                :title="pendingDeleteJobId === job.id ? t('settings.automation.confirmDelete') : t('common.delete')"
                @click="removeJob(job)"
              >
                <Trash2 class="w-3.5 h-3.5" />
              </button>
              <button
                v-if="pendingDeleteJobId === job.id"
                class="h-7 w-7 rounded-md border border-border hover:bg-hover inline-flex items-center justify-center text-muted cursor-pointer shrink-0"
                :title="t('common.cancel')"
                @click="cancelDeleteJob"
              >
                <X class="w-3.5 h-3.5" />
              </button>
            </div>
          </div>
          <p
            v-if="job.lastDeliveryError"
            class="text-[11px] text-warning truncate pl-11"
            :title="job.lastDeliveryError"
          >
            {{ t('settings.automation.deliveryFail', { error: job.lastDeliveryError }) }}
          </p>
          <div
            v-if="editingJobId === job.id"
            class="pl-11 pr-1 pb-1 space-y-3"
            data-testid="cron-job-editor"
          >
            <label class="block">
              <span class="text-[11px] text-muted">{{ t('settings.automation.name') }}</span>
              <input v-model="editForm.label" class="input-base mt-1" :placeholder="t('settings.automation.namePlaceholder')" />
            </label>
            <CronJobComposer
              v-model:prompt-text="editForm.promptText"
              v-model:agent-id="editForm.agentId"
              v-model:expert-id="editForm.expertId"
              v-model:skill-ids="editForm.skillIds"
              v-model:attachments="editForm.attachments"
              v-model:performance-mode="editForm.performanceMode"
              :conversation-id="`cronjob-${job.id}`"
            />
            <CronSchedulePicker v-if="!isCompletedOnce(job)" v-model="editForm.cronExpr" />
            <p v-else class="text-[11px] text-muted">
              {{ t('settings.automation.onceScheduleLocked') }}
            </p>
            <div class="flex flex-wrap items-center gap-x-6 gap-y-2 text-[12px] min-w-0 divide-x divide-border">
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-[11px] text-muted shrink-0 whitespace-nowrap">{{ t('settings.automation.overlapPolicy') }}</span>
                <select
                  class="input-base overlap-policy-select"
                  data-testid="edit-overlap-policy"
                  :value="editOverlapPolicy"
                  :disabled="editOverlapLocked"
                  :title="editOverlapLocked ? OVERLAP_POLICY_ONCE : OVERLAP_POLICY_HINT"
                  @change="editForm.overlapPolicy = ($event.target as HTMLSelectElement).value as OverlapPolicy"
                >
                  <option v-for="opt in OVERLAP_POLICY_CHOICES" :key="opt.value" :value="opt.value">{{ opt.label }}</option>
                </select>
                <span
                  class="inline-flex shrink-0 items-center text-muted hover:text-foreground transition-colors cursor-help"
                  :title="editOverlapLocked ? OVERLAP_POLICY_ONCE : OVERLAP_POLICY_HINT"
                >
                  <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
                </span>
              </div>
              <div class="flex items-center gap-2 pl-3 min-w-0">
                <label
                  class="flex shrink-0 items-center gap-2"
                  :class="editOriginAvailable(job) ? 'text-foreground cursor-pointer' : 'text-muted cursor-not-allowed'"
                  :title="editOriginAvailable(job) ? ORIGIN_HINT : ORIGIN_UNAVAILABLE"
                >
                  <input
                    type="checkbox"
                    class="rounded border-border"
                    :checked="editForm.continueOrigin"
                    :disabled="!editOriginAvailable(job)"
                    @change="toggleEditContinueOrigin(($event.target as HTMLInputElement).checked)"
                  />
                  <span class="shrink-0">{{ t('settings.automation.continueOrigin') }}</span>
                  <span
                    class="inline-flex shrink-0 items-center text-muted hover:text-foreground transition-colors cursor-help"
                    :title="ORIGIN_HINT"
                  >
                    <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
                  </span>
                </label>
                <div
                  v-if="editForm.continueOrigin && editOriginOptions.length > 0"
                  class="relative min-w-0"
                >
                  <button
                    type="button"
                    class="flex h-7 min-w-0 max-w-[220px] items-center justify-between gap-2 rounded-md border border-border bg-card px-2 text-[12px] text-foreground hover:bg-hover cursor-pointer"
                    data-testid="edit-origin-trigger"
                    :title="editSelectedOriginTitle"
                    @click.stop="toggleOriginPicker('edit')"
                  >
                    <span class="min-w-0 truncate">{{ editSelectedOriginTitle }}</span>
                    <ChevronDown class="h-3.5 w-3.5 shrink-0 text-muted" />
                  </button>
                  <div
                    v-if="originPicker === 'edit'"
                    class="absolute left-0 top-full z-30 mt-1 w-72 max-w-[calc(100vw-2rem)] rounded-lg border border-border bg-card p-2 shadow-xl"
                    data-testid="edit-origin-picker"
                    @click.stop
                  >
                    <input
                      ref="originSearchInput"
                      v-model="originQuery"
                      type="search"
                      class="input-base h-7 text-[12px]"
                      :placeholder="t('shell.searchConversations')"
                      data-testid="edit-origin-search"
                      @keydown.esc="closeOriginPicker"
                    />
                    <div class="mt-1 max-h-56 overflow-y-auto">
                      <button
                        v-for="opt in editFilteredOriginOptions"
                        :key="opt.id"
                        type="button"
                        class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[12px] cursor-pointer"
                        :class="opt.id === editForm.originConversationId ? 'bg-accent/10 text-accent' : 'text-foreground hover:bg-hover'"
                        @click="pickEditOrigin(opt.id)"
                      >
                        <span class="min-w-0 truncate">{{ opt.title }}</span>
                        <Check v-if="opt.id === editForm.originConversationId" class="ml-auto h-3.5 w-3.5 shrink-0" />
                      </button>
                      <p v-if="editFilteredOriginOptions.length === 0" class="px-2 py-1.5 text-[11px] text-muted">
                        {{ t('shell.noMatchingConversations') }}
                      </p>
                      <button
                        v-if="chat.hasMoreConversations"
                        type="button"
                        class="mt-1 flex w-full items-center justify-center rounded-md px-2 py-1.5 text-[11px] text-accent hover:bg-hover cursor-pointer disabled:opacity-50"
                        :disabled="chat.loadingMoreConversations"
                        @click="loadMoreOriginOptions"
                      >
                        {{ chat.loadingMoreConversations ? t('shell.loadingEllipsis') : t('shell.loadMore') }}
                      </button>
                    </div>
                  </div>
                </div>
                <span
                  v-else-if="editForm.continueOrigin || !editOriginAvailable(job)"
                  class="min-w-0 truncate text-muted"
                >{{ t('settings.automation.originTarget', { title: t('settings.automation.originUnavailableShort') }) }}</span>
              </div>
              <div class="flex items-center gap-2 pl-3 min-w-0">
                <label class="flex shrink-0 items-center gap-2 text-foreground cursor-pointer">
                  <input v-model="editForm.pushIm" type="checkbox" class="rounded border-border" />
                  <span>{{ t('settings.automation.pushIm') }}</span>
                  <span
                    class="inline-flex items-center text-muted hover:text-foreground transition-colors cursor-help"
                    :title="DELIVER_HINT"
                  >
                    <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
                  </span>
                </label>
                <template v-if="editForm.pushIm">
                  <label
                    v-for="dt in deliveryTargets"
                    :key="dt.channel"
                    class="flex shrink-0 items-center gap-1.5 text-[12px]"
                    :class="dt.bound ? 'text-foreground cursor-pointer' : 'text-muted cursor-not-allowed'"
                  >
                    <input
                      type="checkbox"
                      class="rounded border-border"
                      :disabled="!dt.bound"
                      :checked="editForm.deliverChannels.includes(dt.channel)"
                      @change="toggleEditChannel(dt.channel, ($event.target as HTMLInputElement).checked)"
                    />
                    <span>{{ dt.label }}</span>
                  </label>
                  <span
                    v-if="deliveryTargets.length === 0"
                    class="min-w-0 truncate text-[11px] text-muted"
                    :title="t('settings.automation.noImChannel')"
                  >{{ t('settings.automation.noImChannel') }}</span>
                  <span
                    v-else-if="boundDeliveryTargets.length === 0"
                    class="min-w-0 truncate text-[11px] text-muted"
                    :title="t('settings.automation.bindImFirst')"
                  >{{ t('settings.automation.bindImFirst') }}</span>
                </template>
              </div>
            </div>
            <p v-if="job.lastDeliveryError" class="text-[11px] text-warning">
              {{ t('settings.automation.deliveryFail', { error: job.lastDeliveryError }) }}
            </p>
            <p v-if="editError" class="text-xs text-danger">{{ editError }}</p>
            <div class="flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-border pt-2 min-w-0">
              <div class="flex flex-1 min-w-0 flex-wrap items-center gap-x-4 gap-y-1 text-[11px] text-muted">
                <span class="whitespace-nowrap">{{ t('settings.automation.jobId') }}: <span class="text-foreground">{{ job.id }}</span></span>
                <span class="whitespace-nowrap">{{ t('settings.automation.createdAt') }}: <span class="text-foreground">{{ fmtMs(job.createdAtMs) }}</span></span>
                <span v-if="job.nextRunAtMs" class="whitespace-nowrap">{{ t('settings.automation.nextRun', { when: fmtMs(job.nextRunAtMs) }) }}</span>
                <span v-if="job.lastRunAtMs" class="whitespace-nowrap">{{ t('settings.automation.lastRun', { when: fmtMs(job.lastRunAtMs) }) }}</span>
                <span v-if="job.currentSessionId" class="min-w-0 max-w-full truncate" :title="job.currentSessionId">{{ t('settings.automation.currentSession') }}: <span class="text-foreground">{{ job.currentSessionId }}</span></span>
              </div>
              <div class="flex items-center gap-2 shrink-0 ml-auto">
                <button
                  class="h-7 px-3 rounded-md bg-hover hover:bg-hover text-xs text-foreground cursor-pointer"
                  @click="cancelEditJob"
                >
                  {{ t('settings.automation.cancel') }}
                </button>
                <button
                  class="h-7 px-3 rounded-md bg-accent text-accent-foreground text-xs font-medium hover:opacity-95 cursor-pointer disabled:opacity-50"
                  :disabled="savingEdit"
                  @click="submitEdit(job)"
                >
                  {{ savingEdit ? t('settings.automation.saving') : t('common.save') }}
                </button>
              </div>
            </div>
          </div>
        </div>
      </div>

      <!-- Create form -->
      <div v-if="showForm" class="mt-4 rounded-lg border border-accent/30 bg-accent/5 p-4 space-y-3">
        <label class="block">
          <span class="text-[11px] text-muted">{{ t('settings.automation.name') }}</span>
          <input v-model="form.label" class="input-base mt-1" :placeholder="t('settings.automation.namePlaceholder')" />
        </label>
        <CronJobComposer
          v-model:prompt-text="form.promptText"
          v-model:agent-id="form.agentId"
          v-model:expert-id="form.expertId"
          v-model:skill-ids="form.skillIds"
          v-model:attachments="form.attachments"
          v-model:performance-mode="form.performanceMode"
          :conversation-id="`cronjob-${form.id}`"
        />
        <CronSchedulePicker v-model="form.cronExpr" />
        <div class="flex flex-wrap items-center gap-x-6 gap-y-2 text-[12px] min-w-0 divide-x divide-border">
          <div class="flex items-center gap-2 min-w-0">
            <span class="text-[11px] text-muted shrink-0 whitespace-nowrap">{{ t('settings.automation.overlapPolicy') }}</span>
            <select
              class="input-base overlap-policy-select"
              data-testid="create-overlap-policy"
              :value="createOverlapPolicy"
              :disabled="createOverlapLocked"
              :title="createOverlapLocked ? OVERLAP_POLICY_ONCE : OVERLAP_POLICY_HINT"
              @change="form.overlapPolicy = ($event.target as HTMLSelectElement).value as OverlapPolicy"
            >
              <option v-for="opt in OVERLAP_POLICY_CHOICES" :key="opt.value" :value="opt.value">{{ opt.label }}</option>
            </select>
            <span
              class="inline-flex shrink-0 items-center text-muted hover:text-foreground transition-colors cursor-help"
              :title="createOverlapLocked ? OVERLAP_POLICY_ONCE : OVERLAP_POLICY_HINT"
            >
              <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
            </span>
          </div>
          <div class="flex items-center gap-2 pl-3 min-w-0">
            <label
              class="flex shrink-0 items-center gap-2"
              :class="originBindAvailable ? 'text-foreground cursor-pointer' : 'text-muted cursor-not-allowed'"
              :title="originBindAvailable ? ORIGIN_HINT : ORIGIN_UNAVAILABLE"
            >
              <input
                v-model="form.continueOrigin"
                type="checkbox"
                class="rounded border-border"
                :disabled="!originBindAvailable"
              />
              <span class="shrink-0">{{ t('settings.automation.continueOrigin') }}</span>
              <span
                class="inline-flex shrink-0 items-center text-muted hover:text-foreground transition-colors cursor-help"
                :title="ORIGIN_HINT"
              >
                <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
              </span>
            </label>
            <div
              v-if="form.continueOrigin && createOriginOptions.length > 0"
              class="relative min-w-0"
            >
              <button
                type="button"
                class="flex h-7 min-w-0 max-w-[220px] items-center justify-between gap-2 rounded-md border border-border bg-card px-2 text-[12px] text-foreground hover:bg-hover cursor-pointer"
                data-testid="create-origin-trigger"
                :title="createSelectedOriginTitle"
                @click.stop="toggleOriginPicker('create')"
              >
                <span class="min-w-0 truncate">{{ createSelectedOriginTitle }}</span>
                <ChevronDown class="h-3.5 w-3.5 shrink-0 text-muted" />
              </button>
              <div
                v-if="originPicker === 'create'"
                class="absolute left-0 top-full z-30 mt-1 w-72 max-w-[calc(100vw-2rem)] rounded-lg border border-border bg-card p-2 shadow-xl"
                data-testid="create-origin-picker"
                @click.stop
              >
                <input
                  ref="originSearchInput"
                  v-model="originQuery"
                  type="search"
                  class="input-base h-7 text-[12px]"
                  :placeholder="t('shell.searchConversations')"
                  data-testid="create-origin-search"
                  @keydown.esc="closeOriginPicker"
                />
                <div class="mt-1 max-h-56 overflow-y-auto">
                  <button
                    v-for="opt in createFilteredOriginOptions"
                    :key="opt.id"
                    type="button"
                    class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[12px] cursor-pointer"
                    :class="opt.id === form.originConversationId ? 'bg-accent/10 text-accent' : 'text-foreground hover:bg-hover'"
                    @click="pickCreateOrigin(opt.id)"
                  >
                    <span class="min-w-0 truncate">{{ opt.title }}</span>
                    <Check v-if="opt.id === form.originConversationId" class="ml-auto h-3.5 w-3.5 shrink-0" />
                  </button>
                  <p v-if="createFilteredOriginOptions.length === 0" class="px-2 py-1.5 text-[11px] text-muted">
                    {{ t('shell.noMatchingConversations') }}
                  </p>
                  <button
                    v-if="chat.hasMoreConversations"
                    type="button"
                    class="mt-1 flex w-full items-center justify-center rounded-md px-2 py-1.5 text-[11px] text-accent hover:bg-hover cursor-pointer disabled:opacity-50"
                    :disabled="chat.loadingMoreConversations"
                    @click="loadMoreOriginOptions"
                  >
                    {{ chat.loadingMoreConversations ? t('shell.loadingEllipsis') : t('shell.loadMore') }}
                  </button>
                </div>
              </div>
            </div>
            <span
              v-else-if="form.continueOrigin || !originBindAvailable"
              class="min-w-0 truncate text-muted"
            >{{ t('settings.automation.originTarget', { title: t('settings.automation.originUnavailableShort') }) }}</span>
          </div>
          <div class="flex items-center gap-2 pl-3 min-w-0">
            <label class="flex shrink-0 items-center gap-2 text-foreground cursor-pointer">
              <input v-model="form.pushIm" type="checkbox" class="rounded border-border" />
              <span>{{ t('settings.automation.pushIm') }}</span>
              <span
                class="inline-flex items-center text-muted hover:text-foreground transition-colors cursor-help"
                :title="DELIVER_HINT"
              >
                <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
              </span>
            </label>
            <template v-if="form.pushIm">
              <label
                v-for="dt in deliveryTargets"
                :key="dt.channel"
                class="flex shrink-0 items-center gap-1.5 text-[12px]"
                :class="dt.bound ? 'text-foreground cursor-pointer' : 'text-muted cursor-not-allowed'"
              >
                <input
                  type="checkbox"
                  class="rounded border-border"
                  :disabled="!dt.bound"
                  :checked="form.deliverChannels.includes(dt.channel)"
                  @change="toggleFormChannel(dt.channel, ($event.target as HTMLInputElement).checked)"
                />
                <span>{{ dt.label }}</span>
              </label>
              <span
                v-if="deliveryTargets.length === 0"
                class="min-w-0 truncate text-[11px] text-muted"
                :title="t('settings.automation.noImChannel')"
              >{{ t('settings.automation.noImChannel') }}</span>
              <span
                v-else-if="boundDeliveryTargets.length === 0"
                class="min-w-0 truncate text-[11px] text-muted"
                :title="t('settings.automation.bindImFirst')"
              >{{ t('settings.automation.bindImFirst') }}</span>
            </template>
          </div>
        </div>
        <p v-if="formError" class="text-xs text-danger">{{ formError }}</p>
        <div class="flex items-center justify-end gap-2">
          <button class="h-8 px-3 rounded-md bg-hover hover:bg-hover text-xs text-foreground cursor-pointer" @click="showForm = false">{{ t('settings.automation.cancel') }}</button>
          <button
            class="h-8 px-4 rounded-md bg-accent text-accent-foreground text-xs font-medium hover:opacity-95 cursor-pointer disabled:opacity-50"
            :disabled="creating"
            @click="submitCreate"
          >
            {{ creating ? t('settings.automation.creating') : t('settings.automation.create') }}
          </button>
        </div>
      </div>
    </section>

    <!-- ============ Webhook (web/server only) ============ -->
    <section v-if="!isDesktop" class="rounded-xl border border-border panel p-5">
      <div class="flex items-center justify-between gap-3 mb-3">
        <div class="flex items-center gap-2 min-w-0">
          <Webhook class="w-4 h-4 text-accent shrink-0" />
          <span class="text-sm font-medium text-foreground whitespace-nowrap">{{ t('settings.automation.webhook') }}</span>
          <button
            type="button"
            class="inline-flex items-center text-muted hover:text-foreground transition-colors shrink-0"
            :title="WEBHOOK_SECTION_DESC"
            :aria-label="t('settings.automation.webhookHelp')"
            @click.stop
          >
            <CircleHelp class="w-3.5 h-3.5 pointer-events-none" />
          </button>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <button
            class="h-7 w-7 rounded-md border border-border hover:bg-hover inline-flex items-center justify-center cursor-pointer shrink-0"
            :title="t('settings.automation.refresh')"
            :disabled="loadingWebhook"
            @click="refreshWebhook"
          >
            <RefreshCw class="w-3.5 h-3.5" :class="loadingWebhook ? 'animate-spin text-muted' : 'text-muted'" />
          </button>
          <button
            class="h-7 px-3 rounded-md bg-accent text-accent-foreground text-xs font-medium hover:opacity-95 inline-flex items-center gap-1 cursor-pointer whitespace-nowrap shrink-0"
            @click="openWebhookCreateForm"
          >
            <Plus class="w-3.5 h-3.5 shrink-0" />{{ t('settings.automation.new') }}
          </button>
        </div>
      </div>

      <p v-if="webhookInfo" class="text-xs text-success mb-2">{{ webhookInfo }}</p>
      <p v-if="webhookError" class="text-xs text-danger mb-2">{{ webhookError }}</p>

      <div v-if="webhook" class="space-y-3">
        <div
          v-if="webhook.legacyConfigured"
          class="flex items-center gap-2 rounded-lg border border-warning/30 bg-warning/10 px-3 py-2 text-xs"
        >
          <AlertTriangle class="w-3.5 h-3.5 text-warning shrink-0" />
          <span
            class="min-w-0 flex-1 truncate text-foreground"
            :title="t('settings.automation.legacyTokenBanner', { preview: webhook.legacyPreview, desc: LEGACY_TOKEN_DESC })"
          >
            {{ t('settings.automation.legacyTokenBanner', { preview: webhook.legacyPreview, desc: LEGACY_TOKEN_DESC }) }}
          </span>
          <button
            class="h-7 px-2 rounded border border-border hover:bg-hover text-xs cursor-pointer disabled:opacity-50 whitespace-nowrap shrink-0"
            :disabled="clearingLegacy"
            @click="clearLegacyToken"
          >
            {{ clearingLegacy ? t('settings.automation.clearing') : t('settings.automation.clearLegacyToken') }}
          </button>
        </div>

        <div v-if="!loadingWebhook && webhook.sources.length === 0" class="text-xs text-muted py-4 text-center">
          {{ t('settings.automation.noSources') }}
        </div>

        <div v-else-if="webhook.sources.length" class="space-y-2">
          <div
            v-for="s in webhook.sources"
            :key="s.src"
            class="flex items-center gap-2 rounded-lg border border-border bg-card/40 px-3 py-2 min-w-0"
          >
            <ShieldCheck class="w-3.5 h-3.5 text-success shrink-0" />
            <div
              class="min-w-0 flex-1 flex items-center gap-1.5 text-[12px] truncate"
              :title="`${s.src} · ${s.preview}${s.authHeaderName ? ` · ${s.authHeaderName}` : ''} · ${webhookIngressUrl(s.src)}`"
            >
              <span class="font-medium text-foreground whitespace-nowrap shrink-0">{{ s.src }}</span>
              <span class="text-muted/50 shrink-0">·</span>
              <button
                type="button"
                class="font-mono text-muted truncate hover:text-foreground cursor-pointer text-left min-w-0 disabled:opacity-50"
                :disabled="revealingWebhookTokenSrc === s.src"
                :title="revealingWebhookTokenSrc === s.src
                  ? t('settings.automation.fetchingToken')
                  : (copiedWebhookTokenSrc === s.src ? t('settings.automation.tokenCopiedShort') : t('settings.automation.copyToken'))"
                @click="copyWebhookToken(s)"
              >
                <span v-if="copiedWebhookTokenSrc === s.src" class="text-success">{{ t('settings.automation.copied') }}</span>
                <span v-else-if="revealingWebhookTokenSrc === s.src" class="text-muted">{{ t('settings.automation.copying') }}</span>
                <span v-else>{{ s.preview }}</span>
              </button>
              <span v-if="s.authHeaderName" class="text-muted/50 shrink-0">·</span>
              <span v-if="s.authHeaderName" class="font-mono text-[10px] text-muted/80 truncate">{{ s.authHeaderName }}</span>
              <span class="text-muted/50 shrink-0">·</span>
              <span class="font-mono text-[10px] text-muted/70 truncate">{{ webhookIngressUrl(s.src) }}</span>
              <span class="text-muted/50 shrink-0">·</span>
              <span class="text-[10px] text-muted/80 whitespace-nowrap shrink-0">{{ webhookSessionModeLabel(s.sessionMode) }}</span>
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <select
                class="h-7 max-w-[7.5rem] rounded-md border border-border bg-card px-1.5 text-[10px] text-muted cursor-pointer disabled:opacity-50"
                :value="s.sessionMode ?? 'per_delivery'"
                :disabled="updatingSessionModeSrc === s.src"
                :title="SESSION_MODE_HINT"
                @change="updateWebhookSessionMode(s, ($event.target as HTMLSelectElement).value as WebhookSessionMode)"
              >
                <option value="daily">{{ t('settings.automation.modeDaily') }}</option>
                <option value="per_delivery">{{ t('settings.automation.modePerDelivery') }}</option>
              </select>
              <button
                class="h-7 w-7 rounded-md inline-flex items-center justify-center shrink-0 disabled:opacity-40 disabled:cursor-not-allowed"
                :class="webhookViewSessionId(s)
                  ? 'border border-border bg-hover text-foreground hover:bg-hover cursor-pointer'
                  : 'border border-border text-muted cursor-not-allowed'"
                :title="webhookViewSessionId(s) ? t('settings.automation.viewSessionSrc') : t('settings.automation.noSessionSrc')"
                :disabled="!webhookViewSessionId(s)"
                @click="viewWebhookSession(s)"
              >
                <MessagesSquare class="w-3.5 h-3.5" />
              </button>
              <button
                class="h-7 w-7 rounded-md border border-border hover:bg-hover inline-flex items-center justify-center shrink-0 cursor-pointer text-muted disabled:opacity-40 disabled:cursor-not-allowed"
                :disabled="revealingWebhookTokenSrc === s.src"
                :title="revealingWebhookTokenSrc === s.src ? t('settings.automation.fetchingToken') : t('settings.automation.copyCurl')"
                @click="copyWebhookCurl(s)"
              >
                <Check v-if="copiedWebhookCurlSrc === s.src" class="w-3.5 h-3.5 text-success" />
                <Copy v-else class="w-3.5 h-3.5" />
              </button>
              <button
                class="h-7 w-7 rounded-md border inline-flex items-center justify-center shrink-0 cursor-pointer disabled:opacity-50"
                :class="pendingDeleteWebhookSrc === s.src
                  ? 'border-danger/40 bg-danger/10 text-danger hover:bg-danger/15'
                  : 'border-border hover:bg-hover text-muted'"
                :title="pendingDeleteWebhookSrc === s.src ? t('settings.automation.confirmDeleteSource') : t('settings.automation.deleteSource')"
                :disabled="clearingWebhookSrc === s.src"
                @click="removeWebhookSource(s.src)"
              >
                <Trash2 class="w-3.5 h-3.5" />
              </button>
              <button
                v-if="pendingDeleteWebhookSrc === s.src"
                class="h-7 w-7 rounded-md border border-border hover:bg-hover inline-flex items-center justify-center text-muted cursor-pointer shrink-0"
                :title="t('common.cancel')"
                @click="cancelDeleteWebhookSource"
              >
                <X class="w-3.5 h-3.5" />
              </button>
            </div>
          </div>
        </div>

        <!-- Create form -->
        <div v-if="showWebhookForm" class="rounded-lg border border-accent/30 bg-accent/5 p-4 space-y-3">
          <div class="flex items-end gap-4 min-w-0">
            <label class="block shrink-0 space-y-2">
              <div class="flex h-[14px] items-center">
                <span class="text-[11px] text-muted whitespace-nowrap">{{ t('settings.automation.sourceId') }}</span>
              </div>
              <input
                v-model="webhookSrcInput"
                class="input-base w-[20ch] max-w-[20ch] font-mono text-[12px]"
                placeholder="github"
                :disabled="settingToken"
              />
            </label>
            <label class="block flex-1 min-w-0 space-y-2">
              <div class="flex h-[14px] items-center gap-1">
                <span class="text-[11px] text-muted whitespace-nowrap">Token</span>
                <span
                  class="inline-flex items-center text-muted hover:text-foreground transition-colors cursor-help shrink-0"
                  :title="TOKEN_HINT"
                >
                  <AlertCircle class="w-3.5 h-3.5 pointer-events-none" />
                </span>
              </div>
              <div class="flex items-center gap-2 min-w-0">
                <input
                  v-model="tokenInput"
                  type="password"
                  class="input-base flex-1 min-w-0 font-mono text-[12px]"
                  :placeholder="t('settings.automation.bearerOnce')"
                  autocomplete="new-password"
                  spellcheck="false"
                  :disabled="settingToken"
                />
                <button
                  type="button"
                  class="h-9 w-9 rounded-md border border-border hover:bg-hover inline-flex items-center justify-center shrink-0 cursor-pointer text-muted"
                  :title="t('settings.automation.regenToken')"
                  :disabled="settingToken"
                  @click="tokenInput = generateWebhookToken()"
                >
                  <RefreshCw class="w-3.5 h-3.5" />
                </button>
              </div>
            </label>
            <label class="block shrink-0 space-y-2">
              <div class="flex h-[14px] items-center gap-1">
                <span class="text-[11px] text-muted whitespace-nowrap">{{ t('settings.automation.authHeader') }}</span>
                <span
                  class="inline-flex items-center text-muted hover:text-foreground transition-colors cursor-help shrink-0"
                  :title="AUTH_HEADER_HINT"
                >
                  <AlertCircle class="w-3.5 h-3.5 pointer-events-none" />
                </span>
              </div>
              <input
                v-model="authHeaderInput"
                class="input-base w-[24ch] max-w-[24ch] font-mono text-[12px]"
                :placeholder="t('settings.automation.optional')"
                :disabled="settingToken"
              />
            </label>
            <label class="block shrink-0 space-y-2">
              <div class="flex h-[14px] items-center gap-1">
                <span class="text-[11px] text-muted whitespace-nowrap">{{ t('settings.automation.sessionMode') }}</span>
                <span
                  class="inline-flex items-center text-muted hover:text-foreground transition-colors cursor-help shrink-0"
                  :title="SESSION_MODE_HINT"
                >
                  <AlertCircle class="w-3.5 h-3.5 pointer-events-none" />
                </span>
              </div>
              <select
                v-model="sessionModeInput"
                class="input-base w-[9rem] text-[12px] cursor-pointer"
                :disabled="settingToken"
              >
                <option value="daily">{{ t('settings.automation.modeDaily') }}</option>
                <option value="per_delivery">{{ t('settings.automation.modePerDelivery') }}</option>
              </select>
            </label>
          </div>
          <p v-if="webhookFormError" class="text-xs text-danger">{{ webhookFormError }}</p>
          <div class="flex items-center justify-end gap-2 shrink-0">
            <button
              class="h-8 px-3 rounded-md bg-hover hover:bg-hover text-xs text-foreground cursor-pointer"
              @click="showWebhookForm = false"
            >
              {{ t('common.cancel') }}
            </button>
            <button
              class="h-8 px-4 rounded-md bg-accent text-accent-foreground text-xs font-medium hover:opacity-95 cursor-pointer disabled:opacity-50"
              :disabled="settingToken"
              @click="submitWebhookSource"
            >
              {{ settingToken ? t('settings.automation.adding') : t('settings.automation.add') }}
            </button>
          </div>
        </div>

        <div
          class="rounded-lg border border-border/60 bg-card/30 px-3 py-2.5 space-y-1.5 text-[11px] text-muted leading-relaxed"
        >
          <div class="flex items-start gap-1.5 min-w-0">
            <span class="shrink-0 whitespace-nowrap">{{ t('settings.automation.urlTemplate') }}</span>
            <code class="font-mono text-foreground break-all">{{ WEBHOOK_URL_TEMPLATE }}</code>
          </div>
          <div class="min-w-0">
            {{ t('settings.automation.authDefault') }}
            <code class="font-mono text-foreground/90">Authorization: Bearer …</code>
            {{ t('settings.automation.authOr') }}
            <code class="font-mono text-foreground/90">X-Pointer-Token</code>{{ t('settings.automation.authCustom') }}
          </div>
          <div class="min-w-0">
            {{ t('settings.automation.msgPrefer') }}
            <code class="font-mono text-foreground/90">text</code> /
            <code class="font-mono text-foreground/90">message</code>{{ t('settings.automation.msgFallback') }}
          </div>
          <div class="min-w-0" :title="WEBHOOK_REF_BLOCKING">
            {{ t('settings.automation.syncMode') }}
            <code class="font-mono text-foreground/90">"blocking": true</code>{{ t('settings.automation.syncOptional') }}
            <code class="font-mono text-foreground/90">"timeoutSeconds"</code>{{ t('settings.automation.syncRange') }}
          </div>
        </div>
      </div>
      <div v-else-if="loadingWebhook" class="text-xs text-muted">{{ t('settings.automation.loading') }}</div>
    </section>
  </div>
</template>

<style scoped>
.input-base {
  width: 100%;
  height: 2.25rem;
  border-radius: 0.5rem;
  border: 1px solid hsl(var(--border));
  background: hsl(var(--card));
  color: hsl(var(--foreground));
  padding: 0 0.625rem;
  font-size: 0.8125rem;
  outline: none;
}
.input-base:focus {
  border-color: hsl(var(--accent));
}
.overlap-policy-select {
  width: auto;
  max-width: 100%;
  flex: none;
}
textarea.input-base {
  height: auto;
  padding: 0.5rem 0.625rem;
  line-height: 1.4;
}
select.input-base {
  appearance: none;
  color-scheme: light dark;
  /* Custom chevron: appearance:none removes the native arrow, so render one
     ourselves so the control still reads as a dropdown. */
  background-image: url("data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16' viewBox='0 0 24 24' fill='none' stroke='%23a3a3a3' stroke-width='2' stroke-linecap='round' stroke-linejoin='round'><polyline points='6 9 12 15 18 9'/></svg>");
  background-repeat: no-repeat;
  background-position: right 0.5rem center;
  background-size: 0.875rem 0.875rem;
  padding-right: 1.75rem;
}
</style>
