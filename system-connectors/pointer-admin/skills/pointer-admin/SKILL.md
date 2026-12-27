---
name: pointer-admin
description: >-
  Pointer 平台管理端（admin）操作与市场发布：用已授权的 Pointer Admin 连接器调用 /api/admin/* 管理接口
  （用户、角色与权限、钱包与额度、模型价格、资源与授权、版本发布、用量、审计、总览），并把本地技能 / 插件 / 连接器
  打包发布到 Pointer 控制面（market publish，支持 dryRun 干跑），以及 WorkBuddy 专家 / 连接器包转换。
  Use when user mentions 管理端、admin、用户管理、角色权限、发放额度、钱包、模型价格、资源授权、发布技能、
  发布插件、发布连接器、market publish、上传技能包、pointer-admin、管理接口、审计日志.
  When matched, call skill_read first; do not answer from the skills index alone.
tags:
  - pointer
  - admin
  - publish
  - market
  - connector
  - api
  - skill-publish
---

# Pointer 管理端（pointer-admin）

本技能属于 **Pointer Admin 连接器**（`pointer-admin`）。连接器提供三个 MCP 工具，覆盖管理端接口与市场发布；
本技能说明**怎么用、先做什么、出错怎么查**。管理端接口完整清单用 `admin_help` 现查，不要背。

> 对话中实际可调用的工具名带连接器前缀：`mcp__pointer-admin__admin_help` /
> `mcp__pointer-admin__admin_api` / `mcp__pointer-admin__admin_publish_package`；
> 下文简称 `admin_help` / `admin_api` / `admin_publish_package`。

## 工具

| 工具 | 审批 | 用途 |
|---|---|---|
| `admin_help` | 自动 | 返回管理端接口清单、参数提示与注意事项（纯本地，不发请求） |
| `admin_api` | 需用户确认 | 调 `GET/POST/PUT/PATCH/DELETE /api/admin/*`，返回 `{ok, status, body}` 文本 |
| `admin_publish_package` | 需用户确认 | 打包本地技能 / 插件 / 连接器并发布到控制面；`dryRun: true` 只校验 |

- 先 `admin_help` 确认路径与参数，再 `admin_api`，别猜路径。
- `admin_api` 只接受 `/api/admin/` 前缀；查询参数走 `query` 对象（不要拼进 `path`），请求体走 `body`。
- 响应文本恒为 `{"ok": <2xx>, "status": <int>, "body": <JSON 或原文>}`：**HTTP 非 2xx 也是正常返回**，
  看 `ok` / `status` / `body.message` 判断，不要当工具故障。

## 登录态

- 授权由用户在连接器面板完成（设备授权：打开链接 → 批准）。**不要**让用户把密码或 token 贴进聊天。
- 登录态文件由连接器运行环境通过 `POINTER_ADMIN_TOKEN_FILE` 注入（宿主机上的绝对路径；未注入时缺省
  `~/.pointer/connectors/pointer-admin/auth.json`，0600），含 `admin_base` / `access_token` /
  `refresh_token` / `expires_at` / `user`。
- **不要假设登录态在沙箱的 `~/.pointer` 下**：agent 跑在沙箱里时 `~` 不是宿主机用户目录，那里看不到宿主机登录态文件。
- **判断是否已授权一律以 `admin_api` 为准**（例如 `GET /api/admin/me`：返回 200 即已授权；文本含
  「尚未连接 Pointer 管理端」才是未授权）。**不要**用手动跑 `server.py status` 的结果判断未授权——
  沙箱里跑它通常读不到注入的登录态文件，会误报 `disconnected`。
- access token 过期前会自动用 `refresh_token` 换新并落盘；返回 `401` 时先重试一次刷新。
- 工具报「尚未连接 Pointer 管理端」→ 请用户在连接器里重新授权；报「刷新登录态失败」→ 授权已吊销，同样需重新授权。
- 命令行（仅供宿主机排查，需 `POINTER_ADMIN_TOKEN_FILE` 指向宿主机登录态文件）：
  `python3 {baseDir}/../../server.py status` 输出 `connected` / `disconnected`；
  `... auth` 重新授权；`... unAuth` 退出并删除本地登录态。

## 管理端接口

- 权限由管理端 RBAC 强制校验：**403** = 当前账号没有该权限，不要重试，直接告诉用户缺什么权限。
- **401** = 登录态失效：工具已自动刷新重试过，仍 401 就请用户重新授权。
- **400** = 参数问题：读 `body.message` / `body.error` 修正（路径非法、query 类型不对、字段缺失等）。
- 令牌管理（`/api/admin/tokens`）只接受网页登录会话，用连接器登录态调用会 403 —— 那是预期行为。
- 写操作（创建/修改/删除/发放额度/发布）不可逆：**先向用户确认对象与参数**，再调用。

细节（路径规则、query 取值、常见接口分组、错误表）见 `references/admin-api.md`。

## 发布到控制面

在对话里发布直接用 `admin_publish_package`：

1. 确认 `kind`（`skill` / `plugin` / `connector`）、`path`（本地目录或 `.zip`）与 `slug`。
2. 先 `dryRun: true`：返回 `{ok, dryRun, fields, entries, bytes}`，核对 `fields`（`slug` / `version` / `name` /
   `description` / `activation` / `library` / `visibility`）。
3. 去掉 `dryRun` 正式发布：返回 `{ok, status, body}`（`body` 里有 `created` / `resource` / `version`）。
   插件会额外把 `[plugin].id` 写入资源 `payload.pluginId`，结果带 `pluginId`。
4. 不传 `version` 时服务端自动取下一个 patch 版本（新资源 `1.0.0`）；同版本号重复发布返回 400。

打包要求、字段取值、版本规则、插件 `pluginId`、连接器 `connector.json` 回填、错误排查见 `references/admin-publish.md`；
本机终端 / CI 用 API 令牌发布、以及 WorkBuddy 专家包 / 连接器包转换见 `references/market-publish.md`。

## 流程

1. 判断诉求：查/改管理端数据 → `admin_api`；发布本地包 → `admin_publish_package`；不确定接口 → `admin_help`。
2. 读对应 reference，确认路径、参数与权限要求。
3. 写操作先确认；读操作直接调。
4. 根据 `ok` / `status` / `body` 汇报结果；失败按 401 / 403 / 400 给出下一步。

## 参考文件

| 文件 | 内容 |
|---|---|
| `references/admin-api.md` | `admin_api` 规则、接口分组速查、错误排查 |
| `references/admin-publish.md` | `admin_publish_package` 参数、打包规则、版本与排查 |
| `references/market-publish.md` | 脚本发布（API 令牌）、WorkBuddy 专家 / 连接器转换 |
| `scripts/publish_package.py` | 命令行发布脚本（本机 / CI，只用标准库） |
| `scripts/convert_workbuddy.py` | WorkBuddy 专家包 / 连接器包转换脚本 |

## 输出

```markdown
## 结果
- 操作：查询 / 变更 / 发布
- 对象：
- 状态：成功 / 失败（HTTP 状态与原因）
- 关键信息：
- 仍需你手动：
```
