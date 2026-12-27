import { describe, expect, it } from 'vitest'
import {
  EXPERT_CATEGORIES,
  SKILL_CATEGORIES,
  expertCategoryFor,
  expertCategoryLabel,
  normalizeExpertCategory,
  normalizeSkillCategories,
  skillCategoriesFor,
  skillCategoryLabel
} from './catalogCategories'

describe('catalogCategories 分类目录', () => {
  it('技能 14 个规范分类、专家 15 个分类，id 唯一', () => {
    expect(SKILL_CATEGORIES).toHaveLength(14)
    expect(EXPERT_CATEGORIES).toHaveLength(15)
    expect(new Set(SKILL_CATEGORIES.map(c => c.id)).size).toBe(14)
    expect(new Set(EXPERT_CATEGORIES.map(c => c.id)).size).toBe(15)
    expect(skillCategoryLabel('opc-solo-business')).toBe('OPC·一人公司')
    expect(expertCategoryLabel('08-FinanceInvestment')).toBe('金融投资')
    // 未知 id 原样返回，不抛错。
    expect(skillCategoryLabel('unknown-id')).toBe('unknown-id')
    expect(expertCategoryLabel('99-Nope')).toBe('99-Nope')
  })

  it('normalizeSkillCategories：规范 id 保留、别名映射、去重、未知值忽略', () => {
    expect(normalizeSkillCategories(['productivity-tools'])).toEqual(['productivity-tools'])
    expect(
      normalizeSkillCategories([
        'productivity',
        'writing',
        'design',
        'Design Tools',
        'document',
        'education',
        '知识与学习',
        'engineering',
        'finance',
        'investment-finance',
        '工具>信息查询'
      ])
    ).toEqual([
      'productivity-tools',
      'content-creation',
      'education-learning',
      'knowledge-learning',
      'development-tools',
      'investment-finance'
    ])
    expect(normalizeSkillCategories(['医疗健康|病历质控', '医疗健康'])).toEqual(['health-wellness'])
    expect(normalizeSkillCategories(['效率', '   ', 'nope'])).toEqual([])
    expect(normalizeSkillCategories(undefined)).toEqual([])
  })

  it('normalizeExpertCategory：仅接受已知专家分类 id', () => {
    expect(normalizeExpertCategory('02-Engineering')).toBe('02-Engineering')
    expect(normalizeExpertCategory('  08-FinanceInvestment  ')).toBe('08-FinanceInvestment')
    expect(normalizeExpertCategory('engineering')).toBeNull()
    expect(normalizeExpertCategory('')).toBeNull()
    expect(normalizeExpertCategory(null)).toBeNull()
    expect(normalizeExpertCategory(undefined)).toBeNull()
  })

  it('skillCategoriesFor：后端字段优先，缺失时用 slug 兜底表', () => {
    // 后端已给（含别名）→ 规范化后直接返回。
    expect(skillCategoriesFor('docx', ['productivity'])).toEqual(['productivity-tools'])
    // 后端缺失 → 兜底表。
    expect(skillCategoriesFor('docx', undefined)).toEqual([
      'collaboration',
      'productivity-tools',
      'content-creation'
    ])
    expect(skillCategoriesFor('docx', [])).toEqual([
      'collaboration',
      'productivity-tools',
      'content-creation'
    ])
    expect(skillCategoriesFor('stock-analysis')).toEqual(['investment-finance'])
    expect(skillCategoriesFor('medical-record-qc')).toEqual(['health-wellness'])
    // 未知 slug 且无后端字段 → 空（不猜测）。
    expect(skillCategoriesFor('not-in-catalog')).toEqual([])
    expect(skillCategoriesFor('')).toEqual([])
  })

  it('expertCategoryFor：后端 categoryId 优先，缺失时用 slug 兜底表', () => {
    expect(expertCategoryFor('workbuddy.equity-research', '02-Engineering')).toBe('02-Engineering')
    expect(expertCategoryFor('workbuddy.equity-research', undefined)).toBe('08-FinanceInvestment')
    expect(expertCategoryFor('workbuddy.equity-research', '')).toBe('08-FinanceInvestment')
    // 后端给了未知值 → 退回兜底表。
    expect(expertCategoryFor('workbuddy.ui-designer', 'not-a-category')).toBe('01-ProductDesign')
    // 目录里 toml 无 categoryId 的条目用 WorkBuddy manifest 补齐。
    expect(expertCategoryFor('workbuddy.finance', null)).toBe('08-FinanceInvestment')
    expect(expertCategoryFor('workbuddy.product-management', null)).toBe('01-ProductDesign')
    expect(expertCategoryFor('unknown-slug')).toBeNull()
  })

  it('推荐位不再有前端静态白名单（由管理端配置下发）', async () => {
    const mod = (await import('./catalogCategories')) as Record<string, unknown>
    expect(mod.SKILL_RECOMMENDED_SLUGS).toBeUndefined()
    expect(mod.EXPERT_RECOMMENDED_SLUGS).toBeUndefined()
  })
})
