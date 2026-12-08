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
- deb 打包：`scripts/build-server-deb.mjs` 读取 `package.json`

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
