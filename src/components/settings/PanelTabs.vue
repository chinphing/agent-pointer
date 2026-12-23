<script setup lang="ts">
interface PanelTab {
  id: string
  label: string
  count: number
}

defineProps<{
  tabs: PanelTab[]
  modelValue: string
}>()

const emit = defineEmits<{
  (e: 'update:modelValue', value: string): void
}>()
</script>

<template>
  <div class="flex items-center gap-7 border-b border-border">
    <button
      v-for="tab in tabs"
      :key="tab.id"
      type="button"
      class="relative -mb-px inline-flex items-center gap-1.5 border-b-2 pb-2.5 pt-1 text-sm transition-colors cursor-pointer"
      :class="modelValue === tab.id
        ? 'border-accent font-semibold text-accent'
        : 'border-transparent font-medium text-muted hover:text-foreground'"
      :aria-pressed="modelValue === tab.id"
      @click="emit('update:modelValue', tab.id)"
    >
      {{ tab.label }}
      <span class="tabular-nums">{{ tab.count }}</span>
    </button>
  </div>
</template>
