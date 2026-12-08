/**
 * 产物名里的版本串。
 *
 * 兼容线的 tag 是 `v<版本>-win7[-rc<NN>]`（`v0.1.3-win7-rc06`），产物名要跟 tag
 * 同序：版本在前、`win7` 居中、rc 在后。`POINTER_PACKAGE_VERSION` 不能直接拿来
 * 拼名字 —— 它是**包内**版本（Tauri overlay 的 `version`、deb `DEBIAN/control`
 * 的 `Version:`），按 semver 不含 `win7`：`0.1.3-rc06`。两件事分开派生，谁也不
 * 污染谁：包内版本保持 `0.1.3-rc06`，产物名用这里给出的 `0.1.3-win7-rc06`。
 *
 *   win7ArtifactVersion('0.1.3-rc06') → '0.1.3-win7-rc06'
 *   win7ArtifactVersion('0.1.3')      → '0.1.3-win7'
 *
 * 直接当脚本跑时把结果打到 stdout，两个可复用工作流共用这一份实现，不在各自的
 * shell 里各拼一遍（参数优先，其次 `POINTER_PACKAGE_VERSION`，空值回落
 * `package.json` 的基线版本）：
 *
 *   ARTIFACT_VERSION="$(node scripts/lib/win7-artifact-version.mjs)"
 *   ARTIFACT_VERSION="$(node scripts/lib/win7-artifact-version.mjs 0.1.3-rc06)"
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import { resolveReleaseVersion } from '../rename-release-assets.mjs'

/**
 * 和 `win7-client-build.yml` / `build-linux-server.yml` 的 `Resolve version from
 * tag` 同一条形状校验：包内版本只允许 `X.Y.Z` 或 `X.Y.Z-rcNN`。别的前缀
 * （`-beta`、`-win7`）一律不猜。
 */
const PACKAGE_VERSION_RE = /^(\d+\.\d+\.\d+)(-rc\d+)?$/

export function win7ArtifactVersion(packageVersion) {
  const version = String(packageVersion ?? '').trim()
  const match = PACKAGE_VERSION_RE.exec(version)
  if (!match) {
    throw new Error(`expected a package version like 0.1.3 or 0.1.3-rc06, got '${version}'`)
  }
  const [, release, rc = ''] = match
  return `${release}-win7${rc}`
}

/** 从环境派生：`POINTER_PACKAGE_VERSION`，空值时回落 `package.json`。 */
export function resolveWin7ArtifactVersion(env = process.env) {
  return win7ArtifactVersion(resolveReleaseVersion(env))
}

function isDirectRun() {
  const entry = process.argv[1]
  if (!entry) return false
  return path.resolve(entry) === fileURLToPath(import.meta.url)
}

if (isDirectRun()) {
  const explicit = process.argv[2]
  try {
    const version = explicit
      ? win7ArtifactVersion(explicit)
      : resolveWin7ArtifactVersion(process.env)
    process.stdout.write(`${version}\n`)
  } catch (error) {
    process.stderr.write(`::error::${error.message}\n`)
    process.exit(1)
  }
}
