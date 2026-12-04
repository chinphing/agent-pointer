import type { RenderableAttachment } from './messageNormalizer'
import { getChatMediaLocalPath } from './tauri'
import { isTauriRuntime } from './runtime'

/**
 * 容器档位里 agent 看到的挂载点（guest 坐标），宿主上没有这些目录。
 *
 * 来源：`crates/pointer-core/src/env/mounts.rs` 的 `GUEST_DATA`（`/data`）与
 * `GUEST_HOME`（`/home/pointer`）。附件里出现这两个前缀时是**容器内**坐标，
 * 本机打不开、也定位不到，不能当本机路径用。
 */
const GUEST_CONTAINER_ROOTS = ['/data', '/home/pointer'] as const

/** 是否是容器内挂载点路径（guest 坐标，不是本机路径）。 */
export function isGuestContainerPath(path: string): boolean {
  const t = path.trim()
  return GUEST_CONTAINER_ROOTS.some(root => t === root || t.startsWith(`${root}/`))
}

export function isUserFilesystemPath(path: string): boolean {
  const t = path.trim()
  if (t === '~' || t.startsWith('~/') || t.startsWith('~\\')) return true
  if (/^[A-Za-z]:[\\/]/.test(t)) return true
  return path.startsWith('/')
}

/**
 * 桌面端能当「本机路径」用的绝对路径。
 *
 * 容器档位的 guest 坐标（`/data/...`、`/home/pointer/...`）在这台机器上不存在，
 * 直接算「没有本机路径」，让调用方走会话侧解析，而不是点了才报错。
 */
export function isLocalAbsPath(path: string): boolean {
  if (!isUserFilesystemPath(path)) return false
  if (isTauriRuntime() && isGuestContainerPath(path)) return false
  return true
}

/** Resolve a chat attachment to an absolute on-disk path (desktop only). */
export async function resolveAttachmentAbsPath(
  att: Pick<RenderableAttachment, 'localAbsPath' | 'storageRelPath' | 'mediaRef'>,
  conversationId?: string | null
): Promise<string | null> {
  const local = att.localAbsPath?.trim()
  if (local && isLocalAbsPath(local)) return local

  const rel = att.storageRelPath?.trim()
  if (rel && isTauriRuntime()) {
    try {
      return await getChatMediaLocalPath(rel, conversationId)
    } catch (err) {
      console.warn('resolveAttachmentAbsPath: storage rel failed', rel, err)
    }
  }

  const ref = att.mediaRef?.trim()
  if (ref && isLocalAbsPath(ref)) return ref

  return null
}

export async function prefetchAttachmentAbsPaths(
  attachments: RenderableAttachment[]
): Promise<Record<string, string>> {
  const out: Record<string, string> = {}
  await Promise.all(
    attachments.map(async att => {
      const abs = await resolveAttachmentAbsPath(att)
      if (abs) out[att.id] = abs
    })
  )
  return out
}
