import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'

import {
  resolveWin7ArtifactVersion,
  win7ArtifactVersion,
} from './win7-artifact-version.mjs'

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..', '..')
const SCRIPT = path.join(SCRIPT_DIR, 'win7-artifact-version.mjs')

describe('win7ArtifactVersion', () => {
  it('把 win7 插在版本号与 rc 之间（和 tag 同序）', () => {
    expect(win7ArtifactVersion('0.1.3-rc06')).toBe('0.1.3-win7-rc06')
  })

  it('没有 rc 时贴在版本号后面', () => {
    expect(win7ArtifactVersion('0.1.3')).toBe('0.1.3-win7')
  })

  it('rc 号原样保留，不补零也不截断', () => {
    expect(win7ArtifactVersion('0.1.3-rc1')).toBe('0.1.3-win7-rc1')
    expect(win7ArtifactVersion('0.1.3-rc123')).toBe('0.1.3-win7-rc123')
  })

  it('容忍首尾空白（tag 解析出来的值会带换行）', () => {
    expect(win7ArtifactVersion(' 0.1.3-rc06\n')).toBe('0.1.3-win7-rc06')
  })

  it('已经是产物形态的输入被拒绝，不会插第二次', () => {
    expect(() => win7ArtifactVersion('0.1.3-win7-rc06')).toThrow(/package version/)
    expect(() => win7ArtifactVersion('0.1.3-win7')).toThrow(/package version/)
  })

  it('非 semver 输入直接报错，不猜', () => {
    for (const bad of ['', '  ', '0.1', 'v0.1.3', '0.1.3-rc', '0.1.3-beta']) {
      expect(() => win7ArtifactVersion(bad)).toThrow(/package version/)
    }
  })
})

describe('resolveWin7ArtifactVersion', () => {
  it('从 POINTER_PACKAGE_VERSION 派生', () => {
    expect(resolveWin7ArtifactVersion({ POINTER_PACKAGE_VERSION: '0.1.3-rc06' })).toBe(
      '0.1.3-win7-rc06',
    )
  })

  it('空值时回落 package.json 的基线版本', () => {
    const pkg = JSON.parse(fs.readFileSync(path.join(REPO_ROOT, 'package.json'), 'utf8'))
    expect(resolveWin7ArtifactVersion({ POINTER_PACKAGE_VERSION: '' })).toBe(
      win7ArtifactVersion(pkg.version),
    )
  })
})

describe('CLI（工作流就是这样取值的）', () => {
  it('参数优先，结果打到 stdout', () => {
    const result = spawnSync(process.execPath, [SCRIPT, '0.1.3-rc06'], { encoding: 'utf8' })
    expect(result.status).toBe(0)
    expect(result.stdout.trim()).toBe('0.1.3-win7-rc06')
  })

  it('无参数时读 POINTER_PACKAGE_VERSION', () => {
    const result = spawnSync(process.execPath, [SCRIPT], {
      encoding: 'utf8',
      env: { ...process.env, POINTER_PACKAGE_VERSION: '0.1.3' },
    })
    expect(result.status).toBe(0)
    expect(result.stdout.trim()).toBe('0.1.3-win7')
  })

  it('非法版本非零退出，并带上 ::error::', () => {
    const result = spawnSync(process.execPath, [SCRIPT, 'nope'], { encoding: 'utf8' })
    expect(result.status).not.toBe(0)
    expect(result.stderr).toContain('::error::')
  })
})
