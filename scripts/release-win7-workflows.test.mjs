/**
 * 兼容线发布流水线的结构回归：版本解析在**被调工作流的 job 里**，不是一个前置节点。
 *
 * 这条约束靠 YAML 结构表达，没有别的东西能拦住「顺手又拆回一个 resolve-version
 * 任务 + package_version 输入」的改动 —— 它照样能跑通，只是多一条传参链、多一个
 * 需要排队的节点。所以在这里钉住三件事：
 *   1. `release-win7-chrome63.yml` 只剩四个构建节点，彼此不 `needs`，也不传版本；
 *   2. 两个可复用工作流没有 `package_version` 输入、也没有 job 级
 *      `POINTER_PACKAGE_VERSION`（版本只能由 job 里的那一步写进 `$GITHUB_ENV`）；
 *   3. 那一步叫 `Resolve version from tag`，紧跟 Checkout（回落分支要读工作树），
 *      并且同时派生 `POINTER_PACKAGE_VERSION` 与 `ARTIFACT_VERSION`。
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { load as parseYaml } from 'js-yaml'
import { describe, expect, it } from 'vitest'

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..')
const WORKFLOW_DIR = path.join(REPO_ROOT, '.github', 'workflows')

const RELEASE = 'release-win7-chrome63.yml'
const CLIENT = 'win7-client-build.yml'
const SERVER = 'build-linux-server.yml'

/** `workflow_call` / `on` 在 YAML 1.1 里会被解析成布尔 true。 */
function callInputs(doc) {
  const call = (doc.on ?? doc[true])?.workflow_call
  return Object.keys(call?.inputs ?? {})
}

function load(name) {
  return parseYaml(fs.readFileSync(path.join(WORKFLOW_DIR, name), 'utf8'))
}

function jobSteps(doc) {
  const jobs = Object.values(doc.jobs)
  expect(jobs).toHaveLength(1)
  return jobs[0].steps
}

describe('release-win7-chrome63.yml', () => {
  it('只有四个构建节点，且都不 needs 别人', () => {
    const doc = load(RELEASE)
    expect(Object.keys(doc.jobs)).toEqual([
      'win7-client-community',
      'win7-client-official',
      'server-community',
      'server-official',
    ])
    for (const job of Object.values(doc.jobs)) {
      expect(job.needs).toBeUndefined()
      // 版本在各自 job 里解析，调用方不再往下传。
      expect(job.with).not.toHaveProperty('package_version')
    }
  })
})

describe.each([CLIENT, SERVER])('%s', (name) => {
  it('不再有 package_version 输入', () => {
    expect(callInputs(load(name))).not.toContain('package_version')
  })

  it('版本解析是 job 里的第一步（紧跟 Checkout），并派生两个变量', () => {
    const steps = jobSteps(load(name))
    const checkout = steps.findIndex((step) => step.uses === 'actions/checkout@v4')
    expect(checkout).toBeGreaterThanOrEqual(0)
    // 回落分支读 package.json，所以必须在 Checkout 之后；也要在其它步骤之前，
    // 免得后面用到还没写进 $GITHUB_ENV 的版本。
    const resolve = steps.findIndex((step) => step.name === 'Resolve version from tag')
    expect(resolve).toBe(checkout + 1)

    const run = steps[resolve].run
    expect(run).toContain('POINTER_PACKAGE_VERSION=')
    expect(run).toContain('ARTIFACT_VERSION=')
    // 产物名版本段只能由纯函数派生，工作流里不再写一份插入逻辑。
    expect(run).toContain('scripts/lib/win7-artifact-version.mjs')
  })

  it('版本不从 job 级 env 进来（只能由那一步写）', () => {
    const doc = load(name)
    const job = Object.values(doc.jobs)[0]
    expect(job.env?.POINTER_PACKAGE_VERSION).toBeUndefined()
    expect(job.env?.ARTIFACT_VERSION).toBeUndefined()
  })
})
