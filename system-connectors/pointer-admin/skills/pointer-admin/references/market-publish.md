# 发布技能 / 插件 / 连接器到官网控制面

把本地技能、插件或连接器打包上传到 Pointer 控制面，一次请求完成：建资源（或复用已有资源）→ 上传版本 → 发布 → 授权。

两条路径，按场景选：

| 场景 | 用什么 | 登录态 |
|---|---|---|
| 在 Pointer 对话里发布 | `admin_publish_package` 工具（见 `admin-publish.md`） | 连接器设备授权（无需 API 令牌） |
| 本机终端 / CI 脚本 | `{baseDir}/scripts/publish_package.py`（本文） | `POINTER_ADMIN_TOKEN` API 令牌 |

脚本只依赖 Python 3 标准库，适合本机或 CI 使用。

## 1. 生成 API 令牌

1. 打开控制台 → **个人中心** → **API 令牌**
2. 点 **新建令牌**，填名称（例如「发布技能」）
3. 勾选需要的权限：
   - 发布技能：`skill:write` + `skill:publish`（页面上的「技能 · 上传 / 发布」）
   - 发布插件：`plugin:write` + `plugin:publish`（页面上的「插件 · 上传 / 发布」）
   - 发布连接器：`connector:write` + `connector:publish`（页面上的「连接器 · 上传 / 发布」）
4. 选有效期，点 **创建**
5. 弹窗里复制明文 `ptr_admin_…` —— **只显示一次，关闭后无法再次查看**

令牌只能申请当前账号自己拥有的权限；明文不要贴到聊天、日志或仓库里。

## 2. 保存到 `~/.pointer/.env`

`terminal` 工具默认加载 `~/.pointer/.env`，把地址和令牌写进去即可：

```bash
mkdir -p ~/.pointer
cat >> ~/.pointer/.env <<'EOF'
POINTER_ADMIN_URL=https://你的控制面域名
POINTER_ADMIN_TOKEN=ptr_admin_粘贴令牌
EOF
chmod 600 ~/.pointer/.env
```

注意：

- 不要把 `~/.pointer/.env` 提交到 git，也不要 `cat` / 回显令牌
- 令牌吊销或过期后，用新令牌替换这一行

## 3. 打包要求

脚本可以直接吃**目录**或**已经打好的 zip**：

| 类型 | 目录根必备文件 | zip 结构 |
|---|---|---|
| 技能 `skill` | `SKILL.md` | 目录打包时顶层自动加 `<slug>/` 目录 |
| 插件 `plugin` | `pointer-plugin.toml` | 目录打包时顶层自动加 `<slug>/` 目录 |
| 连接器 `connector` | `mcp.json` 或 `cli.json` | 目录打包时**不加**顶层目录；清单必须在 zip 根目录 |

本地会先按服务端同样的口径校验：

| 限制 | 值 |
|---|---|
| zip 总大小 | ≤ 20 MiB |
| 条目数 | ≤ 2000 |
| 技能单文件 | ≤ 5 MiB |
| 插件 / 连接器单文件 | ≤ 20 MiB |

另外禁止绝对路径与 `..` 路径穿越；包内必须包含对应清单文件。连接器 zip 如果只有单个顶层目录且该目录下有 `mcp.json` / `cli.json`，脚本会自动去掉该层再上传。

## 4. 脚本用法

在技能目录下执行（或写绝对路径）：

```bash
python3 {baseDir}/scripts/publish_package.py \
  --kind skill \
  --path /path/to/my-skill \
  --slug my-skill \
  --name "我的技能" \
  --description "一句话说明" \
  --dry-run
```

`--dry-run` 只做本地校验，打印将要上传的字段与包大小，不发请求。确认无误后去掉 `--dry-run`：

```bash
python3 {baseDir}/scripts/publish_package.py \
  --kind skill --path /path/to/my-skill --slug my-skill
```

不传 `--version` 时由服务端自动取下一个版本号：新资源从 `1.0.0` 开始，已有资源在现有最大 `X.Y.Z` 版本上把 patch 位 +1。`--dry-run` 输出里会用 `"version": "auto"` 标明这一点。需要指定版本时显式传 `--version 1.2.0`。

### 参数

| 参数 | 必填 | 说明 |
|---|---|---|
| `--kind` | 是 | `skill`、`plugin` 或 `connector` |
| `--path` | 是 | 技能 / 插件 / 连接器目录，或已打好的 `.zip` 文件 |
| `--slug` | 是 | 资源标识；同 slug 再次发布即更新该资源 |
| `--version` | 否 | 版本号（≤ 32 字符，不含空白与 `/ \ ? #`）；不传则服务端自动取下一个 patch 版本 |
| `--name` | 否 | 显示名；新建时缺省用 slug，已有资源不传则保留原名；连接器不传时从包内 `connector.json` 回填 |
| `--description` | 否 | 描述；已有资源不传则保留原描述；连接器不传时从包内 `connector.json` 回填 |
| `--activation` | 否 | `optional`（默认，员工自行启用）或 `default_on` |
| `--library` | 否 | 仅技能：`user`（员工个人库，默认）或 `org`（企业共享）；插件/连接器不支持 |
| `--visibility` | 否 | `all`（全员可见）/ `none`（不授权）/ `keep`（保持原授权；新建时等同 all） |
| `--base-url` | 否 | 控制面地址，默认读 `POINTER_ADMIN_URL` |
| `--token` | 否 | API 令牌，默认读 `POINTER_ADMIN_TOKEN` |
| `--dry-run` | 否 | 只校验并打印字段与包大小，不发请求 |

### 插件发布与 `payload.pluginId`

发布 `--kind plugin` 时，脚本会：

1. 发布前从包内 `pointer-plugin.toml` 读 `[plugin].id`（zip 包按最浅层同名文件读）；缺失直接报错，不发请求
2. `POST /api/admin/market/publish` 成功后再 `PUT /api/admin/resources/{id}`，body 为 `{"payload": {...原 payload..., "pluginId": "<id>"}}`（同令牌认证）

控制面下发插件目录时用 `payload.pluginId` 定安装目录，缺了会被拒绝下发，所以这一步不能省。`--dry-run` 输出里的 `pluginId` 就是将要写入的值；正式发布的摘要里也会带 `pluginId`。

控制面在发布插件时会从包内 `pointer-plugin.toml` 与 `skills/*/SKILL.md` 解析详情预览（`description` / `tags` / `quickPrompts` / `defaultInitPrompt` / `skills` / `isExpert`），存成侧车 JSON 并随 `/auth/partner/plugins` 目录条目下发；该字段不计入 `catalogHash`。历史版本可用 `pointer-admin backfill-previews` 回填，服务启动时也会自动幂等回填一次。

### 连接器发布与 `connector.json` 自动回填

发布 `--kind connector` 时，如果没显式传 `--name` / `--description`，脚本会从打包后的 zip 根目录读取 `connector.json`（`convert_workbuddy.py --connectors` 生成，含 `name` / `description`）并回填到上传字段：

- 只回填缺省的字段：显式 `--name` / `--description` 优先，不会被覆盖
- 读取失败、字段缺失、值为空或 `connector.json` 不存在时静默忽略，不影响发布
- `--dry-run` 输出的 `fields` 就是回填后的结果，可以先确认再正式发布
- 只对 `connector` 生效，`skill` / `plugin` 行为不变

### 从 WorkBuddy 专家包转换插件

`{baseDir}/scripts/convert_workbuddy.py` 把 WorkBuddy 专家包（含 `.codebuddy-plugin/plugin.json` 的目录）转成 Pointer 原生插件，输出到 `<out>/workbuddy.<slug>/`：

```bash
# 单个专家包
python3 {baseDir}/scripts/convert_workbuddy.py --source /path/to/expert --out /path/to/out

# 批量：父目录下每个专家包都转，并写 JSON 报告
python3 {baseDir}/scripts/convert_workbuddy.py --all \
  --source-root /path/to/experts/plugins \
  --out /path/to/out \
  --report /path/to/report.json
```

产物：`pointer-plugin.toml`（`[plugin] id = "workbuddy.<slug>"`，按实际内容写 `[skills]` / `[agents]`（含 `lead`） / `[rules]` / `[hooks]` / `[[mcp_servers.server]]` / `[metadata]`）、`skills/<dir>/SKILL.md`（frontmatter 规范化，工具名映射到 Pointer 工具）、`agents/<id>/AGENT.md`（`role = "worker"`、`baseAgent = "general"`、`defaultSkillIds`）、`hooks/hooks.json`、`settings.json`（`{"agent": "<lead>"}`），其余文件原样拷贝；`.mcp.json` 转成 `[[mcp_servers.server]]`。脚本只依赖标准库。

转换规则：

- **Lead**：`expertType = "team"` 时 lead 取 `teamInfo.leadAgent`（缺省 `agentName`），保留 lead 与 `teamInfo.memberAgents` / `agents` 列表中的成员；`expertType = "agent"` 时只转 `agentName` 指向的那个 agent，同目录本地化副本跳过并记进报告的 `skipped_agents`。lead 同时写入 `[agents] lead` 与 `settings.json`。
- **base agent 继承**：每个 agent 写入 `baseAgent = "general"`，在 Pointer 里由会话召唤时继承 general 的工具 / 技能 / 提示词（无需再手写 `accessPolicy`）。
- **头像**：`plugin.json.avatar` 声明的文件另存为 `avatars/000-avatar.<ext>`，保证 Pointer 按字典序取 `avatars/` 首张时命中；agent 头像优先 `members[].avatar`，否则用插件头像。
- **展示名**：专家卡片标题与 WorkBuddy 一致，优先 `profession.zh/en`（职业名，如「独立创业教练」）；`profession` 缺失或与 `displayName` 写反时，用本机 WorkBuddy 元数据（`storage/*/global/expert.json`、`app/cache/experts/manifest.json`）补齐，再回退 `displayName.zh/en` → agent 标题（括号内职业名或中文 H1）→ `name`。agent 展示名（人格名）优先元数据 `name`，再回退 `displayName` / agent `displayName` → `members[].name` → 插件名 → `name`。
- **重复包**：`--all` 按 `plugin.json.name` 去重，同一插件只保留一份（优先目录名与插件名一致的那个），跳过的目录记进报告 `skipped_duplicates`。
- **技能默认值**：agent frontmatter 的 `skills` 映射到 `defaultSkillIds`；未写时回落到 `plugin.json.skills` 清单，清单也缺失则用包内全部已转换技能（报告里 `skills_source` 标 `agent` / `plugin` / `none`）。
- **报告**：每个专家带 `lead` / `avatar` / `skipped_agents` / `warnings` / `agents[].skills_source`；`dependencies`（连接器 / MCP）未映射时保留在 `[metadata]` 并写 warning。

转换完再按上面的 `publish_package.py --kind plugin --path <out>/workbuddy.<slug> --slug workbuddy.<slug>` 发布（插件 id 会自动写进 `payload.pluginId`）。新资源不传 `--name` / `--description` 时平台资源名会落到 slug、描述为空；需要平台卡片直接显示中文名 / 描述时，把转换产物 `pointer-plugin.toml` 里的 `[plugin].name` / `description` 一并传进去（已有资源不传则保留原名）。

### 从 WorkBuddy 连接器市场转换连接器包

`{baseDir}/scripts/convert_workbuddy.py --connectors` 把 WorkBuddy 连接器目录（含 `mcp.json` 或 `cli.json`，如 `~/.workbuddy/connectors-marketplace/connectors/<id>/`）转成可发布的 Pointer 连接器包，输出到 `<out>/<id>/`（目录名即连接器 id）：

```bash
# 单个连接器
python3 {baseDir}/scripts/convert_workbuddy.py --connectors \
  --source ~/.workbuddy/connectors-marketplace/connectors/<id> \
  --out /path/to/out

# 批量：source-root 可以是 connectors-marketplace 根（含 connectors/、icons/）或 connectors 目录
python3 {baseDir}/scripts/convert_workbuddy.py --connectors --all \
  --source-root ~/.workbuddy/connectors-marketplace \
  --out /path/to/out \
  --report /path/to/report.json
```

产物：连接器目录整体原样拷贝（`mcp.json` / `cli.json` / `skills/` 等）；图标从 `icons/<id>.{png,jpg,jpeg,webp,svg}`（`source.parent()/icons` 或再上一级 `icons/`）复制到包内 `avatars/<id>.<ext>`，包内已有头像（`avatars/*` 或 `assets/avatar.png`）则不覆盖，找不到图标也不报错；同级 `.codebuddy-connector/connectors.json` 有该连接器条目时写 `connector.json`（`id` / `name` / `description` / `version` / `authMode`），保留 WorkBuddy 中文名（本地导入、市场元数据缺失时作为展示名回退）。`--slug` 可覆盖输出目录名（即连接器 id）。

转换完按 `publish_package.py --kind connector --path <out>/<id> --slug <id>` 发布：包内 `connector.json` 的 `name` / `description` 会自动回填，需要覆盖时再显式传 `--name "<中文名>"` / `--description "..."`。连接器 zip 要求 `mcp.json` / `cli.json` 直接位于根目录（脚本打包时会自动压平单层目录）。

### 版本与更新

- **不传 `--version`** = 自动版本号：新资源 `1.0.0`，已有资源取现有最大 `X.Y.Z` 的 patch +1（非 `X.Y.Z` 版本号忽略）
- **同 slug 发新版本号** = 更新并发布：资源保留，旧版本仍在历史里，新版本成为当前版本
- **同版本号重复发布** = 400（版本已存在），改一个版本号再发
- 更新已有资源时，`--visibility` 缺省为 `keep`，不会动原有授权；`--name` / `--description` 不传也不会清空

## 5. 验证

脚本成功时打印响应摘要，关键字段：

```json
{
  "ok": true,
  "created": true,
  "resource": { "id": "...", "kind": "skill", "slug": "my-skill", "name": "...", "enabled": true, "activation": "optional", "library": "user" },
  "version": { "id": "...", "version": "1.0.0", "hash": "...", "sizeBytes": 12345 }
}
```

发布插件时摘要还会多一个 `pluginId` 字段，表示已写进资源 `payload.pluginId` 的插件 id。

也可以到控制台 **控制面板 → 资源 → 技能 / 插件 / 连接器** 查看该资源与版本历史，确认当前版本已发布、授权范围正确。

## 6. 常见错误

| 状态 | 常见原因 | 处理 |
|---|---|---|
| **401** | 没带令牌、令牌写错、已吊销或已过期 | 检查 `Authorization: Bearer ptr_admin_…` 与 `~/.pointer/.env`，必要时新建令牌 |
| **403** | 令牌缺少 `{kind}:write` 或 `{kind}:publish`，或当前账号本身没有该权限 | 新建令牌时勾选对应「上传 / 发布」；账号权限不足找管理员 |
| **400** | 包不合规（缺清单文件、超 20 MiB、条目超 2000、单文件超限、路径非法）、同版本号重复、字段取值不合法 | 看服务端 `message`，按上面打包要求与参数表修正；连接器需确认 `mcp.json` / `cli.json` 在 zip 根目录 |

服务端返回非 2xx 时脚本会把 `message` 打到 stderr 并以非 0 退出；令牌本身不会出现在任何输出里。
