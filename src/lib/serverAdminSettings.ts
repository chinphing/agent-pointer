import { invoke } from '@tauri-apps/api/core'
import type { TriggerPluginHooksView } from '../types/serverAdmin'
import { isTauriRuntime, WEB_API_BASE } from './runtime'
import { summarizeErrorResponse } from './httpError'

const TIMEOUT_MS = 12_000

async function webRequest<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers)
  if (init?.body && !(init.body instanceof FormData)) {
    headers.set('Content-Type', 'application/json')
  }
  const controller = new AbortController()
  const timeoutId = window.setTimeout(() => controller.abort(), TIMEOUT_MS)
  try {
    const res = await fetch(`${WEB_API_BASE}${path}`, {
      ...init,
      headers,
      credentials: 'include',
      signal: init?.signal ?? controller.signal
    })
    if (!res.ok) {
      throw new Error(await summarizeErrorResponse(res))
    }
    if (res.status === 204 || res.status === 202) return undefined as T
    return await res.json()
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') {
      throw new Error('请求超时，请确认 pointer-server 已启动')
    }
    if (e instanceof TypeError) {
      throw new Error(
        `无法连接 pointer-server（${WEB_API_BASE || '同源 /api'}）。请先运行 npm run server:dev，或使用 Tauri 桌面端本地保存配置。`
      )
    }
    throw e
  } finally {
    window.clearTimeout(timeoutId)
  }
}

export async function getTriggerPluginHooksEnabled(): Promise<boolean> {
  if (isTauriRuntime()) {
    const view = await invoke<TriggerPluginHooksView>('get_trigger_plugin_hooks_enabled')
    return view.enabled
  }
  const view = await webRequest<TriggerPluginHooksView>('/api/system/trigger-plugin-hooks')
  return view.enabled
}

export async function setTriggerPluginHooksEnabled(enabled: boolean): Promise<boolean> {
  if (isTauriRuntime()) {
    const view = await invoke<TriggerPluginHooksView>('set_trigger_plugin_hooks_enabled', {
      enabled
    })
    return view.enabled
  }
  const view = await webRequest<TriggerPluginHooksView>('/api/system/trigger-plugin-hooks', {
    method: 'PUT',
    body: JSON.stringify({ enabled })
  })
  return view.enabled
}
