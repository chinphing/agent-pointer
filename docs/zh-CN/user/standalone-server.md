# 独立部署 standalone-server

[English](../../en/user/standalone-server.md) | 简体中文

pointer-server 可脱离官方平台独立部署。下面从安装包开始。本地构建（未绑定控制面）**不必**向签发方申请 License。官方 standalone 安装包仍要 License，见文末。两种包的差别在 [which-build.md](which-build.md)，装好后再看。

---

## 快速开始

### 1. 安装

以 Linux `.deb` 为例（包名以实际交付为准）：

```bash
sudo dpkg -i pointer-server_0.1.0_amd64.deb
```

安装后常用路径：

| 内容 | 路径 |
|------|------|
| 可执行文件 | `/usr/bin/pointer-server` |
| 配置目录 | `/etc/pointer-server/` |
| 配置示例 | `/etc/pointer-server/pointer-server.toml.example` |
| 正式配置 | `/etc/pointer-server/pointer-server.toml` |
| systemd 服务 | `pointer-server` |

### 2. 编辑配置

```bash
sudo cp /etc/pointer-server/pointer-server.toml.example /etc/pointer-server/pointer-server.toml
sudo vi /etc/pointer-server/pointer-server.toml
```

最小配置示例：

```toml
[deployment]
mode = "standalone"

[auth.local]
username = "admin"
hmac_secret = "replace-with-long-random-secret"
# Generate with: pointer-server --hash-password --secret '<hmac_secret>' '<password>'
password_hmac = "..."

# Unbound (non-official) builds do not require [license]. Official packages do — see below.

[usage]
report_enabled = false

[server]
addr = "0.0.0.0:8787"
public_url = "https://pointer.example.com"
# Browser tab title (optional; default Pointer · AI 工作台)
# page_title = "Acme · AI 助手"
# Composer placeholder (optional; default 告诉我你想做什么)
# composer_placeholder = "有什么可以帮你？"
# Empty-conversation tip (optional; only on brand-new empty chats)
# welcome_tip_title = "我是财务报销助手"
# welcome_tip_body = "您提交附件后我会自动帮你填报销单，预计 10–30 分钟，期间您可以离开，完成任务后您回来确认信息即可。"
# Turn elapsed chip prefixes (optional; default 工作 →「工作 N m SS s」)
# turn_elapsed_active = "报销单填写中"
# turn_elapsed_done = "报销单已填写"
# Brand name / logo (optional; top-left & bottom-left share brand_icon)
# brand_name = "财务助手"
# brand_icon = "/branding/logo.png"
# SSE padding 注释帧（穿透缓冲型防火墙/反向代理；默认关闭，需要时显式开启 sse_padding_enabled = true）
# 建连发首帧 padding；开启后还会在有真实事件后定时补发（默认 3000ms，0 关闭），避免中途小事件卡在代理缓冲区
# sse_padding_enabled = false
# sse_padding_bytes = 10240
# sse_padding_periodic_bytes = 10240   # 不设置时复用 sse_padding_bytes
# sse_padding_interval_ms = 3000
# Agent terminal：禁止 command/stdin 出现 SESSION_USER_ID（默认关闭）
# forbid_session_user_id_in_terminal = true
app_data_dir = "/var/lib/pointer"
```

生成登录密码摘要（写入 `[auth.local].password_hmac`）：

```bash
/usr/bin/pointer-server --hash-password --secret 'replace-with-long-random-secret' 'your-password'
# 输出：password_hmac = "...."
```

### 4. 启动

```bash
sudo systemctl enable --now pointer-server
sudo systemctl status pointer-server
```

浏览器打开配置的 `public_url`（本机可先用 `http://localhost:8787`）→ 用账号、密码、验证码登录 → **设置 → 模型配置** 添加服务并填写 API Key → 开始对话。

设置里的模型服务与桌面客户端的自定义服务相同：可改地址、模型名单、密钥、上下文、最大输出、思考强度和视觉等能力。

### Web 品牌文案（可选）

在 `[server]` 中可覆盖标签页标题、输入框占位、全新空会话欢迎 tip、回合耗时前缀与品牌名/图标（`page_title` / `composer_placeholder` / `welcome_tip_*` / `turn_elapsed_*` / `brand_name` / `brand_icon`）。对应环境变量见下方「环境变量」表。行为说明见开发者文档旁的 [`../ui/web-branding-welcome-elapsed.md`](../ui/web-branding-welcome-elapsed.md)。

---

## 官方 standalone 安装包的 License

自建（未绑定控制面）跳过本节。只有官方签名的 `pointer-server` 才会在启动时强制校验。

### 首次部署时获取机器绑定（仅官方包）

```bash
/usr/bin/pointer-server --machine-id-json
```

把输出发给 License 签发方。

## License 机制

### License 是什么

License 是 Ed25519 签名的 JSON 字符串，格式为 `base64(payload).base64(signature)`，包含：

- `customer_id`：客户标识
- `expires_at`：过期时间戳
- `features`：许可的功能（如 `chat`, `webhook`, `channels`）
- `max_seats`：最大用户数（可选）
- `machine_id`：绑定的机器 token（`fp1:…` 或 legacy os id，可选）
- `machine_board_fp` / `machine_cloud_fp`：漂移锚点（v2，OS 重装后仍可验证）

### License 验证流程

```
启动时 → 读取 license key → 解包 payload → Ed25519 验签
  → 检查过期 → 检查机器绑定 → 通过 → 正常运行
```

### 如何判断 License 状态

```bash
curl http://localhost:8787/api/license/status
```

返回示例：

```json
{
  "status": "valid",
  "customerId": "acme",
  "expiresAt": 1893455999,
  "features": ["chat", "webhook"],
  "machineBound": true,
  "currentMachineId": "fp1:a1b2c3..."
}
```

`status` 可能的值：

| 值 | 说明 |
|----|------|
| `valid` | 正常 |
| `expired` | 已过期 |
| `notConfigured` | 未配置 License |
| `invalid` | 签名无效 |
| `machineMismatch` | 机器不匹配 |

### 热加载 License（不重启）

```bash
# 设置新 key
export POINTER_LICENSE_KEY="new_payload.new_signature"
# 热加载
curl -X POST http://localhost:8787/api/license/reload
```

---

## 新机器部署完整流程

```
客户方                              签发方（管理员）
──────                              ─────────────────
1. 安装交付的 pointer-server 安装包
2. 获取绑定信息：
   /usr/bin/pointer-server --machine-id-json > identity.json
    ──── 把 identity.json 发给签发方 ─→
                                    3. 签发绑定 License
    ←──── 收到 License Key ─────────
4. 写入 /etc/pointer-server/pointer-server.toml：
   [license]
   key = "base64_payload.base64_signature"
5. systemctl enable --now pointer-server → 成功
```

---

## 管理员登录

> 员工和管理员日常怎么登录、登录不进去怎么查，见 [登录 Pointer](login.md)；这一节是配置与接口层面的细节。

Standalone **不走**官网云电脑 `code/state` 换码。支持：

1. **第三方 SSO**：门户签发短时票后打开 `https://{public_url}/api/auth/callback/portal?ticket=<ticket>`（配置见开发者文档 [standalone-local-login.md](../developer/standalone-local-login.md)）。
2. **账号密码 + 图形验证码**（运维备用）：

```bash
# 1) 发起登录：只返回验证码挑战
curl -s -X POST 'http://localhost:8787/api/auth/login/start?provider=local_password'
# → {"provider":"local_password","kind":"local_password","captcha":{"captchaId":"...","imageSvg":"<svg>...</svg>"}}

# 2) 提交凭据登录（验证码看 SVG）
curl -X POST 'http://localhost:8787/api/auth/login/finish?provider=local_password' \
  -H "Content-Type: application/json" \
  -c /tmp/pointer-cookies.txt \
  -d '{"username":"admin","password":"your-password","captchaId":"...","captcha":"ABCD"}'
```

`GET /api/auth/providers` 返回已启用的登录方式——登录页渲染的就是这份列表。

成功后服务端返回 `Set-Cookie`（`pointer_web_session`），后续请求自动带 Session。
验证码不对返回 `401 invalid_captcha`，账号或密码不对返回 `401 invalid_credentials`。

登录入口默认限流（`[auth.rate_limit]`）：超限时返回 **429**，body 是纯文本错误码 —— `rate_limited`（同一 IP 每分钟 `login/start` 次数超限）、`too_many_attempts`（该 IP 刚失败过，正在冷却）、`login_capacity_reached`（在途登录过多）。等几秒再试即可；前面挂了反向代理时，要把代理地址写进 `trusted_proxies`，否则所有用户共用代理 IP 的额度。

**只支持单实例**：Web 会话与「已发起、未完成」的登录状态都存在进程内存里。重启会让所有在线会话失效；
也不能部署两个实例（或前面挂负载均衡）——在一个实例上发起的登录，另一个实例无法完成，页面会被弹回登录页或报 `invalid_state`。

**上线前自检**：先跑只读检查 `pointer-server auth doctor`（加 `--network` 会额外测试到各 provider 端点的连通性；加 `--exchange` 会对每个 `oauth2_userinfo` / `oidc` provider 发一次假 code 的 token 请求）。
它按「项 → 结论 → 修复建议」逐条输出，有任何 FAIL 时退出码为 1。

配置：`[auth.local]`（密码）与可选的 `[auth.providers.<id>]`（`kind = "token_lookup"`，第三方跳转）。
旧版 `admin_token` 已废弃并忽略。

---

## 模型配置

模型服务分两层：

- **实例级平台服务**：管理员在 `pointer-server.toml` 的 `[[llm_providers]]` 配置，重启生效。所有登录用户都能在对话里使用；界面只读，普通用户看不到模型设置分区，管理员可在 **设置 → 模型配置** 查看并设为默认。
- **自定义服务**：管理员登录后打开 **设置 → 模型配置 → 自定义服务**，添加服务商并填写 API Key。与桌面客户端自定义服务相同，可配置服务 ID、名称、API 地址、模型名单、密钥，以及上下文、最大输出、思考强度、视觉等能力，扩展参数 `extra_body`（本地 / vLLM 等根级采样参数）和单模型覆盖。保存后写入该管理员的用户设置，密钥加密存储，不共享给其他用户。

实例级配置示例：

```toml
[[llm_providers]]
id = "qwen"
name = "千问"
base_url = "https://dashscope.aliyuncs.com/compatible-mode/v1"
api_key = "sk-..."
models = ["qwen3.5-plus"]
# 可选：根级扩展参数（发请求时展平到 chat/completions 根级，与 temperature 同级）
extra_body = { repetition_penalty = 1.1, top_p = 0.8 }

# 可选：按模型覆盖（写入 modelConfigs[model].extraBody，与模板模型参数共存）
[llm_providers.model_extra_body."qwen3.5-plus"]
top_p = 0.9
```

`extra_body` / `model_extra_body` 只接受非空对象；空对象或非对象视作未设置。`api_key` 明文写在配置文件里，请限制文件权限。旧版 `[llm]` 段会被忽略。

更多参数说明见 [`../llm/model-thinking-api.md`](../llm/model-thinking-api.md)。

---

## 浏览器里的限制

`pointer-server` 提供的是**同一套界面**，但浏览器不是桌面壳：少数**本机 OS 能力**在 Web 端没有等价物；另一些能力「能用，但走的是服务端通道」。分开列清楚。

### 完全不可用

| 能力 | 表现 |
|------|------|
| **在 Finder / 文件管理器里显示** | 入口隐藏；唯一仍可见的路径是会话右键菜单，点了提示「网页端不支持在 Finder 中显示」 |
| **用默认应用打开文件** | 工作区里没有「使用默认应用打开」按钮；工作区外的本地文件提示「网页端无法打开工作区外的本地文件」 |
| **系统级目录选择器** | 浏览器没有 OS 原生选目录框；改用应用内选择器浏览 `workspaces` 下的项目子目录（可新建）；只填项目名也会自动建 `workspaces/{slug}` |
| **自动更新器** | Web 端没有更新概念 —— 更新的是 `pointer-server` 本身，由你重新部署 |
| **托盘图标** | 只有桌面端有，浏览器没有等价物 |
| **云主机商店** | 设置里没有「云主机」分区（该分区只在**桌面端且非 standalone**时出现） |

> 新建目录：接口层在 Web 端没有实现（桌面端才有），但当前界面**没有暴露入口** —— 你不会看到「不能建目录」的报错，只是没有地方可建。

### 方式不同，但可用

| 能力 | Web 端怎么做 |
|------|--------------|
| **附件** | 桌面端引用本地路径，Web 端改为 **multipart 上传**（同一套大小上限，默认 100 MB） |
| **打开附件 / 媒体** | 桌面端交给系统默认应用；Web 端是**浏览器下载**或新窗口预览 |
| **终端** | 可用，而且是真正的服务端 PTY。**但它跑在 `pointer-server` 所在主机的工作区目录里**，不是浏览器的本机 |
| **电脑操控（computer）** | 可用，同样作用于 **`pointer-server` 主机**的桌面 |
| **插件导入** | 桌面端选目录 / zip；Web 端改为填路径或上传 zip |
| **Webhook 入站** | 只在 Web / 服务端出现（桌面端的「自动化」里没有这一块） |
| **登录态** | 桌面端存在本机凭据里；Web 端是**每浏览器一份 HttpOnly Cookie** —— 换个浏览器就要重新登录 |

### 另外两条容易误判的

- **平台下发的项对非管理员只读**：模型配置里的「平台服务」对所有非平台管理员都是只读的。这**不是 Web 端特有的限制**，桌面端同样如此
- **共享设置与连接仍受管理员门控**：用平台账号登录时，非管理员看不到「智能体 / 模型 / 系统设置 / 连接 / 调试」；**工作区面板与偏好等个人设置**任意已登录用户可用

---

## 数据目录

通过 `[server].app_data_dir` 指定所有运行时数据的根目录：

| 内容 | 路径 |
|------|------|
| 对话历史 | `{app_data_dir}/conversations.db` |
| Token 用量 | `{app_data_dir}/token_usage.db` |
| 任务板 | `{app_data_dir}/task_boards.db` |
| 工作项 | `{app_data_dir}/work_items.db` |
| 会话日志 | `{app_data_dir}/logs/` |
| 附件媒体 | `{app_data_dir}/conversation-media/` |
| Memory | `{app_data_dir}/memories/` |

---

## 环境变量

| 变量 | 说明 | 默认值 |
|------|------|--------|
| `POINTER_DEPLOYMENT_MODE` | `platform` / `standalone` | `platform` |
| `POINTER_SERVER_ADMIN_USERNAME` | 管理员账号 | 无 |
| `POINTER_SERVER_ADMIN_PASSWORD_HMAC` | 密码 HMAC-SHA256 hex | 无 |
| `POINTER_SERVER_AUTH_HMAC_SECRET` | 计算 password_hmac 的密钥 | 无 |
| `POINTER_LICENSE_KEY` | License key 字符串 | 无 |
| `POINTER_LICENSE_PUBLIC_KEY` | **仅 debug 二进制**可覆盖编译嵌入的公钥；正式 release 包忽略此变量 | 无 |
| `POINTER_USAGE_REPORT_ENABLED` | 是否上报用量 | `false`（standalone） |
| `POINTER_SERVER_PUBLIC_URL` | 服务公网地址 | 自动推断 |
| `POINTER_SERVER_PAGE_TITLE` | 浏览器标签页标题（`index.html` `<title>`） | `Pointer · AI 工作台` |
| `POINTER_SERVER_COMPOSER_PLACEHOLDER` | 输入框默认提示文案（写入 `pointer-composer-placeholder` meta） | `告诉我你想做什么` |
| `POINTER_SERVER_COMPOSER_ADD_MENU_ENABLED` | 输入框 `+` 是否打开加号扩展菜单；`false` 时 `+` 直接打开附件选择器（仅 Web） | `true` |
| `POINTER_SERVER_WELCOME_TIP_TITLE` | 全新空会话欢迎 tip 标题（可选） | （不展示 tip） |
| `POINTER_SERVER_WELCOME_TIP_BODY` | 全新空会话欢迎 tip 正文（可选） | （不展示 tip） |
| `POINTER_SERVER_TURN_ELAPSED_ACTIVE` | 进行中回合耗时前缀（可选） | `工作` |
| `POINTER_SERVER_TURN_ELAPSED_DONE` | 已结束回合耗时前缀（可选） | `工作` |
| `POINTER_SERVER_BRAND_NAME` | 侧栏/顶栏产品名（可选） | `Pointer` |
| `POINTER_SERVER_BRAND_ICON` | 左上角与左下角共用 logo（可选） | `/app-icon.png` |
| `POINTER_SERVER_SSE_PADDING_ENABLED` | SSE padding（穿透缓冲型反代）：建连首帧 + 有真实事件后定时补发 | `false` |
| `POINTER_SERVER_SSE_PADDING_BYTES` | 建连首帧 padding 字节数 | `10240` |
| `POINTER_SERVER_SSE_PADDING_PERIODIC_BYTES` | 定时 padding 字节数（不设置时复用 `POINTER_SERVER_SSE_PADDING_BYTES`） | 同首帧字节数 |
| `POINTER_SERVER_SSE_PADDING_INTERVAL_MS` | 定时 padding 间隔（毫秒，`0` 关闭定时补发） | `3000` |
| `POINTER_APP_DATA_DIR` | 数据目录 | OS 默认 |
| `POINTER_SERVER_STATIC_DIR` | Web UI `dist/` 目录 | 自动探测（含 deb 的 `/usr/share/pointer-server/dist`） |
| `POINTER_SERVER_SKILLS_DIR` | 内置 Skills 源目录 | 自动探测（含 deb 的 `/usr/share/pointer-server/skills`） |
| `POINTER_SERVER_ALLOWED_USER_IDS` | 平台用户白名单 | 空 |
| `POINTER_SERVER_CORS_ORIGINS` | 浏览器 CORS 允许的 Origin（逗号分隔；`*` 镜像任意来源） | 关闭（仅同源） |

> 这里是**精选子集**。完整键表 —— 含 `require_allowed_users`、`forbid_session_user_id_in_terminal`、`[webhooks] bearer_token`、`[auth.providers.<id>]` 登录 provider、`[env]` 与 `[[mcp_servers.server]]` —— 见 [独立部署开发文档](../developer/standalone-deployment.md) 的「配置参考」。

---

## 常见问题

### Q: 启动报 "standalone mode requires a license key"

未配置 License。在 `[license].key` 中设置有效的 License key。

### Q: 启动报 "license bound to machine_id=... but this machine is ..."

License 绑定了其他机器，需要申请当前机器的 License。运行 `/usr/bin/pointer-server --machine-id-json` 获取完整绑定信息。

### Q: 提示「请先登录」

Standalone 下未登录 Web 会话。打开页面用账号密码 + 验证码登录；确认 `[auth.local]` 已配置且 `password_hmac` 与 `hmac_secret` 匹配。

### Q: 登录后无法对话 / 没有模型

让管理员在 `pointer-server.toml` 配置 `[[llm_providers]]` 后重启，或在 **设置 → 模型配置** 添加自定义服务并填写 API Key。旧 `[llm]` 段不会生效。

---

## 相关

| 文档 | 说明 |
|------|------|
| [独立部署开发文档](../developer/standalone-deployment.md) | 完整配置参考、License 模块、API 端点（开发向） |
| [standalone 本地登录](../developer/standalone-local-login.md) | 第三方 SSO 短时票与账号密码登录 |
| [模型服务商](model-providers.md) | 模型服务配置的用户向说明 |
