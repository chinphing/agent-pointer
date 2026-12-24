/**
 * 资源行「更多」菜单里是否显示「版本历史」。
 *
 * 只有带版本的资源（技能 / 插件 / 连接器）才有入口，权限按资源域判断：
 * 技能看 skill:read，插件看 plugin:read，连接器看 connector:read。
 */
export function canViewVersions(kind: string, can: (permission: string) => boolean): boolean {
  if (kind === 'skill') return can('skill:read')
  if (kind === 'plugin') return can('plugin:read')
  if (kind === 'connector') return can('connector:read')
  return false
}

function parseSemverPart(raw: string): number | null {
  if (!/^(0|[1-9]\d*)$/.test(raw)) return null
  const n = Number(raw)
  return Number.isSafeInteger(n) ? n : null
}

function parseSemver(raw: string): [number, number, number] | null {
  const parts = raw.split('.')
  if (parts.length !== 3) return null
  const nums = parts.map(parseSemverPart)
  if (nums.some((n) => n === null)) return null
  return nums as [number, number, number]
}

/**
 * 下一个 patch 版本号：新资源从 1.0.0 起；否则取现有 X.Y.Z 数值最大者，
 * patch 位 +1（若候选已存在则继续 +1）。非 X.Y.Z 版本号忽略。
 *
 * 算法与服务端 `admin/src/versions.rs::next_patch_version` 保持一致。
 */
export function nextPatchVersion(existing: string[]): string {
  let max: [number, number, number] | null = null
  for (const raw of existing) {
    const parts = parseSemver(String(raw ?? '').trim())
    if (!parts) continue
    if (
      !max ||
      parts[0] > max[0] ||
      (parts[0] === max[0] && (parts[1] > max[1] || (parts[1] === max[1] && parts[2] > max[2])))
    ) {
      max = parts
    }
  }
  if (!max) return '1.0.0'
  const taken = new Set(existing.map((v) => String(v ?? '').trim()))
  let patch = max[2]
  let candidate = `${max[0]}.${max[1]}.${patch + 1}`
  while (taken.has(candidate)) {
    patch += 1
    candidate = `${max[0]}.${max[1]}.${patch + 1}`
  }
  return candidate
}
