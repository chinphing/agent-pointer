<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import { FolderOpen, GitBranch, Monitor, SquareTerminal } from 'lucide-vue-next'
import type { WorkspacePrimaryView } from '../../lib/workspaceTabs'

const props = defineProps<{
  /** Rail icon to highlight (doc tabs resolve back to their home view). */
  activeView: WorkspacePrimaryView
  changesCount: number
  terminalCount: number
  desktopAvailable: boolean
}>()

const emit = defineEmits<{
  (e: 'select', view: WorkspacePrimaryView): void
}>()

const { t } = useI18n()

function isActive(view: WorkspacePrimaryView): boolean {
  return props.activeView === view
}
</script>

<template>
  <nav
    class="workspace-rail"
    data-workspace-rail
    :aria-label="t('workspace.railLabel')"
  >
    <button
      type="button"
      class="workspace-rail-btn"
      :class="isActive('files') && 'is-active'"
      :title="t('workspace.filesTab')"
      :aria-label="t('workspace.filesTab')"
      :aria-pressed="isActive('files')"
      @click="emit('select', 'files')"
    >
      <FolderOpen class="workspace-rail-icon" />
    </button>
    <button
      v-if="changesCount > 0"
      type="button"
      class="workspace-rail-btn"
      :class="isActive('changes') && 'is-active'"
      :title="t('workspace.changesTab')"
      :aria-label="t('workspace.changesTab')"
      :aria-pressed="isActive('changes')"
      @click="emit('select', 'changes')"
    >
      <GitBranch class="workspace-rail-icon" />
      <span class="workspace-rail-badge">{{ changesCount }}</span>
    </button>
    <button
      v-if="terminalCount > 0"
      type="button"
      class="workspace-rail-btn"
      :class="isActive('terminal') && 'is-active'"
      :title="t('workspace.debugTerminal')"
      :aria-label="t('workspace.debugTerminal')"
      :aria-pressed="isActive('terminal')"
      @click="emit('select', 'terminal')"
    >
      <SquareTerminal class="workspace-rail-icon" />
      <span class="workspace-rail-badge">{{ terminalCount }}</span>
    </button>
    <button
      v-if="desktopAvailable"
      type="button"
      class="workspace-rail-btn"
      :class="isActive('desktop') && 'is-active'"
      :title="t('workspace.desktopTab')"
      :aria-label="t('workspace.desktopTab')"
      :aria-pressed="isActive('desktop')"
      @click="emit('select', 'desktop')"
    >
      <Monitor class="workspace-rail-icon" />
    </button>
  </nav>
</template>

<style scoped>
/* Collapsed-panel entry: floating capsule pinned to the right edge (Cursor-style). */
.workspace-rail {
  @apply flex shrink-0 flex-col items-center gap-0.5;
  width: 44px;
  margin: 12px 8px 12px 0;
  padding: 6px 0;
  align-self: flex-start;
  border: 1px solid hsl(var(--border));
  border-radius: 14px;
  background: hsl(var(--card));
  box-shadow: 0 2px 8px hsl(var(--foreground) / 0.06);
}
.workspace-rail-btn {
  @apply relative inline-flex h-9 w-9 items-center justify-center rounded-[10px] text-muted transition-colors hover:text-foreground;
}
/* Cursor-style: the active view only darkens the glyph — no tile/background. */
.workspace-rail-btn.is-active {
  @apply text-foreground;
}
.workspace-rail-icon {
  @apply h-[18px] w-[18px];
}
.workspace-rail-badge {
  @apply absolute right-0.5 top-0.5 min-w-3.5 rounded-full bg-hover px-1 text-center text-[9px] font-medium leading-[14px] tabular-nums text-muted;
}
</style>
