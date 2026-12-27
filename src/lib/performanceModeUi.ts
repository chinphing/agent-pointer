/**
 * 性能档位（快速 / 标准 / 高级）的共享 UI 常量。
 *
 * 图标与标签供 Composer 的档位按钮、移动端加号菜单等共用；文案 key 以
 * `PERFORMANCE_MODE_OPTIONS` 里的 `labelKey` 为准。
 */
import type { Component } from 'vue'
import { Gauge, Rocket, Zap } from 'lucide-vue-next'
import type { PerformanceMode } from '../types/chat'

/** 模式档位图标：快速 ⚡ / 标准 仪表 / 高级 火箭 */
export const PERFORMANCE_MODE_ICONS: Record<PerformanceMode, Component> = {
  fast: Zap,
  standard: Gauge,
  expert: Rocket
}
