// @vitest-environment happy-dom
//
// Shared composer footer buttons: ComposerExpertButton (expert / execution agent) and
// ComposerModeButton (fast / standard / expert). Mounted with real i18n, no stores.
import { createApp, h, nextTick, ref, type App, type Component } from 'vue'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'
import ComposerExpertButton from './ComposerExpertButton.vue'
import ComposerModeButton from './ComposerModeButton.vue'

const StubIcon: Component = { render: () => h('i', { class: 'stub-icon' }) }

const workers = [
  { id: 'general', label: '通用助手', icon: StubIcon },
  { id: 'coder', label: '编程专家', icon: StubIcon }
]

const apps: App[] = []

function mount(render: () => ReturnType<typeof h>): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp({ render })
  app.use(i18n)
  apps.push(app)
  app.mount(host)
  return host
}

afterEach(() => {
  for (const app of apps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('ComposerExpertButton', () => {
  it('shows the current execution agent when no expert is summoned', () => {
    const host = mount(() =>
      h(ComposerExpertButton, {
        expert: null,
        agentIcon: StubIcon,
        agentLabel: '通用助手',
        workers,
        selectedAgentId: 'general'
      })
    )
    const trigger = host.querySelector('button.composer-agent-trigger')!
    expect(trigger.textContent).toContain('通用助手')
    expect(host.querySelector('.stub-icon')).not.toBeNull()
    expect(host.querySelector('img')).toBeNull()
    // 没有专家时不显示 hover 清除按钮
    expect(host.querySelector('button[aria-label]')).toBeNull()
  })

  it('shows expert avatar + name and emits clearExpert from the hover remove control', async () => {
    const onClearExpert = vi.fn()
    const host = mount(() =>
      h(ComposerExpertButton, {
        expert: { id: 'writer', name: '写作专家', avatar: '/tmp/writer.png' },
        agentIcon: StubIcon,
        agentLabel: '通用助手',
        workers,
        selectedAgentId: 'general',
        onClearExpert
      })
    )
    const trigger = host.querySelector('button.composer-agent-trigger')!
    expect(trigger.textContent).toContain('写作专家')
    const img = host.querySelector('img') as HTMLImageElement
    expect(img).not.toBeNull()
    expect(img.getAttribute('src')).toContain('/api/plugins/writer/avatar')

    const remove = host.querySelector('button[aria-label]') as HTMLButtonElement
    expect(remove).toBeTruthy()
    remove.click()
    await nextTick()
    expect(onClearExpert).toHaveBeenCalledTimes(1)
  })

  it('falls back to Sparkles when the expert avatar fails to load', async () => {
    const host = mount(() =>
      h(ComposerExpertButton, {
        expert: { id: 'writer', name: '写作专家', avatar: '/tmp/writer.png' },
        agentIcon: StubIcon,
        agentLabel: '通用助手',
        workers,
        selectedAgentId: 'general'
      })
    )
    const img = host.querySelector('img')!
    img.dispatchEvent(new Event('error'))
    await nextTick()
    expect(host.querySelector('img')).toBeNull()
    expect(host.querySelector('button.composer-agent-trigger svg')).not.toBeNull()
  })

  it('opens the worker list, highlights the selected agent and emits selectAgent', async () => {
    const onSelectAgent = vi.fn()
    const host = mount(() =>
      h(ComposerExpertButton, {
        expert: null,
        agentIcon: StubIcon,
        agentLabel: '通用助手',
        workers,
        selectedAgentId: 'general',
        onSelectAgent
      })
    )
    expect(host.querySelector('.composer-dropdown')).toBeNull()
    ;(host.querySelector('button.composer-agent-trigger') as HTMLButtonElement).click()
    await nextTick()

    const items = [...host.querySelectorAll('.composer-dropdown-item')] as HTMLButtonElement[]
    expect(items.map(el => el.textContent?.trim())).toEqual(['通用助手', '编程专家'])
    expect(items[0].classList.contains('composer-dropdown-item-active')).toBe(true)
    expect(items[1].classList.contains('composer-dropdown-item-active')).toBe(false)

    items[1].click()
    await nextTick()
    expect(onSelectAgent).toHaveBeenCalledWith('coder')
    expect(host.querySelector('.composer-dropdown')).toBeNull()
  })

  it('exposes close() returning whether the dropdown was open', async () => {
    const buttonRef = ref<InstanceType<typeof ComposerExpertButton> | null>(null)
    mount(() =>
      h(ComposerExpertButton, {
        ref: buttonRef,
        expert: null,
        agentIcon: StubIcon,
        agentLabel: '通用助手',
        workers,
        selectedAgentId: 'general'
      })
    )
    expect(buttonRef.value?.close()).toBe(false)
    ;(document.querySelector('button.composer-agent-trigger') as HTMLButtonElement).click()
    await nextTick()
    expect(document.querySelector('.composer-dropdown')).not.toBeNull()
    expect(buttonRef.value?.close()).toBe(true)
    await nextTick()
    expect(document.querySelector('.composer-dropdown')).toBeNull()
  })
})

describe('ComposerModeButton', () => {
  it('shows the current mode label and lists all three modes with the selected one checked', async () => {
    const host = mount(() =>
      h(ComposerModeButton, { mode: 'fast', placement: 'inline' })
    )
    const trigger = host.querySelector('button.composer-agent-trigger')!
    expect(trigger.textContent).toContain('快速')
    expect(trigger.getAttribute('title')).toContain('模式设置')

    trigger.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await nextTick()
    const dropdown = host.querySelector('.composer-dropdown')!
    expect(dropdown).not.toBeNull()
    expect(dropdown.classList.contains('composer-dropdown--down')).toBe(true)
    const items = [...host.querySelectorAll('.composer-dropdown-item')] as HTMLButtonElement[]
    expect(items).toHaveLength(3)
    expect(items[0].classList.contains('composer-dropdown-item-active')).toBe(true)
    expect(items[1].classList.contains('composer-dropdown-item-active')).toBe(false)
    // 选中项带 Check 图标
    expect(items[0].querySelectorAll('svg').length).toBeGreaterThan(1)
  })

  it('emits select and closes the dropdown when a mode is clicked', async () => {
    const onSelect = vi.fn()
    const host = mount(() =>
      h(ComposerModeButton, { mode: 'standard', placement: 'footer', onSelect })
    )
    ;(host.querySelector('button.composer-agent-trigger') as HTMLButtonElement).click()
    await nextTick()
    expect(host.querySelector('.composer-dropdown--up')).not.toBeNull()
    const items = [...host.querySelectorAll('.composer-dropdown-item')] as HTMLButtonElement[]
    items[2].click()
    await nextTick()
    expect(onSelect).toHaveBeenCalledWith('expert')
    expect(host.querySelector('.composer-dropdown')).toBeNull()
  })

  it('shows the settings shortcut by default and hides it when showSettingsLink is false', async () => {
    const onOpenSettings = vi.fn()
    const withLink = mount(() =>
      h(ComposerModeButton, { mode: 'standard', onOpenSettings })
    )
    ;(withLink.querySelector('button.composer-agent-trigger') as HTMLButtonElement).click()
    await nextTick()
    const settingsButton = withLink.querySelector(
      'button[title="模型设置"]'
    ) as HTMLButtonElement | null
    expect(settingsButton).not.toBeNull()
    settingsButton!.click()
    await nextTick()
    expect(onOpenSettings).toHaveBeenCalledTimes(1)
    expect(withLink.querySelector('.composer-dropdown')).toBeNull()

    const withoutLink = mount(() =>
      h(ComposerModeButton, { mode: 'standard', showSettingsLink: false })
    )
    ;(withoutLink.querySelector('button.composer-agent-trigger') as HTMLButtonElement).click()
    await nextTick()
    expect(withoutLink.querySelector('.composer-dropdown')).not.toBeNull()
    expect(withoutLink.querySelector('button[title="模型设置"]')).toBeNull()
  })

  it('lists the follow-default option first when includeDefault is set and emits the empty tier', async () => {
    const onSelect = vi.fn()
    const host = mount(() =>
      h(ComposerModeButton, { mode: '', placement: 'inline', includeDefault: true, onSelect })
    )
    const trigger = host.querySelector('button.composer-agent-trigger')!
    expect(trigger.textContent).toContain('跟随默认')

    trigger.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await nextTick()
    const items = [...host.querySelectorAll('.composer-dropdown-item')] as HTMLButtonElement[]
    expect(items.map(el => (el.textContent ?? '').trim())).toEqual([
      '跟随默认',
      '快速',
      '标准',
      '高级'
    ])
    expect(items[0].classList.contains('composer-dropdown-item-active')).toBe(true)

    items[0].click()
    await nextTick()
    expect(onSelect).toHaveBeenCalledWith('')
    expect(host.querySelector('.composer-dropdown')).toBeNull()
  })

  it('exposes close() returning whether the dropdown was open', async () => {
    const buttonRef = ref<InstanceType<typeof ComposerModeButton> | null>(null)
    mount(() => h(ComposerModeButton, { ref: buttonRef, mode: 'expert' }))
    expect(buttonRef.value?.close()).toBe(false)
    ;(document.querySelector('button.composer-agent-trigger') as HTMLButtonElement).click()
    await nextTick()
    expect(buttonRef.value?.close()).toBe(true)
    await nextTick()
    expect(document.querySelector('.composer-dropdown')).toBeNull()
  })
})
