import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'
import {
  BUNDLED_DIR_NAMES,
  REQUIRED_SYSTEM_CONNECTOR_PACKAGES,
} from './package-server.mjs'

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')

describe('server bundle inputs', () => {
  it('ships system-connectors next to skills', () => {
    expect(BUNDLED_DIR_NAMES).toContain('skills')
    expect(BUNDLED_DIR_NAMES).toContain('system-connectors')
  })

  it('has every required system connector package in the repository', () => {
    expect(REQUIRED_SYSTEM_CONNECTOR_PACKAGES).toContain('pointer-admin')

    for (const pkg of REQUIRED_SYSTEM_CONNECTOR_PACKAGES) {
      const pkgDir = path.join(REPO_ROOT, 'system-connectors', pkg)
      expect(fs.existsSync(path.join(pkgDir, 'mcp.json')), `${pkg}/mcp.json`).toBe(true)
      expect(fs.existsSync(path.join(pkgDir, 'cli.json')), `${pkg}/cli.json`).toBe(true)
    }
  })
})

describe('desktop bundle resources', () => {
  it('maps system-connectors/ into the Tauri resource dir', () => {
    const conf = JSON.parse(
      fs.readFileSync(path.join(REPO_ROOT, 'src-tauri', 'tauri.conf.json'), 'utf8')
    )

    expect(conf.bundle.resources['../system-connectors/']).toBe('system-connectors/')
    expect(conf.bundle.resources['../skills/']).toBe('skills/')
  })
})
