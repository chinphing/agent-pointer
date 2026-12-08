# 版本号管理

[English](../../en/contributing/versioning.md) | 简体中文

应用版本以仓库根目录 **`VERSION`** 为唯一来源（当前如 `0.1.2`）。

让 AI / Agent 升级版本时：只改 `VERSION`，然后**必须**执行 `npm run version:sync`（见 `.cursor/rules/versioning.mdc`）。不要手改各处的版本字面量。

## 升级步骤

1. 编辑根目录 `VERSION`（只改这一处）
2. 运行同步：

```bash
npm run version:sync
```

3. 确认无漂移：

```bash
npm run version:check
```

## 会同步到的位置

| 目标 | 用途 |
|------|------|
| `package.json` / `package-lock.json` | npm / 前端包版本 |
| `src-tauri/tauri.conf.json` | Tauri 安装包与 `getVersion()`；`build.rs` 注入 `POINTER_APP_VERSION` |
| `Cargo.toml` `[workspace.package].version` | 各 Rust crate 通过 `version.workspace = true` 继承 |
| `src/lib/appVersion.ts` | 前端回退展示（生成文件，勿手改） |

其它引用请走派生值，不要再写死字面量：

- Rust 运行时：`pointer_core::client_env::app_version()`（优先 `POINTER_APP_VERSION`）
- Rust crate：`env!("CARGO_PKG_VERSION")`
- deb 打包：`scripts/build-server-deb.mjs` 走 `POINTER_PACKAGE_VERSION`（回落 `package.json`）

设计文档里的示例版本号（如自动更新用例）可保持历史数字，不必每次跟着改。

## 发版流程

**源码清单固定基线，产物版本跟 tag。** 两者分工：

| 角色 | 来源 | 何时变 |
|------|------|--------|
| 源码基线 | `VERSION`（经 `npm run version:sync` 铺到各清单） | 只在升级基线时变，如 `0.1.3` |
| 发布号 | git tag | 每次发版都变，如 `v0.1.3-rc07` |
| 产物版本 | CI 用 tag 覆盖 | 自动 |

日常发版**不要手改版本号**。只有升级基线时才动 `VERSION`，并且走脚本：

```bash
# 内测：v0.1.3-rc07
./scripts/release-tag.sh --rc

# 正式：v0.1.3
./scripts/release-tag.sh

# 基线升到 0.1.4 并直接打内测 v0.1.4-rc01
./scripts/release-tag.sh --bump patch --rc

# 只看会打什么 tag，不改任何东西
./scripts/release-tag.sh --rc --dry-run
```

脚本只在本地建 annotated tag，**不 push**。确认后：

```bash
git push origin <tag>
```

push 之后 `Release` workflow 才按 tag 构建。

### 产物版本怎么来的

`Release` workflow 的 `Resolve version from tag` 一步把 tag 去掉 `v` 前缀写进 `POINTER_PACKAGE_VERSION`：

- `scripts/tauri-build.mjs` 用它给 `tauri build` 追加 `--config`，覆盖 `tauri.conf.json` 的 `version`
- `scripts/rename-release-assets.mjs` 用它给服务端 zip / deb 和更新包命名
- `scripts/build-server-deb.mjs` 用同一个值写 `DEBIAN/control`，所以 `dpkg -s pointer-server` 看到的版本与文件名一致

所以安装包叫 `Pointer_0.1.3-rc07_aarch64.dmg`，而 `VERSION` 仍是 `0.1.3`。

预发布的 deb 叫 `0.1.3-rc07`，在 Debian 版本序里**高于** `0.1.3`（后缀被当作 revision，不是预发布）。因此正式版 `0.1.3` 覆盖装 rc 需要 `sudo dpkg -i --allow-downgrades`。改成 `~`（`0.1.3~rc07`）才会排在 `0.1.3` 之前，但产物名要与 git tag 对齐，所以保持现状。

`CARGO_PKG_VERSION` 仍是清单里的基线版本，只用于 User-Agent / MCP clientInfo / OTLP 遥测，用户看不到。

### 脚本会拒绝的情况

| 检查 | 处理 |
|------|------|
| 工作树不干净 | 先提交或 `git stash` |
| `VERSION` 与各清单不一致 | 先 `npm run version:sync` |
| 本地落后 `origin` | 先 `git pull` |
| 正式模式 `v{base}` 已存在 | 先 `--bump` |
| rc 模式 `v{base}` 已存在 | 基线已正式发布，先 `--bump` 升基线 |
| 上一个 rc tag 已指向 HEAD | 没有新提交，先提交改动 |

`--dry-run` 只预览 tag 名（不访问网络、不改文件）；上面会拦住真实运行的项以 `BLOCKED:` 打到 stderr，退出码仍是 0。

### 发完正式版立刻升基线

正式版 `v0.1.3` 之后，下一轮内测必须换基线：

```bash
./scripts/release-tag.sh --bump patch --rc   # → v0.1.4-rc01
```

否则 `v0.1.3` 已经存在，rc 模式会被拒绝——同一个基线不能既正式又内测。

### rc 与正式版的升级关系

semver 里 `0.1.3-rc07 < 0.1.3` 成立，所以内测用户装正式版时会被更新器当作升级，自动收到，不需要手动干预。

## win7 / Chrome63 兼容线

兼容线是**独立的一条发布线**：tag 形态 `v<版本>-win7[-rc<NN>]`，触发 `release-win7-chrome63.yml`，产物名里保留 `win7` 标记。版本注入和 `v*` 线是同一套，只有 `-win7` 标记不同。

`win7` 标记放在**版本号之后、rc 之前**，产物名也照这个顺序拼，和 tag 同序：

| 角色 | 值 |
|------|-----|
| tag（内测） | `v0.1.3-win7-rc05`（rc 号同样两位零填充） |
| tag（正式） | `v0.1.3-win7` |
| 客户端安装包 | `Pointer-<口味>-0.1.3-win7-rc05-x64-setup.exe` / `…-x64-offline-setup.exe` |
| 服务端 zip | `pointer-server-<口味>-0.1.3-win7-rc05-<platform>.zip` |
| 服务端 deb | `pointer-server-<口味>-0.1.3-win7-rc05-<arch>.deb` |

产物名里的版本串 = **tag 去掉 `v` 前缀**（`v0.1.3-win7-rc05` → `0.1.3-win7-rc05`）。它和包内版本 `POINTER_PACKAGE_VERSION`（`0.1.3-rc05`，**不含 `win7`**）不是一回事：后者要写进 Tauri overlay 的 `version` 和 deb `DEBIAN/control` 的 `Version:`，必须是合法 semver，塞进 `win7` 就废了。两者由 `scripts/lib/win7-artifact-version.mjs` 分开派生：

```js
win7ArtifactVersion('0.1.3-rc05') // → '0.1.3-win7-rc05'
win7ArtifactVersion('0.1.3')      // → '0.1.3-win7'
```

```bash
# 兼容线内测：v0.1.3-win7-rc05
./scripts/release-tag.sh --rc --win7

# 兼容线正式 tag：v0.1.3-win7（这条线在 GitHub 上仍按预发布发布）
./scripts/release-tag.sh --win7
```

`--win7` 只换 tag 形态：rc 计数、两位零填充、撞号、上一个 rc 已指向 HEAD 这些检查全部复用同一套实现。两条线的计数**互不干扰**——`v0.1.3-rc07` 存在不影响 `v0.1.3-win7-rc05` 的下一号。计数还会认历史写法 `win7-v0.1.3-rc04`，所以换格式不会撞号。

### 为什么 `release.yml` 必须排除这些 tag

两条线**共用 `v` 前缀**，`v0.1.3-win7-rc05` 会命中 `release.yml` 的 `v*.*.*`，不排除就会连三端正式包一起发。所以它的 tag 过滤器里有一条否定规则：

```yaml
tags:
  - 'v*.*.*'
  - '!v*-win7*'   # 必须排在正向规则之后，否则不生效
```

否定规则**顺序敏感**：`!` 写在被排除的正向规则前面等于没写。反过来 `release-win7-chrome63.yml` 只认 `v*-win7*`，普通 `v*` tag 不会触发它。

版本怎么传到产物里：

1. 两个可复用工作流各自构建 job 的第一步（`Resolve version from tag`）先去掉 `v` 前缀、再删掉版本号中间的 `-win7` 标记（`v0.1.3-win7-rc05` → `0.1.3-rc05`），并校验结果仍是 `X.Y.Z` 或 `X.Y.Z-rcNN`；
2. 解析结果写进 `POINTER_PACKAGE_VERSION`（`$GITHUB_ENV`，同一 job 的后续步骤共用）——**里面不含 `win7`**。`release-win7-chrome63.yml` 不再拆一个前置任务、经 `package_version` 输入往下传：`workflow_call` 不共享 `env`，前置任务的结果只能再走一次传参，白白多一条要维护的链；四个构建任务各解析一次，同一次运行、同一个 tag，结果必然相同；
3. 客户端在 `tauri bundle --config` 上追加一份只含 `version` 的临时 overlay（这条线不走 `scripts/tauri-build.mjs`：Tauri CLI 拒绝 Tier 3 target，编译是 `cargo build`、打包是 `npx tauri bundle`）；
4. 服务端 zip 由 `rename-release-assets.mjs` 用 `POINTER_PACKAGE_VERSION` 命名；
5. 产物名里的版本段由两个可复用工作流调 `scripts/lib/win7-artifact-version.mjs` 从包内版本派生（`0.1.3-rc05` → `0.1.3-win7-rc05`），共用同一份实现，不在两处 shell 里各拼一遍；`win7` 只出现一次（版本号与 rc 之间），两条流水线都断言这一点。

注入链断掉会直接红，不会安静地退回基线版本：

| 防线 | 位置 |
|------|------|
| 安装包名反推出的版本必须等于 `POINTER_PACKAGE_VERSION` | `win7-client-build.yml` 的 `Stage the release assets` |
| zip / deb 名字必须带 `POINTER_PACKAGE_VERSION` | `build-linux-server.yml` 的 `Stage the release assets` |
| 产物名里的版本段必须等于解析阶段派生的 `ARTIFACT_VERSION` | 两个 `Stage the release assets` |
| 产物名里 `win7` 不能出现两次 | 两个 `Stage the release assets` |

手工触发（`win7-client.yml` / `build-linux-server.yml` 的 Run workflow）不是 tag 触发，`Resolve version from tag` 走回落分支读 `package.json` 的基线（`0.1.3`），产物名照新形态拼成 `…-0.1.3-win7-…`。

**Debian 版本序**：预发布的 deb 叫 `0.1.3-rc05`，后缀被 dpkg 当作 revision，因此**高于**正式版 `0.1.3`——用正式版覆盖装 rc 要 `sudo dpkg -i --allow-downgrades`。想让它排在正式版之前得写成 `0.1.3~rc05`，但产物名要与 git tag 对齐，所以保持 `-rc05`。
