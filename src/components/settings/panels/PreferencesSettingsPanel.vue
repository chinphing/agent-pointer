<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Languages, Palette, User, Volume2 } from 'lucide-vue-next'
import { applyTheme } from '../../../lib/theme'
import { applyUiLocale, normalizeUiLocalePreference } from '../../../lib/uiLocale'
import type { ThemePreference, UiLocalePreference } from '../../../types/chat'
import { useSettingsStore } from '../../../stores/settings'

const { t } = useI18n()
const s = useSettingsStore()

const localeOptions: { value: UiLocalePreference; labelKey: string }[] = [
  { value: 'system', labelKey: 'settings.languageSystem' },
  { value: 'zh-CN', labelKey: 'settings.languageZhCN' },
  { value: 'en', labelKey: 'settings.languageEn' }
]

const themeOptions: { value: ThemePreference; labelKey: string }[] = [
  { value: 'system', labelKey: 'settings.theme.system' },
  { value: 'light', labelKey: 'settings.theme.light' },
  { value: 'dark', labelKey: 'settings.theme.dark' }
]

const uiLocale = ref<UiLocalePreference>(
  normalizeUiLocalePreference(s.userSettings.uiLocale) as UiLocalePreference
)
const theme = ref<ThemePreference>((s.userSettings.theme as ThemePreference) || 'system')
const nickname = ref(s.userSettings.userNickname?.trim() || '')
const playSoundOnFinish = ref(s.userSettings.playSoundOnFinish !== false)
const localeSaving = ref(false)
const themeSaving = ref(false)
const nickSaving = ref(false)
const soundSaving = ref(false)

watch(
  () => s.userSettings.uiLocale,
  v => {
    uiLocale.value = normalizeUiLocalePreference(v) as UiLocalePreference
  }
)
watch(
  () => s.userSettings.theme,
  v => {
    theme.value = (v as ThemePreference) || 'system'
  }
)
watch(
  () => s.userSettings.userNickname,
  v => {
    nickname.value = v?.trim() || ''
  }
)
watch(
  () => s.userSettings.playSoundOnFinish,
  v => {
    playSoundOnFinish.value = v !== false
  }
)

async function onUiLocaleChange(next: UiLocalePreference) {
  const prev = uiLocale.value
  uiLocale.value = next
  localeSaving.value = true
  try {
    await s.saveUser({ uiLocale: next })
    applyUiLocale(next)
    console.info('[settings] uiLocale=%s', next)
  } catch (err) {
    uiLocale.value = prev
    console.error('[settings] failed to save uiLocale', err)
  } finally {
    localeSaving.value = false
  }
}

async function onThemeChange(next: ThemePreference) {
  const prev = theme.value
  theme.value = next
  themeSaving.value = true
  try {
    await s.saveUser({ theme: next })
    applyTheme(next)
    console.info('[settings] theme=%s', next)
  } catch (err) {
    theme.value = prev
    console.error('[settings] failed to save theme', err)
  } finally {
    themeSaving.value = false
  }
}

async function onNicknameBlur() {
  const next = nickname.value.trim()
  const prev = s.userSettings.userNickname?.trim() || ''
  if (next === prev) return
  nickSaving.value = true
  try {
    await s.saveUser({ userNickname: next || undefined })
    console.info('[settings] userNickname updated')
  } catch (err) {
    nickname.value = prev
    console.error('[settings] failed to save userNickname', err)
  } finally {
    nickSaving.value = false
  }
}

async function onPlaySoundToggle(checked: boolean) {
  playSoundOnFinish.value = checked
  soundSaving.value = true
  try {
    await s.saveUser({ playSoundOnFinish: checked })
    console.info('[settings] playSoundOnFinish=%s', checked)
  } catch (err) {
    playSoundOnFinish.value = s.userSettings.playSoundOnFinish !== false
    console.error('[settings] failed to save playSoundOnFinish', err)
  } finally {
    soundSaving.value = false
  }
}

const heading = computed(() => t('settings.sections.preferences'))
</script>

<template>
  <section class="space-y-5" :aria-label="heading">
    <div class="rounded-xl border border-border panel p-5 space-y-3">
      <div class="flex items-center justify-between gap-4">
        <div class="min-w-0">
          <p class="text-sm font-medium text-foreground flex items-center gap-2">
            <Languages class="w-4 h-4 text-accent" />{{ t('settings.language') }}
          </p>
          <p class="mt-1 text-sm text-muted">{{ t('settings.languageHint') }}</p>
        </div>
        <select
          class="h-9 min-w-[8.5rem] shrink-0 rounded-lg border border-border bg-card px-3 text-sm text-foreground outline-none focus:border-accent/50 cursor-pointer disabled:opacity-50"
          :value="uiLocale"
          :disabled="localeSaving"
          :aria-label="t('settings.language')"
          @change="onUiLocaleChange(($event.target as HTMLSelectElement).value as UiLocalePreference)"
        >
          <option v-for="opt in localeOptions" :key="opt.value" :value="opt.value">
            {{ t(opt.labelKey) }}
          </option>
        </select>
      </div>
    </div>

    <div class="rounded-xl border border-border panel p-5 space-y-3">
      <div class="flex items-center justify-between gap-4">
        <div class="min-w-0">
          <p class="text-sm font-medium text-foreground flex items-center gap-2">
            <Palette class="w-4 h-4 text-accent" />{{ t('settings.theme.label') }}
          </p>
          <p class="mt-1 text-sm text-muted">{{ t('settings.theme.hint') }}</p>
        </div>
        <select
          class="h-9 min-w-[8.5rem] shrink-0 rounded-lg border border-border bg-card px-3 text-sm text-foreground outline-none focus:border-accent/50 cursor-pointer disabled:opacity-50"
          :value="theme"
          :disabled="themeSaving"
          :aria-label="t('settings.theme.label')"
          @change="onThemeChange(($event.target as HTMLSelectElement).value as ThemePreference)"
        >
          <option v-for="opt in themeOptions" :key="opt.value" :value="opt.value">
            {{ t(opt.labelKey) }}
          </option>
        </select>
      </div>
    </div>

    <div class="rounded-xl border border-border panel p-5 space-y-3">
      <div class="flex items-center justify-between gap-4">
        <div class="min-w-0">
          <p class="text-sm font-medium text-foreground flex items-center gap-2">
            <User class="w-4 h-4 text-accent" />{{ t('settings.nickname') }}
          </p>
          <p class="mt-1 text-sm text-muted">{{ t('settings.nicknameHint') }}</p>
        </div>
        <input
          v-model="nickname"
          type="text"
          class="h-9 w-44 shrink-0 rounded-lg border border-border bg-card px-3 text-sm text-foreground outline-none focus:border-accent/50 disabled:opacity-50"
          :disabled="nickSaving"
          :aria-label="t('settings.nickname')"
          @blur="onNicknameBlur"
        />
      </div>
    </div>

    <div class="rounded-xl border border-border panel p-5 space-y-3">
      <div class="flex items-center justify-between gap-4">
        <div class="min-w-0">
          <p class="text-sm font-medium text-foreground flex items-center gap-2">
            <Volume2 class="w-4 h-4 text-accent" />{{ t('settings.notify.playSound') }}
          </p>
          <p class="mt-1 text-sm text-muted">{{ t('settings.notify.playSoundHint') }}</p>
        </div>
        <label class="relative inline-flex items-center cursor-pointer shrink-0">
          <input
            type="checkbox"
            class="sr-only peer"
            :checked="playSoundOnFinish"
            :disabled="soundSaving"
            @change="onPlaySoundToggle(($event.target as HTMLInputElement).checked)"
          />
          <div class="settings-toggle-track" />
        </label>
      </div>
    </div>
  </section>
</template>
