import type { RunQueueSnapshot } from '../../types/automation'
import type { BackgroundJobView } from '../../types/chat'

/** Conversation ids with a run currently holding a session lane slot. */
export function runningConversationIdsFromQueueSnapshot(
  snapshot: RunQueueSnapshot
): Set<string> {
  const ids = new Set<string>()
  for (const lane of snapshot.lanes) {
    if (!lane.lane.startsWith('session:')) continue
    const fromActiveRuns = Array.isArray(lane.activeRuns) ? lane.activeRuns : []
    if (fromActiveRuns.length > 0) {
      for (const row of fromActiveRuns) {
        const convId = row.conversationId?.trim()
        if (convId) ids.add(convId)
      }
      continue
    }
    // Older servers: only the active count is present.
    if (lane.active > 0) {
      ids.add(lane.lane.slice('session:'.length))
    }
  }
  return ids
}

/**
 * Conversation ids waiting for a lane (in-memory waiters or DB pendingRuns).
 * These are NOT "generating" — only queued behind another run / global cap.
 */
export function queuedConversationIdsFromQueueSnapshot(
  snapshot: RunQueueSnapshot
): Set<string> {
  const running = runningConversationIdsFromQueueSnapshot(snapshot)
  const ids = new Set<string>()
  for (const lane of snapshot.lanes) {
    for (const waiter of lane.waiters) {
      const convId = waiter.conversationId?.trim()
      if (convId && !running.has(convId)) ids.add(convId)
    }
  }
  for (const pending of snapshot.pendingRuns) {
    const convId = pending.conversationId?.trim()
    if (convId && !running.has(convId)) ids.add(convId)
  }
  return ids
}

/**
 * Any conversation with live dispatcher work (running or queued).
 * Used to clear stale UI after Done was dropped; do not treat all as generating.
 */
export function activeConversationIdsFromQueueSnapshot(
  snapshot: RunQueueSnapshot
): Set<string> {
  const ids = runningConversationIdsFromQueueSnapshot(snapshot)
  for (const id of queuedConversationIdsFromQueueSnapshot(snapshot)) {
    ids.add(id)
  }
  return ids
}

/** Server job occupancy. Missing `backgroundJobs` means an older snapshot — skip. */
export type BackgroundJobOccupancyRow = {
  count: number
  jobs: BackgroundJobView[]
}

export function backgroundJobOccupancyFromQueueSnapshot(
  snapshot: RunQueueSnapshot
): Map<string, BackgroundJobOccupancyRow> | null {
  if (!snapshot.backgroundJobs) return null
  const map = new Map<string, BackgroundJobOccupancyRow>()
  for (const row of snapshot.backgroundJobs) {
    const id = row.conversationId?.trim()
    if (!id) continue
    map.set(id, {
      count: Array.isArray(row.jobs) ? row.jobs.length : Math.max(0, Math.floor(Number(row.runningCount) || 0)),
      jobs: Array.isArray(row.jobs) ? row.jobs : []
    })
  }
  return map
}
