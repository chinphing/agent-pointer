# `admin_publish_package`：发布技能 / 插件 / 连接器

把本地技能 / 插件 / 连接器目录（或已打好的 `.zip`）发布到 Pointer 控制面
（`POST /api/admin/market/publish`），复用当前管理端登录态，**不需要 API 令牌**。
本机终端 / CI 用 API 令牌发布、WorkBuddy 转换见 `market-publish.md`。

## 参数

| 参数 | 必填 | 说明 |
|---|---|---|
| `kind` | 是 | `skill` / `plugin` / `connector` |
| `path` | 是 | 本地目录或已打好的 `.zip` 文件 |
| `slug` | 是 | 资源标识（同 slug 再次发布即更新该资源）；不能含 `/`、`\`、`..` |
| `version` | 否 | 版本号（≤ 32 字符，不含空白与 `/ \ ? #`）；不传由服务端自动取下一个 patch 版本 |
| `name` | 否 | 显示名；新建缺省用 slug，已有资源不传则保留原名；连接器不传时从包内 `connector.json` 回填 |
| `description` | 否 | 描述；已有资源不传则保留原描述；连接器不传时从包内 `connector.json` 回填 |
| `activation` | 否 | `optional`（默认，员工自行启用）或 `default_on` |
| `library` | 否 | 仅技能：`user`（员工个人库，默认）或 `org`（企业共享）；插件 / 连接器传了会报错 |
| `visibility` | 否 | `all`（全员可见）/ `none`（不授权）/ `keep`（保持原授权；新建时等同 all） |
| `dryRun` | 否 | `true` 时只校验并打包，返回字段、条目数与包大小，**不发请求** |

## 打包规则（与本地脚本、服务端一致）

| 类型 | 目录根必备文件 | zip 结构 |
|---|---|---|
| 技能 `skill` | `SKILL.md` | 打包时顶层自动加 `<slug>/` |
| 插件 `plugin` | `pointer-plugin.toml` | 打包时顶层自动加 `<slug>/` |
| 连接器 `connector` | `mcp.json` 或 `cli.json` | **不加**顶层目录；清单必须在 zip 根目录 |

限制：zip ≤ 20 MiB、条目 ≤ 2000、技能单文件 ≤ 5 MiB、插件 / 连接器单文件 ≤ 20 MiB；
禁止绝对路径与 `..` 路径穿越。自动跳过 `.git`、`__pycache__`、`.pytest_cache`、`.mypy_cache`、
`.ruff_cache`、`.DS_Store`、`*.pyc`。连接器 zip 若只有单个顶层目录且该目录下有 `mcp.json` /
`cli.json`，会自动去掉该层再上传。

## 结果

- **干跑**（`dryRun: true`）：`{ "ok": true, "dryRun": true, "fields": {...}, "entries": N, "bytes": N }`；
  不传 `version` 时 `fields.version` 为 `"auto"`。
- **正式发布**：`{ "ok": boolean, "status": number, "body": any }`；`body` 含
  `created` / `resource`（`id` / `kind` / `slug` / `name` / `activation` / `library`）/
  `version`（`id` / `version` / `hash` / `sizeBytes`）。
- **插件**：发布成功后自动 `PUT /api/admin/resources/{id}`，把 `[plugin].id` 写入资源
  `payload.pluginId`（控制面下发插件目录靠它，缺了会拒绝下发）；结果多一个 `pluginId`。
  发布前会先读包内 `pointer-plugin.toml` 的 `[plugin].id`，缺失直接报错不发请求。
- **失败**：`{ "ok": false, "status": <4xx>, "body": ... }`，看 `body.message`。

## 版本与更新

- 不传 `version` = 自动版本号：新资源 `1.0.0`，已有资源取现有最大 `X.Y.Z` 的 patch +1。
- 同 slug 发新版本号 = 更新并发布：资源保留，旧版本留在历史里，新版本成为当前版本。
- 同版本号重复发布 = 400（版本已存在），改一个版本号再发。
- 更新已有资源时 `visibility` 缺省为 `keep`，不动原有授权；`name` / `description` 不传也不会清空。

## 常见错误

| 状态 / 文本 | 原因 | 处理 |
|---|---|---|
| 「kind 只能是 skill、plugin 或 connector」 | `kind` 写错 | 改成三个之一 |
| 「缺少 SKILL.md」/「缺少 pointer-plugin.toml」/「缺少 mcp.json 或 cli.json」 | 目录或 zip 根没有对应清单 | 确认 `path` 指向包根目录（不是父目录）；连接器清单要在 zip 根 |
| 「包过大」/「条目过多」/「单文件过大」 | 超出上限 | 删掉产物 / 缓存后重打 |
| 「slug 不合法」/「版本号不能包含…」 | 标识或版本号含非法字符 | 按参数表修正 |
| 「只有技能支持 library」 | 给插件 / 连接器传了 `library` | 去掉 `library` |
| 「发布响应缺少 resource.id」/「更新插件 payload 失败」/「payload.pluginId 未生效」 | 插件 `pluginId` 回写失败 | 看提示里的 HTTP 状态与 `message`；资源可能已发布，按需在控制台补写 `payload.pluginId` |
| `status: 401` | 登录态失效 | 请用户重新授权连接器 |
| `status: 403` | 当前账号缺少该类型的写 / 发布权限 | 让管理员补权限 |
| `status: 400` | 包不合规 / 版本已存在 / 字段取值不合法 | 看 `body.message` 修正；先 `dryRun` 定位 |

## 注意

- 发布是写操作：先 `dryRun: true` 核对 `fields`，再向用户确认后正式发布。
- 同一 slug 会覆盖「当前版本」：确认用户要更新的是同一个资源。
- `path` 支持 `~` 展开；只打包 `path` 指向的目录（或 `.zip` 文件）。
