#!/usr/bin/env node
/**
 * Chrome 63 compatibility gate.
 *
 * Scans `src/` for features the Win7/Chrome 63 image cannot run and exits
 * non-zero on a hit, so the next `merge origin/main` cannot quietly reintroduce
 * them. The rule table — and the reason each allowed feature is allowed — lives
 * in `scripts/lib/legacy-compat-rules.mjs`.
 *
 *   npm run check:legacy            # violations only, exit 1 on any
 *   npm run check:legacy -- --list  # also print the mitigated inventory
 *
 * Scope is `src/` only. `admin/web` is a separate Vite project with its own
 * test runner and its own browser support story.
 */
import { readdir, readFile } from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { CHROME_FLOOR, scanText } from './lib/legacy-compat-rules.mjs'

/** This file's directory, without relying on `import.meta.dirname` (test runners may drop it). */
const scriptDir = path.dirname(fileURLToPath(import.meta.url))

const SCANNED_EXTENSIONS = new Set(['.ts', '.tsx', '.js', '.jsx', '.vue', '.css'])

/** Test code runs in Node, never in the target browser. */
function isTestFile(relPath) {
  return (
    /\.(test|spec)\.[cm]?[jt]sx?$/.test(relPath) ||
    relPath.startsWith('src/test/') ||
    relPath.includes('/__tests__/') ||
    relPath.includes('/__mocks__/')
  )
}

async function walk(dir, out = []) {
  const entries = await readdir(dir, { withFileTypes: true })
  for (const entry of entries) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) {
      if (entry.name === 'node_modules' || entry.name === 'dist') continue
      await walk(full, out)
    } else if (SCANNED_EXTENSIONS.has(path.extname(entry.name))) {
      out.push(full)
    }
  }
  return out
}

/**
 * Scan a repository's `src/` tree.
 *
 * @param {string} repoRoot absolute path to the project root
 * @returns {Promise<{ violations: object[], inventory: object[], scanned: number }>}
 */
export async function runScan(repoRoot) {
  const srcDir = path.join(repoRoot, 'src')
  const files = (await walk(srcDir))
    .map((full) => ({ full, rel: path.relative(repoRoot, full).split(path.sep).join('/') }))
    .filter(({ rel }) => !isTestFile(rel))
    .sort((a, b) => a.rel.localeCompare(b.rel))

  const violations = []
  const inventory = []
  for (const { full, rel } of files) {
    const text = await readFile(full, 'utf8')
    violations.push(...scanText({ file: rel, text }))
    inventory.push(...scanText({ file: rel, text, includeMitigated: true }))
  }
  return { violations, inventory, scanned: files.length }
}

function formatHit(hit) {
  const head = `${hit.file}:${hit.line}:${hit.column}`
  const detail = hit.note ? `\n    ${hit.note}` : ''
  return `${head}  ${hit.ruleId} (Chrome ${hit.chrome}+)\n    ${hit.snippet}${detail}`
}

async function main(argv) {
  const listInventory = argv.includes('--list')
  const repoRoot = path.resolve(scriptDir, '..')
  const { violations, inventory, scanned } = await runScan(repoRoot)

  if (listInventory) {
    const byRule = new Map()
    for (const hit of inventory) {
      const key = `${hit.ruleId} (Chrome ${hit.chrome}+)${hit.mitigation ? ` — ${hit.mitigation}` : ' — UNMITIGATED'}`
      byRule.set(key, (byRule.get(key) ?? 0) + 1)
    }
    console.log(`Chrome ${CHROME_FLOOR}+ inventory — ${scanned} files, ${inventory.length} known usages\n`)
    for (const [key, count] of [...byRule].sort()) console.log(`  ${String(count).padStart(4)}  ${key}`)
    console.log()
  }

  if (!violations.length) {
    console.log(`Chrome ${CHROME_FLOOR} compatibility check passed — ${scanned} files scanned, no unmitigated feature.`)
    return 0
  }

  console.error(`Chrome ${CHROME_FLOOR} compatibility check failed — ${violations.length} hit(s):\n`)
  for (const hit of violations) console.error(formatHit(hit))
  console.error(
    '\nFix the code, extend the postcss/legacy polyfill layer, or — for a false positive only —\n' +
      'append `legacy-compat-ok: <reason>` to the offending line.'
  )
  return 1
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = await main(process.argv.slice(2))
}
