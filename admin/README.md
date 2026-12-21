# pointer-admin

企业控制面：本地账号、RBAC、统一模型目录与密钥、技能/插件下发、用量配额、计费钱包、应用更新、会话查看与审计。
**独立进程**，`pointer-server` 与桌面客户端都是它的 OAuth 客户端。

设计文档：[docs/zh-CN/design/enterprise-admin-console.md](../docs/zh-CN/design/enterprise-admin-console.md)

## 跑起来

```bash
# 首次启动会自动建库、建表、建首个管理员（来自下面的 BOOTSTRAP_*）
POINTER_ADMIN_BOOTSTRAP_USER=admin \
POINTER_ADMIN_BOOTSTRAP_PASSWORD='改成强密码' \
POINTER_ADMIN_OAUTH_SECRET='随便一个长随机串' \
cargo run -p pointer-admin
```

管理端 UI：<http://127.0.0.1:8788>（前端产物在 `admin/web/dist`，没有就显示占位页）

## 环境变量

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `POINTER_ADMIN_ADDR` | `127.0.0.1:8788` | 监听地址 |
| `POINTER_ADMIN_DB_URL` | `sqlite:pointer-admin.db` | 支持 SQLite / PostgreSQL / MySQL |
| `POINTER_ADMIN_DATA_DIR` | `admin/data` | 运行时数据（技能/插件包、会话快照、上传的安装包等） |
| `POINTER_ADMIN_STATIC_DIR` | `admin/web/dist` | 管理端前端产物 |
| `POINTER_ADMIN_BOOTSTRAP_USER` / `_PASSWORD` | 无 | 库为空时创建首个管理员 |
| `POINTER_ADMIN_OAUTH_SECRET` | 无 | 没配则 `/oauth/*` 与 `/auth/app/token` 返回 503 |
| `POINTER_ADMIN_MASTER_KEY` | 无 | **多实例/迁移必配**。不配则密钥按本机标识加密，换机解不开 |
| `POINTER_ADMIN_TENANT` | `default` | 多租户预留，目前单租户 |
| `POINTER_ADMIN_PUBLIC_BASE` | 无 | 对外访问地址，如 `https://admin.example.com`；更新清单拼下载链接用 |
| `POINTER_ADMIN_SERVER_REDIRECT` | `http://127.0.0.1:8787/auth/callback` | 服务端回跳白名单，可多个（逗号或换行分隔） |
| `POINTER_ADMIN_COOKIE_NAME` | `pointer_admin_session` | 管理端会话 Cookie 名 |
| `POINTER_ADMIN_COOKIE_SECURE` | `false` | 走 HTTPS 时必须为 `true` |
| `POINTER_ADMIN_CAPTCHA` | `true` | 登录是否必须过验证码；内网联调可关（关掉会打 WARN） |
| `POINTER_ADMIN_SESSION_TTL` / `_ACCESS_TTL` / `_REFRESH_TTL` | 12h / 1h / 30d | 管理端会话、access token、refresh token 有效期（秒） |
| `POINTER_ADMIN_WORKERS` / `_BLOCKING_THREADS` | 16 / 64 | 异步工作线程数 / 阻塞线程池上限 |
| `POINTER_ADMIN_REQUEST_TIMEOUT_SECS` / `_SLOW_REQUEST_MS` | 30 / 150 | 普通请求超时（秒）/ 慢请求阈值（毫秒） |
| `POINTER_ADMIN_AUTH_CACHE_SECS` | 30 | 鉴权结果进程内缓存有效期（秒），`0` 关闭 |
| `POINTER_ADMIN_POOL_TEST_BEFORE_ACQUIRE` | `false` | 取连接前是否 ping 数据库 |
| `POINTER_ADMIN_ENV_FILE` | `.env` | `.env` 路径；工作目录下没有 `.env` 时静默跳过 |

环境变量也可以写进 `.env`（工作目录下，或 `POINTER_ADMIN_ENV_FILE` 指定）。**OS 环境优先，文件只补空缺**，和 `pointer-server` 的语义一致。

## 测试

```bash
cargo test -p pointer-admin                      # 单测（SQLite 内存库）
bash admin/scripts/smoke.sh                      # 端到端冒烟（真起进程、真发 HTTP）

# 真机数据库（需要显式给一个专用测试库，否则跳过）
POINTER_ADMIN_TEST_DB_URL='postgres://127.0.0.1:5432/pointer_admin_test' \
  cargo test -p pointer-admin --test db_backends
POINTER_ADMIN_TEST_DB_URL='mysql://root@127.0.0.1:3307/pointer_admin_test' \
  cargo test -p pointer-admin --test db_backends
```

冒烟脚本支持 `PORT=` / `DB=` / `POINTER_ADMIN_DATA_DIR=` 覆盖，每次换一个新端口跑。

## 多实例部署

三条硬要求，缺一条就会出随机故障：

1. 同一个 PostgreSQL / MySQL（SQLite 只适合单机）
2. 同一个 `POINTER_ADMIN_MASTER_KEY`
3. 同一个 `POINTER_ADMIN_DATA_DIR`（共享卷）——包存在本地盘，不共享则只有上传的那台能下载

细节与自查清单见设计文档「13.4 部署形态」。

## 控制台

登录 `http://127.0.0.1:8788` 后，控制面板包含：概览、成员、角色、资源、应用更新、用量、计费、会话、审计；个人中心包含我的账户、账单、消费明细、设置。

- **成员 / 角色**：本地账号（建号 + CSV 导入）、4 个内置角色（`super_admin` / `admin` / `viewer` / `member`）与自定义角色，28 项内置权限（`<domain>:<action>`）。
- **资源**：模型服务（provider）、模型（model）、技能（skill）、插件（plugin）、MCP（mcp，预留）、档位映射（tier_profile）。按「全员 / 角色 / 成员」授权；技能与插件支持 zip 版本上传与发布。
- **统一模型下发**：员工登录后从 `/auth/partner/llm-credentials` 取模型服务、模型与 Key；**未配单价的模型不会下发**，模型能力四项（视觉/音频/出图/出视频）建模型时必填。
- **计费 / 用量**：模型单价与基准价、钱包余额与流水、按用户/模型/天的用量统计、月度配额（`warn` / `block`）。
- **应用更新**：上传更新包（`.sig` 必需，进更新清单）与安装包（下载页展示），发布版本。
- **会话 / 审计**：查看客户端上报的会话快照（`conversation:read`）；管理操作流水。

## 目录

```text
admin/
├── src/
│   ├── oauth/        OAuth 授权码/令牌/partner 接口
│   ├── http/         管理端 REST（账号、角色、资源、用量、计费、会话、审计）
│   ├── schema.rs     建表与迁移（当前 SCHEMA_VERSION = 18）
│   ├── crypto.rs     企业密钥加密（AES-256-GCM）
│   ├── billing.rs    模型单价、钱包与扣费流水
│   ├── releases.rs   客户端更新清单、安装包与更新包
│   ├── conversations.rs 客户端上报的会话快照
│   └── versions.rs   技能/插件包版本与下发
├── web/              管理端前端（Vue 3 + Vite，独立工程）
└── scripts/smoke.sh  端到端冒烟
```
