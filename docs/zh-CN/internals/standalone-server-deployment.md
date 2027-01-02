# pointer-server 独立部署完整流程（内部）

[English](../../en/internals/standalone-server-deployment.md) | 简体中文

面向 Pointer 团队：**从构建发布包、签发 License，到客户侧 standalone 上线** 的一站式操作手册。

用户向导读 [`../user/standalone-server.md`](../user/standalone-server.md)；实现细节见 [`../developer/standalone-deployment.md`](../developer/standalone-deployment.md)。

---

## 1. 角色与交付物

| 角色 | 职责 | 交付物 |
|------|------|--------|
| **Pointer 构建机** | 编译 server / license-gen | zip 或 deb 安装包 |
| **Pointer 签发方** | 保管 Ed25519 私钥，为客户签 License | `license.key`（离线）、签发的 License 字符串 |
| **客户运维** | 部署 server、配置 LLM、账号密码 | 可访问的 Web UI + API |

Standalone 模式要点：

- **managed 口味的 standalone 包必须**有效 License（Ed25519 验签，公钥编译在 `crates/pointer-core/license.pub`）；未设置口味（自建 / 未绑定）不强制 —— 未配置时以 `notConfigured` 运行，许可功能关闭；platform 模式（绑定控制面）跳过 License 校验
- **必须**在 Web 设置 → 模型配置 添加服务并填写 API Key（不要写在 TOML）
- **使用账号密码 + 验证码登录**，不走 readflowai.com OAuth
- 默认**不上报** Token 用量（`report_enabled = false`）

---

## 2. 构建发布包（Pointer 侧）

本节打的是 **standalone（独立）** 包。**managed（集中管理）** 口味服务端要额外注入控制面域名（`scripts/build-server.mjs` 会读 `pointer.local.env`，也可用 OS / CI 环境变量显式导出；打包前会校验两半一致），步骤见 [`../zh-CN/deploy/editions.md`](../deploy/editions.md#managed-server)。

统一命令（与桌面端 `tauri:build` 相同 `{模块}:dev|build` 风格）：

```bash
# 开发调试
npm run server:dev

# 打包（自动按当前 OS 选择产物）
npm run server:build
```

| 构建机 OS | 产物 |
|-----------|------|
| macOS | `target/release/pointer-server-bundle/pointer-server-macos-{arm64\|x64}.zip` |
| Windows | `target/release/pointer-server-bundle/pointer-server-windows-x64.zip` |
| Linux | 上述 zip + `target/release/bundle/deb/pointer-server_0.1.0_{amd64\|arm64}.deb`（需 `dpkg-deb`） |

zip 包内目录结构：

```text
pointer-server/
├── pointer-server              # Linux/macOS 二进制（Windows 为 pointer-server.exe）
├── dist/                       # Vue Web UI（同域托管）
├── skills/                     # 内置默认 Skills
├── pointer-server.toml.example
├── start.sh / stop.sh / restart.sh / status.sh
└── start.ps1 / stop.ps1 / restart.ps1 / status.ps1
```

仅重打 zip（已有 release 二进制）：

```bash
npm run server:package
```

License 签发工具打包：

```bash
npm run license-gen:build
# → target/release/license-gen-bundle/license-gen-{platform}-{arch}.zip
```

---

## 3. License 密钥体系（首次，Pointer 签发方）

### 3.1 生成 Ed25519 密钥对

**生产私钥严格离线保存，禁止进 Git。**

```bash
npm run license-gen:build
# 或开发机直接：
cargo run -p pointer-license-gen -- gen-keypair \
  --private-key /secure/offline/license.key \
  --public-key crates/pointer-core/license.pub
```

| 文件 | 用途 |
|------|------|
| `license.key` | 离线签发私钥（仅 license-gen 机器） |
| `crates/pointer-core/license.pub` | 验签公钥，**编译进 pointer-server** |

更新公钥后需**重新编译并发布** pointer-server，客户旧 License 若密钥轮换则失效。

开发环境可使用仓库内测试向量说明：`tools/license-gen/dev-license.key.example`（**禁止用于生产**）。

---

## 4. 为客户签发 License

### 4.1 收集客户机器绑定信息

在**目标部署机器**执行：

```bash
./pointer-server --machine-id          # 主绑定 token（fp1:…）
./pointer-server --machine-id-json     # 完整 JSON（推荐远程签发）
```

**v2 指纹（P1/P2）**

- `machineId` = `fp1:` + SHA256（salt + os_id + board_uuid + cloud_instance）
- `machineBoardFp` / `machineCloudFp` = 漂移锚点：OS 重装后 strict 变化，board 或 cloud 仍匹配则通过
- 云 VM 通过 AWS/Azure IMDS（`169.254.169.254`）读取 instance id
- **旧 License**（裸 os id 字符串）仍兼容 exact match

| 平台 | os_id | board | cloud |
|------|-------|-------|-------|
| Linux | `/etc/machine-id` | DMI product_uuid | AWS/Azure IMDS |
| macOS | IOPlatformUUID | IOPlatformUUID | — |
| Windows | MachineGuid | WMI BIOS UUID | — |

### 4.2 签发命令

**绑定指定机器（推荐生产，含漂移锚点）：**

```bash
# 客户发来 identity.json（来自 --machine-id-json）
./license-gen sign \
  --private-key /secure/offline/license.key \
  --customer-id acme-corp \
  --expires 2027-12-31 \
  --features chat,webhook,channels \
  --machine-id-json ./identity.json
```

**在签发机本机绑定（`--bind-machine`）：**

```bash
./license-gen sign \
  --private-key /secure/offline/license.key \
  --customer-id acme-corp \
  --expires 2027-12-31 \
  --features chat,webhook,channels \
  --bind-machine
```

**仅 strict token（`--machine-id fp1:…`）：**

```bash
./license-gen sign \
  --private-key /secure/offline/license.key \
  --customer-id acme-corp \
  --expires 2027-12-31 \
  --features chat,webhook,channels \
  --machine-id "fp1:…"
```

**Legacy 裸 os id（旧版兼容，无漂移）：**

```bash
./license-gen sign \
  --private-key /secure/offline/license.key \
  --customer-id acme-corp \
  --expires 2027-12-31 \
  --features chat,webhook,channels \
  --machine-id "5A372B48-8721-5807-9645-8E7A560F2518"
```

**不绑机器（仅测试，慎用）：**

```bash
./license-gen sign \
  --private-key /secure/offline/license.key \
  --customer-id acme-corp \
  --expires 2027-12-31 \
  --features chat,webhook,channels
```

stdout 输出一行 License Key，格式：`base64url(payload).base64url(signature)`

License payload 字段：

| 字段 | 说明 |
|------|------|
| `customer_id` | 客户标识，如 `acme-corp` |
| `expires_at` | Unix 时间戳（`--expires` 支持 `YYYY-MM-DD` 或 RFC3339） |
| `features` | 功能列表，常用：`chat`, `webhook`, `channels` |
| `max_seats` | 可选，最大用户数 |
| `machine_id` | 可选，主绑定 token（`fp1:…` 或 legacy os id） |
| `machine_board_fp` | 可选，board 漂移锚点（v2） |
| `machine_cloud_fp` | 可选，cloud instance 漂移锚点（v2） |

---

## 5. 客户侧部署

### 5.1 方式 A：zip 包（macOS / Windows / Linux 通用）

```bash
unzip pointer-server-linux-amd64.zip
cd pointer-server
cp pointer-server.toml.example pointer-server.toml
# 编辑 pointer-server.toml（见第 6 节完整模板）
./start.sh          # Linux / macOS
# .\start.ps1       # Windows
```

### 5.2 方式 B：deb 包（Linux 推荐）

```bash
sudo dpkg -i pointer-server_0.1.0_amd64.deb
/usr/bin/pointer-server --machine-id
sudo cp /etc/pointer-server/pointer-server.toml.example /etc/pointer-server/pointer-server.toml
sudo vi /etc/pointer-server/pointer-server.toml
sudo systemctl enable --now pointer-server
```

deb 安装路径：

| 路径 | 内容 |
|------|------|
| `/usr/bin/pointer-server` | 二进制 |
| `/usr/share/pointer-server/dist/` | Web UI |
| `/usr/share/pointer-server/skills/` | 内置 Skills |
| `/etc/pointer-server/pointer-server.toml` | 运行时配置 |
| `/var/lib/pointer-server/` | 数据目录（deb systemd 默认） |
| `/var/log/pointer-server/` | postinst 创建的日志目录 |

systemd 单元内置环境变量：

```ini
Environment=POINTER_DEPLOYMENT_MODE=standalone
Environment=POINTER_APP_DATA_DIR=/var/lib/pointer-server
Environment=POINTER_SERVER_CONFIG=/etc/pointer-server/pointer-server.toml
Environment=POINTER_SERVER_STATIC_DIR=/usr/share/pointer-server/dist
Environment=POINTER_SERVER_SKILLS_DIR=/usr/share/pointer-server/skills
```

启动时会把 `POINTER_SERVER_SKILLS_DIR`（或 zip 旁的 `skills/`）同步到 `{POINTER_APP_DATA_DIR}/skills/`，再载入 Skill 目录。若日志出现 `bundled skills: no source directory found`，说明未找到内置 Skills 源目录。
---

## 6. 完整配置模板（`pointer-server.toml`）

以下模板包含 standalone 所需的**全部默认段**。模型与 API Key 不在此文件，登录后于 **设置 → 模型配置** 填写。

配置文件查找顺序：

1. 环境变量 `POINTER_SERVER_CONFIG` 指向的绝对路径
2. 可执行文件同目录的 `pointer-server.toml`

```toml
# =============================================================================
# pointer-server standalone 生产配置模板
# 复制为 pointer-server.toml 后修改 auth.local、license.key、public_url
# 模型与 API Key 在登录后于设置 → 模型配置 填写
# =============================================================================

[deployment]
mode = "standalone"

[auth.local]
username = "admin"
hmac_secret = "REPLACE-WITH-LONG-RANDOM-SECRET"
# Generate: pointer-server --hash-password --secret '<hmac_secret>' '<password>'
password_hmac = "REPLACE-WITH-HMAC-HEX"

[license]
# Pointer 签发的 License Key（单行，payload.signature）
key = "REPLACE-WITH-LICENSE-KEY-FROM-POINTER"
# 或从文件读取：
# license_file = "/etc/pointer-server/license.key"

[usage]
report_enabled = false

[server]
addr = "0.0.0.0:8787"
static_dir = "/usr/share/pointer-server/dist"
skills_dir = "/usr/share/pointer-server/skills"
# 浏览器实际访问地址（反代后的 HTTPS 域名，无尾斜杠）
public_url = "https://pointer.acme-corp.com"
# 数据持久化根目录（deb 默认 /var/lib/pointer-server）
app_data_dir = "/var/lib/pointer-server"
# ---- 线程池与超时（不改也能跑；下面写的是默认值）----------------------------
# 异步工作线程数。默认 16，**固定值**，不随 CPU 核数变化。
# 核数默认值在 2 核机器上只有 2 个 worker，被同步阻塞代码占死之后
# 连 /api/health 都要排队几十秒（反代因此超时）。只在压测确认后才调大。
# workers = 16
# 阻塞线程池上限（spawn_blocking）。默认 64。
# 同步文件 IO / sqlite / 子进程都走这个池；池满时排队，但不会占住 async worker。
# blocking_threads = 64
# 普通请求超时（秒）。默认 30。SSE（/api/chat/:id/stream、/api/runs/:id/events）、
# WebSocket（/api/sandbox/desktop/ws）与文件下载/流式媒体端点不受此限。
# request_timeout_secs = 30
# ---- 网页接管桌面（/api/sandbox/desktop/ws）的保活与判死 ----------------------
# 桌面 WS 保活间隔（秒）。默认 20。用户不动鼠标时双向都是零字节，反代的
# proxy_read_timeout / 云 LB 会把连接当死连接回收，前端就显示「连接已断开」。
# 每 N 秒发一次 Ping，浏览器自动回 Pong——那一个 Pong 就是「连接还活着」的凭证。
# 0 = 关闭保活（不建议；同时关闭下面的空闲判死，退回纯转发）。
# desktop_ws_keepalive_secs = 20
# 桌面 WS 空闲判死（秒）。默认 60。这么久**收不到任何帧**（含 Pong）就关闭连接。
# 判据是「收不到 Pong」而不是「发送失败」：断网 / 合盖时本地 send 照样成功。
# 只在连接**回过至少一次 Pong** 后才启用：反代 / 云 LB 吃掉控制帧时不会按空闲误杀。
# 判死窗口必须大于保活周期；配置成 ≤ 保活周期时自动拉到 2 倍周期。
# 0 / 缺省都落回默认值（要关就关保活）。
# desktop_ws_idle_close_secs = 60
# ---- 沙箱（用户容器）生命周期（仅 docker 后端生效）---------------------------
# 服务端每 5 分钟跑一轮后台清扫，两阶段处置：空闲先 stop（容器与容器层都留着，
# 用户回来 docker start 秒级恢复）；只有磁盘压力才 rm，且只删已停止的容器。
# 空闲多少秒后 docker stop。默认 900（15 分钟）；0 / 缺省都落回默认值。
# sandbox_idle_stop_secs = 900
# 兜底强制 stop：空闲超过这条线就**无条件** stop，压过「接管页 pin / 有回合在跑 /
# 终端开着」三条保留规则（这三条都可能僵死，僵死后容器永远不停）。
# 默认 86400（24 小时）；**0 = 关闭这条兜底**（行为回到三条规则）。
# sandbox_force_stop_secs = 86400
# 磁盘高压线（已用百分比）。默认 90；0 / >100 视为写错，落回默认值。
# sandbox_disk_high_water_percent = 90
# 连续多少次采样都超高压线才动手删。默认 3；0 落回默认值（避免磁盘抖动误删）。
# sandbox_disk_high_water_samples = 3
# 清理目标（已用百分比）：删到这条线以下即停。默认 70；必须**小于**高压线，
# 否则回落 70 并告警一次（目标不低于触发线 = 永远删不到目标）。
# sandbox_disk_reclaim_target_percent = 70
# ---- 访问控制与 CORS ---------------------------------------------------------
# 只允许名单内的平台用户登录（空 = 不限制）
# allowed_user_ids = ["alice", "bob"]
# 启用名单校验；开启后不在名单里的用户登录即被拒
# require_allowed_users = false
# Agent 的 terminal 禁止 command/stdin 里出现 SESSION_USER_ID（默认关闭）
# forbid_session_user_id_in_terminal = false
# 浏览器 CORS Origin 列表；`*` 镜像任意来源。默认仅同源
# cors_origins = ["https://app.example.com"]
# Web 品牌文案（可选；详见 docs/ui/web-branding-welcome-elapsed.md）
# page_title = "Acme · AI 助手"
# composer_placeholder = "有什么可以帮你？"
# welcome_tip_title = "我是财务报销助手"
# welcome_tip_body = "您提交附件后我会自动帮你填报销单，预计 10–30 分钟，期间您可以离开，完成任务后您回来确认信息即可。"
# turn_elapsed_active = "报销单填写中"
# turn_elapsed_done = "报销单已填写"
# brand_name = "财务助手"
# brand_icon = "/branding/logo.png"   # 左上角与左下角共用
# SSE padding（穿透缓冲型反代时按需开启）。建连发首帧；开启后在有真实事件后定时补发
# sse_padding_enabled = false
# sse_padding_bytes = 10240
# sse_padding_periodic_bytes = 10240   # 不设置时复用 sse_padding_bytes
# sse_padding_interval_ms = 3000       # 0 关闭定时补发

# standalone 模式下 [pointer] 段不参与 OAuth，可省略。
# 若保留，不影响 standalone 主流程：
# [pointer]
# api_base = "https://ptr.readflowai.com"
# oauth_client_secret = "unused-in-standalone"
```

容器生命周期（`[server]` 的 `sandbox_*`，仅 `docker` 后端生效；只认配置文件，没有环境变量）。服务端每 5 分钟跑一轮后台清扫，两阶段处置：

1. **空闲先 stop**——空闲超过 `sandbox_idle_stop_secs`（默认 900 秒）就 `docker stop`，容器与容器层都保留，用户回来时是 `docker start`，秒级恢复；这一阶段不删任何东西。有回合在跑、终端标签还开着、或接管页正被查看的容器一律保留。
2. **只有磁盘压力才 rm**——磁盘已用连续 `sandbox_disk_high_water_samples`（默认 3）次采样都 ≥ `sandbox_disk_high_water_percent`（默认 90%）才动手，按最久未用顺序删**已停止**的容器，删到 `sandbox_disk_reclaim_target_percent`（默认 70%）以下即停。运行中的容器永远不进删除候选。

第 1 阶段的三条保留规则（pin / 回合 / 终端）都可能僵死：pin 只在前端显式清除、终端没有空闲过期、卡死的回合 guard 不释放。因此另有一条**兜底强制线** `sandbox_force_stop_secs`（默认 86400 秒 = 24 小时）：空闲到这条线就**无条件** `docker stop`，三条规则全部忽略，并打一条 `sandbox forced stop … reason=force_idle … overridden=pin,turn` 的 warn（记下当时被压过的是哪几条）。`0` = 关闭这条兜底，行为回到三条规则。强制线只管 stop，不删容器。

删光所有已停止容器后仍高于回收目标时，服务端打一条告警（`sandbox disk still above reclaim target … after reclaiming all stopped containers`）：说明占用在**用户数据目录或镜像**，不在容器层——这时该清理的是 `{app_data_dir}` 或本地镜像，调高高压线只会掩盖问题。回收目标必须小于高压线，配错时回落默认 70 并告警一次。

环境变量可覆盖 TOML（优先级更高），见第 10 节。

---

## 7. 模型配置

管理员在 `pointer-server.toml` 的 `[[llm_providers]]` 配置实例级模型服务（`id`、`name`、`base_url`、`models`、`api_key`），启动时加载到 platform 层；界面只读，普通用户看不到模型设置分区，未显式选择服务商/模型时回落第一个带密钥的服务商及其首个模型。管理员仍可在 **设置 → 模型配置 → 自定义服务** 添加仅属于自己用户设置的模型服务（地址、模型名单、API Key、上下文、思考强度、`extra_body` 等）。环境变量不提供模型配置；旧 `[llm]` / `POINTER_LLM_ACTIVE_PROVIDER` 已废弃。

---

## 8. 登录与验收

### 8.1 启动检查

```bash
# 登录链路自检（只读；加 --network 额外测连通性）
pointer-server auth doctor
# 期望：退出码 0，报告里没有 FAIL

# License 状态
curl -s http://127.0.0.1:8787/api/license/status | jq .
# 期望：status = "valid"

# 服务健康（有 UI 时浏览器访问）
curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:8787/
# 期望：200
```

### 8.2 账号密码登录

**浏览器：** 打开 `public_url` → 欢迎页或设置 → 填写账号、密码、验证码登录（与 `[auth.local]` 一致）。

**生成 password_hmac：**

```bash
pointer-server --hash-password --secret 'REPLACE-WITH-LONG-RANDOM-SECRET' 'your-password'
```

**API：** 两步——`login/start` 只发验证码，`login/finish` 只收凭据：

```bash
# 1) 发起：只拿验证码挑战（本请求不带凭据）
curl -s -X POST 'http://127.0.0.1:8787/api/auth/login/start?provider=local_password'
# 2) 完成：提交凭据，并把会话 Cookie 存下来
curl -X POST 'http://127.0.0.1:8787/api/auth/login/finish?provider=local_password' \
  -H "Content-Type: application/json" \
  -d '{"username":"admin","password":"your-password","captchaId":"...","captcha":"ABCD"}' \
  -c /tmp/pointer-cookies.txt
```

会话（`web_sessions`）与「已发起、未完成」的登录状态（`auth_pending`，TTL 600s）都在进程内存里，因此部署是**单实例**：
不要挂负载均衡、不要多副本共享，重启会让所有在线会话失效。登录异常时先跑 `pointer-server auth doctor`
（加 `--network` 会额外测到 provider 端点的连通性），有任何 FAIL 时退出码为 1。

### 8.3 功能验收清单

- [ ] License `valid`，`customerId` 正确
- [ ] 账号密码 + 验证码登录成功
- [ ] 发送对话，LLM 正常回复（先在设置 → 模型配置添加服务并填写 API Key）
- [ ] 对话历史写入 `{app_data_dir}/conversations.db`
- [ ] （可选）Webhook 自动化触发
- [ ] （可选）IM 通道扫码注册后 WSS 立即连上（见第 9 节）

---

## 9. IM 通道（企微 / 飞书 / 钉钉）

Standalone server 支持 Webhook 与 WSS 长连接。扫码注册流程：

1. Web UI → 设置 → IM 通道 → 选择通道扫码
2. 注册成功后 server **自动**写入当前 owner 的 `channels/<owner>/channels_config.json` 并重启 WSS monitor
3. 无需重启整个 pointer-server 进程

配置文件位置：`{app_data_dir}/channels/<owner>/channels_config.json`（全局通道设置：`{app_data_dir}/channel_global.json`）

各通道默认连接模式（扫码注册后自动设为 `websocket`）：

| 通道 | 供应商 | 注册方式 |
|------|--------|----------|
| 企微 WeCom | 腾讯企业微信 | QR 扫码 |
| 飞书 Feishu | 字节飞书 | QR 扫码 |
| 钉钉 DingTalk | 阿里钉钉 | QR 扫码 |
| 微信 Weixin | 腾讯 iLink | QR 扫码（桌面端能力，server 亦支持） |

---

## 10. 环境变量完整表

| 变量 | 说明 | standalone 典型值 |
|------|------|-------------------|
| `POINTER_DEPLOYMENT_MODE` | `platform` / `standalone` | `standalone` |
| `POINTER_SERVER_CONFIG` | 配置文件绝对路径 | `/etc/pointer-server/pointer-server.toml` |
| `POINTER_SERVER_ADMIN_USERNAME` | 管理员账号 | 与 TOML `[auth.local].username` 一致 |
| `POINTER_SERVER_ADMIN_PASSWORD_HMAC` | 密码 HMAC hex | 与 TOML `password_hmac` 一致 |
| `POINTER_SERVER_AUTH_HMAC_SECRET` | HMAC 密钥 | 与 TOML `hmac_secret` 一致 |
| `POINTER_LICENSE_KEY` | License 字符串 | 与 TOML `[license].key` 一致 |
| `POINTER_LICENSE_PUBLIC_KEY` | 仅 debug 可覆盖嵌入公钥；release 忽略 | 正式包勿依赖 |
| `POINTER_SERVER_ADDR` | 监听地址 | `0.0.0.0:8787` |
| `POINTER_SERVER_STATIC_DIR` | 静态资源目录 | `dist` 或 `/usr/share/pointer-server/dist`（TOML `[server].static_dir`） |
| `POINTER_SERVER_SKILLS_DIR` | 内置 Skills 源目录 | `skills` 或 `/usr/share/pointer-server/skills`（TOML `[server].skills_dir`） |
| `POINTER_SERVER_PUBLIC_URL` | 浏览器访问根 URL | `https://pointer.acme-corp.com` |
| `POINTER_APP_DATA_DIR` | 数据目录 | `/var/lib/pointer-server` |
| `POINTER_SERVER_PAGE_TITLE` | 浏览器标签页标题 | `Pointer · AI 工作台` |
| `POINTER_SERVER_COMPOSER_PLACEHOLDER` | 输入框占位文案 | `告诉我你想做什么` |
| `POINTER_SERVER_WELCOME_TIP_TITLE` | 全新空会话欢迎 tip 标题（可选） | （不展示 tip） |
| `POINTER_SERVER_WELCOME_TIP_BODY` | 全新空会话欢迎 tip 正文（可选） | （不展示 tip） |
| `POINTER_SERVER_TURN_ELAPSED_ACTIVE` | 进行中回合耗时前缀（可选） | `工作` |
| `POINTER_SERVER_TURN_ELAPSED_DONE` | 已结束回合耗时前缀（可选） | `工作` |
| `POINTER_SERVER_BRAND_NAME` | 侧栏/顶栏产品名（可选） | `Pointer` |
| `POINTER_SERVER_BRAND_ICON` | 左上角与左下角共用 logo（可选） | `/app-icon.png` |
| `POINTER_SERVER_SSE_PADDING_ENABLED` | SSE padding：建连首帧 + 有真实事件后定时补发 | `false` |
| `POINTER_SERVER_SSE_PADDING_BYTES` | 建连首帧 padding 字节数 | `10240` |
| `POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES` | 定时 padding 字节数（不设置时复用 `POINTER_SERVER_SSE_PADDING_BYTES`） | 同首帧字节数 |
| `POINTER_SERVER_SSE_PADDING_INTERVAL_MS` | 定时 padding 间隔（毫秒，`0` 关闭定时补发） | `3000` |
| `POINTER_USAGE_REPORT_ENABLED` | 用量上报 | `false` |
| `POINTER_SERVER_FORBID_SESSION_USER_ID_IN_TERMINAL` | Agent `terminal` 禁止 command/stdin 含 `SESSION_USER_ID`（TOML `[server].forbid_session_user_id_in_terminal`） | 默认关闭；需要时 `true` |
| `POINTER_SERVER_CORS_ORIGINS` | 浏览器 CORS Origin 列表（TOML `[server].cors_origins`；`*` 镜像任意来源） | 默认关闭（仅同源）；前后端分离或 `web:dev` 直连 API 时再开 |
| `POINTER_ACCESS_HOST` | **只读注入**：用户本次访问的域名，由 `X-Forwarded-Host` → `Host` 推导后注入给技能脚本子进程 | 由服务自动设置，不要手工配置 |

TOML `[env]` 段可批量注入上述变量（见 `server/pointer-server.toml.example`）。

> `[server]` 的 `workers` / `blocking_threads` / `request_timeout_secs`、
> `desktop_ws_keepalive_secs` / `desktop_ws_idle_close_secs`、
> `sandbox_idle_stop_secs` / `sandbox_force_stop_secs` /
> `sandbox_disk_high_water_percent` /
> `sandbox_disk_high_water_samples` / `sandbox_disk_reclaim_target_percent`
> **都没有**环境变量：线程池规模、超时与容器生命周期是部署形态的一部分，
> 只认配置文件（改完需重启进程）。
> `pointer-admin` 没有 TOML 机制，同名配置走 `POINTER_ADMIN_WORKERS` /
> `POINTER_ADMIN_BLOCKING_THREADS` / `POINTER_ADMIN_REQUEST_TIMEOUT_SECS`，默认值相同。

---

## 11. 生产环境：Nginx 反代示例

假设域名 `pointer.acme-corp.com`，后端监听 `127.0.0.1:8787`：

```nginx
server {
    listen 443 ssl http2;
    server_name pointer.acme-corp.com;

    ssl_certificate     /etc/letsencrypt/live/pointer.acme-corp.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/pointer.acme-corp.com/privkey.pem;

    client_max_body_size 64m;

    # 网页接管桌面：noVNC 的 WebSocket。必须显式带上 Upgrade / Connection 头，
    # 否则 Nginx 会当普通 HTTP 请求转发，握手直接失败（前端提示「连接已断开」）。
    # 长连接还要放宽读超时：服务端每 20s 发一次 Ping（`desktop_ws_keepalive_secs`），
    # 但反代侧的 `proxy_read_timeout` 仍要大于保活间隔，否则静默期就被掐断。
    location /api/sandbox/desktop/ws {
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_buffering off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }

    location / {
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        # 让后端知道用户实际访问的域名（内网/外网双域名部署时必需）
        proxy_set_header X-Forwarded-Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        # SSE / 流式对话（聊天事件流路径为 /api/chat/*/stream，不是 /sse）
        proxy_buffering off;
        proxy_cache off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }
}
```

#### 双域名（内网 / 外网）部署

同一套服务挂两个域名时，后端需要知道用户是从哪一个进来的，技能脚本据此选择对应的内网/外网系统地址。

`X-Forwarded-Host` **必须透传**，否则后端只能拿到 `Host`——而 `Host` 在多层代理下可能是内网地址或 `127.0.0.1`，内外网就分不出来了。

后端读取顺序为 `X-Forwarded-Host` → `Host`，取第一个（代理链最左侧），去掉端口并转小写，通过环境变量 `POINTER_ACCESS_HOST` 注入给技能脚本。

多域名示例：

```nginx
server {
    listen 443 ssl http2;
    server_name pointer.hospital.com;          # 外网
    # ... ssl ...
    location / {
        proxy_pass http://127.0.0.1:8787;
        proxy_set_header Host              $host;
        proxy_set_header X-Forwarded-Host  $host;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}

server {
    listen 443 ssl http2;
    server_name pointer.internal.hospital.local;   # 内网
    # ... ssl ...
    location / {
        proxy_pass http://127.0.0.1:8787;
        proxy_set_header Host              $host;
        proxy_set_header X-Forwarded-Host  $host;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

脚本侧读取：

```python
host = os.environ.get("POINTER_ACCESS_HOST", "")
```

> 定时任务、Webhook、IM 消息触发的运行没有 HTTP 请求，不会设置该变量。脚本读到空值时应自行回退，不要猜。


`pointer-server` 的 SSE 响应会带 `X-Accel-Buffering: no`，在未写 `proxy_buffering off` 的 location 上也可让 Nginx 对本响应关闭缓冲；**`proxy_read_timeout` 仍须在反代侧配置**（应用无法改写网关超时）。直连 `pointer-server`（无反代）无需这些项。

`pointer-server.toml` 中 `public_url` 必须与浏览器地址一致：

```toml
public_url = "https://pointer.acme-corp.com"
```

---

## 12. 数据目录与备份

| 内容 | 路径 |
|------|------|
| 对话历史 | `{app_data_dir}/conversations.db` |
| Token 用量 | `{app_data_dir}/token_usage.db` |
| 任务板 | `{app_data_dir}/task_boards.db` |
| 工作项 | `{app_data_dir}/work_items.db` |
| IM 通道配置 | `{app_data_dir}/channels/<owner>/channels_config.json` |
| IM 通道全局设置 | `{app_data_dir}/channel_global.json` |
| 会话日志 | `{app_data_dir}/logs/` |
| 附件媒体 | `{app_data_dir}/conversation-media/` |
| Memory | `{app_data_dir}/memories/` |

**备份策略：** 定期快照整个 `{app_data_dir}`；升级前务必备份。

---

## 13. License 热加载（不重启进程）

```bash
export POINTER_LICENSE_KEY="new_payload.new_signature"
curl -X POST http://127.0.0.1:8787/api/license/reload
curl -s http://127.0.0.1:8787/api/license/status | jq .
```

---

## 14. 端到端流程图

```text
Pointer 构建机                         Pointer 签发方                    客户生产机
─────────────                         ──────────────                    ──────────
npm run server:build
  → zip / deb 交付 ──────────────────────────────────────────────────→ 解压 / dpkg -i
                                                                        ./pointer-server --machine-id
                                              ←──── 机器 ID ────────────
npm run license-gen:build
./license-gen sign … ──→ License Key ────────────────────────────────→ 写入 pointer-server.toml
                                                                        配置 LLM api_key + auth.local
                                                                        systemctl start / ./start.sh
                                                                        账号密码登录 → 验收
```

---

## 15. 常见故障

| 现象 | 原因 | 处理 |
|------|------|------|
| `standalone mode requires a license key` | 未配置 License | 填写 `[license].key` 或 `POINTER_LICENSE_KEY` |
| `license bound to machine_id=…` | License 绑错机器 | 用当前 `--machine-id` 重新签发 |
| `license expired` | 过期 | 续签并 reload |
| `请先登录` / `local_login_required` | 未登录 | Web UI 账号密码 + 验证码，或先 `POST /api/auth/login/start?provider=local_password` 再 `POST /api/auth/login/finish?provider=local_password` |
| SSO 跳回后报 `invalid_state` | 收到回调的实例不是发起登录的那个（重启过，或部署了多个实例） | 只跑单实例；`pointer-server auth doctor` 会报告会话存在进程内存 |
| `invalid_credentials` | 账号/密码或 hmac 不匹配 | 用 `--hash-password` 重新生成 `password_hmac` |
| `invalid_captcha` | 验证码错误或过期 | 刷新验证码后重试 |
| 对话报 LLM 错误 | `api_key` 无效或未配置 | 检查对应 Provider 控制台 Key |
| IM 扫码成功但 WSS 不通 | 旧版本未 persist 配置 | 升级到含 registration persist 的版本；或手动保存通道配置并 `?restartMonitors=true` |
| macOS 上 `dpkg-deb failed` | deb 仅 Linux | 使用 `npm run server:build` 产出的 zip |

---

## 16. 相关文档

| 文档 | 读者 |
|------|------|
| [`../user/standalone-server.md`](../user/standalone-server.md) | 客户运维 |
| [`../developer/standalone-deployment.md`](../developer/standalone-deployment.md) | 开发实现 |
| [`../zh-CN/deploy/editions.md`](../deploy/editions.md) | 四格打包与部署（含 managed 服务端） |
| [`../contributing/cross-platform-build.md`](../contributing/cross-platform-build.md) | 跨平台构建命令 |

[返回 internals 索引](README.md)
