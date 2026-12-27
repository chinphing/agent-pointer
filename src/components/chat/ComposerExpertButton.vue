<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch, type Component } from 'vue'
import { useI18n } from 'vue-i18n'
import { ChevronDown, Sparkles, X } from 'lucide-vue-next'
import { expertAvatarSrc } from '../../lib/summonAvatars'

interface ExpertButtonWorkerOption {
  id: string
  label: string
  icon: Component
}

interface ExpertButtonExpert {
  id: string
  name: string
  avatar?: string | null
}

const props = withDefaults(
  defineProps<{
    /** 当前召唤的专家；为空时按钮显示当前执行智能体。 */
    expert?: ExpertButtonExpert | null
    /** 当前执行智能体图标/名称（无专家时显示）。 */
    agentIcon: Component
    agentLabel: string
    /** 可切换的执行智能体列表。 */
    workers: readonly ExpertButtonWorkerOption[]
    /** 当前执行智能体 id（高亮选中项）。 */
    selectedAgentId?: string
    /** 下拉展开方向：inline 输入框朝下，footer 朝上。 */
    placement?: 'footer' | 'inline'
  }>(),
  { expert: null, selectedAgentId: '', placement: 'footer' }
)

const emit = defineEmits<{
  selectAgent: [id: string]
  clearExpert: []
}>()

const { t } = useI18n()

const rootRef = ref<HTMLElement | null>(null)
const open = ref(false)
const avatarBroken = ref(false)

watch(
  () => props.expert?.id,
  () => {
    avatarBroken.value = false
  }
)

const avatarSrc = computed(() => {
  const expert = props.expert
  if (!expert || avatarBroken.value) return null
  return expertAvatarSrc(expert.id, expert.avatar ?? null)
})

function onDocumentClick(e: MouseEvent) {
  if (!open.value) return
  const root = rootRef.value
  if (root && !root.contains(e.target as Node)) open.value = false
}

onMounted(() => document.addEventListener('click', onDocumentClick))
onBeforeUnmount(() => document.removeEventListener('click', onDocumentClick))

function selectAgent(id: string) {
  open.value = false
  emit('selectAgent', id)
}

/** 关闭下拉；返回是否原本处于打开状态（供 Esc 决定是否 preventDefault）。 */
function close(): boolean {
  const wasOpen = open.value
  open.value = false
  return wasOpen
}

defineExpose({ close })
</script>

<template>
  <div ref="rootRef" class="relative">
    <div class="group relative inline-flex items-center">
      <button
        type="button"
        class="composer-agent-trigger cursor-pointer"
        :title="expert?.name"
        :aria-expanded="open"
        @click="open = !open"
      >
        <template v-if="expert">
          <img
            v-if="avatarSrc"
            :src="avatarSrc"
            alt=""
            class="w-4 h-4 shrink-0 rounded-full object-cover"
            draggable="false"
            @error="avatarBroken = true"
          />
          <Sparkles v-else class="w-4 h-4 shrink-0 text-muted" />
          <span class="whitespace-nowrap">{{ expert.name }}</span>
        </template>
        <template v-else>
          <component :is="agentIcon" class="w-4 h-4 shrink-0 text-muted" />
          <span class="whitespace-nowrap">{{ agentLabel }}</span>
        </template>
        <ChevronDown
          class="w-3.5 h-3.5 shrink-0 text-muted transition-opacity"
          :class="expert ? 'group-hover:opacity-0' : ''"
        />
      </button>
      <button
        v-if="expert"
        type="button"
        class="absolute right-1 top-1/2 inline-flex h-4 w-4 -translate-y-1/2 items-center justify-center rounded text-muted opacity-0 pointer-events-none transition-opacity hover:bg-hover hover:text-foreground group-hover:opacity-100 group-hover:pointer-events-auto cursor-pointer"
        :aria-label="t('chat.addMenuRemove')"
        :title="t('chat.addMenuRemove')"
        @click.stop="emit('clearExpert')"
      >
        <X class="h-3.5 w-3.5" />
      </button>
    </div>

    <div
      v-if="open"
      class="composer-dropdown composer-dropdown--fit"
      :class="placement === 'inline' ? 'composer-dropdown--down' : 'composer-dropdown--up'"
    >
      <div class="px-2 py-1.5 border-b border-border">
        <div class="text-[11px] text-muted font-medium whitespace-nowrap">{{ t('chat.executionAgent') }}</div>
      </div>
      <div class="p-1 space-y-0.5 max-h-60 overflow-y-auto">
        <button
          v-for="w in workers"
          :key="w.id"
          type="button"
          class="composer-dropdown-item composer-dropdown-item--compact cursor-pointer"
          :class="w.id === selectedAgentId ? 'composer-dropdown-item-active' : ''"
          @click="selectAgent(w.id)"
        >
          <component :is="w.icon" class="w-3.5 h-3.5 shrink-0" />
          <span class="whitespace-nowrap">{{ w.label }}</span>
        </button>
      </div>
    </div>
  </div>
</template>
