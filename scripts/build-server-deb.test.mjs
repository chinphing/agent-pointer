import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'
import {
  DEB_SYSTEM_CONNECTORS_DIR,
  debPackage,
  systemdServiceUnit,
} from './build-server-deb.mjs'

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const MANIFEST_VERSION = JSON.parse(
  fs.readFileSync(path.join(REPO_ROOT, 'package.json'), 'utf8'),
).version

/** A tag-shaped pre-release, not the manifest baseline. */
const RC_VERSION = { POINTER_PACKAGE_VERSION: '0.1.3-rc05' }

describe('debPackage', () => {
  it('names the package and its control file after the release tag', () => {
    const { baseName, control } = debPackage({ arch: 'amd64', env: RC_VERSION })

    expect(baseName).toBe('pointer-server-community-0.1.3-rc05-amd64')
    expect(control).toContain('Version: 0.1.3-rc05\n')
  })

  it('carries one version in both the file name and DEBIAN/control', () => {
    const { version, baseName, control } = debPackage({ arch: 'amd64', env: RC_VERSION })

    // A release page showing `…-0.1.3-rc05-amd64.deb` next to a package that
    // installs as `0.1.3` is the bug this test exists for.
    expect(baseName).toContain(version)
    expect(control).toContain(`Version: ${version}\n`)
  })

  it('falls back to the manifest version when the tag version is unset', () => {
    const { baseName, control } = debPackage({ arch: 'amd64', env: {} })

    expect(baseName).toBe(`pointer-server-community-${MANIFEST_VERSION}-amd64`)
    expect(control).toContain(`Version: ${MANIFEST_VERSION}\n`)
  })

  it('keeps the maintainer override and the detected architecture', () => {
    const { control } = debPackage({
      arch: 'arm64',
      env: { ...RC_VERSION, POINTER_DEB_MAINTAINER: 'Ops <ops@example.com>' },
    })

    expect(control).toContain('Architecture: arm64\n')
    expect(control).toContain('Maintainer: Ops <ops@example.com>\n')
  })
})

describe('systemdServiceUnit', () => {
  it('points the service at the deb-bundled system connectors directory', () => {
    const unit = systemdServiceUnit()

    expect(DEB_SYSTEM_CONNECTORS_DIR).toBe('/usr/share/pointer-server/system-connectors')
    expect(unit).toContain(
      `Environment=POINTER_SERVER_SYSTEM_CONNECTORS_DIR=${DEB_SYSTEM_CONNECTORS_DIR}\n`
    )
  })

  it('keeps the existing bundled-dir environment variables', () => {
    const unit = systemdServiceUnit()

    expect(unit).toContain('Environment=POINTER_SERVER_STATIC_DIR=/usr/share/pointer-server/dist\n')
    expect(unit).toContain('Environment=POINTER_SERVER_SKILLS_DIR=/usr/share/pointer-server/skills\n')
  })
})
