# CWPT Auto Login（服务端作用域插件）

登录 Pointer 成功后，用 SSO 自动登录财务报销平台（cwpt.whuh.com），把会话
cookie 写入该用户的工作区，供后续技能直接复用，不必每次重新登录。

## 安装

把本目录整体拷到服务端插件根：

```bash
cp -R deploy/server-plugins/com.pointer.cwpt-login /var/lib/pointer/server-plugins/
```

服务端插件根默认 `{app_data}/server-plugins`，可用 `[plugins] server_dir` 覆盖。
目录不在任何用户挂载点内，普通用户在插件页看不到，沙箱里也读不到脚本。

## 触发

`hooks/hooks.json` 声明 `PostUserLogin`，登录成功（本地密码 / SSO / 平台回调）
后异步执行，不阻塞登录。

## 输入

| 来源 | 内容 |
|---|---|
| 环境变量 | `POINTER_USER_ID`、`POINTER_USER_KEY`、`POINTER_WORKSPACE`、`POINTER_APP_ROOT`、`POINTER_APP_DATA` |
| 参数 | `--user-id <uid> --workspace <path>` |

`login_id` 取 `POINTER_USER_ID` 去掉身份源前缀（`portal:fanwei1` → `fanwei1`）。

## 输出

`{workspace}/.cwpt/token.json`（0600）：

```json
{
  "base_url": "https://cwpt.whuh.com",
  "login_id": "fanwei1",
  "loginidweaver": "23442",
  "cookies": { "ecology_JSessionid": "...", "loginidweaver": "23442" },
  "issued_at": 1795885918
}
```

工作区在沙箱内是 `/data/workspaces/default`，技能读 `.cwpt/token.json` 即可复用会话。

## 依赖

只用 Python 3 标准库（`urllib` + `http.cookiejar`），不需要额外安装。

## 可配置环境变量

| 变量 | 默认 |
|---|---|
| `CWPT_BASE_URL` | `https://cwpt.whuh.com` |
| `CWPT_SSO_APPID` | `32b88cd9-83fe-4352-a73f-652f415faca1` |
