// @vitest-environment happy-dom
import { createApp, defineComponent, h, nextTick, ref } from 'vue'
import { describe, expect, it } from 'vitest'
import {
  mediaGenOptionValue,
  mediaGenUnavailableOption
} from './mediaGenerationOptions'

describe('mediaGenUnavailableOption', () => {
  it('当前值有匹配项时返回 null', () => {
    expect(
      mediaGenUnavailableOption('qwen:qwen-image-3.0', ['qwen:qwen-image-3.0'])
    ).toBeNull()
  })

  it('空值返回 null', () => {
    expect(mediaGenUnavailableOption('', ['qwen:qwen-image-3.0'])).toBeNull()
  })

  it('当前值不在候选里时保留原值并取出模型名', () => {
    expect(
      mediaGenUnavailableOption('doubao:doubao-seedream-5-0-lite-260128', [
        'qwen:qwen-image-3.0'
      ])
    ).toEqual({
      value: 'doubao:doubao-seedream-5-0-lite-260128',
      model: 'doubao-seedream-5-0-lite-260128'
    })
  })
})

describe('媒体生成下拉兜底选项', () => {
  it('旧值不在候选项时，切回平台默认后不会停在空白', async () => {
    const current = ref('doubao:doubao-seedream-5-0-lite-260128')
    const candidates = [{ providerId: 'qwen', model: 'qwen-image-3.0' }]
    let select!: HTMLSelectElement

    const Root = defineComponent({
      setup() {
        return () => {
          const values = candidates.map(item =>
            mediaGenOptionValue(item.providerId, item.model)
          )
          const stale = mediaGenUnavailableOption(current.value, values)
          return h(
            'select',
            {
              ref: (el: any) => {
                if (el) select = el
              },
              value: current.value,
              onChange: (e: any) => {
                // 模拟 setMediaModelOverride：保存前先触发一次重渲染（ref 还是旧值），
                // 保存返回后才把 ref 置成新值。
                const next = e.target.value
                void Promise.resolve().then(() => {
                  current.value = next
                })
              }
            },
            [
              h('option', { value: '' }, '平台默认（qwen-image-3.0）'),
              ...candidates.map(item =>
                h(
                  'option',
                  { value: mediaGenOptionValue(item.providerId, item.model) },
                  item.model
                )
              ),
              ...(stale
                ? [h('option', { value: stale.value }, `已保存：${stale.model}（当前不可用）`)]
                : [])
            ]
          )
        }
      }
    })

    const mount = document.createElement('div')
    document.body.appendChild(mount)
    const app = createApp(Root)
    app.mount(mount)
    await nextTick()

    // 旧值有兜底选项，选中态有落点。
    expect(select.selectedIndex).toBe(2)

    select.value = ''
    select.dispatchEvent(new Event('change'))
    await nextTick()
    await nextTick()

    expect(current.value).toBe('')
    expect(select.selectedIndex).toBe(0)
    app.unmount()
  })
})
