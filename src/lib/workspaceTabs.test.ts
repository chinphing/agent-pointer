import { describe, expect, it } from 'vitest'
import {
  filterPreviewTabsForConversation,
  parseWorkspaceTabsStore,
  serializeWorkspaceTabsStore,
  workspaceActiveAfterClose,
  workspacePreviewTabId,
  workspaceRailActiveView,
  workspaceTabIdsToClose
} from './workspaceTabs'

describe('workspace preview tabs', () => {
  const ids = ['file:a.ts', 'diff:a.ts', 'file:b.ts']

  it('deduplicates identity by kind and path', () => {
    expect(workspacePreviewTabId('file', 'a.ts')).toBe('file:a.ts')
    expect(workspacePreviewTabId('diff', 'a.ts')).toBe('diff:a.ts')
    expect(workspacePreviewTabId('turn-diff', 'a.ts', 'turn-1')).toBe('turn-diff:turn-1:a.ts')
  })

  it('selects close scopes', () => {
    expect(workspaceTabIdsToClose(ids, 'diff:a.ts', 'close')).toEqual(['diff:a.ts'])
    expect(workspaceTabIdsToClose(ids, 'diff:a.ts', 'close-others')).toEqual(['file:a.ts', 'file:b.ts'])
    expect(workspaceTabIdsToClose(ids, 'diff:a.ts', 'close-right')).toEqual(['file:b.ts'])
    expect(workspaceTabIdsToClose(ids, 'diff:a.ts', 'close-all')).toEqual(ids)
  })

  it('keeps active tabs or picks right then left after closing', () => {
    expect(workspaceActiveAfterClose(ids, 'file:a.ts', ['file:b.ts'], 'file:b.ts', 'files')).toBe('file:a.ts')
    expect(workspaceActiveAfterClose(ids, 'diff:a.ts', ['diff:a.ts'], 'diff:a.ts', 'changes')).toBe('file:b.ts')
    expect(workspaceActiveAfterClose(ids, 'file:b.ts', ['file:b.ts'], 'file:b.ts', 'files')).toBe('diff:a.ts')
    expect(workspaceActiveAfterClose(['file:a.ts'], 'file:a.ts', ['file:a.ts'], 'file:a.ts', 'files')).toBe('files')
    expect(workspaceActiveAfterClose(ids, 'diff:a.ts', ids, 'diff:a.ts', 'terminal')).toBe('terminal')
  })

  it('keeps file/git tabs but drops other conversations turn-diffs', () => {
    const tabs = [
      { id: 'file:a.ts', kind: 'file' },
      { id: 'diff:a.ts', kind: 'diff' },
      { id: 'turn-diff:t1:a.ts', kind: 'turn-diff', conversationId: 'c1' },
      { id: 'turn-diff:t2:b.ts', kind: 'turn-diff', conversationId: 'c2' }
    ]
    expect(filterPreviewTabsForConversation(tabs, 'c2').map(tab => tab.id)).toEqual([
      'file:a.ts',
      'diff:a.ts',
      'turn-diff:t2:b.ts'
    ])
  })

  it('maps the active view onto a rail icon', () => {
    const tabs = [
      { id: 'file:a.ts', kind: 'file' as const },
      { id: 'diff:a.ts', kind: 'diff' as const },
      { id: 'turn-diff:t1:b.ts', kind: 'turn-diff' as const }
    ]
    expect(workspaceRailActiveView('files', tabs)).toBe('files')
    expect(workspaceRailActiveView('terminal', tabs)).toBe('terminal')
    expect(workspaceRailActiveView('file:a.ts', tabs)).toBe('files')
    expect(workspaceRailActiveView('diff:a.ts', tabs)).toBe('changes')
    expect(workspaceRailActiveView('turn-diff:t1:b.ts', tabs)).toBe('changes')
    // Unknown / closed tab id falls back to Files.
    expect(workspaceRailActiveView('file:missing.ts', tabs)).toBe('files')
  })

  it('parses persisted tabs defensively and keeps the newest conversations', () => {
    expect(parseWorkspaceTabsStore(null)).toEqual({})
    expect(parseWorkspaceTabsStore('not json')).toEqual({})
    expect(parseWorkspaceTabsStore('[]')).toEqual({})

    const raw = JSON.stringify({
      c1: {
        activeView: 'diff:a.ts',
        docTabs: [
          { id: 'file:a.ts', kind: 'file', path: 'a.ts', title: 'a.ts' },
          { id: 'diff:a.ts', kind: 'diff', path: 'a.ts', title: 'a.ts', change: { path: 'a.ts', status: 'M.', staged: true } },
          { id: 'turn-diff:t1:b.ts', kind: 'turn-diff', path: 'b.ts', title: 'b.ts', conversationId: 'c1', turnId: 't1' },
          { id: 'bad', kind: 'weird', path: 'x' },
          null
        ]
      },
      c2: { docTabs: [{ id: 'file:z.ts', kind: 'file', path: 'z.ts' }] }
    })
    const parsed = parseWorkspaceTabsStore(raw)
    expect(parsed.c1!.activeView).toBe('diff:a.ts')
    expect(parsed.c1!.docTabs.map(tab => tab.id)).toEqual(['file:a.ts', 'diff:a.ts', 'turn-diff:t1:b.ts'])
    expect(parsed.c1!.docTabs[1]!.change).toEqual({ path: 'a.ts', status: 'M.', staged: true })
    expect(parsed.c2!.activeView).toBe('files')
    expect(parsed.c2!.docTabs[0]!.title).toBe('z.ts')

    const many: Record<string, { activeView: string; docTabs: [] }> = {}
    for (let i = 0; i < 25; i++) many[`c${i}`] = { activeView: 'files', docTabs: [] }
    const kept = JSON.parse(serializeWorkspaceTabsStore(many, 20)) as Record<string, unknown>
    expect(Object.keys(kept)).toHaveLength(20)
    expect(kept.c0).toBeUndefined()
    expect(kept.c24).toBeDefined()
  })
})
