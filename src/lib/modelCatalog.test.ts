import { describe, expect, it } from 'vitest'
import type { ProviderConfig } from '../types/chat'
import {
  buildModelCatalog,
  coerceModelRef,
  compactModelRef,
  modelRefValue,
  modelSelection,
  normalizeModelId,
  resolveModelRef,
  resolveModelRefSlots,
  storedModelRef
} from './modelCatalog'

const ID_A = '0123456789abcdef0123456789abcdef'
const ID_B = 'fedcba9876543210fedcba9876543210'

function provider(over: Partial<ProviderConfig> = {}): ProviderConfig {
  return {
    id: 'qwen',
    name: '千问',
    baseUrl: 'https://example.invalid/v1',
    apiKey: '',
    models: ['qwen3.5-plus', 'qwen-vl-max'],
    modelConfigs: {
      'qwen3.5-plus': { modelId: ID_A, supportsVision: true },
      'qwen-vl-max': { supportsVision: true }
    },
    ...over
  }
}

describe('normalizeModelId', () => {
  it('只认 32 位小写 hex', () => {
    expect(normalizeModelId(ID_A)).toBe(ID_A)
    expect(normalizeModelId(` ${ID_A.toUpperCase()} `)).toBe(ID_A)
    expect(normalizeModelId('not-a-hex-id')).toBe('')
    expect(normalizeModelId(ID_A.slice(0, 31))).toBe('')
    expect(normalizeModelId(undefined)).toBe('')
  })
})

describe('buildModelCatalog', () => {
  it('只索引显式 modelId，不派生', () => {
    const catalog = buildModelCatalog([provider()])
    expect(catalog.entries).toHaveLength(1)
    expect(catalog.byId.get(ID_A)).toMatchObject({
      modelId: ID_A,
      providerId: 'qwen',
      providerName: '千问',
      model: 'qwen3.5-plus'
    })
    // 没有显式 id 的模型不进目录：前端不实现 sha256 派生。
    expect(catalog.idFor('qwen', 'qwen-vl-max')).toBe('')
    expect(catalog.byName('qwen-vl-max')).toBeUndefined()
  })

  it('models 与 modelConfigs 两个来源都算登记过', () => {
    const catalog = buildModelCatalog([
      provider({
        models: ['qwen3.5-plus'],
        modelConfigs: { 'only-in-configs': { modelId: ID_B } }
      })
    ])
    expect(catalog.byId.get(ID_B)?.model).toBe('only-in-configs')
  })

  it('同名模型挂在不同服务商下是两条记录', () => {
    const catalog = buildModelCatalog([
      provider(),
      provider({ id: 'backup', name: '备用', modelConfigs: { 'qwen3.5-plus': { modelId: ID_B } } })
    ])
    expect(catalog.idFor('qwen', 'qwen3.5-plus')).toBe(ID_A)
    expect(catalog.idFor('backup', 'qwen3.5-plus')).toBe(ID_B)
    // 同名多服务商：按名字反查不安全，一律不命中。
    expect(catalog.byName('qwen3.5-plus')).toBeUndefined()
  })

  it('空目录不炸', () => {
    const catalog = buildModelCatalog(undefined)
    expect(catalog.entries).toEqual([])
    expect(catalog.idFor('', '')).toBe('')
    expect(catalog.byName('x')).toBeUndefined()
  })
})

describe('coerceModelRef', () => {
  it('三种形状都读', () => {
    expect(coerceModelRef({ modelId: ID_A })).toEqual({ modelId: ID_A })
    expect(coerceModelRef({ providerId: 'qwen', model: 'qwen3.5-plus' })).toEqual({
      providerId: 'qwen',
      model: 'qwen3.5-plus'
    })
    expect(coerceModelRef(' qwen3.5-plus ')).toEqual({ model: 'qwen3.5-plus' })
    expect(coerceModelRef({})).toBeNull()
    expect(coerceModelRef(null)).toBeNull()
  })
})

describe('resolveModelRef', () => {
  const catalog = buildModelCatalog([provider()])

  it('id → 服务商 + 名字', () => {
    expect(resolveModelRef({ modelId: ID_A }, catalog)).toEqual({
      modelId: ID_A,
      providerId: 'qwen',
      model: 'qwen3.5-plus'
    })
  })

  it('老形状命中目录里的显式 id 时补上 id', () => {
    expect(resolveModelRef({ providerId: 'qwen', model: 'qwen3.5-plus' }, catalog)).toEqual({
      modelId: ID_A,
      providerId: 'qwen',
      model: 'qwen3.5-plus'
    })
    expect(resolveModelRef({ providerId: 'qwen', model: 'qwen-vl-max' }, catalog)).toEqual({
      modelId: '',
      providerId: 'qwen',
      model: 'qwen-vl-max'
    })
  })

  it('目录里查不到的 id 保留下来，不丢配置', () => {
    const unknown = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
    expect(resolveModelRef({ modelId: unknown }, catalog)).toEqual({
      modelId: unknown,
      providerId: '',
      model: ''
    })
    expect(resolveModelRef({ modelId: unknown, providerId: 'qwen', model: 'x' }, catalog)).toEqual({
      modelId: unknown,
      providerId: 'qwen',
      model: 'x'
    })
  })

  it('裸名字：目录里唯一同名记录能反查服务商与 id', () => {
    expect(resolveModelRef('qwen3.5-plus', catalog, 'qwen')).toEqual({
      modelId: ID_A,
      providerId: 'qwen',
      model: 'qwen3.5-plus'
    })
    // 目录里没有同名记录：挂到当前服务商，没有 id。
    expect(resolveModelRef('mystery-model', catalog, 'qwen')).toEqual({
      modelId: '',
      providerId: 'qwen',
      model: 'mystery-model'
    })
  })

  it('槽位三键同一条解析路径', () => {
    expect(resolveModelRefSlots(catalog, ID_A, '', '')).toEqual({
      modelId: ID_A,
      providerId: 'qwen',
      model: 'qwen3.5-plus'
    })
    expect(resolveModelRefSlots(catalog, undefined, '', '')).toBeNull()
  })
})

describe('下拉框取值 / 落库', () => {
  const catalog = buildModelCatalog([provider()])

  it('modelRefValue 只在两半齐全时给值', () => {
    expect(modelRefValue({ providerId: 'qwen', model: 'qwen3.5-plus' })).toBe('qwen:qwen3.5-plus')
    expect(modelRefValue({ modelId: ID_A })).toBe('')
    expect(modelRefValue(null)).toBe('')
  })

  it('选择结果带显式 id；没有 id 就留空', () => {
    expect(modelSelection('qwen', 'qwen3.5-plus', catalog)).toEqual({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
    expect(modelSelection('qwen', 'qwen-vl-max', catalog)).toEqual({
      providerId: 'qwen',
      model: 'qwen-vl-max',
      modelId: ''
    })
    expect(modelSelection('', 'qwen3.5-plus', catalog)).toBeNull()
  })

  it('有 id 只写 id，否则退回老形状', () => {
    expect(storedModelRef({ providerId: 'qwen', model: 'qwen3.5-plus', modelId: ID_A })).toEqual({
      modelId: ID_A
    })
    expect(storedModelRef({ providerId: 'qwen', model: 'qwen-vl-max', modelId: '' })).toEqual({
      providerId: 'qwen',
      model: 'qwen-vl-max'
    })
    expect(storedModelRef(null)).toBeNull()
  })

  it('compactModelRef 收敛引用但保留思考参数', () => {
    const tier = {
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A,
      thinkingIntensity: 'high',
      enableThinking: true
    }
    expect(compactModelRef({ ...tier })).toEqual({
      modelId: ID_A,
      thinkingIntensity: 'high',
      enableThinking: true
    })
    // 没有 id 的引用原样返回。
    const legacy = { providerId: 'qwen', model: 'qwen-vl-max', thinkingIntensity: 'off' }
    expect(compactModelRef({ ...legacy })).toEqual(legacy)
  })
})
