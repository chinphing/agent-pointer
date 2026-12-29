<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { LoaderCircle } from 'lucide-vue-next'
import { openExternalUrl } from '../../../lib/openExternalUrl'
import type { ConnectorView, ConnectorTokenSchemaField } from '../../../types/connector'

const props = withDefaults(
  defineProps<{
    connector: ConnectorView
    values: Record<string, string>
    saving: boolean
    error: string
    showIntro?: boolean
  }>(),
  { showIntro: true }
)

const emit = defineEmits<{
  (e: 'save'): void
  (e: 'cancel'): void
  (e: 'update-field', key: string, value: string): void
}>()

const { t, locale } = useI18n()
const isEnglishLocale = computed(() => locale.value.toLowerCase().startsWith('en'))

function tokenText(zh: string | null | undefined, en: string | null | undefined): string {
  return (isEnglishLocale.value ? en : zh) || zh || en || ''
}

function tokenFieldLabel(f: ConnectorTokenSchemaField): string {
  return tokenText(f.label, f.label_en) || f.key
}

function tokenFieldDescription(f: ConnectorTokenSchemaField): string {
  return tokenText(f.description, f.description_en)
}

function tokenFieldPlaceholder(f: ConnectorTokenSchemaField, c: ConnectorView): string {
  if ((c.tokenConfigured ?? []).includes(f.key)) return t('settings.connectors.tokenKeepPlaceholder')
  return tokenText(f.placeholder, f.placeholder_en) || tokenFieldLabel(f)
}

function tokenFieldHelpText(f: ConnectorTokenSchemaField): string {
  return tokenText(f.helpText, f.helpText_en)
}

function tokenFieldHint(f: ConnectorTokenSchemaField): string {
  return tokenFieldDescription(f) || tokenFieldHelpText(f)
}

function tokenDocLabel(c: ConnectorView): string {
  return (
    tokenText(c.tokenSchema?.docLabel, c.tokenSchema?.docLabel_en) ||
    t('settings.connectors.tokenDoc')
  )
}

function openTokenDoc(url: string | null | undefined) {
  if (url) void openExternalUrl(url)
}

function onInput(key: string, event: Event) {
  const target = event.target as HTMLInputElement | null
  if (target) emit('update-field', key, target.value)
}
</script>

<template>
  <div>
    <template v-if="showIntro">
      <h4 class="text-[16px] font-semibold text-foreground">
        {{
          tokenText(connector.tokenSchema?.title, connector.tokenSchema?.title_en) ||
          t('settings.connectors.tokenFormTitle')
        }}
      </h4>
      <p
        v-if="tokenText(connector.tokenSchema?.description, connector.tokenSchema?.description_en)"
        class="mt-2 text-[14px] leading-6 text-muted"
      >
        {{ tokenText(connector.tokenSchema?.description, connector.tokenSchema?.description_en) }}
      </p>
    </template>
    <button
      v-if="connector.tokenSchema?.docUrl && (showIntro || !(connector.tokenSchema?.fields?.length))"
      type="button"
      class="inline-flex text-[13px] text-accent hover:underline cursor-pointer"
      :class="showIntro ? 'mt-2' : ''"
      @click="openTokenDoc(connector.tokenSchema?.docUrl)"
    >
      {{ tokenDocLabel(connector) }}
    </button>
    <p v-if="!(connector.tokenSchema?.fields?.length)" class="mt-3 text-[13px] text-muted">
      {{ t('settings.connectors.tokenNoFields') }}
    </p>
    <div
      v-if="connector.tokenSchema?.fields?.length"
      class="space-y-3.5"
      :class="showIntro ? 'mt-5' : 'mt-3'"
    >
      <div v-for="(f, index) in connector.tokenSchema.fields" :key="f.key">
        <div class="flex items-center justify-between gap-3">
          <label
            class="block text-[13px] font-medium text-foreground"
            :for="`connector-token-${connector.connectorId}-${f.key}`"
          >
            {{ tokenFieldLabel(f) }}
            <span v-if="f.required" class="text-danger">*</span>
          </label>
          <button
            v-if="index === 0 && !showIntro && connector.tokenSchema?.docUrl"
            type="button"
            class="shrink-0 text-[12px] text-accent hover:underline cursor-pointer"
            @click="openTokenDoc(connector.tokenSchema?.docUrl)"
          >
            {{ tokenDocLabel(connector) }}
          </button>
        </div>
        <input
          :id="`connector-token-${connector.connectorId}-${f.key}`"
          :value="values[f.key] ?? ''"
          :type="f.type === 'password' ? 'password' : 'text'"
          class="mt-2 h-12 w-full rounded-xl border border-border bg-card px-4 text-[14px] text-foreground outline-none transition-colors placeholder:text-muted focus:border-accent focus:ring-2 focus:ring-accent/20"
          :placeholder="tokenFieldPlaceholder(f, connector)"
          autocomplete="off"
          spellcheck="false"
          @input="onInput(f.key, $event)"
        />
        <p v-if="tokenFieldHint(f)" class="mt-1.5 text-[12px] leading-5 text-muted">
          <a
            v-if="f.helpUrl && !tokenFieldDescription(f)"
            :href="f.helpUrl"
            target="_blank"
            rel="noopener noreferrer"
            class="text-accent hover:underline"
            @click.prevent="openTokenDoc(f.helpUrl)"
          >{{ tokenFieldHint(f) }}</a>
          <span v-else>{{ tokenFieldHint(f) }}</span>
        </p>
      </div>
    </div>
    <p
      v-if="error"
      class="mt-4 rounded-lg border border-danger/30 bg-danger/10 px-3 py-2 text-[12px] text-danger"
    >
      {{ error }}
    </p>
    <div class="mt-6 flex items-center justify-center gap-3 border-t border-border pt-7">
      <button
        type="button"
        class="inline-flex h-11 w-[88px] items-center justify-center rounded-xl border border-border bg-hover/40 text-[14px] text-foreground transition-colors hover:bg-hover cursor-pointer disabled:opacity-50"
        :disabled="saving"
        @click="emit('cancel')"
      >
        {{ t('common.cancel') }}
      </button>
      <button
        type="button"
        class="inline-flex h-11 w-[132px] items-center justify-center gap-2 rounded-xl bg-accent px-5 text-[14px] font-medium text-accent-foreground transition-opacity hover:opacity-95 cursor-pointer disabled:opacity-50"
        :disabled="saving || !(connector.tokenSchema?.fields?.length)"
        @click="emit('save')"
      >
        <LoaderCircle v-if="saving" class="h-4 w-4 animate-spin" aria-hidden="true" />
        {{
          (connector.tokenConfigured?.length ?? 0) > 0
            ? t('settings.connectors.tokenUpdate')
            : t('settings.connectors.tokenSaveAndConnect')
        }}
      </button>
    </div>
  </div>
</template>
