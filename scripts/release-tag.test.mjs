import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { afterEach, describe, expect, it } from 'vitest'

/**
 * `scripts/release-tag.sh --dry-run` 的回归测试。
 *
 * 重点是 `--win7` 这条兼容线：它必须和 `v*` 线共用同一套 rc 计数 / 两位零填充 /
 * 撞号检测，只是 tag 形态不同（`win7` 标记在版本号之后、rc 之前）。线上真实存在
 * 一个旧格式的单数字 tag `win7-v0.1.3-rc4`，所以「旧格式也计入计数」同样是断言
 * 的一部分。
 *
 * 脚本用 `git rev-parse --show-toplevel` 找仓库根，所以每个用例都跑在一个临时
 * 仓库里；`--dry-run` 不写文件、不访问网络，诊断信息走 stderr，tag 名是 stdout
 * 的最后一行。
 */

const SCRIPT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'release-tag.sh')

// bash + git 都要在。CI 只跑 Linux，这里挡的是本地 Windows 上的误报。
const CAN_RUN =
  process.platform !== 'win32' && spawnSync('git', ['--version'], { stdio: 'ignore' }).status === 0

const tempDirs = []

afterEach(() => {
  for (const dir of tempDirs.splice(0)) fs.rmSync(dir, { recursive: true, force: true })
})

function run(command, args, cwd) {
  const result = spawnSync(command, args, { cwd, encoding: 'utf8' })
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(' ')} failed: ${result.stderr || result.stdout}`)
  }
  return result
}

/** 一个只够 dry-run 用的仓库：VERSION + 一个提交（工作树必须干净）+ 若干 tag。 */
function makeRepo(tags = []) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'pointer-release-tag-'))
  tempDirs.push(root)
  run('git', ['init', '-q', '.'], root)
  run('git', ['config', 'user.email', 'test@example.com'], root)
  run('git', ['config', 'user.name', 'test'], root)
  // 全局开着 commit.gpgsign 的机器上，临时仓库的提交会要签名。
  run('git', ['config', 'commit.gpgsign', 'false'], root)
  fs.writeFileSync(path.join(root, 'VERSION'), '0.1.3\n')
  run('git', ['add', 'VERSION'], root)
  run('git', ['commit', '-qm', 'init'], root)
  for (const tag of tags) run('git', ['tag', tag], root)
  return root
}

function dryRunTag(root, ...args) {
  const result = run('bash', [SCRIPT, ...args, '--dry-run'], root)
  return result.stdout.trim().split('\n').pop()
}

describe.skipIf(!CAN_RUN)('release-tag.sh', () => {
  it('puts the win7 marker after the version and pads the first rc to two digits', () => {
    expect(dryRunTag(makeRepo(), '--rc', '--win7')).toBe('v0.1.3-win7-rc01')
    expect(dryRunTag(makeRepo(), '--rc')).toBe('v0.1.3-rc01')
  })

  it('counts the win7 line independently and accepts the legacy tag shape', () => {
    // 线上现状：win7 线停在一个旧格式的 `win7-v0.1.3-rc4`，正式线已经到 rc07。
    const root = makeRepo(['win7-v0.1.3-rc4', 'v0.1.3-rc07'])
    expect(dryRunTag(root, '--rc', '--win7')).toBe('v0.1.3-win7-rc05')
    expect(dryRunTag(root, '--rc')).toBe('v0.1.3-rc08')
  })

  it('takes the highest rc across the new and the legacy win7 tag shapes', () => {
    // 换格式时两种写法混在仓库里：谁号码大就从谁往后数，否则会撞号。
    const root = makeRepo(['win7-v0.1.3-rc04', 'v0.1.3-win7-rc05'])
    expect(dryRunTag(root, '--rc', '--win7')).toBe('v0.1.3-win7-rc06')
  })

  it('does not let a win7 tag consume a number on the main line', () => {
    expect(dryRunTag(makeRepo(['v0.1.3-win7-rc05']), '--rc')).toBe('v0.1.3-rc01')
  })

  it('keeps the two-digit width when the counter crosses nine', () => {
    expect(dryRunTag(makeRepo(['v0.1.3-win7-rc09']), '--rc', '--win7')).toBe(
      'v0.1.3-win7-rc10'
    )
    expect(dryRunTag(makeRepo(['win7-v0.1.3-rc9']), '--rc', '--win7')).toBe(
      'v0.1.3-win7-rc10'
    )
  })

  it('puts the win7 marker on the stable tag too', () => {
    expect(dryRunTag(makeRepo(), '--win7')).toBe('v0.1.3-win7')
    expect(dryRunTag(makeRepo())).toBe('v0.1.3')
  })
})
