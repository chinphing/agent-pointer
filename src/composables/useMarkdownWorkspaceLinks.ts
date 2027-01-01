import { nextTick, onBeforeUnmount, watch, type Ref } from 'vue'
import { useChatStore } from '../stores/chat'
import { useWorkspacePanelStore } from '../stores/workspacePanel'
import { useCanOpenSettings } from './useAppAdmin'
import { workspaceFileLinkTarget } from '../lib/workspacePanel'

/**
 * Intercept `pointer-file://` links in markdown HTML (assistant content) and
 * open the target file in the workspace panel.
 *
 * The scheme is an agreement with the model, documented in
 * `crates/pointer-core/src/agents/_shared/COMMUNICATION_PUBLIC.md`.
 */
export function useMarkdownWorkspaceLinks(
  rootRef: Ref<HTMLElement | null>,
  getTickSource: () => string
) {
  const chat = useChatStore()
  const workspacePanel = useWorkspacePanelStore()
  const canOpenSettings = useCanOpenSettings()

  function openLink(href: string) {
    const workspaceRoot = chat.current?.workspaceRoot?.trim()
    const conversationId = chat.current?.id
    const target = workspaceRoot ? workspaceFileLinkTarget(workspaceRoot, href) : null
    if (!workspaceRoot || !conversationId || !target) {
      console.warn('[useMarkdownWorkspaceLinks] cannot open workspace file link', {
        href,
        conversationId,
        hasWorkspace: Boolean(workspaceRoot)
      })
      return
    }
    workspacePanel.openWorkspaceFile({
      conversationId,
      path: target.path,
      ...(target.line ? { line: target.line } : {}),
      ...(target.endLine ? { endLine: target.endLine } : {})
    })
  }

  function onClick(e: MouseEvent) {
    const target = e.target
    if (!(target instanceof Element)) return
    const anchor = target.closest('a')
    if (!anchor || !rootRef.value?.contains(anchor)) return
    const href = anchor.getAttribute('href')
    if (!href || !/^pointer-file:/i.test(href.trim())) return
    e.preventDefault()
    e.stopPropagation()
    if (!canOpenSettings.value) return
    openLink(href)
  }

  let bound: HTMLElement | null = null

  function bind(el: HTMLElement | null) {
    if (bound === el) return
    if (bound) bound.removeEventListener('click', onClick)
    bound = el
    if (bound) bound.addEventListener('click', onClick)
  }

  watch(rootRef, el => bind(el), { immediate: true })
  watch(getTickSource, () => nextTick(() => bind(rootRef.value)))

  onBeforeUnmount(() => bind(null))
}
