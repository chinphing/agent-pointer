<script setup lang="ts">
import { onUnmounted } from 'vue'
import { useI18n } from 'vue-i18n'
import { Plus, Terminal, X } from 'lucide-vue-next'
import type { SettingsDialogForm } from '../../../composables/useSettingsDialogForm'

const { t } = useI18n()

const props = defineProps<{
  form: SettingsDialogForm
}>()

const {
  debugDumpLlmPrompts,
  rawContentViewEnabled,
  debugSaveComputerCaptures,
  terminalEnvRows,
  addTerminalEnvRow,
  removeTerminalEnvRow,
  saveTerminalEnvRows
} = props.form

let terminalEnvSaveTimer: ReturnType<typeof setTimeout> | null = null
function onTerminalEnvRowChanged() {
  if (terminalEnvSaveTimer) clearTimeout(terminalEnvSaveTimer)
  terminalEnvSaveTimer = setTimeout(() => {
    terminalEnvSaveTimer = null
    saveTerminalEnvRows()
  }, 300)
}

onUnmounted(() => {
  if (terminalEnvSaveTimer) {
    clearTimeout(terminalEnvSaveTimer)
    saveTerminalEnvRows()
  }
})
</script>

<template>
  <section class="space-y-5">
    <div class="rounded-xl border border-border panel p-5">
      <div class="flex items-center justify-between gap-4">
        <div class="min-w-0">
          <p class="text-sm font-medium text-foreground">{{ t('settings.debug.saveRequests') }}</p>
          <p class="mt-1 text-xs text-muted">{{ t('settings.debug.saveRequestsHint') }}</p>
        </div>
        <label class="relative inline-flex items-center cursor-pointer shrink-0">
          <input v-model="debugDumpLlmPrompts" type="checkbox" class="sr-only peer" />
          <div class="settings-toggle-track" />
        </label>
      </div>
    </div>

    <div class="rounded-xl border border-border panel p-5">
      <div class="flex items-center justify-between gap-4">
        <div class="min-w-0">
          <p class="text-sm font-medium text-foreground">{{ t('settings.debug.rawContent') }}</p>
          <p class="mt-1 text-xs text-muted">{{ t('settings.debug.rawContentHint') }}</p>
        </div>
        <label class="relative inline-flex items-center cursor-pointer shrink-0">
          <input v-model="rawContentViewEnabled" type="checkbox" class="sr-only peer" />
          <div class="settings-toggle-track" />
        </label>
      </div>
    </div>

    <div class="rounded-xl border border-border panel p-5">
      <div class="flex items-center justify-between gap-4">
        <div class="min-w-0">
          <p class="text-sm font-medium text-foreground">{{ t('settings.debug.saveCaptures') }}</p>
          <p class="mt-1 text-xs text-muted">{{ t('settings.debug.saveCapturesHint') }}</p>
        </div>
        <label class="relative inline-flex items-center cursor-pointer shrink-0">
          <input v-model="debugSaveComputerCaptures" type="checkbox" class="sr-only peer" />
          <div class="settings-toggle-track" />
        </label>
      </div>
    </div>

    <div class="rounded-xl border border-border panel p-5 space-y-3">
      <div class="flex items-center justify-between gap-2">
        <h4 class="text-sm font-medium text-foreground flex items-center gap-2">
          <Terminal class="w-4 h-4 text-accent" />{{ t('settings.runtime.terminalEnv') }}
        </h4>
        <button
          type="button"
          class="inline-flex items-center gap-1 h-7 px-2.5 rounded-lg bg-accent/10 text-[11px] font-medium text-accent hover:bg-accent/20 cursor-pointer transition-colors shrink-0"
          @click="addTerminalEnvRow(); onTerminalEnvRowChanged()"
        >
          {{ t('settings.runtime.add') }}
          <Plus class="w-3 h-3" />
        </button>
      </div>
      <p class="text-[11px] text-muted">{{ t('settings.runtime.terminalEnvHint') }}</p>

      <div
        v-if="terminalEnvRows.length === 0"
        class="rounded-lg border border-dashed border-border bg-card/40 px-3 py-4 text-center text-[11px] text-muted"
      >
        {{ t('settings.runtime.terminalEnvEmpty') }}
      </div>

      <div v-else class="space-y-2">
        <div
          v-for="row in terminalEnvRows"
          :key="row.id"
          class="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto] gap-2 items-center"
        >
          <input
            v-model="row.key"
            type="text"
            spellcheck="false"
            :placeholder="t('settings.keyAPITOKEN_105c40')"
            class="h-8 px-2.5 rounded-lg bg-card border border-border text-[12px] text-foreground font-mono outline-none focus:border-accent/50 transition-colors min-w-0"
            @input="onTerminalEnvRowChanged"
          />
          <input
            v-model="row.value"
            type="text"
            spellcheck="false"
            placeholder="VALUE"
            class="h-8 px-2.5 rounded-lg bg-card border border-border text-[12px] text-foreground font-mono outline-none focus:border-accent/50 transition-colors min-w-0"
            @input="onTerminalEnvRowChanged"
          />
          <button
            type="button"
            class="p-1.5 rounded-lg text-muted hover:text-destructive hover:bg-destructive/10 cursor-pointer transition-colors shrink-0"
            :title="t('settings.runtime.deleteEnv', { key: row.key || t('settings.runtime.envVarFallback') })"
            :aria-label="t('settings.runtime.deleteEnvAria')"
            @click="removeTerminalEnvRow(row.id); onTerminalEnvRowChanged()"
          >
            <X class="w-3.5 h-3.5" />
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
