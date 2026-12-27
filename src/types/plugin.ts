/**
 * Pointer 插件（P1）API 类型。
 * 对应 Rust `pointer_core::plugins` 的序列化视图。
 */

export type PluginStatus =
  | 'discovered'
  | 'rejected'
  | 'enabled'
  | 'disabled'
  | 'needs_reauth'
  | 'degraded'

export interface PluginTag {
  zh: string
  en: string
}

export interface PluginSkill {
  id: string
  name: string
  description: string
}

export interface PluginView {
  pluginId: string
  name: string
  version: string
  description: string
  /** 作用域：`user` / `workspace` / `server`（服务端作用域只读）。 */
  scope?: PluginScope
  isUserLevel: boolean
  status: PluginStatus
  statusReason?: string | null
  isAuthorized: boolean
  isEnabled: boolean
  /** 能力单元清单（skills/agents/rules/hooks/mcp_servers/tools(n)）。 */
  capabilities: string[]
  /** 是否为 WorkBuddy 转换而来的专家插件（未启用时按钮显示「召唤」）。 */
  isExpert?: boolean
  /** 专家头像本地绝对路径（`avatars/*.png` 或 `assets/avatar.png`）。 */
  avatar?: string | null
  /** 专家领域标签（WorkBuddy 转换包 metadata.tags）。 */
  tags?: PluginTag[]
  /** 专家示例问题（WorkBuddy metadata.quickPrompts）。 */
  quickPrompts?: PluginTag[]
  /** 专家召唤时默认填入输入框的示例（WorkBuddy metadata.defaultInitPrompt）。 */
  defaultInitPrompt?: PluginTag | null
  /** 专家自带技能摘要（只读，按名称排序；不进入常规技能列表）。 */
  skills?: PluginSkill[]
  /** 专家分类 id（manifest `metadata.categoryId`，原文值）。 */
  categoryId?: string | null
}

/** 插件作用域。`server` = 运维投放在 `{app_data}/server-plugins`，只读。 */
export type PluginScope = 'user' | 'workspace' | 'server'

export interface ImportReport {
  pluginId: string
  pluginName: string
  targetDir: string
  converted: string[]
  skipped: string[]
  unmapped: string[]
}

export type PluginKind = 'pointer' | 'codex' | 'claude'

export interface DiscoveredPlugin {
  kind: PluginKind
  root: string
  manifest: string
  name: string
  version: string
  description: string
}

export interface ExternalPluginSource {
  id: string
  label: string
  path: string
  pluginName: string
  pluginVersion: string
  description: string
}

export interface ExternalPluginsProbeResult {
  sources: ExternalPluginSource[]
  total: number
}

/** 企业下发的插件（控制面目录里的条目）。 */
export interface OrgPluginView {
  slug: string
  name: string
  pluginId?: string
  description?: string
  version: string
  sizeBytes: number
  /** `optional` = 需按需安装；`default_on` = 已自动下发 */
  activation: string
  installed: boolean
  /** 控制面头像地址（`/auth/partner/plugins/<slug>/<version>/avatar`）；没有头像时为空串。 */
  avatarUrl?: string
  /** 控制面目录随附的详情预览（标签 / 示例问题 / 自带技能）；旧目录缓存可能没有。 */
  preview?: OrgPluginPreview | null
}

/** 未下载企业插件的详情预览（从包内 manifest / SKILL.md 解析，不落盘安装）。 */
export interface OrgPluginPreview {
  description: string
  tags: PluginTag[]
  quickPrompts: PluginTag[]
  defaultInitPrompt?: PluginTag | null
  skills: PluginSkill[]
  isExpert: boolean
  /** 专家分类 id（manifest `metadata.categoryId`）。 */
  categoryId?: string | null
}
