<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { ChevronDown, FileDiff, FileText } from 'lucide-vue-next'
import type { FileChangeSummary } from '../../lib/toolCallDisplay'
import { workspaceRelativeDisplayPathWithFallbacks } from '../../lib/toolCallDisplay'
import { lastTurnFileChanges } from '../../lib/lastTurnFileChanges'
import { useChatStore } from '../../stores/chat'
import { useWorkspacePanelStore } from '../../stores/workspacePanel'
import { useCanOpenSettings } from '../../composables/useAppAdmin'

const props = defineProps<{
  turnId: string
  files: FileChangeSummary[]
  expanded: boolean
}>()

const emit = defineEmits<{
  toggle: []
}>()

const { t } = useI18n()
const chat = useChatStore()
const workspacePanel = useWorkspacePanelStore()
const canOpenSettings = useCanOpenSettings()
const canOpenWorkspace = () => canOpenSettings.value

const displayRoots = computed(() => {
  const conv = chat.current
  const project = chat.projectById(conv?.projectId ?? conv?.pendingProjectId)
  return [conv?.workspaceRoot, project?.workspaceRoot]
})

const singleFile = computed(() => (props.files.length === 1 ? props.files[0] : null))
/** 「本轮改动」段只展示最后一条 lead turn，旧轮次的摘要不给这个入口。 */
const isCurrentTurn = computed(() =>
  lastTurnFileChanges(chat.current?.messages)?.turnId === props.turnId
)

const headerLabel = computed(() => {
  if (singleFile.value) {
    return t('chat.modifiedOneFile', { name: singleFile.value.fileName })
  }
  return t('chat.modifiedFiles', { count: props.files.length })
})

const totals = computed(() => {
  let adds = 0
  let dels = 0
  for (const file of props.files) {
    adds += file.adds
    dels += file.dels
  }
  return { adds, dels }
})

function displayPath(change: FileChangeSummary): string {
  // 后端算好的相对路径优先（见 `FileChangeSummary.relPath`）；历史消息没有这个
  // 字段时才回退到字符串剥离。非工作区路径保持原样，长度自适应交给 CSS sizer。
  if (change.relPath) return change.relPath
  return workspaceRelativeDisplayPathWithFallbacks(change.path, displayRoots.value)
}

function openFile(path: string): void {
  const conversationId = chat.current?.id
  const workspaceRoot = chat.current?.workspaceRoot?.trim()
  if (!props.turnId || !conversationId || !workspaceRoot) {
    console.warn('[ChangeSummary] cannot open turn diff', {
      turnId: props.turnId,
      conversationId,
      hasWorkspace: Boolean(workspaceRoot),
      path
    })
    return
  }
  if (!canOpenWorkspace()) return
  workspacePanel.openTurnDiff({
    conversationId,
    turnId: props.turnId,
    path
  })
}

function onHeaderClick(): void {
  if (singleFile.value) {
    openFile(singleFile.value.path)
    return
  }
  emit('toggle')
}

function openTurnChanges(): void {
  const conversationId = chat.current?.id
  const workspaceRoot = chat.current?.workspaceRoot?.trim()
  if (!conversationId || !workspaceRoot) {
    console.warn('[ChangeSummary] cannot open turn changes', {
      conversationId,
      hasWorkspace: Boolean(workspaceRoot)
    })
    return
  }
  if (!canOpenWorkspace()) return
  workspacePanel.openTurnChanges({ conversationId })
}
</script>

<template>
  <section v-if="files.length" class="change-summary">
    <div v-if="!singleFile" class="change-summary-sizer" aria-hidden="true">
      <div
        v-for="change in files"
        :key="`sizer-${change.path}`"
        class="change-summary-sizer-row"
      >
        <span>{{ displayPath(change) }}</span>
        <span v-if="change.adds > 0">+{{ change.adds }}</span>
        <span v-if="change.dels > 0">-{{ change.dels }}</span>
      </div>
    </div>
    <div class="change-summary-header">
      <button
        type="button"
        class="change-summary-header-main"
        :aria-expanded="singleFile ? undefined : expanded"
        :title="singleFile ? displayPath(singleFile) : undefined"
        @click="onHeaderClick"
      >
        <FileText class="h-3.5 w-3.5 shrink-0 text-muted" />
        <span class="ellipsis-start min-w-0 text-[13px] text-muted">
          <span class="ellipsis-start-content">{{ headerLabel }}</span>
        </span>
        <span
          v-if="totals.adds > 0"
          class="shrink-0 text-[11px] tabular-nums text-green-500"
        >+{{ totals.adds }}</span>
        <span
          v-if="totals.dels > 0"
          class="shrink-0 text-[11px] tabular-nums text-red-500"
        >-{{ totals.dels }}</span>
        <ChevronDown
          v-if="!singleFile"
          class="ml-auto h-3.5 w-3.5 shrink-0 text-muted transition-transform duration-200"
          :class="expanded ? 'rotate-180' : ''"
        />
      </button>
      <button
        v-if="isCurrentTurn"
        type="button"
        class="change-summary-open-turn"
        :title="t('chat.openTurnChanges')"
        :aria-label="t('chat.openTurnChanges')"
        @click="openTurnChanges"
      >
        <FileDiff class="h-3.5 w-3.5" />
      </button>
    </div>

    <div
      v-if="!singleFile"
      class="change-summary-files"
      :class="{ 'is-collapsed': !expanded }"
      :aria-hidden="!expanded"
      :inert="!expanded"
    >
      <button
        v-for="change in files"
        :key="change.path"
        type="button"
        class="change-summary-file"
        :title="displayPath(change)"
        @click="openFile(change.path)"
      >
        <span class="ellipsis-start min-w-0 flex-1 font-mono">
          <span class="ellipsis-start-content">{{ displayPath(change) }}</span>
        </span>
        <span
          v-if="change.adds > 0"
          class="shrink-0 text-green-500 tabular-nums"
        >+{{ change.adds }}</span>
        <span
          v-if="change.dels > 0"
          class="shrink-0 text-red-500 tabular-nums"
        >-{{ change.dels }}</span>
      </button>
    </div>
  </section>
</template>

<style scoped>
.change-summary {
  display: grid;
  grid-template-columns: minmax(0, max-content);
  width: max-content;
  max-width: 100%;
  min-width: 0;
  @apply overflow-hidden rounded-lg border border-border/80 bg-card;
}
.change-summary-sizer {
  grid-column: 1;
  height: 0;
  overflow: hidden;
  visibility: hidden;
  pointer-events: none;
}
.change-summary-sizer-row {
  display: flex;
  width: max-content;
  align-items: center;
  gap: 0.5rem;
  padding: 0 0.75rem;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 12px;
  white-space: nowrap;
}
.change-summary-header {
  grid-column: 1;
  min-width: 0;
  min-height: 34px;
  @apply flex w-full items-center transition-colors hover:bg-hover/40;
}
.change-summary-header-main {
  min-width: 0;
  min-height: 34px;
  @apply flex flex-1 items-center gap-2 pl-3 pr-1 text-left;
}
.change-summary-open-turn {
  @apply mr-1.5 flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded text-muted transition-colors hover:bg-hover hover:text-foreground/85;
}
.change-summary-files {
  grid-column: 1;
  min-width: 0;
  max-height: 12rem;
  overflow-x: hidden;
  overflow-y: auto;
  @apply divide-y divide-border/80 border-t border-border/80;
}
.change-summary-files.is-collapsed {
  max-height: 0;
  overflow: hidden;
  border-top-width: 0;
}
.change-summary-file {
  min-height: 32px;
  width: 100%;
  max-width: 100%;
  min-width: 0;
  box-sizing: border-box;
  @apply flex cursor-pointer items-center gap-2 px-3 text-[12px] text-muted transition-colors hover:bg-hover/40 hover:text-foreground/85;
}
</style>
