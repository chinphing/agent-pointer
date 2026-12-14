import { describe, expect, it } from 'vitest'
import { unpricedModels } from './modelPricing'

describe('unpricedModels', () => {
  it('只返回没配费率的模型，已配的不算', () => {
    const rows = [
      { model: 'qwen3.8-max', configured: true, ratio: 1 },
      { model: 'qwen4-35b-a3b', configured: false, ratio: 0 },
    ]
    expect(unpricedModels(rows, ['qwen3.8-max', 'qwen4-35b-a3b'])).toEqual(['qwen4-35b-a3b'])
  })

  it('单价列表里查不到的模型也算没配', () => {
    expect(unpricedModels([], ['brand-new-model'])).toEqual(['brand-new-model'])
  })

  it('去重、忽略空白名并保持输入顺序', () => {
    const rows = [{ model: 'a', configured: true, ratio: 1 }]
    expect(unpricedModels(rows, ['b', ' a ', 'b', '', '  ', 'c'])).toEqual(['b', 'c'])
  })

  it('全部已配时返回空数组', () => {
    const rows = [{ model: 'a', configured: true, ratio: 1 }]
    expect(unpricedModels(rows, ['a'])).toEqual([])
  })
})
