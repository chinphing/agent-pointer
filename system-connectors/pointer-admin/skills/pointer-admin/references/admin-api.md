# `admin_api`：调用 Pointer 管理端接口

用当前 Pointer 平台登录态调 `GET / POST / PUT / PATCH / DELETE /api/admin/*`，返回 `{ok, status, body}`。
接口清单用 `admin_help` 现查（纯本地，不发请求），不要凭记忆拼路径。

## 规则

- `path` 必须以 `/api/admin/` 开头；禁止 `..`、`//`、`\`、`?`、`#`、`%`、空白与控制字符
  （查询参数放 `query` 对象，请求体放 `body`，都不要塞进 `path`）。
- `method` 只支持 `GET / POST / PUT / PATCH / DELETE`（大小写不敏感）。
- `query` 必须是对象；值支持字符串 / 数字 / 布尔，或它们的数组（数组展开成重复参数）；`null` 跳过。
- 请求自动带 `Authorization: Bearer <access token>`；access token 过期会先刷新再请求，
  返回 401 时会强制刷新重试一次。
- 权限由管理端 RBAC 按当前账号角色强制校验，缺权限返回 403。

## 参数

| 参数 | 必填 | 说明 |
|---|---|---|
| `method` | 是 | `GET` / `POST` / `PUT` / `PATCH` / `DELETE` |
| `path` | 是 | 管理端路径，如 `/api/admin/users` |
| `query` | 否 | 查询参数对象，如 `{"page": 1, "pageSize": 20, "q": "张"}` |
| `body` | 否 | JSON 请求体（写操作使用） |

## 结果

JSON 文本：`{ "ok": boolean, "status": number, "body": any }`

- `ok` = HTTP 2xx；`status` = HTTP 状态码；`body` = 响应 JSON（不是 JSON 时是原始文本）。
- **HTTP 非 2xx 也是正常返回**（`ok: false`），不是工具故障；看 `status` 与 `body.message`。

## 接口分组速查（完整清单用 `admin_help`）

| 分组 | 常用路径 |
|---|---|
| 身份 | `GET /api/admin/me`、`POST /api/admin/me/password` |
| 用户 | `GET|POST /api/admin/users`、`POST /api/admin/users/import`、`POST /api/admin/users/:id/status`、`/phone`、`/password`、`/roles` |
| 钱包与额度 | `GET /api/admin/users/:id/wallet`、`POST /api/admin/users/:id/wallet/grant`、`GET /api/admin/my-wallet`、`GET /api/admin/my-wallet/ledger` |
| 模型价格 | `GET|POST /api/admin/model-prices`、`PUT /api/admin/model-prices/base`、`DELETE /api/admin/model-prices/:model` |
| 角色与权限 | `GET|POST /api/admin/roles`、`PUT|DELETE /api/admin/roles/:id`、`GET /api/admin/permissions` |
| 资源与授权 | `GET|POST /api/admin/resources`、`GET|PUT|DELETE /api/admin/resources/:id`、`GET|PUT /api/admin/resources/:id/grants`、`POST /api/admin/resources/:id/reveal` |
| 资源版本 | `GET|POST /api/admin/resources/:id/versions`、`POST /api/admin/resources/:id/versions/:vid/publish`、`DELETE /api/admin/resources/:id/versions/:vid` |
| 市场发布 | `POST /api/admin/market/publish`（优先用 `admin_publish_package`） |
| 客户端发布 | `GET|POST /api/admin/releases`、`POST /api/admin/releases/:id/publish`、`POST /api/admin/releases/:id/artifacts`（multipart） |
| 用量与审计 | `GET /api/admin/usage`、`GET|PUT /api/admin/usage/quota/:id`、`GET /api/admin/audit`、`GET /api/admin/overview` |
| 会话记录 | `GET /api/admin/conversations`、`GET /api/admin/conversations/:conversation_id/tabs`、`GET /api/admin/threads/:thread_id/turns`、`GET /api/admin/turns/:turn_id` |
| 令牌（仅网页会话） | `GET|POST /api/admin/tokens`、`DELETE /api/admin/tokens/:id` |

## 常见错误

| 现象 | 原因 | 处理 |
|---|---|---|
| 工具返回 `isError`，文本含「path 必须以 /api/admin/ 开头」 | 路径不在管理端前缀下 | 改成 `/api/admin/...` |
| 文本含「path 含非法字符」 | 路径里有 `..` / `%` / `?` / `#` / 空白 | 去掉这些字符；查询参数放 `query` |
| 文本含「query.xxx 只支持…」 | query 值类型不对（对象 / 嵌套数组） | 换成字符串、数字、布尔或它们的数组 |
| 文本含「尚未连接 Pointer 管理端」 | 还没有登录态 | 请用户在连接器里完成设备授权 |
| 文本含「刷新登录态失败」 | refresh token 已吊销或过期 | 请用户重新授权 |
| `status: 401` | 登录态失效（已自动刷新重试过） | 请用户重新授权；仍失败检查 `POINTER_API_BASE` 是否指向同一控制面 |
| `status: 403` | 当前账号角色缺权限；或用了 Bearer 调仅网页会话的接口（如 `/api/admin/tokens`） | 让管理员补权限；令牌类接口改用网页控制台 |
| `status: 400` | 参数或业务校验失败 | 读 `body.message` / `body.error`，修正参数 |
| `status: 404` | 路径不存在或对象不存在 | `admin_help` 核对路径；核对 `:id` |
| 文本含「无法连接 …」 | 控制面地址不可达 / `POINTER_API_BASE` 没配 | 检查网络与控制面地址 |

## 注意

- 写操作（创建 / 修改 / 删除 / 发放额度 / 发布）不可逆：**先向用户确认对象与关键参数**，再调用。
- `/api/admin/resources/:id/reveal` 会返回密钥明文：只在用户明确要求时调用，不要把明文写进文件或日志。
- 大列表接口用 `query` 分页（如 `page` / `pageSize`），不要一次性拉全量。
