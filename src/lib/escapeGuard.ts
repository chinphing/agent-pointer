import { invoke, isTauri } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

/**
 * macOS consumes Esc in native fullscreen before the DOM sees the keydown, so
 * a fullscreen overlay (image preview, diagram zoom) cannot stop the window
 * from leaving fullscreen. While an overlay holds the guard, the native side
 * swallows Esc and reports it back as this event — the overlay closes, and the
 * window stays fullscreen.
 */
export const ESCAPE_GUARD_EVENT = 'escape-guard://escape'

/** Same origin rules as `runtime.ts`'s `isTauriRuntime` (no import.meta.env here). */
function isTauriRuntime(): boolean {
  if (typeof window === 'undefined') return false
  if (!isTauri()) return false
  const { protocol, hostname } = window.location
  if (protocol === 'tauri:') return true
  if (hostname === 'localhost' || hostname === '127.0.0.1') return true
  if (hostname.endsWith('.localhost')) return true
  return false
}

let activeClose: (() => void) | null = null
let armed = false
let listening = false

function setArmed(next: boolean) {
  if (armed === next) return
  armed = next
  if (!isTauriRuntime()) return
  void invoke('set_escape_guard', { active: next }).catch(err => {
    console.warn('[escapeGuard] set_escape_guard failed', err)
  })
}

/**
 * Hold Esc for an open overlay: native Esc is swallowed and routed to `close`.
 * Returns a release function; the guard disarms once no overlay holds it.
 */
export function holdEscape(close: () => void): () => void {
  activeClose = close
  setArmed(true)
  if (isTauriRuntime() && !listening) {
    listening = true
    void listen(ESCAPE_GUARD_EVENT, () => {
      activeClose?.()
    }).catch(err => {
      listening = false
      console.warn('[escapeGuard] listen failed', err)
    })
  }
  let released = false
  return () => {
    if (released) return
    released = true
    if (activeClose !== close) return
    activeClose = null
    setArmed(false)
  }
}
