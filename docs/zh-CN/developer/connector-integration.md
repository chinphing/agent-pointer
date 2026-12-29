# 连接器接入与认证对接（developer）

[English](../../en/developer/connector-integration.md) | 简体中文

> 面向**外部系统开发者与连接器作者**。说明 Pointer 连接器包结构、五类认证路径，以及外部系统要接入 MCP OAuth 时必须提供的端点与 JSON。
> 连接器运行时内部实现见 [`../design/connector-runtime.md`](../design/connector-runtime.md)（设计文档，不在文档站发布）。
> 面向 Agent 的连接器编写技能见仓库 `skills/connector-manager/`。

---

## 1. 连接器包结构

连接器是一个目录，至少包含 `mcp.json` 或 `cli.json` 之一：

```text
my-connector/
  mcp.json                     # 可选：MCP server 声明
  cli.json                     # 可选：CLI 安装 / 认证 / 状态命令
  token-schema.json            # 可选：token / API Key 表单定义
  skills/                      # 可选：连接器自带技能
    <skill-name>/SKILL.md
  avatars/                     # 可选：头像，按文件名排序取第一张
  assets/avatar.png            # 可选：头像兜底
  connector.json               # 安装元数据，由市场安装 / 本地导入写入
```

关键规则：

- 连接器**不是 Pointer 插件**，没有 `pointer-plugin.toml`。
- 本地导入时，**目录名即连接器 id**；校验拒绝空、`.`、`..`、路径分隔符、`..` 和以 `.` 开头的 id。
- `skills/`（或单数 `skill/`）下的技能在连接器启用时加载，`plugin_id = connector:<id>`，默认启用；禁用连接器时一并注销。
- `mcp.json` 的顶层 `preAuth: "cli"` 表示先用 CLI 完成登录，再使用 stdio MCP server。
- 本地导入是**一次性快照**，目标 id 已存在时拒绝覆盖；修改源目录后需要删除/重命名已安装包再重新导入。
- 包内不要写真实密钥；`headers` / `env` / `url` 使用 `${NAME}` 或 `${secrets.NAME}`，缺失时 fail closed（装配报错，不会发空值）。

### 五类连接器与认证路径

| 类型 | 判定依据 | 认证方式 |
|------|----------|----------|
| `mcp-token` | `token-schema.json`、内嵌 `x-workbuddy.auth.tokenSchema`、`x-workbuddy.auth.type=token` 或 `authMode=token` | 渲染 token 表单 → 加密保存到本机 → 解析 `${KEY}`（headers/env/url） |
| `mcp-oauth` | HTTP MCP server，无静态 header 元数据 | 401 发现 → RFC 9728 → RFC 8414/OIDC → RFC 7591 动态注册 → PKCE S256 → loopback 回调 |
| `mcp-server-side` | HTTP MCP 带 `staticHeaders`，或市场元数据 `auth_mode=server-side` | 静态 Header / 服务端认证；HTTP 端点返回 401 时仍可能走 OAuth |
| `mcp-stdio-cli` | stdio MCP server | CLI 预认证（`preAuth: "cli"`）后启动 stdio MCP |
| `cli-only` | 只有 `cli.json` | CLI `init` / `auth` / `status` / `unAuth` |

### 1.1 Token / API Key 认证

外部服务只要求静态 API Key / Token 时，在包内提供 `token-schema.json`：

```json
{
  "title": "Example API Token",
  "description": "请输入 Example 控制台签发的 Token",
  "docUrl": "https://example.com/token",
  "docLabel": "打开 Token 控制台",
  "fields": [
    {
      "key": "EXAMPLE_TOKEN",
      "label": "API Token",
      "type": "password",
      "required": true,
      "placeholder": "粘贴 API Token"
    }
  ]
}
```

`mcp.json` 中用同名 `${KEY}` 引用：

```json
{
  "mcpServers": {
    "example": {
      "type": "streamableHttp",
      "url": "https://api.example.com/mcp?key=${EXAMPLE_TOKEN}",
      "headers": {
        "Authorization": "Bearer ${EXAMPLE_TOKEN}"
      }
    }
  }
}
```

流程与规则：

- 优先读取 `token-schema.json`；缺失时回退到 `mcpServers.*.x-workbuddy.auth.tokenSchema`。
- 有 schema 字段、`x-workbuddy.auth.type: "token"` 或 `authMode: "token"` 时分类为 `mcp-token`，不再走 OAuth。
- 设置页按 schema 渲染表单；保存后写入加密 `secret_store`（scope `connector:<id>`）并自动启用连接器。
- 只接受 schema 声明的 key；省略的 key 保留旧值，空值清除可选字段，必填字段不能清空。
- `${KEY}` / `${secrets.KEY}` 在 `headers`、`env`、`url` 中解析；缺值 fail closed。
- 解绑会清除已保存的 token 并禁用连接器；凭据不写入包文件或合并后的 `mcp.json`。

---

## 2. MCP OAuth 对接

### 2.1 总体时序

```mermaid
sequenceDiagram
  participant P as Pointer
  participant M as MCP resource server
  participant A as Authorization server
  participant B as Browser
  P->>M: POST initialize（无 token）
  M-->>P: 401 + WWW-Authenticate
  P->>M: GET resource metadata（RFC 9728）
  M-->>P: resource / authorization_servers / scopes_supported
  P->>A: GET authorization server metadata（RFC 8414 / OIDC）
  A-->>P: authorization_endpoint / token_endpoint / registration_endpoint
  P->>A: POST dynamic client registration（RFC 7591）
  A-->>P: client_id（可选 client_secret）
  P->>B: 打开 authorization_endpoint + PKCE S256
  B->>A: 用户登录与授权
  A->>P: redirect http://127.0.0.1:<port>/callback?code=...&state=...
  P->>A: POST token_endpoint（code + code_verifier）
  A-->>P: access_token / refresh_token
  P->>M: MCP 请求 + Authorization: Bearer <token>
```

### 2.2 MCP 端点返回 401

未认证的 MCP `initialize` 请求应返回 `401`，建议带：

```http
WWW-Authenticate: Bearer resource_metadata="https://api.example.com/.well-known/oauth-protected-resource"
```

Pointer 接受 `resource_metadata` 或 `resource_metadata_uri`，相对地址按 MCP URL 解析。没有该头时按 RFC 9728 默认位置尝试：

```text
{origin}/.well-known/oauth-protected-resource{path}
{origin}/.well-known/oauth-protected-resource
{origin}{path}/.well-known/oauth-protected-resource
```

`{path}` 为 MCP URL 路径（去掉末尾 `/`）。SSE 端点在 `POST` 返回 400 / 404 / 405 / 406 时，Pointer 会再用 `GET Accept: text/event-stream` 重试。

### 2.3 资源元数据（RFC 9728）

`resource_metadata` 地址返回：

```json
{
  "resource": "https://api.example.com/mcp",
  "authorization_servers": ["https://auth.example.com"],
  "scopes_supported": ["mcp:read", "mcp:write"]
}
```

Pointer 读取：

- `authorization_servers[0]`：授权服务器 issuer
- `resource`：存在时作为 OAuth `resource` 参数
- `scopes_supported`：未显式指定 scope 时使用

`authorization_servers` 建议非空；缺失时 Pointer 会尝试用 `resource` 或元数据 URL 的 origin 兜底。该地址直接返回授权服务器元数据（含 `authorization_endpoint` 与 `token_endpoint`）也兼容。

### 2.4 授权服务器元数据（RFC 8414 / OIDC）

按顺序请求，直到返回 200 且元数据有效：

```text
{origin}/.well-known/oauth-authorization-server{path}
{origin}/.well-known/openid-configuration{path}
{origin}{path}/.well-known/oauth-authorization-server
{origin}{path}/.well-known/openid-configuration
```

必需字段：

```json
{
  "issuer": "https://auth.example.com",
  "authorization_endpoint": "https://auth.example.com/authorize",
  "token_endpoint": "https://auth.example.com/token",
  "registration_endpoint": "https://auth.example.com/register",
  "scopes_supported": ["mcp:read", "mcp:write"],
  "code_challenge_methods_supported": ["S256"],
  "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
  "revocation_endpoint": "https://auth.example.com/revoke"
}
```

Pointer 要求：

- `authorization_endpoint` 非空
- `token_endpoint` 非空
- 没有已保存客户端时必须有 `registration_endpoint`

可选字段：

- `token_endpoint_auth_methods_supported`：为空或含 `none` 时选 `none`；否则含 `client_secret_post` 时选 `client_secret_post`；否则回退 `none`。**不支持 `client_secret_basic`**。
- `revocation_endpoint`：解绑时用于撤销远端 token。
- `scopes_supported`：主要参考资源元数据的 scope。

Pointer 固定使用 PKCE S256，授权服务器必须支持 `S256`。

### 2.5 动态客户端注册（RFC 7591）

Pointer 向 `registration_endpoint` 发送：

```json
{
  "client_name": "Pointer",
  "redirect_uris": ["http://127.0.0.1:54321/callback"],
  "grant_types": ["authorization_code", "refresh_token"],
  "response_types": ["code"],
  "token_endpoint_auth_method": "none",
  "scope": "mcp:read mcp:write"
}
```

`scope` 仅在非空时发送。返回 200 / 201：

```json
{
  "client_id": "pointer-abc123",
  "client_secret": "optional-secret",
  "token_endpoint_auth_method": "none"
}
```

要求：

- `client_id` 非空。
- 返回 `client_secret` 时，Pointer 用 `client_secret_post` 做换取 / 刷新。
- 必须接受**随机端口的 loopback redirect URI**；端口每次授权可能变化。
- 已注册客户端的 `redirect_uri` 与新回调不一致时，Pointer 会重新注册。

### 2.6 授权端点

Pointer 在浏览器打开：

```text
authorization_endpoint
  ?response_type=code
  &client_id=...
  &redirect_uri=http%3A%2F%2F127.0.0.1%3A<port>%2Fcallback
  &code_challenge=...
  &code_challenge_method=S256
  &state=...
  [&scope=mcp%3Aread%20mcp%3Awrite]
  [&resource=https%3A%2F%2Fapi.example.com%2Fmcp]
```

授权服务器需要完成用户认证与授权，校验 `client_id`、`redirect_uri`、`code_challenge`、`state`，成功后带 `code` 与相同 `state` 跳回 `redirect_uri`；失败时返回标准 OAuth 错误（`error` / `error_description` / `state`）。

### 2.7 Token 端点

授权码换取（`application/x-www-form-urlencoded`）：

```text
grant_type=authorization_code
code=...
client_id=...
code_verifier=...
redirect_uri=http://127.0.0.1:<port>/callback
[client_secret=...]
[resource=https://api.example.com/mcp]
```

成功响应：

```json
{
  "access_token": "...",
  "token_type": "Bearer",
  "expires_in": 3600,
  "refresh_token": "...",
  "scope": "mcp:read mcp:write"
}
```

要求：

- `access_token` 非空。
- `expires_in` 可选；存在时 Pointer 计算绝对过期时间。
- `refresh_token` 可选；没有它时 access token 过期后无法刷新。
- `token_type` 可选；Pointer 按 Bearer 使用。

刷新：

```text
grant_type=refresh_token
refresh_token=...
client_id=...
[client_secret=...]
[resource=https://api.example.com/mcp]
```

返回新的 `access_token`；`refresh_token` 可选，未返回时 Pointer 保留旧值。

可选撤销（RFC 7009）：声明 `revocation_endpoint` 后，解绑时按 RFC 7009 调用。

### 2.8 MCP 资源服务器

授权完成后，Pointer 在 MCP 请求中发送：

```http
Authorization: Bearer <access_token>
```

MCP server 应校验 Bearer token；缺失、无效或过期时返回 `401` 并带 `WWW-Authenticate`。OAuth token 在配置 Header 解析之后注入，会覆盖静态 `Authorization`。

---

## 3. 当前 Pointer 侧限制

以下为当前实现约束，不是外部系统要求：

1. **必须支持动态客户端注册。** Pointer 目前没有使用预置 `client_id` / `client_secret` 的路径；`mcp.json` 的 `oauth` 字段仅解析保留，运行时未使用。外部系统无法提供 `registration_endpoint` 时，OAuth 无法完成，需要改 Pointer 代码。
2. **loopback 回调端口每次可能变化。** 不要只白名单一个固定端口；应支持动态注册或 loopback 重定向模式。
3. **仅支持 PKCE S256。**
4. **Token 端点认证仅支持 `none` / `client_secret_post`**，不支持 `client_secret_basic`。
5. **只对第一个带 URL 的 HTTP MCP server 做 OAuth 发现。** 包内声明多个 HTTP server 时，把需要认证的放第一位或拆成多个连接器。
6. **回调等待 180 秒**；用户需在该时间内完成浏览器授权。
7. **发现请求单次 HTTP 超时 20 秒。**
8. **自动化测试不覆盖真实浏览器 OAuth。** 单测覆盖发现、DCR、PKCE、回调、换取、刷新与凭据存储；真实授权需手工联调。

---

## 4. 静态 Header / 服务端认证

`staticHeaders` 用于公开静态值，`headers` 用于动态值，均支持 `${NAME}` / `${secrets.NAME}`：

```json
{
  "mcpServers": {
    "example": {
      "type": "streamableHttp",
      "url": "https://api.example.com/mcp",
      "headers": {
        "Authorization": "Bearer ${secrets.EXAMPLE_TOKEN}"
      }
    }
  }
}
```

解析顺序：

1. 用户连接器状态 `headerOverrides` / `envOverrides`
2. Pointer `secret_store`（scope = `connector:<id>`）
3. 缺失占位符 → 装配失败（fail closed）

`staticHeaders` 打底、`headers` 覆盖；`staticEnv` 打底、`env` 覆盖；连接器运行环境最后覆盖。

外部系统只需校验最终 Header。注意：即使配置了静态 Header，HTTP 端点返回 401 时 Pointer 仍可能按 OAuth 能力尝试发现。

---

## 5. CLI 认证对接

外部系统通过本地 CLI 登录时使用 `cli.json`：

```json
{
  "init": {
    "darwin": "npm install -g example-cli",
    "linux": "npm install -g example-cli",
    "win32": "npm install -g example-cli.cmd"
  },
  "versionCheck": {
    "command": {
      "darwin": "example-cli --version",
      "linux": "example-cli --version",
      "win32": "example-cli.cmd --version"
    },
    "minVersion": "1.2.3"
  },
  "auth": {
    "darwin": "example-cli login",
    "linux": "example-cli login",
    "win32": "example-cli.cmd login"
  },
  "status": {
    "darwin": "example-cli status",
    "linux": "example-cli status",
    "win32": "example-cli.cmd status"
  },
  "statusMatchJson": { "identity": "user" },
  "unAuth": {
    "darwin": "example-cli logout",
    "linux": "example-cli logout",
    "win32": "example-cli.cmd logout"
  }
}
```

CLI 契约：

- `init` 安装或初始化 CLI。
- `auth` 登录，可为单命令或步骤数组；步骤支持 `skipIf`、`authWaitForExit`、`authUrlDomain`。
- `status` 退出码 0，且输出匹配 `statusMatch`（正则）或 `statusMatchJson`（JSON 子集）。
- `unAuth` 登出；已登出 / 未配置的输出视为成功（幂等）。
- 命令经 shell 执行：Unix 用 `sh -c`，Windows 用 `cmd /C`；跨平台命令需分别配置 `darwin` / `linux` / `win32`。

---

## 6. 联调验收清单

- [ ] 未认证 `initialize` 返回 401，并带 `WWW-Authenticate`
- [ ] RFC 9728 资源元数据可访问，包含 `authorization_servers`
- [ ] RFC 8414 或 OIDC 授权服务器元数据可访问
- [ ] `authorization_endpoint`、`token_endpoint`、`registration_endpoint` 存在
- [ ] 动态注册接受随机端口的 loopback redirect URI
- [ ] 授权端点支持 PKCE S256 并回传相同 `state`
- [ ] Token 端点支持 `authorization_code` 与 `refresh_token`
- [ ] Token 响应包含 `access_token`；需要刷新时返回 `refresh_token`
- [ ] MCP server 校验 `Authorization: Bearer <token>`
- [ ] 错误响应使用标准 OAuth JSON（`error` / `error_description`）
- [ ] 手工联调：导入连接器 → 启用 → 浏览器授权 → 工具可调用 → 刷新 / 重新登录正常
