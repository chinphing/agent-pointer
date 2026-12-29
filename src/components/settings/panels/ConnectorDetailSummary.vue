<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { X } from 'lucide-vue-next'
import PanelGlyph from '../PanelGlyph.vue'
import { connectorAvatarSrc } from '../../../lib/summonAvatars'
import type { ConnectorView } from '../../../types/connector'

const props = withDefaults(
  defineProps<{
    connector: ConnectorView
    src?: string | null
    connecting?: boolean
    statusLabel?: string
    statusClass?: string
    statusTone?: 'success' | 'warning' | 'idle'
    closeable?: boolean
  }>(),
  { closeable: true }
)

const emit = defineEmits<{
  (e: 'close'): void
}>()

const { t } = useI18n()

const isMarketOnly = computed(() => props.connector.kind === 'market')

const authModeLabel = computed<Record<string, string>>(() => ({
  oauth: t('settings.connectors.authModeOAuth'),
  token: t('settings.connectors.authModeToken'),
  'server-side': t('settings.connectors.authModeServerSide'),
  cli: t('settings.connectors.authModeCli'),
  platform: t('settings.connectors.authModePlatform')
}))

const typeLabel = computed(() => {
  const c = props.connector
  if (c.kind === 'builtin-admin') return t('settings.connectors.typeBuiltin')
  return c.kind === 'cli-only'
    ? t('settings.connectors.typeCli')
    : t('settings.connectors.typeMcp')
})

const resolvedStatusLabel = computed(() => {
  if (props.statusLabel) return props.statusLabel
  const c = props.connector
  if (props.connecting) return t('settings.connectors.connecting')
  const connected = c.enabled && (c.status === 'enabled' || c.status === 'authorized')
  if (connected) return t('settings.connectors.statusConnected')
  const hasCredential = c.status === 'authorized' || (c.tokenConfigured?.length ?? 0) > 0
  if (hasCredential) return t('settings.connectors.statusDisabled')
  return t('settings.connectors.statusNotConnected')
})

const resolvedStatusClass = computed(() => {
  if (props.statusClass) return props.statusClass
  const c = props.connector
  if (props.connecting) return 'text-warning'
  const connected = c.enabled && (c.status === 'enabled' || c.status === 'authorized')
  if (connected) return 'text-foreground'
  const hasCredential = c.status === 'authorized' || (c.tokenConfigured?.length ?? 0) > 0
  if (hasCredential) return 'text-warning'
  return 'text-muted'
})

const resolvedStatusTone = computed<'success' | 'warning' | 'idle'>(() => {
  if (props.statusTone) return props.statusTone
  const c = props.connector
  if (props.connecting) return 'warning'
  const connected = c.enabled && (c.status === 'enabled' || c.status === 'authorized')
  if (connected) return 'success'
  const hasCredential = c.status === 'authorized' || (c.tokenConfigured?.length ?? 0) > 0
  if (hasCredential) return 'warning'
  return 'idle'
})

const statusDotClass = computed(() => {
  if (resolvedStatusTone.value === 'success') return 'bg-success'
  if (resolvedStatusTone.value === 'warning') return 'bg-warning'
  return 'bg-warning'
})

const resolvedSrc = computed(() => {
  if (props.src !== undefined) return props.src
  return connectorAvatarSrc(props.connector.connectorId, props.connector.avatar)
})
</script>

<template>
  <div class="flex items-start justify-between gap-3">
    <div class="flex min-w-0 items-start gap-3">
      <PanelGlyph
        :name="connector.name"
        :seed="connector.connectorId"
        :src="resolvedSrc"
      />
      <div class="min-w-0">
        <h3 class="truncate text-[22px] font-semibold text-foreground">{{ connector.name }}</h3>
        <p
          v-if="!isMarketOnly"
          class="mt-1 truncate font-mono text-[12px] text-muted"
        >{{ connector.connectorId }}</p>
      </div>
    </div>
    <button
      v-if="closeable"
      type="button"
      class="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-[10px] border border-border bg-hover/40 text-muted hover:bg-hover hover:text-foreground cursor-pointer"
      :aria-label="t('common.close')"
      @click="emit('close')"
    >
      <X class="h-4 w-4" aria-hidden="true" />
    </button>
  </div>

  <p v-if="connector.description" class="mt-5 text-[14px] leading-6 text-muted">
    {{ connector.description }}
  </p>

  <div class="mt-5 flex items-center justify-between gap-4 text-[12px]">
    <div v-if="!isMarketOnly" class="flex items-center gap-2 text-muted">
      <span>{{ typeLabel }}</span>
      <span class="opacity-50">·</span>
      <span>{{ authModeLabel[connector.authMode] ?? connector.authMode }}</span>
    </div>
    <div class="ml-auto flex shrink-0 items-center gap-2">
      <span class="h-1.5 w-1.5 rounded-full" :class="statusDotClass"></span>
      <span :class="resolvedStatusClass">{{ resolvedStatusLabel }}</span>
    </div>
  </div>

  <div class="mt-5 border-t border-border"></div>
</template>
