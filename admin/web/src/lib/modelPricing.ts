/**
 * 模型费率的判定小工具。
 *
 * 控制面 `credentials::build_for_user` 只下发已配费率的模型
 * （`model_prices` 表里有该模型才会进 catalog）。管理端在模型服务里新建
 * 模型时不会自动配费率，所以保存后必须把没配费率的模型指出来，否则它们
 * 会静默不出现在员工客户端。
 */
export interface PriceRow {
  model: string
  configured: boolean
  ratio?: number
}

/** 从单价列表里筛出这些模型中还没配费率的（列表里查不到也算没配）。 */
export function unpricedModels(rows: PriceRow[], models: string[]): string[] {
  const priced = new Set(
    (rows || [])
      .filter((row) => row && row.configured)
      .map((row) => row.model)
  )
  const seen = new Set<string>()
  const out: string[] = []
  for (const raw of models || []) {
    const name = String(raw ?? '').trim()
    if (!name || seen.has(name)) continue
    seen.add(name)
    if (!priced.has(name)) out.push(name)
  }
  return out
}
