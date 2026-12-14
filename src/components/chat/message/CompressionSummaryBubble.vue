<script setup lang="ts">
import { useI18n } from 'vue-i18n'

const { t } = useI18n()

import { computed, ref } from 'vue'
import { ChevronDown, ChevronRight } from 'lucide-vue-next'
import { parseMarkdown } from '../../../lib/markdownConfig'
import { compressionSummaryBody } from '../../../lib/compressionMessage'
import { useMarkdownCodeCopy } from '../../../composables/useMarkdownCodeCopy'
import { useMarkdownCharts } from '../../../composables/useMarkdownCharts'
import { useMarkdownSvgs } from '../../../composables/useMarkdownSvgs'
import { useMarkdownMermaid } from '../../../composables/useMarkdownMermaid'
import { useMarkdownExternalLinks } from '../../../composables/useMarkdownExternalLinks'

/**
 * Collapsed chip for an auto-compression summary.
 *
 * Takes the raw summary text, not a message row: the same text shows up in the lead
 * thread (`MessageRow`) and inside a sub-agent round (`SubAgentContentBlock`), and both
 * places must collapse it the same way.
 */
const props = defineProps<{ content: string }>()

const expanded = ref(false)
const bodyRef = ref<HTMLElement | null>(null)

const summaryBody = computed(() => compressionSummaryBody(props.content))

const html = computed(() => parseMarkdown(summaryBody.value))

useMarkdownCodeCopy(bodyRef, () => html.value)
useMarkdownCharts(bodyRef, () => html.value)
useMarkdownSvgs(bodyRef, () => html.value)
useMarkdownMermaid(bodyRef, () => html.value)
useMarkdownExternalLinks(bodyRef, () => html.value)
</script>

<template>
  <div class="chat-column px-3" role="group">
    <button
      type="button"
      class="tool-call-trigger py-0.5 inline-flex items-center gap-0.5 text-[11px] text-muted hover:text-foreground/70 transition-colors cursor-pointer"
      :aria-expanded="expanded"
      @click="expanded = !expanded"
    >
      <span>{{ t('chat.s_2cae38') }}</span>
      <component
        :is="expanded ? ChevronDown : ChevronRight"
        class="tool-call-chevron h-3 w-3 shrink-0 hidden"
        aria-hidden="true"
      />
    </button>

    <div
      v-if="expanded && summaryBody.trim()"
      ref="bodyRef"
      class="mt-1 md-body text-[11px] text-muted max-w-none"
      v-html="html"
    />
  </div>
</template>
