import { beforeEach, describe, expect, it } from 'vitest'
import {
  clearTurnStatus,
  recordTurnStatus,
  resetTurnStatusStateForTests,
  turnStatus
} from './turnStatus'

describe('turnStatus', () => {
  beforeEach(() => resetTurnStatusStateForTests())

  it('records and reads a cancelled turn', () => {
    recordTurnStatus('conv-1', 'user-1', 'cancelled')
    expect(turnStatus('conv-1', 'user-1')).toBe('cancelled')
  })

  it('scopes by conversation and by turn', () => {
    recordTurnStatus('conv-1', 'user-1', 'cancelled')
    expect(turnStatus('conv-2', 'user-1')).toBeNull()
    expect(turnStatus('conv-1', 'user-2')).toBeNull()
  })

  it('ignores blank ids instead of recording a blank key', () => {
    recordTurnStatus('', 'user-1', 'cancelled')
    recordTurnStatus('conv-1', '   ', 'cancelled')
    expect(turnStatus('conv-1', 'user-1')).toBeNull()
    expect(turnStatus('', 'user-1')).toBeNull()
  })

  it('treats a missing conversation id as unknown', () => {
    expect(turnStatus(null, 'user-1')).toBeNull()
    expect(turnStatus(undefined, 'user-1')).toBeNull()
  })

  it('clears one turn without touching its neighbours', () => {
    recordTurnStatus('conv-1', 'user-1', 'cancelled')
    recordTurnStatus('conv-1', 'user-2', 'cancelled')
    clearTurnStatus('conv-1', 'user-1')
    expect(turnStatus('conv-1', 'user-1')).toBeNull()
    expect(turnStatus('conv-1', 'user-2')).toBe('cancelled')
  })
})
