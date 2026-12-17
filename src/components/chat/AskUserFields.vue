<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { AskUserOption, AskUserQuestion } from '../../lib/askUser'

/**
 * Attached-field controls of a picked option ("附带属性"). Rendered directly
 * under the option that declares them, so the nesting reads at a glance.
 */
const { t } = useI18n()
const props = defineProps<{
  question: AskUserQuestion
  fields: AskUserQuestion[]
  /** `<questionId>.<fieldId>` → current value. */
  values: Record<string, string>
  disabled?: boolean
}>()
const emit = defineEmits<{ set: [field: AskUserQuestion, value: string] }>()

function optionValue(option: AskUserOption): string {
  return option.value?.trim() || option.label
}

function rowsFor(field: AskUserQuestion): AskUserOption[] {
  if (field.kind !== 'boolean') return field.options
  return [
    { label: t('chat.askUserBoolYes'), value: '是' },
    { label: t('chat.askUserBoolNo'), value: '否' }
  ]
}

function valueOf(field: AskUserQuestion): string {
  return props.values[`${props.question.id}.${field.id}`] ?? ''
}
</script>

<template>
  <div class="space-y-1.5">
    <div
      v-for="field in fields"
      :key="field.id"
      class="flex min-w-0 items-center justify-between gap-3"
    >
      <span
        class="min-w-0 truncate text-[11.5px] leading-5 text-muted"
        :title="field.title"
      >{{ field.title }}</span>
      <div class="flex min-w-0 shrink-0 items-center gap-1.5">
        <template v-if="field.kind === 'enum' || field.kind === 'boolean'">
          <button
            v-for="option in rowsFor(field)"
            :key="optionValue(option)"
            type="button"
            class="max-w-full whitespace-normal break-words rounded-md border px-2 py-0.5 text-[11.5px] leading-5 transition-colors disabled:cursor-default"
            :class="valueOf(field) === optionValue(option)
              ? 'border-accent bg-accent/10 text-accent'
              : 'border-foreground/20 text-foreground/80 hover:border-foreground/35 hover:bg-hover/50'"
            :disabled="disabled"
            :title="option.label"
            @click="emit('set', field, optionValue(option))"
          >{{ option.label }}</button>
        </template>
        <template v-else-if="field.kind === 'date'">
          <input
            type="date"
            class="rounded-md border border-foreground/15 bg-background px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none focus:border-accent"
            :value="valueOf(field)"
            :disabled="disabled"
            @input="emit('set', field, ($event.target as HTMLInputElement).value)"
          >
        </template>
        <template v-else>
          <span class="flex min-w-0 items-stretch overflow-hidden rounded-md border border-foreground/15 bg-background focus-within:border-accent">
            <input
              :type="field.kind === 'number' ? 'number' : 'text'"
              class="w-20 min-w-0 bg-transparent px-2 py-0.5 text-[11.5px] leading-5 text-foreground outline-none placeholder:text-muted/80"
              :value="valueOf(field)"
              :placeholder="field.placeholder ?? ''"
              :disabled="disabled"
              @input="emit('set', field, ($event.target as HTMLInputElement).value)"
            >
            <span
              v-if="field.unit"
              class="flex shrink-0 items-center border-l border-foreground/15 bg-foreground/5 px-1.5 text-[11px] text-muted"
            >{{ field.unit }}</span>
          </span>
        </template>
      </div>
    </div>
  </div>
</template>
