import type { Project, SkillDef } from '../types/chat'

export interface SkillDirectoryCandidate {
  name: string
  path: string
}

/**
 * Editable user skill directories that can be turned into a project.
 *
 * Excludes system / org / external (non-mutable) skills and roots that already
 * have a project. Sandbox deployments expose guest paths under
 * `/home/pointer/.pointer/skills/user/...`.
 */
export function userSkillDirectoryCandidates(
  skills: readonly SkillDef[],
  existingProjects: readonly Project[]
): SkillDirectoryCandidate[] {
  const existingRoots = new Set(
    existingProjects
      .filter(p => !p.isArchived)
      .map(p => p.workspaceRoot?.trim())
      .filter(Boolean)
  )
  const seen = new Set<string>()
  const out: SkillDirectoryCandidate[] = []
  for (const skill of skills) {
    const path = skill.source?.trim()
    if (
      !path ||
      skill.provenance === 'system' ||
      skill.provenance === 'org' ||
      skill.provenance === 'external' ||
      skill.mutable === false ||
      existingRoots.has(path)
    ) {
      continue
    }
    out.push({ name: skill.name, path })
  }
  out.sort((a, b) => a.name.localeCompare(b.name))
  // Same directory may map to several skill names; keep the first after sorting.
  return out.filter(candidate => {
    if (seen.has(candidate.path)) return false
    seen.add(candidate.path)
    return true
  })
}
