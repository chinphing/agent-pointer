# 连接器运行时设计（首轮）

> 状态：首轮实现完成（core + server API + 桌面端 Tauri 命令 + 设置页连接器面板），未 commit/push。
> 基线 tag：`connector-baseline-20261223`。
> 目标：让 Pointer 直接复用现有连接器包（`mcp.json` / `cli.json` / `skills/`），不把 531 个连接器改写成 Pointer 插件。

## 1. 类型与测试目标

按接入形态分 5 类（首轮覆盖前 4 类，每类 2 个；token 认证后补）：

| 类型 | 测试目标 | 关键点 |
|---|---|---|
| MCP token | `itjuzi-mcp` | `token-schema.json` / 内嵌 `x-workbuddy.auth.tokenSchema`；`mcp-token` 分类；表单保存到 `secret_store`；headers/env/url 占位符解析 |
| MCP OAuth | `getnote`、`tencent-map-guide` | 401 `WWW-Authenticate` → `resource_metadata` → OAuth 元数据 → PKCE/loopback；`mcp__server__tool` 命名 |
| MCP server-side / header | `qcc-company`、`fbs-connector` | server-side 工具面；`staticHeaders`、`disabledTools`、多工具 |
| stdio MCP + CLI preAuth | `cloudbase`、`zspace-nas` | `mcp.json` 的 `command/args/staticEnv/runtime`；`cli.json` 的 init/auth/status |
| CLI-only | `feishu`、`wecom` | `cli.json` 的 `init`/`versionCheck`/`auth`/`status`/`unAuth`、`authUrlDomain` |

`ToolSearch` / `AskUserQuestion` / `present_files` 不在本轮连接器范围内。

## 2. 目录布局

```text
{app_data}/connectors-marketplace/connectors/<connector-id>/
  mcp.json
  cli.json
  skills/

{user_home}/.pointer/connectors/<user-key>/
  mcp.json                  # 合并后的启用 MCP 配置（key: connector:<id>）
  connector-states.json     # enabled / userDisabled / headerOverrides / envOverrides
  .credentials.v3.json      # 加密 OAuth 凭据
  .master.key               # 凭据主密钥
```

包目录可通过配置覆盖；测试使用临时目录。用户目录按 Pointer 现有 `user_home_host_root` 隔离。

## 3. 模块

- `connectors/manifest.rs`：解析 `mcp.json`（`mcpServers` 的 HTTP/stdio、`headers`、`staticHeaders`、`staticEnv`、`timeout`、`disabledTools`、`oauth`、`runtime`）、`cli.json`（`init`、`versionCheck`、`auth`、`status`、`unAuth`、`authUrlDomain`）和 `token-schema.json`（或内嵌 `x-workbuddy.auth.tokenSchema`），按包内容 + 市场元数据分 5 类；token 连接器归为 `mcp-token`。
- `connectors/registry.rs`：扫描包目录、按用户启用/禁用、持久化 `connector-states.json`、写合并 `mcp.json`；`ConnectorView`（含 `tokenSchema` / `tokenConfigured`）；加载/注销连接器 `skills/`。
- `connectors/runtime.rs`：MCP 连接与工具注册（`mcp__<connector>__<tool>`）、`disabledTools` 过滤、header/env/url 占位符解析（`${NAME}` / `${secrets.NAME}`，缺任一变量 fail closed）、OAuth Bearer 注入。
- `connectors/oauth.rs`：401 `WWW-Authenticate` 发现（兼容 `resource_metadata` / `resource_metadata_uri`、相对路径）、受保护资源元数据（无 `WWW-Authenticate` 时回退 RFC 9728 `.well-known`）、授权服务器元数据（RFC 8414 路径插入 + OIDC 回退）、RFC 7591 动态客户端注册（按 `redirect_uri` 复用/重新注册）、PKCE S256、loopback 回调、code 交换、refresh、token/客户端/元数据加密存储；`probe_mcp_endpoint` 用 `initialize` 区分免 OAuth / 需 OAuth（SSE 端点 POST 405 时回退 GET SSE 流探测）；`start_authorization` / `complete_authorization` / `authorize_connector` 高层流程。
- `connectors/credentials.rs`：AES-256-GCM + HKDF-SHA256 凭据文件，按用户隔离。
- `connectors/cli.rs`：平台命令选择、版本检查/比较、`statusMatch` 正则与 `statusMatchJson` 子集匹配、`skipIf`、`init`/`auth`/`unAuth` 执行封装；`CliStatusView` / `CliCommandResult` 等 JSON 视图。
- `connectors/market.rs`：连接器市场目录拉取、远端 zip 下载安装（`source=market`）、本地目录包导入（`source=local`）；写入 `connector.json` 元数据并重扫注册表。
- `connectors/admin.rs`：内置 `pointer-admin` 连接器（`kind=builtin-admin`、`authMode=platform`）。登录平台后自动出现，启用时注册 `admin_api`（通用 `/api/admin/*` 请求，高危需审批）、`admin_publish_package`（打包上传技能/插件/连接器，高危需审批）、`admin_help`（接口清单）；禁用或登出时注销工具。调用时通过 `PlatformAuthManager::ensure_access_token()` 自动取/刷新平台 access token，不落盘、不写环境变量。

## 4. 复用边界

- 复用 `plugins::mcp::McpClient` / `McpSessionManager` 的传输与握手。
- 复用 `secret_store` 的静态密钥；连接器 OAuth 凭据单独存 `.credentials.v3.json`。
- 复用 `skills::external::load_skill_from_dir` 加载连接器 `skills/`（兼容单数 `skill/` 目录）；技能以 `plugin_id = connector:<id>` 标记，禁用时注销。连接器技能设为 `default_enabled`，启用连接器后自动并入各 agent 的会话技能集；普通技能清单仍按 `pluginId` 过滤，不单独展示。
- 连接器 `cli.json` 的 `env` 在加载时归一化：展开 `$HOME` / `${HOME}`，并把 `.../connectors-marketplace/connectors/<id>` 重写到实际包目录，避免包内脚本路径失效。
- 连接器不是 `PluginKind`；插件通过 `dependencies.connectors` 依赖连接器（依赖解析尚未接入插件导入/启用流程）。

## 5. 服务端 API（最小集合）

均需 `require_platform_access`，用户取 `platform_session_user_id`，返回 camelCase JSON。

| 方法 | 路径 | 行为 |
|---|---|---|
| GET | `/api/connectors` | 当前用户连接器列表（`connectorId/name/kind/authMode/enabled/status/skills/tools`） |
| POST | `/api/connectors/:id/enable` | 启用并同步 MCP 会话/技能 |
| POST | `/api/connectors/:id/disable` | 禁用、注销工具/会话/技能 |
| POST | `/api/connectors/:id/authorize` | 先探测 MCP 端点：免 OAuth 返回 `{connectorId, authorizeUrl: "", state: "", noAuth: true}` 并自动启用；需 OAuth 返回 `{connectorId, authorizeUrl, state}`，后台等 loopback 回调（180s）后换 token 并同步 |
| POST | `/api/connectors/:id/token` | 保存 `token-schema.json` 字段（JSON map：key → value），写入加密 `secret_store` 并自动启用；只接受 schema 声明的 key |
| DELETE | `/api/connectors/:id/token` | 清除该连接器保存的 token 字段并禁用（等价于 token 连接器解绑） |
| POST | `/api/connectors/:id/cli/status` | 同步返回 `{status: connected\|disconnected\|unknown, versionOk}` |
| POST | `/api/connectors/:id/cli/install` | 后台执行 `init`（300s），返回 `{started: true}` |
| POST | `/api/connectors/:id/cli/auth` | 后台执行 `auth` 步骤（300s），成功后同步会话；返回 `{started: true}` |
| POST | `/api/connectors/:id/cli/logout` | 同步执行 `unAuth`（30s），返回 `{success, exitCode, stdout, stderr, timedOut}` |
| GET | `/api/connectors/market` | 拉取 admin 连接器市场目录，叠加当前用户安装/启用状态 |
| POST | `/api/connectors/market/:slug/install` | 下载并安装市场连接器；`default_on` 自动启用 |
| POST | `/api/connectors/import-local` | 导入本地目录包（JSON `{path}`），目录名作连接器 id |

`authorize` 只处理带 HTTP MCP 端点的连接器；免 OAuth 端点会记录 `no_auth` 状态并直接启用（`status=enabled`），不再显示待授权；纯 CLI 连接器走 `cli/*`。`install`/`auth` 因可能超过普通路由 30s 超时层，采用后台执行 + 前端轮询 `cli/status`。

桌面端（Tauri）同名命令已接入：`list_connectors`、`enable_connector`、`disable_connector`、`authorize_connector`、`connector_cli_status`、`connector_cli_install`、`connector_cli_auth`、`connector_cli_logout`、`connector_market_catalog`、`connector_market_install`、`connector_import_local`，用户身份走 `platform_auth_gate::require_platform_user_id`。

界面入口：**设置 → 连接器**（`SettingsDialog.vue` 的 `connectors` 分区，`ConnectorsPanel.vue`）。面板支持列表、状态徽标、启用/禁用、OAuth 连接与轮询、CLI 状态/安装/登录/退出；「自定义连接器」弹窗支持本地包目录导入与连接器市场下载。

## 6. 验收与实测

1. 8 个目标包的 `mcp.json`/`cli.json` 能解析并分类：`cargo test -p pointer-core --lib connectors` → **41 passed**。
2. MCP 工具注册为 `mcp__<connector>__<tool>`，`disabledTools` 生效；header/env 占位符缺失 fail closed。
3. OAuth mock 覆盖：401 发现 → 动态注册 → 授权 URL/PKCE → loopback 回调 → 换 token → refresh → 端口变化重新注册；凭据文件加解密往返。
4. 连接器启用/禁用：加载技能、注销技能、过期 token 自动刷新并落盘：`cargo test -p pointer-core --lib connector_tests` → **4 passed**。
5. 服务端：`cargo test -p pointer-server` → **111 passed**；`cargo check -p pointer-server` 通过。
6. 真实端点探测（2026-12-23）：`getnote`、`tencent-map-guide`、`qcc-company`、`fbs-connector` 均返回 401，`WWW-Authenticate` 带 `resource_metadata`；对应元数据均有 `registration_endpoint` / `authorization_endpoint` / `token_endpoint`，支持 PKCE S256。
7. 本机 CLI 现状：`wecom-cli 0.1.9`，`auth show` 返回 `unauthorized`（低于 `minVersion 1.3.4`）；`tcb`、`lark-cli` 未安装。

## 7. 内置 `pointer-admin` 连接器（平台登录免 token）

- 控制面 `/api/admin/*` 的 Bearer 鉴权在 `ptr_admin_…` API 令牌未命中时，回退查 `sessions` 中 `kind=access` 的平台 access token（拒绝 `kind=refresh`）；权限仍按用户 RBAC 计算，无权限返回 403；该凭据不能管理 API 令牌。
- 桌面端只要平台会话存在（内存会话，或仅有 `auth.dat` refresh token 的冷启动状态）就注入合成包 `pointer-admin`；启用状态复用现有 `connector-states.json`，不新增持久化表。
- 工具：
  - `admin_api`：`method` + `/api/admin/` 前缀 `path`，可选 `query` / `body`；拒绝 `..`、`//`、`%`、绝对 URL 与空白。
  - `admin_publish_package`：本地目录或 zip，按 `publish_package.py` 同规则打包（连接器根目录 `mcp.json`/`cli.json`，技能/插件带 `<slug>/` 顶层目录，单条目 20 MiB），`dryRun` 只打包不上传。
  - `admin_help`：返回常用 admin 接口与参数说明，测试断言清单与 `admin/src/http/mod.rs` 路由双向一致。
- 平台 token 由 Pointer 调用时现取/刷新，不要求用户手动复制；原有 `publish_package.py` 手动发布方式保留。

## 8. 已知缺口（本轮未做）

- 连接器市场已接通 admin（`connector` 资源 + `/auth/partner/connectors`）与客户端下载安装；本地目录包通过「自定义连接器 → 本地包」导入。
- 未做插件 `dependencies.connectors` 自动解析与启用。
- 未对真实 OAuth 服务完成浏览器授权（需要用户点击授权）；只做了发现与 mock 全流程。
- 未真实执行 CLI `npm install -g` / 登录；`install`/`auth` 只提供 API，测试用 mock 脚本。
- `ConnectorView.status` 不主动跑 CLI status（避免列表慢）；CLI 状态需单独调 `cli/status`。
- `qcc-company` / `fbs-connector` 市场元数据标 `server-side`，但真实端点走 OAuth 发现；当前按元数据归类，运行时仍可走 OAuth 授权。
- `ToolSearch` / `DeferExecuteTool` / `present_files` / `AskUserQuestion` / `connect_cloud_service` 等宿主工具不在本轮连接器范围。
