import type { OrgPluginView, PluginView } from '../../../types/plugin'

/** 专家卡片数据：已安装插件与未下载的企业专家共用同一种卡片。 */
export type PluginCard =
  | { kind: 'installed'; key: string; plugin: PluginView; org?: OrgPluginView }
  | { kind: 'org'; key: string; org: OrgPluginView }

/**
 * 专家卡片渲染所需的视图数据：由面板按当前状态算好，
 * 卡片组件只负责展示并抛出交互事件（推荐区与列表复用同一张卡片）。
 */
export interface ExpertCardView {
  card: PluginCard
  /** 卡片标识：已安装 pluginId / 未下载企业目录 slug（置顶键与 data 钩子都用它）。 */
  slug: string
  name: string
  avatarSrc: string | null
  pinned: boolean
  canPin: boolean
  pinLabel: string
  categoryLabel: string
  sourceLabel: string
  /** 无分类的已安装插件展示来源徽标；有分类时用「分类 · 来源」一行替代。 */
  sourceBadge: { label: string; className: string } | null
  description: string
  tags: string[]
  expanded: boolean
  /** 该卡片正在执行操作（召唤 / 安装 / 卸载）。 */
  busy: boolean
  /** 召唤按钮禁用（busy / rejected / server / 已有安装在进行）。 */
  summonDisabled: boolean
  menuOpen: boolean
}
