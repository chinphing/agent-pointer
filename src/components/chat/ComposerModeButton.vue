<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, type Component } from 'vue'
import { useI18n } from 'vue-i18n'
import { Check, ChevronDown, Settings2 } from 'lucide-vue-next'
import { PERFORMANCE_MODE_OPTIONS, type PerformanceMode } from '../../types/chat'
import { PERFORMANCE_MODE_ICONS } from '../../lib/performanceModeUi'

/** 空档位 = 跟随智能体默认档位（仅 includeDefault 时可选）。 */
type ModeChoiceValue = PerformanceMode | ''

const DEFAULT_MODE_LABEL_KEY = 'settings.automation.performanceModeDefault'

const props = withDefaults(
  defineProps<{
    /** 当前档位；'' 表示跟随智能体默认档位。 */
    mode: ModeChoiceValue
    /** 下拉展开方向：inline 输入框朝下，footer 朝上。 */
    placement?: 'footer' | 'inline'
    /** 下拉右上角的「模型设置」入口；定时任务等没有模型设置页的场景可关闭。 */
    showSettingsLink?: boolean
    /** 是否在下拉里提供「跟随默认」选项（定时任务等需要空档位的场景）。 */
    includeDefault?: boolean
  }>(),
  { placement: 'footer', showSettingsLink: true, includeDefault: false }
)

const emit = defineEmits<{
  select: [mode: ModeChoiceValue]
  openSettings: []
}>()

const { t } = useI18n()

const rootRef = ref<HTMLElement | null>(null)
const open = ref(false)

const modeChoices = computed<{ value: ModeChoiceValue; labelKey: string; icon: Component }[]>(() => {
  const choices = PERFORMANCE_MODE_OPTIONS.map(option => ({
    value: option.value as ModeChoiceValue,
    labelKey: option.labelKey,
    icon: PERFORMANCE_MODE_ICONS[option.value]
  }))
  if (props.includeDefault) {
    choices.unshift({
      value: '',
      labelKey: DEFAULT_MODE_LABEL_KEY,
      icon: PERFORMANCE_MODE_ICONS.standard
    })
  }
  return choices
})

const modeIcon = computed(() =>
  props.mode === '' ? PERFORMANCE_MODE_ICONS.standard : PERFORMANCE_MODE_ICONS[props.mode]
)
const modeLabelKey = computed(() =>
  props.mode === ''
    ? DEFAULT_MODE_LABEL_KEY
    : modeChoices.value.find(option => option.value === props.mode)?.labelKey ?? 'chat.modeStandard'
)

function onDocumentClick(e: MouseEvent) {
  if (!open.value) return
  const root = rootRef.value
  if (root && !root.contains(e.target as Node)) open.value = false
}

onMounted(() => document.addEventListener('click', onDocumentClick))
onBeforeUnmount(() => document.removeEventListener('click', onDocumentClick))

function selectMode(mode: ModeChoiceValue) {
  open.value = false
  emit('select', mode)
}

function openSettings() {
  open.value = false
  emit('openSettings')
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
  <div ref="rootRef" class="relative flex min-w-0 items-center">
    <button
      type="button"
      class="composer-agent-trigger"
      :title="t('chat.modeSettingsTitle')"
      :aria-expanded="open"
      @click="open = !open"
    >
      <component :is="modeIcon" class="w-4 h-4 shrink-0 text-muted" />
      <span class="whitespace-nowrap">{{ t(modeLabelKey) }}</span>
      <ChevronDown class="w-3.5 h-3.5 shrink-0 text-muted" />
    </button>
    <div
      v-if="open"
      class="composer-dropdown composer-mode-dropdown flex flex-col"
      :class="placement === 'inline' ? 'composer-dropdown--down' : 'composer-dropdown--up'"
    >
      <!-- 右上角快速入口：进入智能体设置页设置模型 -->
      <div class="flex items-center justify-between gap-2 px-2 py-1.5 border-b border-border">
        <div class="text-[11px] text-muted font-medium whitespace-nowrap">{{ t('chat.mode') }}</div>
        <button
          v-if="showSettingsLink"
          type="button"
          class="inline-flex items-center gap-1 rounded p-1 text-muted hover:bg-hover hover:text-foreground cursor-pointer transition-colors"
          :title="t('chat.modelSettings')"
          @click="openSettings"
        >
          <Settings2 class="w-3.5 h-3.5" />
        </button>
      </div>
      <div class="p-1 space-y-0.5">
        <button
          v-for="m in modeChoices"
          :key="m.value"
          type="button"
          class="composer-dropdown-item composer-dropdown-item--compact cursor-pointer"
          :class="m.value === mode ? 'composer-dropdown-item-active' : ''"
          @click="selectMode(m.value)"
        >
          <component :is="m.icon" class="w-3.5 h-3.5 shrink-0" />
          <span class="flex-1 whitespace-nowrap">{{ t(m.labelKey) }}</span>
          <Check v-if="m.value === mode" class="h-3.5 w-3.5 shrink-0 text-muted" />
        </button>
      </div>
    </div>
  </div>
</template>
