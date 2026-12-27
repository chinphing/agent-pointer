/**
 * 技能 / 专家分类目录与兜底映射（单点）。
 *
 * - 规范分类 id → 中文名：技能 14 个、专家 15 个。
 * - 后端字段优先（技能 `categories` / 专家 `categoryId`），缺失时用静态兜底表：
 *   - 技能兜底：企业目录 117 个 slug → 规范分类 id（来源：技能市场 categories + SKILL.md frontmatter）。
 *   - 专家兜底：企业目录 slug → WorkBuddy 分类 id（来源：pointer-plugin.toml `[metadata] categoryId`）。
 * - 推荐清单暂为静态 slug 列表，后续可替换为接口数据。
 */

export interface CatalogCategory {
  id: string
  /** 中文展示名。 */
  label: string
}

/** 技能规范分类（14 个）。 */
export const SKILL_CATEGORIES: readonly CatalogCategory[] = [
  { id: 'collaboration', label: '办公协同' },
  { id: 'development-tools', label: '开发工具' },
  { id: 'investment-finance', label: '投资理财' },
  { id: 'productivity-tools', label: '效率工具' },
  { id: 'content-creation', label: '内容创作' },
  { id: 'news-information', label: '信息资讯' },
  { id: 'education-learning', label: '教育学习' },
  { id: 'data-analysis', label: '数据分析' },
  { id: 'website-deployment', label: '网站部署' },
  { id: 'lifestyle-services', label: '生活服务' },
  { id: 'business-operations', label: '商业运营' },
  { id: 'opc-solo-business', label: 'OPC·一人公司' },
  { id: 'knowledge-learning', label: '知识与学习' },
  { id: 'health-wellness', label: '健康医疗' }
]

/** 专家分类（15 个，WorkBuddy 专家分类 id）。 */
export const EXPERT_CATEGORIES: readonly CatalogCategory[] = [
  { id: '01-ProductDesign', label: '产品设计' },
  { id: '02-Engineering', label: '技术工程' },
  { id: '03-GameSpatial', label: '游戏空间' },
  { id: '04-DataAI', label: '数据智能' },
  { id: '05-MarketingGrowth', label: '营销增长' },
  { id: '06-ContentCreative', label: '内容创作' },
  { id: '07-SalesCommerce', label: '销售商务' },
  { id: '08-FinanceInvestment', label: '金融投资' },
  { id: '09-OperationsHR', label: '运营人力' },
  { id: '10-ProjectQuality', label: '项目质量' },
  { id: '11-SecurityCompliance', label: '法务安全' },
  { id: '12-IndustryConsultant', label: '行业顾问' },
  { id: '13-TencentZone', label: '腾讯专区' },
  { id: '14-GlobalDevelopment', label: '全球发展' },
  { id: '15-BackToSchool', label: '开学季' }
]

const SKILL_CATEGORY_LABELS = new Map(SKILL_CATEGORIES.map(c => [c.id, c.label]))
const EXPERT_CATEGORY_LABELS = new Map(EXPERT_CATEGORIES.map(c => [c.id, c.label]))

/**
 * 技能 frontmatter / 市场里的历史值 → 规范分类 id。
 * 未知值直接忽略（不猜测分类）。
 */
const SKILL_CATEGORY_ALIASES: Record<string, string> = {
  productivity: 'productivity-tools',
  writing: 'content-creation',
  design: 'content-creation',
  'Design Tools': 'content-creation',
  document: 'productivity-tools',
  education: 'education-learning',
  '知识与学习': 'knowledge-learning',
  engineering: 'development-tools',
  finance: 'investment-finance',
  'investment-finance': 'investment-finance',
  '工具>信息查询': 'productivity-tools'
}

function normalizeSkillCategory(raw: string): string | null {
  const value = raw.trim()
  if (!value) return null
  if (SKILL_CATEGORY_LABELS.has(value)) return value
  if (value.startsWith('医疗健康')) return 'health-wellness'
  return SKILL_CATEGORY_ALIASES[value] ?? SKILL_CATEGORY_ALIASES[value.toLowerCase()] ?? null
}

/** 规范化技能分类：别名映射、去重、丢弃未知值（保持输入顺序）。 */
export function normalizeSkillCategories(raw?: readonly string[] | null): string[] {
  const out: string[] = []
  for (const item of raw ?? []) {
    const id = normalizeSkillCategory(item)
    if (id && !out.includes(id)) out.push(id)
  }
  return out
}

/** 规范化专家分类：必须是已知专家分类 id，否则返回 null。 */
export function normalizeExpertCategory(raw?: string | null): string | null {
  const value = (raw ?? '').trim()
  if (!value) return null
  return EXPERT_CATEGORY_LABELS.has(value) ? value : null
}

/** 技能分类中文名；未知 id 原样返回。 */
export function skillCategoryLabel(id: string): string {
  return SKILL_CATEGORY_LABELS.get(id) ?? id
}

/** 专家分类中文名；未知 id 原样返回。 */
export function expertCategoryLabel(id: string): string {
  return EXPERT_CATEGORY_LABELS.get(id) ?? id
}

/**
 * 技能兜底分类：企业目录 slug → 规范分类 id。
 * 目录缓存（旧版本）没有 `categories` 字段时用；值已是规范 id。
 */
const SKILL_CATEGORY_FALLBACK: Record<string, readonly string[]> = {
  'academic-paper-writing': ['education-learning'],
  'aihot': ['news-information'],
  'beike-assistant': ['lifestyle-services', 'productivity-tools'],
  'bgm-library': ['content-creation', 'productivity-tools', 'lifestyle-services'],
  'bid-document-pro': ['content-creation'],
  'browser-automation-cdp': ['productivity-tools', 'development-tools', 'data-analysis'],
  'cangjie-skill': ['education-learning'],
  'cantian-bazi': ['lifestyle-services', 'news-information', 'content-creation'],
  'capcut': ['productivity-tools', 'education-learning', 'content-creation'],
  'chinese-official-writing': ['collaboration', 'content-creation'],
  'deai-promax': ['content-creation'],
  'deep-research': ['opc-solo-business', 'data-analysis'],
  'delivery-no-pseudoblock': ['collaboration', 'opc-solo-business', 'productivity-tools'],
  'delivery-quality-gate': ['productivity-tools', 'development-tools', 'collaboration'],
  'dev-expert': ['education-learning', 'website-deployment', 'business-operations'],
  'docx': ['collaboration', 'productivity-tools', 'content-creation'],
  'frontend-design': ['productivity-tools', 'development-tools'],
  'frontend-dev': ['opc-solo-business', 'development-tools'],
  'github': ['development-tools'],
  'global-biblio-base': ['education-learning', 'knowledge-learning', 'news-information'],
  'gov-doc-writing': ['collaboration', 'productivity-tools', 'content-creation'],
  'grill-me': ['development-tools'],
  'grilling': ['development-tools'],
  'guizang-ppt-skill': ['content-creation'],
  'gzh-design': ['opc-solo-business', 'productivity-tools', 'content-creation'],
  'human-writing': ['opc-solo-business', 'content-creation', 'knowledge-learning'],
  'humanizer': ['opc-solo-business', 'content-creation'],
  'humanizer-zh-pro': ['productivity-tools', 'content-creation', 'education-learning'],
  'ifind-finance-data': ['investment-finance'],
  'ima-skill': ['collaboration', 'productivity-tools', 'data-analysis'],
  'ima-skills': ['content-creation'],
  'impeccable': ['opc-solo-business', 'development-tools'],
  'jianying-editor': ['productivity-tools', 'content-creation', 'opc-solo-business'],
  'kdocs': ['collaboration'],
  'knowledge-card': ['opc-solo-business', 'productivity-tools', 'content-creation'],
  'knowledge-card-generator': ['content-creation', 'knowledge-learning', 'productivity-tools'],
  'lark-doc': ['collaboration'],
  'lexiang-knowledge-base': ['collaboration'],
  'llm-wiki': ['productivity-tools', 'content-creation'],
  'markitdown': ['productivity-tools', 'development-tools', 'collaboration'],
  'markitdown-skill': ['productivity-tools'],
  'medical-record-qc': ['health-wellness'],
  'mini-program-development': ['content-creation', 'data-analysis', 'productivity-tools'],
  'minimax-docx': ['productivity-tools', 'content-creation'],
  'minimax-xlsx': ['productivity-tools', 'content-creation'],
  'multi-search-engine': ['news-information', 'knowledge-learning'],
  'mx-finance-data': ['investment-finance'],
  'nano-banana-pro': ['content-creation'],
  'obsidian': ['productivity-tools', 'content-creation'],
  'pdf': ['collaboration', 'development-tools', 'productivity-tools'],
  'pdf-image-text-extractor': ['content-creation', 'productivity-tools'],
  'pdfkit-py': ['productivity-tools'],
  'pkulaw': ['productivity-tools'],
  'pptx': ['collaboration', 'development-tools', 'productivity-tools'],
  'pptx-generator': ['opc-solo-business', 'content-creation'],
  'preflight-no-false-start': ['productivity-tools', 'collaboration'],
  'qcc-company': ['opc-solo-business', 'business-operations'],
  'qq-email': ['collaboration'],
  'remotion-video-toolkit': ['content-creation'],
  'skill-creator': ['development-tools'],
  'skills-security-check': ['development-tools'],
  'stock-analysis': ['investment-finance'],
  'tencent-meeting-skill': ['collaboration'],
  'tencent-news': ['news-information'],
  'tencent-survey': ['collaboration', 'data-analysis'],
  'tencentcloud-ocr': ['content-creation'],
  'tencentmap-map-assistant': ['lifestyle-services', 'development-tools', 'content-creation'],
  'tmeet-skill': ['collaboration'],
  'ui-ux-pro-max': ['opc-solo-business', 'development-tools', 'content-creation'],
  'we-health-skill': ['health-wellness'],
  'web-access': ['productivity-tools'],
  'web-design-engineer': ['content-creation'],
  'wechat-article-search': ['news-information', 'knowledge-learning'],
  'wechat-miniprogram': ['opc-solo-business', 'development-tools'],
  'wechat-publisher': ['opc-solo-business', 'content-creation'],
  'wechat-write': ['content-creation'],
  'wecom-unified': ['collaboration'],
  'weread-skills': ['education-learning'],
  'westockdata': ['investment-finance', 'productivity-tools', 'news-information'],
  'word-docx': ['productivity-tools'],
  'workbuddy-docx': ['collaboration'],
  'xlsx': ['collaboration', 'development-tools', 'productivity-tools']
}

/** 专家兜底分类：企业目录 slug → 专家分类 id。 */
const EXPERT_CATEGORY_FALLBACK: Record<string, string> = {
  'workbuddy.3d-modeling': '03-GameSpatial',
  'workbuddy.a-stock-trading-assistant': '08-FinanceInvestment',
  'workbuddy.ai-image-prompt-engineer': '01-ProductDesign',
  'workbuddy.alice-financial-copilot': '08-FinanceInvestment',
  'workbuddy.andon-q-expert': '13-TencentZone',
  'workbuddy.ask-liuxiaopai': '12-IndustryConsultant',
  'workbuddy.chaogeek-kongming': '12-IndustryConsultant',
  'workbuddy.china-ecommerce-operations-expert': '05-MarketingGrowth',
  'workbuddy.cloudbase-webdev-expert': '02-Engineering',
  'workbuddy.cocos-game-artist': '03-GameSpatial',
  'workbuddy.content-writer': '06-ContentCreative',
  'workbuddy.data-analytics-reporter': '04-DataAI',
  'workbuddy.designkit-ppt-beautify': '06-ContentCreative',
  'workbuddy.designkit-rotation-video': '06-ContentCreative',
  'workbuddy.equity-research': '08-FinanceInvestment',
  'workbuddy.fapiao-agent': '08-FinanceInvestment',
  'workbuddy.finance': '08-FinanceInvestment',
  'workbuddy.fullstack-dev': '02-Engineering',
  'workbuddy.fullstack-dev-engineer': '02-Engineering',
  'workbuddy.game-designer': '03-GameSpatial',
  'workbuddy.game-mechanics-designer': '03-GameSpatial',
  'workbuddy.game-planner': '03-GameSpatial',
  'workbuddy.godot-game-script-engineer': '03-GameSpatial',
  'workbuddy.huashu-doc-reviewer': '11-SecurityCompliance',
  'workbuddy.indie-founder-coach': '12-IndustryConsultant',
  'workbuddy.jiayi-ads-analytics-expert': '05-MarketingGrowth',
  'workbuddy.liang-hua-ce-lve-gong-cheng-shi': '08-FinanceInvestment',
  'workbuddy.lighthouse-ops': '02-Engineering',
  'workbuddy.litigation-legal': '11-SecurityCompliance',
  'workbuddy.long-manuscript-expert': '12-IndustryConsultant',
  'workbuddy.market-researcher': '08-FinanceInvestment',
  'workbuddy.miniprogram-clouddev-expert': '02-Engineering',
  'workbuddy.multi-cloud-expert': '13-TencentZone',
  'workbuddy.mvp-dev-expert-team': '02-Engineering',
  'workbuddy.narrative-designer': '03-GameSpatial',
  'workbuddy.network-security-expert': '02-Engineering',
  'workbuddy.ppt-maker-expert': '06-ContentCreative',
  'workbuddy.product-management': '01-ProductDesign',
  'workbuddy.product-pm-expert': '01-ProductDesign',
  'workbuddy.promo-page-designer': '06-ContentCreative',
  'workbuddy.senior-developer': '02-Engineering',
  'workbuddy.smart-stock-analyst': '08-FinanceInvestment',
  'workbuddy.smb-finance': '08-FinanceInvestment',
  'workbuddy.strategy-backtest-expert': '08-FinanceInvestment',
  'workbuddy.tdx-multi-condition-screener': '08-FinanceInvestment',
  'workbuddy.tdx-value-assessor': '08-FinanceInvestment',
  'workbuddy.tencent-global-expert': '12-IndustryConsultant',
  'workbuddy.tencent-security-expert': '13-TencentZone',
  'workbuddy.tencentcloud-api': '13-TencentZone',
  'workbuddy.ui-designer': '01-ProductDesign',
  'workbuddy.unity-game-suite': '03-GameSpatial',
  'workbuddy.unreal-system-engineer': '03-GameSpatial',
  'workbuddy.we-chat-mini-program-developer': '02-Engineering',
  'workbuddy.wechat-minigame-dev': '03-GameSpatial',
  'workbuddy.wechat-miniprogram-expert': '02-Engineering',
  'workbuddy.wealth-management': '08-FinanceInvestment',
  'workbuddy.well-arch-expert': '13-TencentZone',
  'workbuddy.wm': '07-SalesCommerce',
  'workbuddy.workbench-builder-expert': '02-Engineering',
  'workbuddy.workspace-builder': '02-Engineering',
  'workbuddy.zhichang-friend': '09-OperationsHR'
}

/** 技能分类：后端 `categories` 优先（规范化），缺失时按 slug 查兜底表。 */
export function skillCategoriesFor(slug: string, raw?: readonly string[] | null): string[] {
  const fromRaw = normalizeSkillCategories(raw)
  if (fromRaw.length) return fromRaw
  const key = (slug ?? '').trim()
  if (!key) return []
  const fallback = SKILL_CATEGORY_FALLBACK[key] ?? SKILL_CATEGORY_FALLBACK[key.toLowerCase()]
  return fallback ? normalizeSkillCategories(fallback) : []
}

/** 专家分类：后端 `categoryId` 优先，缺失时按 slug 查兜底表。 */
export function expertCategoryFor(slug: string, raw?: string | null): string | null {
  const fromRaw = normalizeExpertCategory(raw)
  if (fromRaw) return fromRaw
  const key = (slug ?? '').trim()
  if (!key) return null
  return EXPERT_CATEGORY_FALLBACK[key] ?? null
}
