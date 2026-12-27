/**
 * Shared `/` skill menu state for composer-like inputs (chat Composer, cron job composer).
 *
 * - Trigger detection / filtering / keyboard navigation reuse `lib/composerSlashMenu`.
 * - Applying a skill removes the `/query` token from the draft and hands the skill to the
 *   caller (`onSelectSkill`) — the prompt never keeps `/skillId`.
 * - Esc closes the menu and suppresses it for the rest of the same `/...` token
 *   (continuing to type does not re-open it); clearing the input, blur/focus, or starting
 *   a new `/` after whitespace restores it.
 */
import { computed, ref, toValue, type ComputedRef, type MaybeRefOrGetter, type Ref } from 'vue'
import {
  clampSlashMenuIndex,
  detectSlashTrigger,
  filterSlashSkills,
  isSlashMenuSuppressed,
  moveSlashMenuIndex,
  reconcileSlashSuppression,
  resetSlashSuppression,
  slashTriggerKey,
  suppressSlashTrigger,
  type SlashMenuSkill,
  type SlashSuppression,
  type SlashTrigger
} from '../lib/composerSlashMenu'

export interface UseComposerSlashMenuOptions {
  /** 可被 `/` 调用的技能列表（通常 `skillsStore.skills`）。 */
  skills: MaybeRefOrGetter<readonly SlashMenuSkill[]>
  /** 当前输入元素（Composer 的 textarea 在 iframe 里，需每次取最新节点）。 */
  getTextarea?: () => HTMLTextAreaElement | null
  /** textarea 不可用时的草稿文本兜底。 */
  getText?: () => string
  /** 应用技能时写入新文本（光标由 composable 在 textarea 上设置）。 */
  setText?: (text: string) => void
  /** 选中技能后回调：把技能加入已选技能 chips。 */
  onSelectSkill?: (skill: SlashMenuSkill) => void
  /** 菜单打开 / 查询变化时回调：按需加载目录、关闭加号菜单等。 */
  onOpen?: (trigger: SlashTrigger) => void
  /** 应用技能并改写文本后回调（例如触发 autoResize）。 */
  onApplied?: () => void
}

export interface UseComposerSlashMenuReturn {
  /** 当前激活的 trigger；菜单是否显示以它为准。 */
  trigger: Ref<SlashTrigger | null>
  /** 高亮项下标（随 trigger 变化重置为 0）。 */
  activeIndex: Ref<number>
  /** 过滤并排序后的可选技能。 */
  options: ComputedRef<SlashMenuSkill[]>
  /** 根据输入元素当前文本/光标重新计算 trigger（输入、光标移动时调用）。 */
  refresh: () => void
  /** 正常关闭（应用后 / 打开加号菜单 / 点击外部）：清空 trigger 与 Esc 压制。 */
  close: () => void
  /** Esc 关闭：清空 trigger 并压制本次 `/...` 输入，继续打字不再弹出。 */
  dismiss: () => void
  /** 失焦 / 聚焦 / 清空输入：解除 Esc 压制。 */
  resetSuppression: () => void
  /** 应用技能：删除 `/query`，保持焦点/光标，回调选中技能。 */
  applySkill: (skill: SlashMenuSkill) => void
  /** 处理键盘事件；返回 true 表示已消费（调用方应直接 return）。 */
  handleKeydown: (e: KeyboardEvent) => boolean
  setActiveIndex: (index: number) => void
}

export function useComposerSlashMenu(
  options: UseComposerSlashMenuOptions
): UseComposerSlashMenuReturn {
  const trigger = ref<SlashTrigger | null>(null)
  const activeIndex = ref(0)
  const suppression = ref<SlashSuppression | null>(null)

  const filteredSkills = computed(() =>
    filterSlashSkills(toValue(options.skills), trigger.value?.query ?? '')
  )

  function setActiveIndex(index: number) {
    activeIndex.value = index
  }

  function refresh() {
    const el = options.getTextarea?.() ?? null
    const text = el?.value ?? options.getText?.() ?? ''
    const caret = el ? el.selectionStart ?? text.length : text.length
    const next = detectSlashTrigger(text, caret)
    // trigger 消失（清空 / 空白 / 光标离开该 token）时自动解除 Esc 压制。
    suppression.value = reconcileSlashSuppression(suppression.value, next)
    const effective = isSlashMenuSuppressed(suppression.value, next) ? null : next
    if (slashTriggerKey(effective) !== slashTriggerKey(trigger.value)) {
      activeIndex.value = 0
    }
    trigger.value = effective
    if (effective) options.onOpen?.(effective)
  }

  function close() {
    trigger.value = null
    activeIndex.value = 0
    suppression.value = resetSlashSuppression()
  }

  function dismiss() {
    if (trigger.value) suppression.value = suppressSlashTrigger(trigger.value)
    trigger.value = null
    activeIndex.value = 0
  }

  function resetSuppression() {
    suppression.value = resetSlashSuppression()
  }

  function applySkill(skill: SlashMenuSkill) {
    const currentTrigger = trigger.value
    if (!currentTrigger) return
    const el = options.getTextarea?.() ?? null
    const current = el?.value ?? options.getText?.() ?? ''
    const before = current.slice(0, currentTrigger.start)
    const after = current.slice(currentTrigger.end)
    const nextText = before + after
    const caret = before.length
    options.setText?.(nextText)
    if (el) {
      el.value = nextText
      el.focus()
      el.setSelectionRange(caret, caret)
    }
    close()
    options.onSelectSkill?.(skill)
    options.onApplied?.()
  }

  function handleKeydown(e: KeyboardEvent): boolean {
    if (!trigger.value) return false
    if (e.key === 'Escape') {
      e.preventDefault()
      dismiss()
      return true
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault()
      const count = filteredSkills.value.length
      if (count > 0) {
        activeIndex.value = moveSlashMenuIndex(
          activeIndex.value,
          e.key === 'ArrowDown' ? 1 : -1,
          count
        )
      }
      return true
    }
    if ((e.key === 'Enter' || e.key === 'Tab') && !e.shiftKey) {
      const list = filteredSkills.value
      const chosen = list[clampSlashMenuIndex(activeIndex.value, list.length)]
      if (chosen) {
        e.preventDefault()
        applySkill(chosen)
        return true
      }
    }
    return false
  }

  return {
    trigger,
    activeIndex,
    options: filteredSkills,
    refresh,
    close,
    dismiss,
    resetSuppression,
    applySkill,
    handleKeydown,
    setActiveIndex
  }
}
