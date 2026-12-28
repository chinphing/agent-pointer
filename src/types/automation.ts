/**
 * Automation (cron + webhook) types shared by the desktop (Tauri IPC) and web
 * (HTTP) runtimes. Field names are camelCase to match the backend views in
 * `pointer-core` (`CronJobView` / `WebhookConfigView`).
 */

import type { MediaAttachment } from './chat'

export interface CronJob {
  id: string
  label: string
  cronExpr: string
  /** `cron` (recurring) or `once` (one-shot soft-complete). */
  scheduleKind?: string
  /** Original schedule string (e.g. `30m`, `daily@9:30`). */
  scheduleRaw?: string | null
  conversationId: string
  /** Active cron session id (`cron:{jobId}:{yyyymmdd}`); null until first fire. */
  currentSessionId?: string | null
  promptText: string
  leadAgentId?: string | null
  enabled: boolean
  lastRunAtMs?: number | null
  nextRunAtMs?: number | null
  createdAtMs: number
  /**
   * Optional Run → IM delivery spec (e.g. "feishu", "feishu:ou_xxx",
   * "feishu:group:oc_xxx", comma-separated, "all", or "origin" to continue in
   * the origin conversation). Empty / null = no push after the run.
   */
  deliver?: string | null
  /**
   * Conversation where the job was created. When set, the job fires directly
   * in this conversation (keeping its transcript/context) instead of a
   * dedicated `cron:{id}` session.
   */
  originConversationId?: string | null
  /** Last IM delivery error; cleared when a later delivery succeeds. */
  lastDeliveryError?: string | null
  /**
   * Per-job model tier (`fast` / `standard` / `expert`). Null / empty = no
   * override: each run follows the agent default chain.
   */
  performanceMode?: string | null
  /** Task-level expert plugin id; null / empty = no expert. */
  expertId?: string | null
  /** Task-level skill ids. */
  skillIds?: string[]
  /**
   * What happens when the previous run is still active at the next firing:
   * `skip` drops this firing (default), `coalesce` runs once after it ends.
   * One-shot jobs are always `coalesce`.
   */
  overlapPolicy?: 'skip' | 'coalesce' | string | null
  /** Task attachments uploaded into the job's own `cronjob-{id}` conversation. */
  attachments?: MediaAttachment[]
}

export interface CreateCronJobInput {
  id: string
  label: string
  /** Recurring 6-field cron; optional when `schedule` is set. */
  cronExpr?: string
  /** Friendly / one-shot schedule (`30m`, ISO, `daily@9:30`). Preferred. */
  schedule?: string
  /** Ignored by the backend: each cron job owns a dedicated `cron:{id}` session. */
  conversationId?: string
  promptText: string
  leadAgentId?: string | null
  enabled?: boolean
  /** Optional Run → IM delivery spec. See `CronJob.deliver`. */
  deliver?: string | null
  /** Bind the job to an existing conversation to continue in on each fire. */
  originConversationId?: string | null
  /** Optional per-job model tier. Empty / null = follow the agent default. */
  performanceMode?: string | null
  /** Optional task-level expert plugin id; empty string clears it. */
  expertId?: string | null
  /** Optional task-level skill ids; empty array clears them. */
  skillIds?: string[]
  /** Overlap policy (`skip` default / `coalesce`); one-shot schedules always coalesce. */
  overlapPolicy?: 'skip' | 'coalesce' | string | null
  /** Optional task attachments (each needs a `storageRelPath`); empty array clears. */
  attachments?: MediaAttachment[]
}

export interface UpdateCronJobInput {
  /** Editable content fields. Omit to leave unchanged. */
  label?: string
  promptText?: string
  /** Empty string clears the stored agent (falls back to the default). */
  leadAgentId?: string | null
  /** Friendly schedule string (preferred) or 6-field cron. */
  schedule?: string
  cronExpr?: string
  enabled?: boolean
  /** Optional Run → IM deliver spec. Pass empty string to clear. */
  deliver?: string | null
  /** Origin conversation to continue in; pass empty string to clear. */
  originConversationId?: string | null
  /** Optional per-job model tier. Pass empty string to clear the override. */
  performanceMode?: string | null
  /** Optional task-level expert plugin id; pass empty string to clear. */
  expertId?: string | null
  /** Optional task-level skill ids; pass `[]` to clear. */
  skillIds?: string[]
  /** Overlap policy (`skip` / `coalesce`); blank resets to `skip`. */
  overlapPolicy?: 'skip' | 'coalesce' | string | null
  /** Optional task attachments; pass `[]` to clear (files are never deleted). */
  attachments?: MediaAttachment[]
}

/** One channel deliver option from `GET /api/cron-jobs/delivery-targets`. */
export interface CronDeliveryTarget {
  deliver: string
  channel: string
  accountId: string
  label: string
  recipientId: string
  isGroup: boolean
  isHome: boolean
  /** False when the channel is enabled but has no binding yet. */
  bound: boolean
  displayName?: string | null
}

export type WebhookSessionMode = 'daily' | 'per_delivery'

/** One configured webhook ingress source (token omitted on web HTTP API). */
export interface WebhookSource {
  /** URL path segment (`POST /api/webhooks/{src}`). */
  src: string
  /** Full bearer token (desktop IPC only; empty on web after refresh). */
  token?: string
  /** Masked preview (`****` + last 4). */
  preview: string
  /** Full ingress URL (web/server only; empty on desktop). */
  url?: string
  /** Stable source key (`webhook:{src}`). */
  conversationId: string
  /** Active session id; daily = dated, per_delivery = latest delivery. */
  currentSessionId?: string | null
  /** Whether any session for this source has stored messages. */
  hasTranscript: boolean
  /** Custom auth header; omit for default Bearer + X-Pointer-Token. */
  authHeaderName?: string | null
  /** `per_delivery` (default) or `daily`. */
  sessionMode?: WebhookSessionMode
}

/**
 * Webhook config: per-source tokens. Each source has its own Bearer token;
 * ingress rejects requests when the token does not match the `:src` path.
 * `legacyConfigured` indicates the deprecated single global token (applies to
 * all sources until cleared and replaced with per-source tokens).
 */
export interface WebhookConfig {
  sources: WebhookSource[]
  urlTemplate: string
  legacyConfigured: boolean
  legacyPreview?: string | null
}

export interface SetWebhookSourceInput {
  src: string
  token: string
  authHeaderName?: string | null
  sessionMode?: WebhookSessionMode
}

/** Poll response for `GET /api/webhooks/:src/runs/:runId`. */
export interface WebhookRunView {
  runId: string
  status: string
  conversationId: string
  text?: string
  error?: string
}

/** Full bearer token returned by settings reveal API. */
export interface WebhookTokenReveal {
  src: string
  token: string
  preview: string
}

/** Dispatcher per-lane queue waiter (settings UI). */
export interface QueueWaiterView {
  runId: string
  conversationId: string
  triggerSource: string
}

/** Per-lane queue depth in the nested lane registry. */
export interface LaneQueueView {
  lane: string
  active: number
  waiting: number
  maxConcurrent: number
  /** Runs holding a lane slot (running). Prefer over `active` count when present. */
  activeRuns?: QueueWaiterView[]
  waiters: QueueWaiterView[]
}

/** Persisted run still waiting for a lane slot (`runs.status = queued`). */
export interface PendingRunView {
  runId: string
  conversationId: string
  triggerSource: string
  createdAtMs: number
}

import type { BackgroundJobView } from './chat'

/** Combined dispatcher queue snapshot for settings / observability. */
export interface BackgroundJobOccupancyView {
  conversationId: string
  runningCount: number
  jobs?: BackgroundJobView[]
}

export interface RunQueueSnapshot {
  maxConcurrentMain: number
  maxConcurrentCron: number
  lanes: LaneQueueView[]
  pendingRuns: PendingRunView[]
  /** Jobs still queued/running. Independent of dispatcher lanes. */
  backgroundJobs?: BackgroundJobOccupancyView[]
}
