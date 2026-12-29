/**
 * 连接器（Connector）API 类型。
 * 对应 Rust `pointer_core::connectors` 的序列化视图。
 */

export type ConnectorStatus = 'disabled' | 'needs-auth' | 'authorized' | 'enabled'

export interface ConnectorTokenSchemaField {
  key: string
  label: string
  label_en?: string | null
  type?: string | null
  required?: boolean
  placeholder?: string | null
  placeholder_en?: string | null
  description?: string | null
  description_en?: string | null
  defaultValue?: string | null
  helpText?: string | null
  helpText_en?: string | null
  helpUrl?: string | null
}

export interface ConnectorTokenSchema {
  title: string
  title_en?: string | null
  description?: string | null
  description_en?: string | null
  docUrl?: string | null
  docLabel?: string | null
  docLabel_en?: string | null
  fields: ConnectorTokenSchemaField[]
}

export interface ConnectorView {
  connectorId: string
  /** 市场元数据里的中文展示名；缺失时回退为包 id。 */
  name: string
  /** 市场元数据里的中文描述；缺失时为空串。 */
  description: string
  /** `mcp-oauth` / `mcp-token` / `mcp-server-side` / `mcp-stdio-cli` / `cli-only`。 */
  kind: string
  /** `oauth` / `token` / `server-side` / `cli`。 */
  authMode: string
  enabled: boolean
  status: ConnectorStatus
  skills: string[]
  tools: string[]
  /** token 连接器的凭证表单定义。 */
  tokenSchema?: ConnectorTokenSchema | null
  /** 已保存到本机凭证库的 token 字段 key（不返回明文）。 */
  tokenConfigured?: string[]
  /** 头像文件绝对路径（包内 `avatars/*` / `assets/avatar.png`）；无头像为 null。 */
  avatar?: string | null
}

export interface ConnectorAuthorizeStart {
  connectorId: string
  authorizeUrl: string
  state: string
  /** 端点免 OAuth（initialize 直接成功）：后端已启用，无需打开授权 URL。 */
  noAuth?: boolean
}

export type ConnectorCliStatus = 'connected' | 'disconnected' | 'unknown'

export type ConnectorCliActionState = 'idle' | 'running' | 'succeeded' | 'failed' | 'cancelled'

export interface ConnectorCliStatusView {
  status: ConnectorCliStatus
  versionOk: boolean | null
  /** CLI 是否已安装可用（版本满足，或无 versionCheck 时安装成功 / 已连接）。 */
  installed?: boolean
  /** 后台登录状态。 */
  authState?: ConnectorCliActionState
  /** 从登录输出里提取到的授权链接。 */
  authUrl?: string | null
  /** 登录流式输出（含 ASCII 二维码）。 */
  authOutput?: string
  /** 登录失败原因。 */
  authError?: string | null
  /** 后台安装状态。 */
  installState?: ConnectorCliActionState
  /** 安装流式输出。 */
  installOutput?: string
  /** 安装失败原因。 */
  installError?: string | null
}

export interface ConnectorCliActionStarted {
  started: boolean
}

export interface ConnectorCliCommandResult {
  success: boolean
  exitCode: number
  stdout: string
  stderr: string
  timedOut: boolean
  /** 失败时的人类可读错误（优先取 CLI JSON 输出的 error.message）。 */
  message?: string | null
}

/** 连接器市场中的一个可下载连接器包。 */
export interface ConnectorMarketItem {
  slug: string
  name: string
  description: string
  version: string
  hash: string
  sizeBytes: number
  /** `default_on` 表示下载后默认启用。 */
  activation: string
  installed: boolean
  installedVersion: string
  installedHash: string
  enabled: boolean
  /** 市场头像地址（控制面只在该版本有头像文件时下发）；空 / 缺省表示没有头像。 */
  avatarUrl?: string
}

export interface ConnectorMarketCatalog {
  connectors: ConnectorMarketItem[]
  catalogHash: string
}
