#!/usr/bin/env node
/**
 * Package pointer-server release binary, dist/, and config example into a zip.
 * Invoked automatically at the end of `npm run server:build` (zip, all platforms).
 * Linux .deb is separate: `npm run server:deb` or `npm run server:build:linux`.
 */
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { platformTag } from './lib/platform-tag.mjs'
import { serverZipBaseName } from './rename-release-assets.mjs'
import { syncServerDeployScripts } from './lib/sync-server-deploy-scripts.mjs'
import { assertNoForbiddenReleasePaths } from './lib/release-hygiene.mjs'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const ROOT = path.resolve(__dirname, '..')
const BIN_NAME = process.platform === 'win32' ? 'pointer-server.exe' : 'pointer-server'
const BIN_PATH = path.join(ROOT, 'target', 'release', BIN_NAME)
const DIST_DIR = path.join(ROOT, 'dist')
const CONFIG_EXAMPLE = path.join(ROOT, 'server', 'pointer-server.toml.example')

/**
 * 随包目录：源目录名 = zip / release 内目录名。
 * - skills/：默认内置技能
 * - system-connectors/：系统连接器包（如 pointer-admin），服务端从
 *   `{exe_dir}/system-connectors` 同步到 `{app_data}/system-connectors`
 * - docker/：沙箱镜像的构建上下文（Dockerfile + 入口脚本 + 桌面菜单），
 *   让目标机能直接 `docker build -f docker/... .`，不必再拿仓库
 */
export const BUNDLED_DIR_NAMES = ['skills', 'system-connectors', 'docker']
/** 系统连接器目录里必须存在的包（缺一个，随包系统连接器就不完整）。 */
export const REQUIRED_SYSTEM_CONNECTOR_PACKAGES = ['pointer-admin']

function ensureInputs() {
  const missing = []
  if (!fs.existsSync(BIN_PATH)) missing.push(BIN_PATH)
  if (!fs.existsSync(DIST_DIR)) missing.push(DIST_DIR)
  for (const name of BUNDLED_DIR_NAMES) {
    const dir = path.join(ROOT, name)
    if (!fs.existsSync(dir)) {
      missing.push(dir)
      continue
    }
    if (name !== 'system-connectors') continue
    for (const pkg of REQUIRED_SYSTEM_CONNECTOR_PACKAGES) {
      const pkgDir = path.join(dir, pkg)
      if (!fs.existsSync(pkgDir)) missing.push(pkgDir)
    }
  }
  if (!fs.existsSync(CONFIG_EXAMPLE)) missing.push(CONFIG_EXAMPLE)
  if (missing.length > 0) {
    console.error('[package-server] Missing required inputs:')
    for (const item of missing) console.error(`  • ${item}`)
    process.exit(1)
  }
}

function copyTree(src, dest) {
  fs.cpSync(src, dest, { recursive: true })
}

/** Antivirus scanners hold a freshly copied 55 MB binary for a few seconds — retry past that. */
const WIN32_ZIP_ATTEMPTS = 4
const WIN32_ZIP_RETRY_DELAY_MS = 3000

/** Synchronous sleep (no deps): lets a virus scanner release the freshly copied binary. */
function sleepSync(ms) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms)
}

/**
 * Zip tool for the Windows path: the bundled bsdtar at `%SystemRoot%\System32\tar.exe`.
 *
 * A bare `tar` resolves to Git's GNU tar first on the Windows runner, and GNU tar reads
 * `D:\a\...\Pointer.zip` as a remote archive spec, failing with
 * `tar: Cannot connect to D: resolve failed`. GNU tar cannot write zip either — only
 * bsdtar's `-a` does that.
 */
function tarBinary() {
  if (process.platform === 'win32') {
    const systemTar = path.join(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'tar.exe')
    if (fs.existsSync(systemTar)) return systemTar
  }
  return 'tar'
}

/** Entry names inside a zip, or null when the archive cannot be read. */
function listZipEntries(zipPath) {
  const result = spawnSync(tarBinary(), ['-tf', zipPath], {
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  })
  if (result.status !== 0) return null
  return (result.stdout ?? '')
    .split(/\r?\n/)
    .filter(line => line.length > 0)
}

/**
 * Zip the staging tree with the bundled bsdtar (`C:\Windows\System32\tar.exe`).
 *
 * `Compress-Archive` only reports non-terminating errors for a single locked file, so
 * powershell.exe still exits 0 and the bundle silently ships without the 55 MB binary
 * (antivirus scanning it right after the copy). bsdtar exits non-zero on a locked input,
 * and the finished archive is verified afterwards — a partial zip is deleted, never kept.
 */
function createZipWindows(stagingRoot, zipPath, innerDirName) {
  const tarCheck = spawnSync(tarBinary(), ['--version'], { stdio: 'ignore' })
  if (tarCheck.status !== 0) {
    console.error(
      '[package-server] `tar` not found. Windows 10 1803+ bundles C:\\Windows\\System32\\tar.exe.'
    )
    process.exit(1)
  }

  const requiredEntry = `${innerDirName}/${BIN_NAME}`
  for (let attempt = 1; attempt <= WIN32_ZIP_ATTEMPTS; attempt += 1) {
    const result = spawnSync(tarBinary(), ['-a', '-c', '-f', zipPath, '-C', stagingRoot, innerDirName], {
      stdio: 'inherit',
    })
    const entries = result.status === 0 ? listZipEntries(zipPath) : null
    if (entries !== null && entries.includes(requiredEntry)) return

    const reason =
      result.status !== 0
        ? `tar exited with code ${result.status ?? 'null'}`
        : `archive is missing ${requiredEntry}`
    fs.rmSync(zipPath, { force: true })
    if (attempt === WIN32_ZIP_ATTEMPTS) {
      console.error(
        `[package-server] Zip creation failed (${reason}) after ${WIN32_ZIP_ATTEMPTS} attempts.`
      )
      console.error('[package-server] No zip was kept — check the locked file and re-run the build.')
      process.exit(1)
    }
    console.warn(`[package-server] Zip attempt ${attempt} failed (${reason}); retrying…`)
    sleepSync(WIN32_ZIP_RETRY_DELAY_MS)
  }
}

function createZip(stagingRoot, zipPath) {
  fs.mkdirSync(path.dirname(zipPath), { recursive: true })
  if (fs.existsSync(zipPath)) fs.unlinkSync(zipPath)

  const innerDirName = 'pointer-server'

  if (process.platform === 'win32') {
    createZipWindows(stagingRoot, zipPath, innerDirName)
    return
  }

  const zipCheck = spawnSync('zip', ['-h'], { stdio: 'ignore' })
  if (zipCheck.status !== 0) {
    console.error('[package-server] `zip` command not found. Install zip (e.g. apt install zip).')
    process.exit(1)
  }

  const result = spawnSync('zip', ['-r', zipPath, innerDirName], {
    cwd: stagingRoot,
    stdio: 'inherit',
  })
  if (result.status !== 0) {
    console.error('[package-server] zip failed.')
    process.exit(result.status ?? 1)
  }
}

function main() {
  ensureInputs()

  const bundleRoot = path.join(ROOT, 'target', 'release', 'pointer-server-bundle')
  const stagingRoot = path.join(bundleRoot, 'staging')
  const bundleName = serverZipBaseName(platformTag(), process.env)
  const stagingDir = path.join(stagingRoot, 'pointer-server')
  const zipPath = path.join(bundleRoot, `${bundleName}.zip`)

  fs.rmSync(stagingRoot, { recursive: true, force: true })
  fs.mkdirSync(stagingDir, { recursive: true })

  fs.copyFileSync(BIN_PATH, path.join(stagingDir, BIN_NAME))
  copyTree(DIST_DIR, path.join(stagingDir, 'dist'))
  for (const name of BUNDLED_DIR_NAMES) {
    copyTree(path.join(ROOT, name), path.join(stagingDir, name))
  }
  fs.copyFileSync(CONFIG_EXAMPLE, path.join(stagingDir, 'pointer-server.toml.example'))
  syncServerDeployScripts(stagingDir)

  const releaseDir = path.join(ROOT, 'target', 'release')
  syncServerDeployScripts(releaseDir)
  for (const name of BUNDLED_DIR_NAMES) {
    copyTree(path.join(ROOT, name), path.join(releaseDir, name))
  }

  // Defence in depth: the staging tree is built from explicit inputs (never the
  // repository root), but no release may carry per-developer or signing material.
  assertNoForbiddenReleasePaths(
    fs.readdirSync(stagingRoot, { recursive: true }),
    'server bundle staging tree'
  )

  createZip(stagingRoot, zipPath)
  fs.rmSync(stagingRoot, { recursive: true, force: true })

  const sizeMb = (fs.statSync(zipPath).size / (1024 * 1024)).toFixed(1)
  console.log(`[package-server] Created ${zipPath} (${sizeMb} MiB)`)
  console.log('[package-server] Bundle layout (inside pointer-server/):')
  console.log(`  pointer-server/${BIN_NAME}`)
  console.log('  pointer-server/dist/')
  console.log('  pointer-server/skills/          (default bundled skills)')
  console.log('  pointer-server/system-connectors/ (bundled system connectors, e.g. pointer-admin)')
  console.log('  pointer-server/docker/          (sandbox image build context)')
  console.log('  pointer-server/pointer-server.toml.example')
  console.log('  pointer-server/start.sh / stop.sh / restart.sh / status.sh')
  console.log('  pointer-server/start.ps1 / stop.ps1 / restart.ps1 / status.ps1 (Windows)')
  console.log('[package-server] Deploy: unzip, cd pointer-server, copy pointer-server.toml.example → pointer-server.toml, then ./start.sh or .\\start.ps1')
}

function isDirectRun() {
  const entry = process.argv[1]
  if (!entry) return false
  return path.resolve(entry) === fileURLToPath(import.meta.url)
}

// Importing this module (unit tests) must not run the packager.
if (isDirectRun()) main()
