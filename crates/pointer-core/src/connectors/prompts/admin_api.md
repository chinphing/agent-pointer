---
schema:
  type: object
  properties:
    method:
      type: string
      enum:
        - GET
        - POST
        - PUT
        - PATCH
        - DELETE
    path:
      type: string
      description: 以 /api/admin/ 开头的管理端接口路径，如 /api/admin/me
    query:
      type: object
      description: 可选查询参数（键值对）
      additionalProperties: true
    body:
      description: 可选 JSON 请求体
  required:
    - method
    - path
  additionalProperties: false
---

### `admin_api`

使用当前 Pointer 平台登录态调用管理端 `/api/admin/*` 接口。

- 只接受以 `/api/admin/` 开头的路径；禁止 `..`、绝对 URL、其他主机。
- 请求自动携带当前平台 access token（`Authorization: Bearer …`）。
- 权限由管理端服务端按当前用户角色强制校验；缺权限时返回 403。
- 先调用 `admin_help` 查看常用接口与参数。

#### 参数

- **`method`** — `GET` / `POST` / `PUT` / `PATCH` / `DELETE`
- **`path`** — 管理端路径，如 `/api/admin/users`
- **`query`** — 可选查询参数对象
- **`body`** — 可选 JSON 请求体

#### 结果

JSON：`{ "ok": boolean, "status": number, "body": any }`。
