// @vitest-environment node
//
// Pin the "expert lives on the agent button" wiring without mounting Composer.
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

function source(path: string): string {
  return readFileSync(new URL(path, import.meta.url), 'utf8')
}

function sliceBetween(text: string, startMarker: string, endMarker: string): string {
  const start = text.indexOf(startMarker)
  expect(start).toBeGreaterThanOrEqual(0)
  const end = text.indexOf(endMarker, start)
  expect(end).toBeGreaterThan(start)
  return text.slice(start, end)
}

describe('composer expert agent button', () => {
  const composer = source('./Composer.vue')
  const expertButton = source('./ComposerExpertButton.vue')

  it('removes the expert chip from the attachment row and keeps skill chips', () => {
    expect(composer).not.toContain(':label="summonExpertChip.name"')
    expect(composer).not.toContain('@activate="openAddMenuForExperts"')
    expect(composer).not.toContain('function openAddMenuForExperts')
    expect(composer).toContain(
      'const hasSummonChips = computed(() => summonChipSkills.value.length > 0)'
    )
    expect(composer).toContain('v-if="composerAttachments.length || hasSummonChips"')
    expect(composer).toContain('kind="skill"')
  })

  it('renders expert avatar + name on the agent button with a hover remove control', () => {
    // 专家 / 智能体按钮抽成共享组件：头像、名称、Sparkles 回退与 hover 清除按钮都在组件内
    const button = sliceBetween(
      expertButton,
      '<div class="group relative inline-flex items-center">',
      'v-if="open"'
    )
    expect(button).toContain('expert')
    expect(button).toContain('avatarSrc')
    expect(button).toContain('{{ expert.name }}')
    expect(button).toContain('Sparkles')
    expect(button).toContain('group-hover:opacity-100')
    expect(button).toContain("@click.stop=\"emit('clearExpert')\"")
    // 主按钮仍打开执行智能体选择器
    expect(button).toContain('@click="open = !open"')
    // 组件内头像加载失败回退 Sparkles，并在切换专家后重置
    expect(expertButton).toContain('@error="avatarBroken = true"')
    expect(expertButton).toContain("() => props.expert?.id")
    // Composer 把专家 chip、当前智能体与事件接到共享按钮上
    expect(composer).toContain('<ComposerExpertButton')
    expect(composer).toContain(':expert="summonExpertChip"')
    expect(composer).toContain(':agent-icon="currentAgentIcon"')
    expect(composer).toContain(':agent-label="currentAgentLabel"')
    expect(composer).toContain('@select-agent="onExpertButtonSelectAgent"')
    expect(composer).toContain('@clear-expert="clearSummonExpert"')
  })

  it('switches the conversation lead to the expert base agent on summon', () => {
    const apply = sliceBetween(composer, 'async function applySummonExpert', 'async function selectSummonExpert')
    expect(apply).toContain('resolveExpertBaseAgentId(id)')
    expect(apply).toContain("syncConversationLeadAgent(baseId || 'general')")
    const resolve = sliceBetween(composer, 'function findExpertBaseAgentId', 'function syncConversationLeadAgent')
    expect(resolve).toContain('a.pluginId === expertId')
    expect(resolve).toContain('baseAgentId')
    expect(resolve).toContain('refreshAgentsCatalog()')
    expect(resolve).toContain('ensureAgentsCatalog()')
  })

  it('syncs old conversations to the expert base agent when loading summons', () => {
    const load = sliceBetween(composer, 'async function loadSummonsForConversation', 'function persistSummons')
    expect(load).toContain('syncSummonExpertBaseAgent(conversationId, selection.expertId)')
    const sync = sliceBetween(composer, 'async function syncSummonExpertBaseAgent', 'async function applySummonExpert')
    expect(sync).toContain('syncConversationLeadAgent(baseId)')
  })

  it('reloads summons from the server when another entry clears the expert summon', () => {
    const block = sliceBetween(composer, 'watch(sessionSummonsRevision', 'function onKeydown')
    expect(block).toContain("const id = chat.current?.id?.trim() ?? ''")
    expect(block).toContain('void loadSummonsForConversation(id)')
    // 只重新加载，不再 persist
    expect(block).not.toContain('persistSummons')
  })

  it('clears the expert when the user manually switches the execution agent', () => {
    const select = sliceBetween(composer, 'function selectWorkerAgent', 'let composerResizeRaf')
    expect(select).toContain('chat.setConversationAgent(agent.id)')
    expect(select).toContain('clearSummonExpert()')
    // 技能 chip 不清
    expect(select).not.toContain('summonSkillIds')
  })

  it('clearSummonExpert only clears the expert id and persists, without uninstalling anything', () => {
    const body = sliceBetween(composer, 'function clearSummonExpert', 'function onAddMenuUploadFile')
    expect(body).toContain('summonExpertId.value = null')
    expect(body).toContain('void persistSummons()')
    // 只解除召唤，不卸载 / 删除安装包，也不动技能 chip
    expect(body).not.toContain('uninstall')
    expect(body).not.toContain('deletePlugin')
    expect(body).not.toContain('removePlugin')
    expect(body).not.toContain('pluginsStore.')
    expect(body).not.toContain('summonSkillIds')
  })
})
