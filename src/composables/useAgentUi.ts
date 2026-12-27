import { ref, computed, onMounted, type ComputedRef } from 'vue'
import { listAgents } from '../lib/api'
import { resolveAgentUi, resolveLeadAgentUi, type ResolvedAgentUi } from '../lib/agentUi'
import type { AgentDef } from '../types/chat'
import { useSettingsStore } from '../stores/settings'

export const agentsCache = ref<AgentDef[]>([])
let loaded = false
let loadPromise: Promise<AgentDef[]> | null = null

/** Single shared fetch; concurrent callers await the same in-flight request. */
function fetchAgentsCatalog(): Promise<AgentDef[]> {
  if (loadPromise) return loadPromise
  const request = Promise.resolve()
    .then(() => listAgents())
    .then(list => {
      agentsCache.value = list
      loaded = true
      return list
    })
  loadPromise = request
  void request.then(
    () => {
      if (loadPromise === request) loadPromise = null
    },
    () => {
      if (loadPromise === request) loadPromise = null
    }
  )
  return request
}

/** Single shared fetch; concurrent callers await the same in-flight request. */
export function ensureAgentsCatalog(): Promise<AgentDef[]> {
  if (loaded) return Promise.resolve(agentsCache.value)
  return fetchAgentsCatalog()
}

/**
 * Force a fresh `listAgents()` fetch (e.g. after installing an expert plugin so its
 * agent def with `baseAgentId` shows up). Concurrent callers share the in-flight
 * request; `loaded` stays true only after a successful fetch.
 */
export function refreshAgentsCatalog(): Promise<AgentDef[]> {
  loaded = false
  return fetchAgentsCatalog()
}

export function useAgentsCatalog() {
  onMounted(() => {
    void ensureAgentsCatalog().catch(e => console.warn('[agents] list failed', e))
  })
  return agentsCache
}

export function useLeadAgentUi(): {
  leadUi: ComputedRef<ResolvedAgentUi>
  agents: typeof agentsCache
} {
  const settings = useSettingsStore()
  const agents = useAgentsCatalog()
  const leadUi = computed(() => resolveLeadAgentUi(settings.settings, agents.value))
  return { leadUi, agents }
}

export function uiForMessageAgent(
  agentId: string | undefined,
  agentName: string | undefined,
  settings: ReturnType<typeof useSettingsStore>['settings'],
  agents: AgentDef[]
): ResolvedAgentUi {
  const id = agentId?.trim()
  let ui: ResolvedAgentUi
  if (id) {
    const a = agents.find(x => x.id === id)
    ui = a ? resolveAgentUi(a, settings) : resolveLeadAgentUi(settings, agents)
  } else {
    ui = resolveLeadAgentUi(settings, agents)
  }
  // 专家消息：后端 agentId 是 base agent，agentName 才是专家名（如「三维造物师」）。
  const name = agentName?.trim()
  return name ? { ...ui, composerLabel: name } : ui
}
