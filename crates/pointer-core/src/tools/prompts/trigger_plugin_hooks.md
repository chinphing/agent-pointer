---
schema:
  type: object
  properties:
    plugin:
      type: string
      description: 服务端插件 id 或目录名
  required:
    - plugin
  additionalProperties: false
---

### `trigger_plugin_hooks`

主动触发一个服务端作用域插件中声明了 `ondemand: true` 的 `PostUserLogin` hook。

- 只能触发 server scope 插件；用户级/工作区级插件不可触发
- 插件没有 `ondemand: true` 的 hook 时会返回错误
- 执行环境与登录后 hook 一致：宿主进程、用户默认工作区、`POINTER_USER_ID` / `POINTER_USER_KEY` / `POINTER_WORKSPACE`
- 返回每条 hook 的 `exit_code`、`timed_out`、`duration_ms`、`stdout`、`stderr`、`error`

参数 `plugin` 可以是插件 manifest 的 `[plugin].id`，也可以是服务端插件目录名。
