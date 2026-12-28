<script setup lang="ts">
import { defineAsyncComponent, onMounted, ref, watch } from 'vue'
import { storeToRefs } from 'pinia'
import AppShell from './components/layout/AppShell.vue'
import ChatView from './components/chat/ChatView.vue'
import LoginPage from './components/auth/LoginPage.vue'
import ComputerCompactBar from './components/chat/ComputerCompactBar.vue'
import { useComputerCompactMode } from './composables/useComputerCompactMode'
import { useChannelPairingPrompt } from './composables/useChannelPairingPrompt'
import { useCanOpenSettings, isAdminOnlySettingsSection } from './composables/useAppAdmin'
import { useExternalSkillsImportPrompt } from './composables/useExternalSkillsImportPrompt'
import { useAppUpdater } from './composables/useAppUpdater'
import UpdateReadyBanner from './components/updater/UpdateReadyBanner.vue'
import { useChatStore } from './stores/chat'
import { usePlatformAuthStore } from './stores/platformAuth'
import { useSettingsStore } from './stores/settings'
import { useSkillsStore } from './stores/skills'
import { usePluginsStore } from './stores/plugins'
import { useOrgRecommendationsStore } from './stores/orgRecommendations'
import { useChannelAccessStore } from './stores/channelAccess'
import { isTauriRuntime } from './lib/runtime'
import { initPlatformWebBase } from './lib/platformUrls'
import { migrateLegacyTurnElapsedOnce } from './lib/turnElapsedMigration'
import { refreshOrgCatalog } from './lib/api'

const isDesktopApp = isTauriRuntime()

/** Web login lives on its own page; desktop keeps the in-app panel. */
const LOGIN_PATH = '/login'

function normalizePath(pathname: string): string {
  const trimmed = pathname.replace(/\/+$/, '')
  return trimmed || '/'
}

/** `?next=` is only honoured for same-origin absolute paths. */
function toSafeSameOriginPath(target: string): string {
  if (typeof window === 'undefined') return '/'
  try {
    const resolved = new URL(target, window.location.origin)
    if (resolved.origin !== window.location.origin) return '/'
    return `${resolved.pathname}${resolved.search}${resolved.hash}` || '/'
  } catch {
    return '/'
  }
}

function readLoginNext(): string {
  if (typeof window === 'undefined') return '/'
  const raw = new URLSearchParams(window.location.search).get('next') ?? ''
  return toSafeSameOriginPath(raw)
}

const onLoginRoute = ref(!isDesktopApp && normalizePath(window.location.pathname) === LOGIN_PATH)
const loginNext = ref(readLoginNext())

function goToLogin() {
  const target = normalizePath(window.location.pathname) + window.location.search
  window.location.replace(`${LOGIN_PATH}?next=${encodeURIComponent(target)}`)
}

function leaveLoginPage() {
  window.location.replace(toSafeSameOriginPath(loginNext.value))
}

/** Lazy: keep first paint free of settings / modal / skills graphs. */
const SettingsView = defineAsyncComponent(
  () => import('./components/settings/SettingsDialog.vue')
)
const ChannelPairingModal = defineAsyncComponent(
  () => import('./components/channels/ChannelPairingModal.vue')
)
const TerminalInputModal = defineAsyncComponent(
  () => import('./components/chat/TerminalInputModal.vue')
)
const ExternalSkillsImportModal = defineAsyncComponent(
  () => import('./components/skills/ExternalSkillsImportModal.vue')
)

const chat = useChatStore()
const { terminalInputRequest } = storeToRefs(chat)
const platformAuth = usePlatformAuthStore()
const settings = useSettingsStore()
const skills = useSkillsStore()
const plugins = usePluginsStore()
const orgRecommendations = useOrgRecommendationsStore()
const channelAccess = useChannelAccessStore()

const showSettings = ref(false)
const canOpenSettings = useCanOpenSettings()
const settingsInitialSection = ref('preferences')
const {
  open: pairingModalOpen,
  pendingItem: pairingModalPending,
  dismiss: dismissPairingModal,
  onApproved: onPairingApproved
} = useChannelPairingPrompt()

const {
  open: externalSkillsOpen,
  sources: externalSkillSources,
  totalSkills: externalSkillsTotal,
  importing: externalSkillsImporting,
  checkOnBoot: checkExternalSkillsOnBoot,
  dismiss: dismissExternalSkills,
  importSelected: importExternalSkillsSelected
} = useExternalSkillsImportPrompt()

const {
  isCompact,
  planSummary,
  planLine,
  statusLine,
  twoLines,
  expand: expandComputerCompact,
  stop: stopComputerCompact
} = useComputerCompactMode()

const {
  updateReady,
  updateVersion,
  updateNotes,
  applyUpdateNow,
  dismissReady,
  skipVersion,
} = useAppUpdater()

onMounted(() => {
  // 控制面地址来自运行期绑定（官方包不烧域名）；纯 Web 构建用构建期内联的同一个变量。
  void initPlatformWebBase().catch((e) => {
    // 桌面端读失败要说出来：命令没注册 / IPC 故障，和「没配置地址」是两回事。
    console.warn('[platformUrls] 读取控制面地址失败：', e)
  })
  void Promise.all([platformAuth.load(), onLoginRoute.value ? Promise.resolve() : settings.load()])
    .then(async () => {
      if (!isDesktopApp) {
        if (onLoginRoute.value) {
          if (platformAuth.session.logged_in) {
            leaveLoginPage()
            return
          }
          return
        }
        if (!platformAuth.session.logged_in) {
          goToLogin()
          return
        }
      }
      await channelAccess.load()
      // 启动时先刷新企业目录元数据（只拉元数据，不下载包），让技能页复用内存数据时目录仍是最新。
      // 失败不阻断启动；仅登录后执行一次。standalone 没有控制面：不请求企业目录 / 推荐位。
      const standalone = platformAuth.isStandalone
      if (!standalone) {
        await refreshOrgCatalog().catch(() => {})
      }
      await Promise.all([
        skills.load(),
        plugins.load(),
        standalone ? Promise.resolve() : orgRecommendations.load(true)
      ])
      await checkExternalSkillsOnBoot()
      await chat.init()
      // One-shot, failure-safe: fold the legacy localStorage turn-elapsed blob
      // into `messages.turn_elapsed_ms`, then drop the key. Runs after the
      // first conversation load so the batch never competes with it for the
      // store's write connection; fire-and-forget so a slow batch (19k legacy
      // turns) never delays chat boot.
      void migrateLegacyTurnElapsedOnce()
      if (chat.currentId) {
        void chat.refreshTaskBoard(chat.currentId)
        void chat.refreshSubAgentTaskBoards(chat.currentId)
      }
    })
    .catch(e => console.error('[app boot]', e))

  if (!isDesktopApp) {
    watch(
      () => platformAuth.session.logged_in,
      (loggedIn, wasLoggedIn) => {
        if (loggedIn && onLoginRoute.value) {
          // Signed in on the page itself: bounce to where the user came from.
          leaveLoginPage()
          return
        }
        if (loggedIn && !wasLoggedIn) {
          void channelAccess.load(true)
        }
        if (wasLoggedIn && !loggedIn) {
          channelAccess.reset()
          chat.resetForPlatformLogout()
          goToLogin()
        }
      }
    )
  }
})

function openSettings(section = 'preferences') {
  if (!canOpenSettings.value) {
    console.warn('[app] settings stayed closed: sign in before the settings view can load')
    return
  }
  const admin = platformAuth.isPlatformAdmin || settings.isPlatformAdmin || settings.isLocalAdmin
  const sectionAllowed =
    (isAdminOnlySettingsSection(section) && !admin) ||
    (section === 'channels' && !channelAccess.canManageChannels)
  settingsInitialSection.value = sectionAllowed ? 'preferences' : section
  showSettings.value = true
}

function openAutomation() {
  openSettings('automation')
}

watch(showSettings, open => {
  if (open && isCompact.value) expandComputerCompact()
})
</script>

<template>
  <div class="h-full w-full min-h-0 flex flex-col">
  <LoginPage v-if="onLoginRoute" />
  <template v-else>
  <ComputerCompactBar
    v-if="isCompact"
    :class="isDesktopApp
      ? 'h-full w-full min-h-0'
      : 'fixed bottom-4 right-4 z-[500] w-[min(400px,calc(100vw-32px))] shadow-lg'"
    :plan-summary="planSummary"
    :plan-line="planLine"
    :status-line="statusLine"
    :two-lines="twoLines"
    @expand="expandComputerCompact"
    @stop="stopComputerCompact"
  />
    <template v-else>
      <SettingsView
        v-if="showSettings"
        class="min-h-0 flex-1 overflow-hidden"
        :initial-section="settingsInitialSection"
        @close="showSettings = false"
      />
      <AppShell
        v-else
        class="min-h-0 flex-1 overflow-hidden"
        @open-settings="openSettings"
        @open-automation="openAutomation"
      >
        <ChatView />
      </AppShell>
    </template>
  </template>
  </div>

  <ChannelPairingModal
    v-model:open="pairingModalOpen"
    :pending="pairingModalPending"
    @approved="onPairingApproved"
    @dismiss="dismissPairingModal"
  />

  <ExternalSkillsImportModal
    v-model:open="externalSkillsOpen"
    :sources="externalSkillSources"
    :total-skills="externalSkillsTotal"
    :importing="externalSkillsImporting"
    @dismiss="dismissExternalSkills"
    @import="ids => importExternalSkillsSelected(ids, () => skills.load({ rescan: true }))"
  />

  <TerminalInputModal
    v-if="terminalInputRequest"
    :request="terminalInputRequest"
    @close="chat.dismissTerminalInputModal()"
  />

  <UpdateReadyBanner
    v-if="updateReady"
    :version="updateVersion"
    :notes="updateNotes"
    @apply="applyUpdateNow"
    @dismiss="dismissReady"
    @skip-version="skipVersion"
  />
</template>
