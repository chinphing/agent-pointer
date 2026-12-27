// @vitest-environment happy-dom
//
// `/` skill menu state shared by composer-like inputs. Mounts a minimal textarea host
// (no i18n, no stores) and drives the composable the way Composer does: refresh on
// input / cursor move, handleKeydown on keydown, resetSuppression on blur / focus.
import { createApp, defineComponent, h, ref } from 'vue'
import { afterEach, describe, expect, it } from 'vitest'
import { useComposerSlashMenu, type UseComposerSlashMenuReturn } from './useComposerSlashMenu'

const skills = [
  { id: 'alpha', name: 'Alpha', description: 'first' },
  { id: 'zeta', name: 'Zeta', description: 'second' }
]

interface Mounted {
  textarea: HTMLTextAreaElement
  menu: UseComposerSlashMenuReturn
  selected: string[]
  applied: () => number
  unmount: () => void
}

const mounted: Mounted[] = []

function mountComposer(): Mounted {
  const selected: string[] = []
  let appliedCount = 0
  let menu!: UseComposerSlashMenuReturn
  const host = document.createElement('div')
  document.body.appendChild(host)
  const Host = defineComponent({
    setup() {
      const textareaRef = ref<HTMLTextAreaElement | null>(null)
      const textRef = ref('')
      menu = useComposerSlashMenu({
        skills: () => skills,
        getTextarea: () => textareaRef.value,
        getText: () => textRef.value,
        setText: value => {
          textRef.value = value
        },
        onSelectSkill: skill => selected.push(skill.id),
        onApplied: () => {
          appliedCount += 1
        }
      })
      return () =>
        h('textarea', {
          ref: (el: unknown) => {
            textareaRef.value = (el as HTMLTextAreaElement | null) ?? null
          }
        })
    }
  })
  const app = createApp(Host)
  app.mount(host)
  const textarea = host.querySelector('textarea') as HTMLTextAreaElement
  const entry: Mounted = {
    textarea,
    menu,
    selected,
    applied: () => appliedCount,
    unmount: () => {
      app.unmount()
      host.remove()
    }
  }
  mounted.push(entry)
  return entry
}

afterEach(() => {
  while (mounted.length) mounted.pop()?.unmount()
})

function typeInto(m: Mounted, value: string, caret = value.length) {
  m.textarea.value = value
  m.textarea.setSelectionRange(caret, caret)
  m.menu.refresh()
}

function pressKey(key: string): KeyboardEvent {
  return new KeyboardEvent('keydown', { key, cancelable: true })
}

describe('useComposerSlashMenu', () => {
  it('opens on /, filters, and applies the highlighted skill with Enter', () => {
    const m = mountComposer()
    typeInto(m, '/')
    expect(m.menu.trigger.value).toEqual({ start: 0, end: 1, query: '' })
    expect(m.menu.options.value.map(s => s.id)).toEqual(['alpha', 'zeta'])

    expect(m.menu.handleKeydown(pressKey('ArrowDown'))).toBe(true)
    expect(m.menu.activeIndex.value).toBe(1)
    expect(m.menu.handleKeydown(pressKey('Enter'))).toBe(true)
    expect(m.selected).toEqual(['zeta'])
    expect(m.applied()).toBe(1)
    expect(m.menu.trigger.value).toBeNull()
    expect(m.textarea.value).toBe('')
  })

  it('applies with Tab, removes only the /query token and keeps the caret in place', () => {
    const m = mountComposer()
    typeInto(m, 'hi /ze rest', 6)
    expect(m.menu.trigger.value).toEqual({ start: 3, end: 6, query: 'ze' })
    expect(m.menu.options.value.map(s => s.id)).toEqual(['zeta'])

    expect(m.menu.handleKeydown(pressKey('Tab'))).toBe(true)
    expect(m.textarea.value).toBe('hi  rest')
    expect(m.textarea.selectionStart).toBe(3)
    expect(document.activeElement).toBe(m.textarea)
    expect(m.selected).toEqual(['zeta'])
  })

  it('click selection applies the skill', () => {
    const m = mountComposer()
    typeInto(m, '/al')
    const chosen = m.menu.options.value.find(s => s.id === 'alpha')!
    m.menu.applySkill(chosen)
    expect(m.selected).toEqual(['alpha'])
    expect(m.menu.trigger.value).toBeNull()
    expect(m.textarea.value).toBe('')
  })

  it('Esc closes the menu and keeps it closed while typing the same /... token', () => {
    const m = mountComposer()
    typeInto(m, '/al')
    expect(m.menu.trigger.value).toEqual({ start: 0, end: 3, query: 'al' })

    expect(m.menu.handleKeydown(pressKey('Escape'))).toBe(true)
    expect(m.menu.trigger.value).toBeNull()

    typeInto(m, '/alp')
    expect(m.menu.trigger.value).toBeNull()
    typeInto(m, '/alpha')
    expect(m.menu.trigger.value).toBeNull()
  })

  it('reopens for a new slash after whitespace', () => {
    const m = mountComposer()
    typeInto(m, '/al')
    m.menu.handleKeydown(pressKey('Escape'))
    typeInto(m, '/al /')
    expect(m.menu.trigger.value).toEqual({ start: 4, end: 5, query: '' })
    expect(m.menu.options.value.map(s => s.id)).toEqual(['alpha', 'zeta'])
  })

  it('reopens after the input is cleared and a fresh / is typed', () => {
    const m = mountComposer()
    typeInto(m, '/al')
    m.menu.handleKeydown(pressKey('Escape'))
    typeInto(m, '')
    expect(m.menu.trigger.value).toBeNull()
    typeInto(m, '/')
    expect(m.menu.trigger.value).toEqual({ start: 0, end: 1, query: '' })
  })

  it('blur/focus reset restores the menu for the same token', () => {
    const m = mountComposer()
    typeInto(m, '/al')
    m.menu.handleKeydown(pressKey('Escape'))
    typeInto(m, '/alp')
    expect(m.menu.trigger.value).toBeNull()

    m.menu.resetSuppression()
    typeInto(m, '/alp')
    expect(m.menu.trigger.value).toEqual({ start: 0, end: 4, query: 'alp' })
  })

  it('normal close (apply / open add menu) is not a suppression', () => {
    const m = mountComposer()
    typeInto(m, '/al')
    m.menu.close()
    typeInto(m, '/al')
    expect(m.menu.trigger.value).toEqual({ start: 0, end: 3, query: 'al' })
  })

  it('ignores navigation keys when no menu is open', () => {
    const m = mountComposer()
    typeInto(m, 'hello')
    expect(m.menu.handleKeydown(pressKey('ArrowDown'))).toBe(false)
    expect(m.menu.handleKeydown(pressKey('Escape'))).toBe(false)
    expect(m.menu.handleKeydown(pressKey('Enter'))).toBe(false)
  })

  it('resets the highlighted index when the query changes', () => {
    const m = mountComposer()
    typeInto(m, '/')
    m.menu.handleKeydown(pressKey('ArrowDown'))
    expect(m.menu.activeIndex.value).toBe(1)
    typeInto(m, '/a')
    expect(m.menu.activeIndex.value).toBe(0)
  })
})
