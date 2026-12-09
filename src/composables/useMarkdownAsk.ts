import { createApp, nextTick, onBeforeUnmount, onMounted, watch, type App, type Ref } from 'vue'
import AskUserQuestions from '../components/chat/AskUserQuestions.vue'
import { parseAskUserArgs } from '../lib/askUser'
import { decodeAskConfig } from '../lib/markdownAsk'
import { useChatStore } from '../stores/chat'
import { i18n } from '../i18n'

/**
 * Mount `AskUserQuestions` into every `[data-ask-config]` host produced by a
 * ```ask fence.
 *
 * The card is part of the assistant's text, not a tool call, so there is no
 * waiter to resolve: submitting sends the answer as a normal user message and
 * the model picks it up on its next turn.
 */
export function useMarkdownAsk(rootRef: Ref<HTMLElement | null>, tick?: () => unknown) {
  const chat = useChatStore()
  const apps = new Map<HTMLElement, App>()

  function unmountDetached() {
    for (const [node, app] of apps) {
      if (!node.isConnected) {
        app.unmount()
        apps.delete(node)
      }
    }
  }

  function mountHost(node: HTMLElement) {
    if (apps.has(node)) return
    const encoded = node.getAttribute('data-ask-config') ?? ''
    const raw = encoded ? decodeAskConfig(encoded) : null
    const args = raw ? parseAskUserArgs(raw) : null
    if (!args) {
      node.classList.add('md-ask--invalid')
      node.textContent = i18n.global.t('chat.askFenceInvalid')
      return
    }
    const app = createApp(AskUserQuestions, {
      args,
      onSubmit: async (_entries: string[], text: string) => {
        await chat.sendUserMessage(text)
      }
    })
    app.use(i18n)
    app.mount(node)
    apps.set(node, app)
  }

  function attach() {
    const root = rootRef.value
    if (!root) return
    unmountDetached()
    root.querySelectorAll('.md-ask').forEach(node => {
      if (node instanceof HTMLElement) mountHost(node)
    })
  }

  let raf = 0
  function scheduleAttach() {
    if (raf) return
    raf = window.requestAnimationFrame(() => {
      raf = 0
      attach()
    })
  }

  let observer: MutationObserver | null = null

  function bindObserver(root: HTMLElement | null) {
    observer?.disconnect()
    observer = null
    if (!root || typeof MutationObserver === 'undefined') return
    observer = new MutationObserver(mutations => {
      // v-html patches replace the host node; remount so the card survives.
      const touches = mutations.some(mutation =>
        Array.from(mutation.addedNodes).some(
          node => node instanceof HTMLElement && (node.matches('.md-ask') || node.querySelector('.md-ask'))
        )
      )
      if (touches) scheduleAttach()
    })
    observer.observe(root, { childList: true, subtree: true })
  }

  onMounted(() => nextTick(attach))
  watch(rootRef, el => {
    bindObserver(el)
    nextTick(attach)
  })
  if (tick) watch(tick, () => nextTick(attach))
  watch(
    () => apps.size,
    () => nextTick(attach)
  )

  onBeforeUnmount(() => {
    if (raf) window.cancelAnimationFrame(raf)
    observer?.disconnect()
    for (const app of apps.values()) app.unmount()
    apps.clear()
  })
}
