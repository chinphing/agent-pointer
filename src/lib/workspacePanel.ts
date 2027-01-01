export const GIT_INITIALIZATION_TASK = '请为当前工作区初始化 Git 仓库。先分析项目架构和技术栈，识别构建产物、本地配置、缓存、IDE 文件及敏感文件；检查现有 .gitignore，并结合分析结果决定合适的忽略模板。先向我说明拟采用的方案，再写入或补充 .gitignore，最后执行 git init，并运行 git status 验证初始化结果。'

export const WORKSPACE_PANEL_MIN_WIDTH = 280
export const WORKSPACE_PANEL_DEFAULT_WIDTH = 360
// Keep the fixed cap deliberately above normal desktop widths. The actual limit
// is viewport width minus the left-side chat/navigation area below.
export const WORKSPACE_PANEL_MAX_WIDTH = 2_000
/** 变更审阅视图在宽面板下切到「左文件列表 / 右连续 Diff」分栏的阈值。 */
export const WORKSPACE_REVIEW_SPLIT_MIN_WIDTH = 640

export function clampWorkspacePanelWidth(
  width: number,
  viewportWidth = typeof window === 'undefined' ? 1440 : window.innerWidth
): number {
  const responsiveMax = Math.max(
    WORKSPACE_PANEL_MIN_WIDTH,
    Math.min(WORKSPACE_PANEL_MAX_WIDTH, viewportWidth - 320)
  )
  return Math.round(Math.min(Math.max(width, WORKSPACE_PANEL_MIN_WIDTH), responsiveMax))
}

export function readWorkspacePanelWidth(value: string | null, viewportWidth?: number): number {
  const parsed = value === null ? Number.NaN : Number(value)
  return clampWorkspacePanelWidth(Number.isFinite(parsed) ? parsed : WORKSPACE_PANEL_DEFAULT_WIDTH, viewportWidth)
}

/**
 * Join a workspace-relative path onto the workspace root.
 *
 * `workspaceRoot` 是后端给的**存储契约形态**（`~/...`，家目录外才是绝对路径）。
 * 这里只做字符串拼接，不展开 `~`：真正的展开由后端在访问文件系统前完成
 * （`user_data_paths::expand_home`），前端不猜家目录在哪。
 */
export function workspaceAbsolutePath(workspaceRoot: string, relativePath: string): string {
  const root = workspaceRoot.replace(/[\\/]+$/, '')
  const trimmed = relativePath.trim()
  if (
    trimmed === '~'
    || trimmed.startsWith('~/')
    || trimmed.startsWith('~\\')
    || isAbsoluteFilesystemPath(trimmed)
  ) {
    return trimmed.replace(/[\\/]+$/, '') || trimmed
  }
  const relative = trimmed.replace(/^[\\/]+/, '')
  if (!relative) return root
  const separator = root.includes('\\') && !root.includes('/') ? '\\' : '/'
  return `${root}${separator}${relative.replace(/[\\/]/g, separator)}`
}

export type WorkspaceMarkdownReference =
  | { kind: 'external'; url: string }
  | { kind: 'workspace'; path: string }
  | { kind: 'local'; path: string }
  | { kind: 'unsupported'; label: string }

function decodeReferencePath(value: string): string {
  try {
    return decodeURIComponent(value)
  } catch {
    return value
  }
}

function isAbsoluteFilesystemPath(path: string): boolean {
  return path.startsWith('/') || path.startsWith('\\\\') || /^[A-Za-z]:[\\/]/.test(path)
}

function workspaceRelativePath(workspaceRoot: string, absolutePath: string): string | null {
  const normalizedRoot = workspaceRoot.replace(/\\/g, '/').replace(/\/+$/, '')
  const normalizedPath = absolutePath.replace(/\\/g, '/')
  const caseInsensitive = /^[A-Za-z]:\//.test(normalizedRoot)
  const rootForCompare = caseInsensitive ? normalizedRoot.toLowerCase() : normalizedRoot
  const pathForCompare = caseInsensitive ? normalizedPath.toLowerCase() : normalizedPath
  if (pathForCompare === rootForCompare) return ''
  if (!pathForCompare.startsWith(`${rootForCompare}/`)) return null
  return normalizedPath.slice(normalizedRoot.length + 1)
}

/** 助手正文里约定的工作区文件链接 scheme（见 `_shared/COMMUNICATION_PUBLIC.md`）。 */
export const WORKSPACE_FILE_LINK_SCHEME = 'pointer-file:'

function classifyFilesystemReference(
  workspaceRoot: string,
  absolutePath: string
): WorkspaceMarkdownReference {
  const relative = workspaceRelativePath(workspaceRoot, absolutePath)
  return relative === null
    ? { kind: 'local', path: absolutePath }
    : { kind: 'workspace', path: relative }
}

export function resolveWorkspaceMarkdownReference(
  workspaceRoot: string,
  sourcePath: string,
  href: string
): WorkspaceMarkdownReference {
  const trimmed = href.trim()
  if (!trimmed) return { kind: 'unsupported', label: href }
  let decodedPathPart = decodeReferencePath(trimmed.split('#', 1)[0]!.split('?', 1)[0]!)

  // `pointer-file://…` 不走 URL 解析：`pointer-file://a/b.md` 会把首段 `a`
  // 当成 host 吃掉，只能按字符串剥 scheme。
  const fileLink = /^pointer-file:(.*)$/i.exec(decodedPathPart)
  if (fileLink) {
    // `pointer-file://a/b.md` 是相对路径，`pointer-file:///abs/b.md` 是绝对路径：
    // 先去掉 scheme 的 `//`，剩下还带前导斜杠才算绝对。
    const remainder = fileLink[1]!
    let target = remainder.startsWith('//') ? remainder.slice(2) : remainder.replace(/^[\\/]+/, '')
    if (!target) return { kind: 'unsupported', label: href }
    if (/^\/[A-Za-z]:\//.test(target)) target = target.slice(1)
    if (isAbsoluteFilesystemPath(target)) return classifyFilesystemReference(workspaceRoot, target)
    // 该 scheme 的约定是工作区相对路径，与链接所在文件无关。
    return resolveRelativeReference(workspaceRoot, '', target)
  } else if (isAbsoluteFilesystemPath(decodedPathPart)) {
    // A Windows drive path is parsed as a URL with a one-letter protocol, so
    // filesystem absolutes must be classified before URL handling.
    return classifyFilesystemReference(workspaceRoot, decodedPathPart)
  } else if (!isAbsoluteFilesystemPath(decodedPathPart)) {
    try {
      const url = new URL(trimmed)
      if (url.protocol === 'http:' || url.protocol === 'https:') {
        return { kind: 'external', url: trimmed }
      }
      if (url.protocol === 'file:') {
        let localPath = decodeReferencePath(url.pathname)
        if (/^\/[A-Za-z]:\//.test(localPath)) localPath = localPath.slice(1)
        return classifyFilesystemReference(workspaceRoot, localPath)
      }
      return { kind: 'unsupported', label: trimmed }
    } catch {
      // Relative and absolute filesystem references are handled below.
    }
  }

  const pathPart = decodedPathPart
  if (!pathPart) return { kind: 'unsupported', label: trimmed }
  return resolveRelativeReference(workspaceRoot, sourcePath, pathPart)
}

/** 相对路径引用：以 `sourcePath` 所在目录为基准（`sourcePath` 为空时即工作区根）。 */
export function workspaceFileLinkPath(workspaceRoot: string, href: string): string | null {
  if (!/^pointer-file:/i.test(href.trim())) return null
  const reference = resolveWorkspaceMarkdownReference(workspaceRoot, '', href)
  return reference.kind === 'workspace' ? reference.path : null
}

export type WorkspaceFileLinkTarget = {
  path: string
  /** 1-based 起始行（`#L42`）。 */
  line?: number
  /** 1-based 结束行（`#L42-L50`），缺省表示只高亮 `line` 一行。 */
  endLine?: number
}

/** 解析链接 fragment 里的行号锚点：`#L42` / `#L42-L50`。 */
function parseLineFragment(href: string): { line: number; endLine?: number } | null {
  const hashIndex = href.indexOf('#')
  if (hashIndex < 0) return null
  const fragment = href.slice(hashIndex + 1).split('?', 1)[0]!.trim()
  const match = /^L(\d+)(?:-L?(\d+))?$/i.exec(fragment)
  if (!match) return null
  const line = Number(match[1])
  if (!Number.isFinite(line) || line < 1) return null
  const endLine = match[2] ? Number(match[2]) : undefined
  return endLine && endLine > line ? { line, endLine } : { line }
}

/**
 * `pointer-file:` 链接的完整目标：工作区相对路径 + 可选行号锚点。
 * 非该 scheme、或解析不到工作区路径时返回 null；行号锚点非法时只丢锚点，文件照常打开。
 */
export function workspaceFileLinkTarget(
  workspaceRoot: string,
  href: string
): WorkspaceFileLinkTarget | null {
  const path = workspaceFileLinkPath(workspaceRoot, href)
  if (!path) return null
  return { path, ...(parseLineFragment(href.trim()) ?? {}) }
}
function resolveRelativeReference(
  workspaceRoot: string,
  sourcePath: string,
  pathPart: string
): WorkspaceMarkdownReference {
  const sourceDirectory = sourcePath.replace(/\\/g, '/').split('/').slice(0, -1)
  const parts = [...sourceDirectory]
  let escapedWorkspace = false
  for (const part of pathPart.replace(/\\/g, '/').split('/')) {
    if (!part || part === '.') continue
    if (part === '..') {
      if (parts.length > 0) parts.pop()
      else escapedWorkspace = true
      continue
    }
    parts.push(part)
  }
  if (!escapedWorkspace) return { kind: 'workspace', path: parts.join('/') }

  const unresolved = [...sourceDirectory, pathPart].join('/')
  return { kind: 'local', path: workspaceAbsolutePath(workspaceRoot, unresolved) }
}

export function clampContextMenuPosition(
  clientX: number,
  clientY: number,
  viewportWidth: number,
  viewportHeight: number,
  menuWidth = 208,
  menuHeight = 220
): { left: number; top: number } {
  return {
    left: Math.max(8, Math.min(clientX, viewportWidth - menuWidth - 8)),
    top: Math.max(8, Math.min(clientY, viewportHeight - menuHeight - 8))
  }
}
