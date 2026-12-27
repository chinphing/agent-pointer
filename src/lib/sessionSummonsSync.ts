/**
 * 会话级召唤（expertId / skillIds）跨组件同步。
 *
 * 召唤状态由 Composer 持有并写入（get/setConversationSummons）。其它入口
 * （如 ChatTopBar 选技能目录自动切 coder）直接改会话召唤后调用
 * `notifySessionSummonsChanged`，Composer 监听 revision 重新加载当前会话；
 * 这里只发信号、不落库，避免和 Composer 的 persist 链路重复写。
 */
import { ref } from 'vue'
import { getConversationSummons, setConversationSummons } from './api'
import { fromSessionSummons } from './summonCatalog'

/** 会话召唤被外部改动后自增；Composer watch 它重新加载当前会话。 */
export const sessionSummonsRevision = ref(0)

/** 最近一次被外部改动的会话 id。 */
export const sessionSummonsChangedConversationId = ref<string | null>(null)

/** 通知 Composer：指定会话的召唤状态已在外部被改写（只发信号，不写库）。 */
export function notifySessionSummonsChanged(conversationId: string) {
  const id = conversationId.trim()
  if (!id) return
  sessionSummonsChangedConversationId.value = id
  sessionSummonsRevision.value += 1
}

/**
 * 清掉会话的专家召唤、保留技能 chip（手动切换执行智能体时用）。
 * - 无会话 id / 会话没有 expertId：不做多余写，返回 false；
 * - 写成功才 notify；接口失败只 console.warn，返回 false（不影响调用方的切 agent / 选项目）。
 */
export async function clearConversationSummonExpert(
  conversationId: string | null | undefined
): Promise<boolean> {
  const id = conversationId?.trim() ?? ''
  if (!id) return false
  try {
    const current = fromSessionSummons(await getConversationSummons(id))
    if (!current.expertId) return false
    await setConversationSummons(id, { expertId: null, skillIds: current.skillIds })
    notifySessionSummonsChanged(id)
    return true
  } catch (e) {
    console.warn('[session-summons] clear expert failed', id, e)
    return false
  }
}
