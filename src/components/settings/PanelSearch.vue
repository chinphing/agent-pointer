<script setup lang="ts">
import { Search } from 'lucide-vue-next'

const model = defineModel<string>({ default: '' })

defineProps<{
  placeholder: string
}>()
</script>

<template>
  <div class="flex h-9 w-[220px] max-w-full items-center gap-2 rounded-[10px] border border-border bg-card px-3">
    <Search class="h-4 w-4 shrink-0 text-muted" aria-hidden="true" />
    <input
      v-model="model"
      type="text"
      :placeholder="placeholder"
      class="min-w-0 flex-1 border-0 bg-transparent text-[13px] text-foreground outline-none placeholder:text-muted"
    />
  </div>
</template>
