<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ChevronLeft, FolderOpen, FolderPlus, X } from 'lucide-vue-next'
import { useWorkspaceChooser } from '../../composables/useWorkspaceChooser'

const props = defineProps<{
  open: boolean
  /** Sandbox browse binds a session env; pass current conversation when available. */
  conversationId?: string
}>()

const emit = defineEmits<{
  (e: 'close'): void
  (e: 'select', path: string): void
}>()

const { t } = useI18n()
const chooser = useWorkspaceChooser()

const selectedRoot = ref('')
const creating = ref(false)
const newFolderName = ref('')
const selecting = ref(false)

const parentPath = computed(() => chooser.listing.value?.parent ?? selectedRoot.value)
const entries = computed(() =>
  (chooser.listing.value?.entries ?? []).filter(e => e.isDir)
)
const canCreate = computed(() => !!chooser.policy.value?.canCreateDirectories)
const roots = computed(() => chooser.policy.value?.selectableRoots ?? [])
/** `.../workspaces` catalog is an index only (sandbox). Local home roots stay selectable. */
const atCatalogRoot = computed(() => {
  const parent = parentPath.value.replace(/\\/g, '/').replace(/\/+$/, '')
  if (parent !== '/data/workspaces' && !/\/workspaces$/.test(parent)) return false
  return roots.value.some(r => r.replace(/\\/g, '/').replace(/\/+$/, '') === parent)
})

watch(
  () => props.open,
  async open => {
    if (!open) return
    creating.value = false
    newFolderName.value = ''
    chooser.error.value = null
    try {
      const policy = await chooser.loadPolicy()
      const root = policy.selectableRoots[0] ?? ''
      selectedRoot.value = root
      if (root) await chooser.browse(root, props.conversationId)
    } catch (e) {
      console.error('[workspace-chooser] open failed', e)
    }
  }
)

async function openRoot(root: string) {
  selectedRoot.value = root
  await chooser.browse(root, props.conversationId)
}

async function enterDir(path: string) {
  await chooser.browse(path, props.conversationId)
}

async function goUp() {
  const parent = parentPath.value.replace(/\\/g, '/')
  if (!parent || roots.value.includes(parent)) return
  const idx = parent.lastIndexOf('/')
  if (idx <= 0) {
    if (selectedRoot.value) await chooser.browse(selectedRoot.value, props.conversationId)
    return
  }
  // Keep leading slash for absolute Unix paths ("/data/workspaces/x" → "/data/workspaces").
  const up = parent.slice(0, idx) || '/'
  await chooser.browse(up, props.conversationId)
}

const canGoUp = computed(() => {
  const parent = parentPath.value.replace(/\\/g, '/')
  if (!parent) return false
  return !roots.value.some(r => r.replace(/\\/g, '/') === parent)
})

async function confirmSelect() {
  if (atCatalogRoot.value) {
    chooser.error.value = t('workspace.chooserCatalogHint')
    return
  }
  await selectPath(parentPath.value.trim())
}

async function selectEntry(path: string) {
  await selectPath(path.trim())
}

async function selectPath(path: string) {
  if (!path || selecting.value) return
  selecting.value = true
  chooser.error.value = null
  try {
    const result = await chooser.select(path, props.conversationId)
    emit('select', result.path)
    emit('close')
  } catch (e) {
    chooser.error.value = e instanceof Error ? e.message : String(e)
    console.error('[workspace-chooser] select failed', e)
  } finally {
    selecting.value = false
  }
}

async function createFolder() {
  const name = newFolderName.value.trim()
  const parent = parentPath.value.trim()
  if (!name || !parent) return
  try {
    await chooser.createDir(parent, name, props.conversationId)
    newFolderName.value = ''
    creating.value = false
  } catch (e) {
    chooser.error.value = e instanceof Error ? e.message : String(e)
    console.error('[workspace-chooser] create dir failed', e)
  }
}
</script>

<template>
  <Teleport to="body">
    <div
      v-if="open"
      class="fixed inset-0 z-[60] flex items-center justify-center bg-foreground/32 p-4"
      @click.self="emit('close')"
    >
      <section
        class="flex max-h-[min(32rem,90vh)] w-full max-w-md flex-col rounded-xl border border-border bg-card p-5 shadow-2xl"
        role="dialog"
        aria-modal="true"
        :aria-label="t('workspace.chooserTitle')"
      >
        <div class="flex items-center justify-between gap-3">
          <h2 class="text-sm font-semibold text-foreground">{{ t('workspace.chooserTitle') }}</h2>
          <button
            type="button"
            class="inline-flex h-7 w-7 items-center justify-center rounded-md text-muted hover:bg-hover hover:text-foreground"
            :title="t('common.close')"
            :aria-label="t('common.close')"
            @click="emit('close')"
          >
            <X class="h-4 w-4" />
          </button>
        </div>

        <div v-if="roots.length > 1" class="mt-3 flex flex-wrap gap-1">
          <button
            v-for="root in roots"
            :key="root"
            type="button"
            class="inline-flex items-center justify-center gap-1.5 rounded-md border border-border px-2.5 py-1.5 text-xs text-foreground transition hover:bg-hover"
            :class="selectedRoot === root ? 'border-accent text-accent' : ''"
            :title="root"
            @click="openRoot(root)"
          >
            <span class="max-w-[9rem] truncate">{{ root }}</span>
          </button>
        </div>

        <div class="mt-3 flex min-w-0 items-center gap-1.5">
          <button
            type="button"
            class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-muted hover:bg-hover hover:text-foreground disabled:opacity-40"
            :disabled="!canGoUp || chooser.loading.value"
            :title="t('workspace.chooserUp')"
            :aria-label="t('workspace.chooserUp')"
            @click="goUp"
          >
            <ChevronLeft class="h-4 w-4" />
          </button>
          <p class="min-w-0 flex-1 truncate font-mono text-[11px] text-muted" :title="parentPath">
            {{ parentPath || '—' }}
          </p>
        </div>

        <div class="mt-2 min-h-0 flex-1 overflow-y-auto rounded-md border border-border">
          <div v-if="chooser.loading.value" class="px-3 py-6 text-center text-xs text-muted">
            {{ t('workspace.chooserLoading') }}
          </div>
          <div
            v-else-if="entries.length === 0"
            class="px-3 py-6 text-center text-xs text-muted"
          >
            {{ t('workspace.chooserEmpty') }}
          </div>
          <button
            v-for="entry in entries"
            :key="entry.path"
            type="button"
            class="flex w-full items-center gap-2 border-b border-border px-3 py-2 text-left text-xs text-foreground last:border-b-0 hover:bg-hover"
            :title="entry.path"
            @click="enterDir(entry.path)"
            @dblclick.prevent="selectEntry(entry.path)"
          >
            <FolderOpen class="h-3.5 w-3.5 shrink-0 text-accent" />
            <span class="min-w-0 truncate">{{ entry.name }}</span>
          </button>
        </div>
        <p v-if="atCatalogRoot && !chooser.loading.value" class="mt-2 text-[11px] text-muted">
          {{ t('workspace.chooserCatalogHint') }}
        </p>

        <div v-if="canCreate" class="mt-2">
          <button
            v-if="!creating"
            type="button"
            class="inline-flex items-center justify-center gap-1.5 rounded-md border border-border px-2.5 py-1.5 text-xs text-foreground transition hover:bg-hover"
            @click="creating = true"
          >
            <FolderPlus class="h-3.5 w-3.5" />
            {{ t('workspace.chooserNewFolder') }}
          </button>
          <div v-else class="flex gap-2">
            <input
              v-model="newFolderName"
              class="min-w-0 flex-1 rounded-md border border-border bg-background px-2.5 py-1.5 text-xs text-foreground outline-none placeholder:text-muted focus:border-accent focus:ring-1 focus:ring-accent/30"
              :placeholder="t('workspace.chooserNewFolderPlaceholder')"
              @keydown.enter.prevent="createFolder"
            >
            <button
              type="button"
              class="inline-flex shrink-0 items-center justify-center rounded-md border border-border px-2.5 py-1.5 text-xs text-foreground hover:bg-hover"
              @click="createFolder"
            >
              {{ t('common.create') }}
            </button>
            <button
              type="button"
              class="inline-flex shrink-0 items-center justify-center rounded-md border border-border px-2.5 py-1.5 text-xs text-foreground hover:bg-hover"
              @click="creating = false; newFolderName = ''"
            >
              {{ t('common.cancel') }}
            </button>
          </div>
        </div>

        <p v-if="chooser.error.value" class="mt-2 text-xs text-danger">{{ chooser.error.value }}</p>

        <div class="mt-4 flex justify-end gap-2">
          <button
            type="button"
            class="inline-flex items-center justify-center rounded-md border border-border px-2.5 py-1.5 text-xs text-foreground hover:bg-hover"
            @click="emit('close')"
          >
            {{ t('common.cancel') }}
          </button>
          <button
            type="button"
            class="rounded-md bg-accent px-3 py-1.5 text-xs font-medium text-accent-foreground transition hover:brightness-105 disabled:cursor-not-allowed disabled:opacity-50"
            :disabled="!parentPath.trim() || atCatalogRoot || selecting || chooser.loading.value"
            :title="atCatalogRoot ? t('workspace.chooserCatalogHint') : undefined"
            @click="confirmSelect"
          >
            {{ selecting ? t('workspace.chooserSelecting') : t('workspace.chooserSelectHere') }}
          </button>
        </div>
      </section>
    </div>
  </Teleport>
</template>
