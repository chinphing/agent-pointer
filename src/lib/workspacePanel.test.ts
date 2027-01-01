import { describe, expect, it } from 'vitest'
import {
  clampContextMenuPosition,
  clampWorkspacePanelWidth,
  GIT_INITIALIZATION_TASK,
  readWorkspacePanelWidth,
  resolveWorkspaceMarkdownReference,
  workspaceAbsolutePath,
  workspaceFileLinkPath,
  workspaceFileLinkTarget
} from './workspacePanel'

describe('workspacePanel helpers', () => {
  it('provides a Git initialization task that requires project analysis and verification', () => {
    expect(GIT_INITIALIZATION_TASK).toContain('分析项目架构和技术栈')
    expect(GIT_INITIALIZATION_TASK).toContain('构建产物、本地配置、缓存、IDE 文件及敏感文件')
    expect(GIT_INITIALIZATION_TASK).toContain('现有 .gitignore')
    expect(GIT_INITIALIZATION_TASK).toContain('先向我说明拟采用的方案')
    expect(GIT_INITIALIZATION_TASK).toContain('写入或补充 .gitignore')
    expect(GIT_INITIALIZATION_TASK).toContain('git init')
    expect(GIT_INITIALIZATION_TASK).toContain('git status')
  })

  it('clamps persisted panel widths against fixed and viewport limits', () => {
    expect(clampWorkspacePanelWidth(100, 1440)).toBe(280)
    expect(clampWorkspacePanelWidth(900, 1440)).toBe(900)
    expect(clampWorkspacePanelWidth(3_000, 1440)).toBe(1_120)
    expect(clampWorkspacePanelWidth(600, 800)).toBe(480)
    expect(readWorkspacePanelWidth('invalid', 1440)).toBe(360)
    expect(readWorkspacePanelWidth('420', 1440)).toBe(420)
  })

  it('builds platform-appropriate absolute paths from relative workspace entries', () => {
    expect(workspaceAbsolutePath('/tmp/project/', 'src/main.ts')).toBe('/tmp/project/src/main.ts')
    expect(workspaceAbsolutePath('C:\\project\\', 'src/main.ts')).toBe('C:\\project\\src\\main.ts')
  })

  it('does not join an already-absolute path onto the workspace root', () => {
    expect(
      workspaceAbsolutePath(
        '/Users/me/Library/Application Support/PointerApp/session-sandboxes/abc',
        '/Users/me/.pi/agent/models.json'
      )
    ).toBe('/Users/me/.pi/agent/models.json')
    expect(workspaceAbsolutePath('/tmp/project', 'C:\\Users\\me\\file.json')).toBe('C:\\Users\\me\\file.json')
    expect(workspaceAbsolutePath('/tmp/project', '~/Desktop/a.png')).toBe('~/Desktop/a.png')
  })

  it('resolves Markdown links relative to their source file', () => {
    expect(resolveWorkspaceMarkdownReference('/tmp/project', 'docs/guide/index.md', '../api.md#usage'))
      .toEqual({ kind: 'workspace', path: 'docs/api.md' })
    expect(resolveWorkspaceMarkdownReference('/tmp/project', 'README.md', 'docs/setup%20guide.md'))
      .toEqual({ kind: 'workspace', path: 'docs/setup guide.md' })
  })

  it('classifies external and local Markdown links across platforms', () => {
    expect(resolveWorkspaceMarkdownReference('/tmp/project', 'README.md', 'https://example.com/docs'))
      .toEqual({ kind: 'external', url: 'https://example.com/docs' })
    expect(resolveWorkspaceMarkdownReference('/tmp/project', 'README.md', '/tmp/project/docs/api.md'))
      .toEqual({ kind: 'workspace', path: 'docs/api.md' })
    expect(resolveWorkspaceMarkdownReference('C:\\project', 'README.md', 'C:\\project\\docs\\api.md'))
      .toEqual({ kind: 'workspace', path: 'docs/api.md' })
    expect(resolveWorkspaceMarkdownReference('/tmp/project', 'docs/guide.md', '../../outside.md'))
      .toEqual({ kind: 'local', path: '/tmp/project/docs/../../outside.md' })
  })

  it('resolves pointer-file links from assistant content as workspace paths', () => {
    expect(
      resolveWorkspaceMarkdownReference('/tmp/project', '', 'pointer-file://crates/pointer-core/src/agents/mod.rs')
    ).toEqual({ kind: 'workspace', path: 'crates/pointer-core/src/agents/mod.rs' })
    expect(
      resolveWorkspaceMarkdownReference('/tmp/project', 'docs/guide.md', 'pointer-file://src/main.ts#L12')
    ).toEqual({ kind: 'workspace', path: 'src/main.ts' })
    expect(
      resolveWorkspaceMarkdownReference('/tmp/project', '', 'pointer-file:///tmp/project/docs/api.md')
    ).toEqual({ kind: 'workspace', path: 'docs/api.md' })
    expect(
      resolveWorkspaceMarkdownReference('/tmp/project', '', 'pointer-file:///Users/me/outside.md')
    ).toEqual({ kind: 'local', path: '/Users/me/outside.md' })
    expect(resolveWorkspaceMarkdownReference('/tmp/project', '', 'pointer-file://'))
      .toEqual({ kind: 'unsupported', label: 'pointer-file://' })
  })

  it('extracts workspace paths from pointer-file links only', () => {
    expect(workspaceFileLinkPath('/tmp/project', 'pointer-file://src/main.ts')).toBe('src/main.ts')
    expect(workspaceFileLinkPath('/tmp/project', 'pointer-file:///Users/me/outside.md')).toBeNull()
    expect(workspaceFileLinkPath('/tmp/project', 'https://example.com/docs')).toBeNull()
    expect(workspaceFileLinkPath('/tmp/project', 'docs/api.md')).toBeNull()
  })

  it('parses line anchors on pointer-file links', () => {
    expect(workspaceFileLinkTarget('/tmp/project', 'pointer-file://src/main.ts#L42'))
      .toEqual({ path: 'src/main.ts', line: 42 })
    expect(workspaceFileLinkTarget('/tmp/project', 'pointer-file://src/main.ts#L42-L50'))
      .toEqual({ path: 'src/main.ts', line: 42, endLine: 50 })
    expect(workspaceFileLinkTarget('/tmp/project', 'pointer-file://src/main.ts#l7-l9'))
      .toEqual({ path: 'src/main.ts', line: 7, endLine: 9 })
    // 无锚点 / 非法锚点只丢行号，文件照常打开。
    expect(workspaceFileLinkTarget('/tmp/project', 'pointer-file://src/main.ts'))
      .toEqual({ path: 'src/main.ts' })
    expect(workspaceFileLinkTarget('/tmp/project', 'pointer-file://src/main.ts#readme'))
      .toEqual({ path: 'src/main.ts' })
    expect(workspaceFileLinkTarget('/tmp/project', 'pointer-file://src/main.ts#L0'))
      .toEqual({ path: 'src/main.ts' })
    // 非 pointer-file 或解析不到工作区路径 → null。
    expect(workspaceFileLinkTarget('/tmp/project', 'https://example.com/a#L3')).toBeNull()
    expect(workspaceFileLinkTarget('/tmp/project', 'pointer-file:///Users/me/outside.md#L3')).toBeNull()
  })

  it('keeps context menus inside the viewport', () => {
    expect(clampContextMenuPosition(790, 590, 800, 600)).toEqual({ left: 584, top: 372 })
    expect(clampContextMenuPosition(-5, -10, 800, 600)).toEqual({ left: 8, top: 8 })
  })
})
