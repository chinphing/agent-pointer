# 企业内网部署

[English](../../en/deploy/enterprise.md) | 简体中文

这一篇讲**一套装完**：控制面 + 客户端（或服务端）。

企业内网部署不是「装一个程序」，而是让三样东西互相认出来——控制面负责账号、权限、模型与技能下发、用量计费和发版，客户端负责日常使用，服务端（可选）给团队共用模型网关。缺哪一环都会出现「能登录但更新不了」「能发消息但看不到余额」这类半通状态。

只看单个产物怎么打，去 [打包与部署](README.md)。这一篇讲怎么把它们串起来。

---

## 1. 三个角色与拓扑

```
                    ┌──────────────────────┐
                    │  控制面 pointer-admin │  账号 / 权限 / 配额 / 发版
                    │  :8788               │
                    └───────┬──────────────┘
                            │ HTTPS
              ┌─────────────┴─────────────┐
              │                           │
    ┌─────────▼─────────┐       ┌─────────▼──────────┐
    │ 客户端（桌面 App） │       │ 服务端 pointer-server│  可选：团队共用模型网关
    │ managed 口味       │       │  :8787              │
    └───────────────────┘       └────────────────────┘
```

三者的关系：

| 角色 | 干什么 | 谁维护 |
|---|---|---|
| **控制面** | 登录、权限、模型/技能/插件下发、用量配额、计费、审计、发版、下载页 | IT / 运维 |
| **客户端** | 员工日常使用，登录后从控制面取身份与模型 | IT 打一次包发下去 |
| **服务端** | 团队共用一个模型网关（可选） | IT / 运维 |

**控制面是必需项，服务端是可选项。** 只有控制面也能用：员工各自填自己的模型 Key，或者在控制台配置统一模型目录（见 §7）。

---

## 2. 第一步：部署控制面

<a id="control-plane"></a>

### 2.1 需要什么

- 一台 Linux 服务器（2 核 2 G 起步足够）
- 一个域名 + 有效证书（Cookie 鉴权与 OAuth 回调都要求）
- 数据库：默认 SQLite，生产建议 PostgreSQL；也支持 MySQL

### 2.2 环境变量

| 变量 | 默认值 | 说明 |
|---|---|---|
| `POINTER_ADMIN_ADDR` | `127.0.0.1:8788` | 监听地址。前面有反代时保持回环，不要直接暴露 |
| `POINTER_ADMIN_DB_URL` | `sqlite:pointer-admin.db` | 数据库连接串，支持 SQLite / PostgreSQL / MySQL |
| `POINTER_ADMIN_STATIC_DIR` | 无 | 前端构建产物目录，必须指向 `admin/web/dist` |
| `POINTER_ADMIN_DATA_DIR` | 无 | 运行时数据（技能/插件包、会话快照、上传的安装包等） |
| `POINTER_ADMIN_PUBLIC_BASE` | 无 | 对外访问地址，如 `https://admin.example.com`；更新清单拼下载链接用 |
| `POINTER_ADMIN_OAUTH_SECRET` | 无 | OAuth 客户端密钥，**必填**，见 §2.4 |
| `POINTER_ADMIN_SERVER_REDIRECT` | `http://127.0.0.1:8787/auth/callback` | 服务端回跳地址，**可多个**（逗号或换行分隔）；多套服务端 / 内外网地址各写一份 |
| `POINTER_ADMIN_TENANT` | 默认租户 | 多租户部署时用 |
| `POINTER_ADMIN_MASTER_KEY` | 无 | 加密模型服务 Key 的主密钥。**多实例 / 换机迁移必配**；不配则按本机标识派生，换台机器解不开 |
| `POINTER_ADMIN_COOKIE_NAME` | `pointer_admin_session` | 管理端会话 Cookie 名 |
| `POINTER_ADMIN_COOKIE_SECURE` | `false` | 走 HTTPS 时必须为真 |
| `POINTER_ADMIN_CAPTCHA` | `true` | 内网可关；公网建议开 |

会话有效期三个变量：`POINTER_ADMIN_SESSION_TTL`、`POINTER_ADMIN_ACCESS_TTL`、`POINTER_ADMIN_REFRESH_TTL`（默认 12h / 1h / 30d，单位秒）。

运行参数（一般不用动）：`POINTER_ADMIN_WORKERS`（默认 16）、`POINTER_ADMIN_BLOCKING_THREADS`（64）、`POINTER_ADMIN_REQUEST_TIMEOUT_SECS`（30）、`POINTER_ADMIN_SLOW_REQUEST_MS`（150）、`POINTER_ADMIN_AUTH_CACHE_SECS`（30，`0` 关闭）、`POINTER_ADMIN_POOL_TEST_BEFORE_ACQUIRE`（默认关）。

环境变量也可以写进 `.env`（工作目录下，或 `POINTER_ADMIN_ENV_FILE` 指定）；**OS 环境优先，文件只补空缺**。

### 2.3 首启账号

**第一次启动必须给一个能登录的账号，否则服务起来了也没人进得去。** 启动日志会明确提示：

```
库里还没有任何账号。请设置 POINTER_ADMIN_BOOTSTRAP_USER 与
POINTER_ADMIN_BOOTSTRAP_PASSWORD 后重启，否则没人能登录。
```

```bash
POINTER_ADMIN_BOOTSTRAP_USER=admin \
POINTER_ADMIN_BOOTSTRAP_PASSWORD='换成强密码' \
./pointer-admin
```

首次启动会自动建表、写入默认租户，不需要手工跑 SQL。账号建成后可以把这两个变量去掉。

### 2.4 OAuth 客户端自动登记

设了 `POINTER_ADMIN_OAUTH_SECRET` 之后，控制面启动时会自动登记两个客户端：

| 客户端 | 类型 | 回跳地址 |
|---|---|---|
| 服务端 | 公开（PKCE） | `POINTER_ADMIN_SERVER_REDIRECT`（多个用逗号分隔） |
| 桌面端 | 公开（回环） | 无，走 `127.0.0.1` 回环 |

**不需要手工插库。** 这个 secret 要和客户端构建时用的一致，否则换票失败。

### 2.5 反代与 TLS

```nginx
location / {
    proxy_pass http://127.0.0.1:8788;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
}
```

`X-Forwarded-Proto` 必须传——控制面靠它判断是不是 HTTPS，决定 Cookie 要不要加 `Secure`。

### 2.6 构建与打包

控制面自己不做前端构建，它只负责把 `POINTER_ADMIN_STATIC_DIR` 里的文件发出去。所以它有**两半**：二进制 + 前端产物，两半必须同源。

一条命令搞定：

```bash
npm run admin:build
# 产物：
#   target/release/pointer-admin-bundle/pointer-admin-{os}-{arch}/
#   target/release/pointer-admin-bundle/pointer-admin-{os}-{arch}.tar.gz
```

包里是 `pointer-admin`、`web/`、`build-info.json`、`README.txt`。`build-info.json` 记着两半的 commit 与 sha256——排查「二进制是新的、页面是旧的」时先看它。

启动：

```bash
cd pointer-admin-{os}-{arch}
POINTER_ADMIN_STATIC_DIR=./web ./pointer-admin
```

只想重新打包、不重新编译用 `npm run admin:package`。缺任何一半会直接失败，不会产出半成品——控制面起来白屏比构建失败难查得多。

### 2.7 启停与维护

**生产用包里自带的 shell 脚本**，不依赖 node / npm：

```bash
cd pointer-admin-{os}-{arch}
./pointer-admin.sh start      # 后台启动，写 PID 文件
./pointer-admin.sh status     # 运行中退出 0，已停止退出 1
./pointer-admin.sh restart
./pointer-admin.sh stop       # 先 TERM，10 秒不退再 KILL
```

PID 和日志都在解包目录下：`pointer-admin.pid`、`pointer-admin.log`。

脚本会把 `POINTER_ADMIN_STATIC_DIR` 自动指向同目录的 `web/`，所以不用手工设；数据库和数据目录仍然由环境变量决定，脚本不去猜——那两样指向真实数据，猜错比启动失败更危险。

**开发机**用 npm 脚本，等价但多一层 node：

```bash
npm run admin:start / admin:status / admin:stop / admin:restart
```

要开机自启和崩溃拉起，交给 systemd（`pointer-admin.sh` 可作 `ExecStart`，配 `Type=forking` + `PIDFile`），或者直接 `ExecStart` 二进制用 `Type=simple`。

### 2.8 控制台里做什么

登录后进入控制台。控制面板 9 页，个人中心 4 页：

| 页面 | 作用 |
|---|---|
| 概览 | 成员、资源、用量摘要 |
| 成员 | 建号、CSV 导入、启停、重置密码、分配角色、查看钱包 |
| 角色 | 4 个内置角色（`super_admin` / `admin` / `viewer` / `member`）+ 自定义角色，28 项权限 |
| 资源 | 模型服务、模型、技能、插件、MCP（预留）、档位映射；按「全员 / 角色 / 成员」授权；技能/插件上传版本并发布 |
| 应用更新 | 上传安装包与更新包、发布版本（见 §6） |
| 用量 | 按用户/模型/天的用量统计、月度配额（`warn` / `block`） |
| 计费 | 模型单价与基准价、钱包赠送/充值/扣费流水 |
| 会话 | 查看客户端上报的会话快照（需 `conversation:read`） |
| 审计 | 管理操作流水 |

个人中心：我的账户、账单、消费明细、设置（改密码）。

**要让员工登录后不用自己填 Key**：在「资源」里添加模型服务（含 API Key）和模型，并给模型配置单价——**未配单价的模型不会下发**；再把授权范围设成全员、某个角色或某个成员。模型能力四项（视觉 / 音频 / 出图 / 出视频）建模型时必填。客户端启动后 15 秒拉一次，之后每 6 小时一次，改动最迟在下一次拉取后生效。

---

<a id="client"></a>
## 3. 第二步：构建客户端

客户端从开源仓构建，加一个烘焙进二进制的控制面地址。

### 3.1 构建

```bash
POINTER_EDITION=managed \
POINTER_API_BASE=https://admin.example.com \
npm run tauri:build
```

`POINTER_EDITION=managed` 但缺控制面地址时，`crates/pointer-core/build.rs` **直接 panic**，构建失败。这是刻意的——避免产出一个「看起来是企业版、实际谁都不连」的半绑定包。

### 3.2 签名密钥对

自动更新需要一对签名密钥：

```bash
# 生成（私钥严格保管，不进仓库）
npm run tauri signer generate -w ~/.tauri/pointer-updater.key
```

私钥旁边会生成 `.pub`（`~/.tauri/pointer-updater.key.pub`）。**构建时如果私钥旁边有 `.pub`，构建脚本会嵌这把公钥**，不需要改 `src-tauri/tauri.conf.json`。

> 漏了 `.pub` 就会用仓库里那把公钥，你签的包验不过，**更新会静默失效**——没有报错，只是永远提示「已是最新」。

---

## 4. 第三步：部署服务端

<a id="server"></a>

什么时候需要这一节：员工用浏览器而不是桌面客户端来用，或者团队要共用一个模型网关。两者都不需要就跳过——员工各自在客户端里填模型 Key 即可。

> **浏览器要求**：服务端 UI 最低 **Chrome 63.0.3239**（稳定版）。产物里用到 async iteration（来自终端组件），63.0.3239 起默认开启；更早的 63 开发构建（如 63.0.3205）会在解析阶段报 `Unexpected reserved word`，页面白屏。

产物与客户端不同：

```bash
npm run server:build
# target/release/pointer-server-bundle/pointer-server-{平台}-{架构}.zip
```

服务端的回跳地址要和控制面的 `POINTER_ADMIN_SERVER_REDIRECT` 对齐，否则 OAuth 换票失败。

服务端要真正执行命令、读写文件、开浏览器，还需要**沙箱执行环境**：可启用 Docker 容器隔离（每个会话独立容器），多用户互不可信时用 envd + Cube（每人独立内核）。后端选型、镜像与 Cube 安装见 [沙箱执行环境部署](sandbox-backend.md)。

---

## 5. 第四步：验证连通

装完之后按这四步确认，**每一步都要真看到结果**，不要凭「服务起来了」判断。

| # | 验证什么 | 怎么做 | 期望 |
|---|---|---|---|
| 1 | 控制面活着 | 浏览器打开 `https://admin.example.com/` | 出现登录页，不是 404/白屏 |
| 2 | 能登录 | 用 §2.3 的账号登录 | 进入控制台，导航完整 |
| 3 | 客户端认控制面 | 打开构建好的客户端 → 登录 | 登录跳转到 `admin.example.com`，不是别的域名 |
| 4 | 链接指向正确 | 客户端里点「余额」 | 跳到 `admin.example.com` 下的账单页 |

第 3、4 步最关键——它们证明客户端里烘焙的地址确实生效了。如果跳到官方域名，说明构建时 `POINTER_API_BASE` 没生效。

---

## 6. 自动更新

控制面提供 `GET /api/updates/latest?target=…&arch=…&current_version=…`，客户端从这个地址取更新清单。

产物分两类，别传混：

- **更新包**（Tauri updater 产物，如 `.tar.gz`）：进更新清单，**必须带 `.sig` 全文**，否则上传会被拒绝；清单也会跳过未签名的产物。
- **安装包**（`.dmg` / `.msi` / `.nsis` / `.deb` / `.AppImage`）：出现在公开下载页 `/download`，走系统自身的签名机制，不要求 `.sig`。

两个前提：

1. **公钥要配对**。客户端构建时嵌的公钥，必须和签更新包的私钥是一对。
2. **`POINTER_ADMIN_PUBLIC_BASE` 已设**。更新清单和下载链接都按它拼，没设会拼不出可下载地址。

上传入口在控制台的「应用更新」页，需要 `release:write` 权限；发布后员工端最长等 6 小时（或重启客户端）看到新版本。

---

## 7. 模型目录与统一 Key

控制面支持**统一模型目录**：管理员在控制台「资源」里添加模型服务（含 API Key）和模型，员工登录后自动拿到这些模型，**不用自己填 Key**。

- 授权范围按「全员 / 角色 / 成员」控制；模型继承所属模型服务的可见性。
- **模型必须配置单价才会下发**（「计费」页设置模型单价或基准价）；没配单价的模型员工看不到。
- 模型能力四项（视觉 / 音频 / 出图 / 出视频）建模型时必填。
- 档位映射（`tier_profile`）决定不同角色拿到的默认档位，按「用户直授 > 角色 > 全员」取一条。

如果企业不在控制台配置任何模型，员工看到的就是空目录，需要自己填模型服务商的 API Key。开源版不内置任何厂商凭据——企业用自己的 API Key 在控制台里配即可。

---

## 8. 上线检查清单

- [ ] 域名与证书就绪，`X-Forwarded-Proto` 已透传
- [ ] `POINTER_ADMIN_OAUTH_SECRET` 已设，且与客户端构建时一致
- [ ] `POINTER_ADMIN_BOOTSTRAP_USER` / `PASSWORD` 已设，账号可登录
- [ ] `POINTER_ADMIN_STATIC_DIR` 指向前端产物，首页不是白屏
- [ ] `POINTER_ADMIN_DATA_DIR` 可写（技能/插件包、会话快照、上传的安装包都要用）
- [ ] `POINTER_ADMIN_PUBLIC_BASE` 已设（更新清单与下载链接要用）
- [ ] 多实例或计划换机时已设 `POINTER_ADMIN_MASTER_KEY`，且各实例一致
- [ ] 数据库已备份策略（SQLite 单文件 / PG、MySQL 常规备份）
- [ ] 客户端构建日志里 `POINTER_EDITION=managed` 且域名烘焙成功
- [ ] 签名私钥旁有 `.pub`，构建嵌的是自己的公钥
- [ ] 至少上传过一个**带 `.sig` 的更新包**（自动更新）和一个安装包（下载页）
- [ ] 客户端登录跳转到自己的控制面域名
- [ ] 客户端「余额」链接指向自己的控制面
- [ ] 需要统一模型时：模型服务与模型已授权、模型已配单价
- [ ] 服务端需要隔离时：已配置沙箱执行环境（Docker 容器隔离，或 envd + Cube 每人独立内核）
- [ ] 关掉不需要的功能（内网可关验证码）

---

## 9. 排错

| 现象 | 先查 |
|---|---|
| 首页白屏 / 404 | `POINTER_ADMIN_STATIC_DIR` 指对了没，前端构建跑过没 |
| 服务起来了但登不进去 | 首启账号设了吗，日志有没有那句提示 |
| 登录后立刻掉线 | `POINTER_ADMIN_COOKIE_SECURE` 与 HTTPS 是否匹配；反代有没有传 `X-Forwarded-Proto` |
| 客户端登录跳到官方域名 | 构建时 `POINTER_API_BASE` 没生效，检查构建日志 |
| 一直提示「已是最新」 | 签名公钥不配对，或更新包没带 `.sig` |
| 客户端登录报换票失败 | 控制面的 `OAUTH_SECRET` 与客户端不一致 |
| 员工看不到企业模型 | 模型服务/模型是否已授权、模型是否配了单价、是否已启用 |
| 换机或加实例后模型 Key 解不开 | `POINTER_ADMIN_MASTER_KEY` 是否一致；不配则只能原机解密 |

---

## 相关文档

- [打包与部署](README.md) —— 口味与运行形态的总览
- [构建产物与口味](editions.md) —— 单个产物怎么打
- [平台打包](platforms.md) —— 三个平台的差异
- [桌面端 OAuth 对接](../developer/desktop-oauth-web-integration.md) —— 换票细节
