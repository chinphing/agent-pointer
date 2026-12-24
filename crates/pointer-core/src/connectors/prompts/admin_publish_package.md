---
schema:
  type: object
  properties:
    kind:
      type: string
      enum:
        - skill
        - plugin
        - connector
    path:
      type: string
      description: 本地目录或已打好的 .zip 文件路径
    slug:
      type: string
      description: 资源标识（同 slug 再次发布即更新）
    version:
      type: string
      description: 可选版本号；不传由服务端自动递增 patch
    name:
      type: string
    description:
      type: string
    activation:
      type: string
      enum:
        - optional
        - default_on
    library:
      type: string
      enum:
        - org
        - user
      description: 仅技能：落盘库（默认 user）
    visibility:
      type: string
      enum:
        - all
        - none
        - keep
    dryRun:
      type: boolean
      description: 只校验并打包，不上传
  required:
    - kind
    - path
    - slug
  additionalProperties: false
---

### `admin_publish_package`

把本地技能 / 插件 / 连接器目录（或 zip）发布到 Pointer 官网控制面
（`POST /api/admin/market/publish`），复用当前平台登录态。

打包规则与服务端一致：技能 / 插件 zip 顶层加 `<slug>/`，连接器保持根目录
（根目录必须有 `mcp.json` 或 `cli.json`）；单文件上限技能 5 MiB、插件/连接器
20 MiB；最多 2000 条目；跳过 `.git`、`__pycache__`、`.DS_Store`、`*.pyc` 等缓存。

#### 参数

- **`kind`** — `skill` / `plugin` / `connector`
- **`path`** — 本地目录或 `.zip`
- **`slug`** — 资源标识
- **`version`** — 可选；缺省由服务端自动取下一个 patch 版本
- **`name` / `description` / `activation` / `library` / `visibility`** — 可选元数据
- **`dryRun`** — `true` 时只校验并返回字段、条目数与包大小，不发请求

#### 结果

JSON：`{ "ok": boolean, "status": number, "body": any }`；`dryRun` 时返回
`{ "ok": true, "dryRun": true, "fields": {...}, "entries": number, "bytes": number }`。
