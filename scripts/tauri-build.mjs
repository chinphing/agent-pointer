#!/usr/bin/env node
/**
 * Cross-platform wrapper for `tauri build`.
 * Managed client builds load or create the updater signing key.
 * Linux AppImage: set NO_STRIP=true (linuxdeploy strip / .relr.dyn incompatibility).
 * Windows / macOS: unchanged env.
 */
import { unlinkSync, writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import os from 'node:os';
import path from 'node:path';
import { applyPointerLocalEnv } from './lib/load-pointer-local-env.mjs';
import { prepareUpdaterSigning } from './lib/updater-signing-key.mjs';
import { markBuiltReleaseFiles } from './rename-release-assets.mjs';

/** Prerelease / build metadata are legal here: `0.1.3-rc07` is a valid tag version. */
const SEMVER = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;

const env = { ...process.env };
applyPointerLocalEnv(env, { logPrefix: '[tauri-build]' });

let prepared
try {
  prepared = await prepareUpdaterSigning({ env, argv: process.argv.slice(2) })
} catch (err) {
  console.error(`[tauri-build] ${err instanceof Error ? err.message : err}`)
  process.exit(1)
}

if (process.platform === 'linux') {
  env.NO_STRIP = 'true';
  env.APPIMAGE_EXTRACT_AND_RUN = '1';
  console.log('[tauri-build] Linux: NO_STRIP=true, APPIMAGE_EXTRACT_AND_RUN=1');
}

const extra = prepared.argv
const edition = (env.POINTER_EDITION || '').trim().toLowerCase();
const isManaged = edition === 'managed';
if (isManaged) {
  console.log(`[tauri-build] POINTER_EDITION=${edition}`);
} else {
  // Standalone build: no updater artifacts, no baked-in control plane.
  extra.push('--config', 'src-tauri/tauri.personal.conf.json');
  console.log('[tauri-build] standalone build (no updater artifacts)');
}

// Release builds stamp the version from the git tag so the manifests keep one
// stable baseline. `--config` entries merge in order and the last one wins, so
// this goes after every other overlay. A temp file keeps the JSON intact on
// Windows, where spawnSync runs through the shell.
let versionOverlayPath = null;
const buildVersion = String(env.POINTER_PACKAGE_VERSION || '').trim();
if (buildVersion) {
  if (!SEMVER.test(buildVersion)) {
    console.error(
      `[tauri-build] POINTER_PACKAGE_VERSION is not a semver version: ${buildVersion}`,
    );
    process.exit(1);
  }
  versionOverlayPath = path.join(
    os.tmpdir(),
    `pointer-build-version-${process.pid}-${Date.now()}.json`,
  );
  writeFileSync(versionOverlayPath, `${JSON.stringify({ version: buildVersion })}\n`);
  extra.push('--config', versionOverlayPath);
  console.log(`[tauri-build] version ${buildVersion} (from POINTER_PACKAGE_VERSION)`);
}

let status = 1
try {
  const result = spawnSync('npx', ['tauri', 'build', ...extra], {
    stdio: 'inherit',
    env,
    shell: process.platform === 'win32',
  });
  status = result.status ?? 1;
  if (status !== 0 && process.platform === 'linux') {
    const bundleArgs = extra.join(' ').toLowerCase();
    const buildsAppImage = bundleArgs.length === 0 || bundleArgs.includes('appimage');
    if (buildsAppImage) {
      console.error('\n[tauri-build] AppImage 打包失败（linuxdeploy）。常见原因：');
      console.error('  • 未安装系统依赖 → bash scripts/install-linux-build-deps.sh');
      console.error('  • 直接运行 npx/cargo tauri build（未设 NO_STRIP）→ 请用 npm run tauri:build');
      console.error('  • 查看具体错误 → npm run tauri:build -- --bundles appimage --verbose\n');
    }
  }
  if (status === 0) {
    try {
      const renamed = markBuiltReleaseFiles(process.cwd(), env);
      for (const file of renamed) {
        console.log(`[tauri-build] marked ${file}`);
      }
    } catch (err) {
      console.error(`[tauri-build] ${err instanceof Error ? err.message : err}`);
      status = 1;
    }
  }
} finally {
  for (const overlay of [prepared.overlayPath, versionOverlayPath]) {
    if (!overlay) continue;
    try {
      unlinkSync(overlay)
    } catch (err) {
      console.warn(
        `[tauri-build] could not remove build overlay ${overlay}: ${err instanceof Error ? err.message : err}`,
      )
    }
  }
}

process.exit(status);
