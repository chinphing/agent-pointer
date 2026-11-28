import { describe, expect, it } from 'vitest'
import {
  activeConversationIdsFromQueueSnapshot,
  backgroundJobOccupancyFromQueueSnapshot,
  queuedConversationIdsFromQueueSnapshot,
  runningConversationIdsFromQueueSnapshot,
} from './dispatcherRunSync'
import type { RunQueueSnapshot } from '../../types/automation'

describe('runningConversationIdsFromQueueSnapshot', () => {
  it('prefers activeRuns over waiters/pending', () => {
    const snapshot: RunQueueSnapshot = {
      maxConcurrentMain: 4,
      maxConcurrentCron: 4,
      lanes: [
        {
          lane: 'session:conv-active',
          active: 1,
          waiting: 0,
          maxConcurrent: 1,
          activeRuns: [
            {
              runId: 'run-active',
              conversationId: 'conv-active',
              triggerSource: 'ipc',
            },
          ],
          waiters: [],
        },
        {
          lane: 'session:conv-queued',
          active: 0,
          waiting: 1,
          maxConcurrent: 1,
          activeRuns: [],
          waiters: [
            {
              runId: 'run-1',
              conversationId: 'conv-queued',
              triggerSource: 'http_runs',
            },
          ],
        },
      ],
      pendingRuns: [
        {
          runId: 'run-2',
          conversationId: 'conv-pending',
          triggerSource: 'ipc',
          createdAtMs: 1,
        },
      ],
    }

    const running = runningConversationIdsFromQueueSnapshot(snapshot)
    expect(running.has('conv-active')).toBe(true)
    expect(running.has('conv-queued')).toBe(false)
    expect(running.has('conv-pending')).toBe(false)

    const queued = queuedConversationIdsFromQueueSnapshot(snapshot)
    expect(queued.has('conv-queued')).toBe(true)
    expect(queued.has('conv-pending')).toBe(true)
    expect(queued.has('conv-active')).toBe(false)

    const active = activeConversationIdsFromQueueSnapshot(snapshot)
    expect(active.has('conv-active')).toBe(true)
    expect(active.has('conv-queued')).toBe(true)
    expect(active.has('conv-pending')).toBe(true)
  })

  it('falls back to active count when activeRuns missing', () => {
    const snapshot: RunQueueSnapshot = {
      maxConcurrentMain: 4,
      maxConcurrentCron: 4,
      lanes: [
        {
          lane: 'session:conv-legacy',
          active: 1,
          waiting: 0,
          maxConcurrent: 1,
          waiters: [],
        },
      ],
      pendingRuns: [],
    }
    expect(runningConversationIdsFromQueueSnapshot(snapshot).has('conv-legacy')).toBe(true)
  })
})

describe('backgroundJobOccupancyFromQueueSnapshot', () => {
  it('treats missing field as unknown', () => {
    const snapshot: RunQueueSnapshot = {
      maxConcurrentMain: 4,
      maxConcurrentCron: 4,
      lanes: [],
      pendingRuns: []
    }
    expect(backgroundJobOccupancyFromQueueSnapshot(snapshot)).toBeNull()
  })

  it('maps empty list to no occupancy', () => {
    const snapshot: RunQueueSnapshot = {
      maxConcurrentMain: 4,
      maxConcurrentCron: 4,
      lanes: [],
      pendingRuns: [],
      backgroundJobs: []
    }
    const occupancy = backgroundJobOccupancyFromQueueSnapshot(snapshot)
    expect(occupancy).not.toBeNull()
    expect(occupancy?.size).toBe(0)
  })

  it('keeps nested job titles', () => {
    const snapshot: RunQueueSnapshot = {
      maxConcurrentMain: 4,
      maxConcurrentCron: 4,
      lanes: [],
      pendingRuns: [],
      backgroundJobs: [
        {
          conversationId: 'conv-a',
          runningCount: 1,
          jobs: [
            {
              jobId: 'job_term',
              status: 'running',
              kind: 'terminal',
              title: 'python scrape.py'
            }
          ]
        }
      ]
    }
    const occupancy = backgroundJobOccupancyFromQueueSnapshot(snapshot)
    expect(occupancy?.get('conv-a')).toEqual({
      count: 1,
      jobs: [
        {
          jobId: 'job_term',
          status: 'running',
          kind: 'terminal',
          title: 'python scrape.py'
        }
      ]
    })
  })
})
