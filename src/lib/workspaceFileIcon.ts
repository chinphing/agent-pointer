/**
 * File-tree / tab icon colour by extension — distinguishes file types at a glance.
 * Tailwind default palette (emerald / sky / amber / rose) is available alongside the
 * semantic tokens; unknown extensions fall back to muted.
 */
const FILE_ICON_TONE: Record<string, string> = {
  vue: 'text-emerald-600',
  ts: 'text-sky-600',
  tsx: 'text-sky-600',
  js: 'text-sky-600',
  jsx: 'text-sky-600',
  mjs: 'text-sky-600',
  cjs: 'text-sky-600',
  py: 'text-sky-600',
  rs: 'text-sky-600',
  go: 'text-sky-600',
  java: 'text-sky-600',
  rb: 'text-sky-600',
  php: 'text-sky-600',
  c: 'text-sky-600',
  h: 'text-sky-600',
  cpp: 'text-sky-600',
  swift: 'text-sky-600',
  kt: 'text-sky-600',
  sh: 'text-sky-600',
  json: 'text-amber-600',
  yml: 'text-amber-600',
  yaml: 'text-amber-600',
  toml: 'text-amber-600',
  ini: 'text-amber-600',
  xml: 'text-amber-600',
  lock: 'text-amber-600',
  png: 'text-rose-600',
  jpg: 'text-rose-600',
  jpeg: 'text-rose-600',
  gif: 'text-rose-600',
  webp: 'text-rose-600',
  svg: 'text-rose-600',
  ico: 'text-rose-600',
  pdf: 'text-rose-600',
}

export function workspaceFileIconClass(fileName: string): string {
  const dot = fileName.lastIndexOf('.')
  if (dot <= 0) return 'text-muted'
  const ext = fileName.slice(dot + 1).toLowerCase()
  return FILE_ICON_TONE[ext] ?? 'text-muted'
}
