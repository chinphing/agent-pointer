import type { RenderableAttachment } from './messageNormalizer'
import { getChatMediaLocalPath } from './tauri'
import { isTauriRuntime } from './runtime'

export function isUserFilesystemPath(path: string): boolean {
  const t = path.trim()
  if (t === '~' || t.startsWith('~/') || t.startsWith('~\\')) return true
  if (/^[A-Za-z]:[\\/]/.test(t)) return true
  return path.startsWith('/')
}

/**
 * 桌面端能当「本机路径」用的绝对路径。
 *
 * 只判断「是不是绝对路径」：这个字段由后端给，后端只在**宿主档位**（`EnvKind::Local`）
 * 才填 `localAbsPath`；容器档位下它一定是空的。前端不再自己按 `/data`、
 * `/home/pointer` 这些前缀猜环境——那套前缀表已经删掉，判定只有一处。
 */
export function isLocalAbsPath(path: string): boolean {
  return isUserFilesystemPath(path)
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
