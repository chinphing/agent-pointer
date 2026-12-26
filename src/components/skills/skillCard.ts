import type { AvailableOrgSkill, SkillDef } from '../../types/chat'

/** 技能卡片视图模型：已安装技能与企业「可启用」技能统一成同一张卡片。 */
export interface SkillCard {
  /** 稳定 key：`kind:id`，同名的排序兜底，也用作 v-for key。 */
  key: string
  kind: 'installed' | 'available'
  id: string
  /** 稳定置顶键：已安装 = 包内 name；可启用 = slug（下载落盘后保持不变）。 */
  pinId: string
  /** 用户可见名称（已安装 = displayName/name；可启用 = 目录显示名/slug）。 */
  label: string
  description: string
  descriptionTitle: string
  /** 规范化后的技能分类 id（可能为空：无分类技能只在「全部」下出现）。 */
  categories: string[]
  enabled: boolean
  /** 可启用项正在下载：switch 禁用并显示旋转指示。 */
  busy: boolean
  avatarSrc: string | null
  skill?: SkillDef
  item?: AvailableOrgSkill
}
