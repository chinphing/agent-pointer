import { saveChatAttachment } from './api'
import { mediaKindFromFile, mimeTypeFromFileName } from './attachmentSupport'
import type { AskUserFile } from './askUser'

/** One file the user picked, before it is copied into the conversation store. */
export interface AskUserPick {
  name: string
  sizeBytes: number
  /** Desktop: absolute path handed back by the system dialog. */
  path?: string
  /** Web: the browser `File`. */
  file?: File
}

function newAttachmentId(): string {
  const cryptoApi = globalThis.crypto as Crypto | undefined
  if (cryptoApi?.randomUUID) return cryptoApi.randomUUID()
  return `ask-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`
}

/** `<12-hex>_<name>` — the short id the stored file name carries. */
function shortIdFromRel(rel: string): string | undefined {
  const fileName = rel.split('/').pop() ?? ''
  const id = fileName.split('_')[0] ?? ''
  return /^[0-9a-f]{12}$/i.test(id) ? id.toLowerCase() : undefined
}

/**
 * Copy picked files into the conversation's attachment store and return the
 * references the answer carries.
 *
 * Same store the composer uses — nothing new is invented here. The difference
 * is only the handle the model gets: these files never become a chat message,
 * so there is no attachment manifest entry for them. A `pointer-media://`
 * reference resolves on its own, which is why it travels instead of an id.
 */
export async function storeAskUserFiles(
  conversationId: string,
  questionId: string,
  picks: AskUserPick[]
): Promise<AskUserFile[]> {
  const stored: AskUserFile[] = []
  for (const pick of picks) {
    const rel = await saveChatAttachment({
      conversationId,
      attachmentId: newAttachmentId(),
      fileName: pick.name,
      sourcePath: pick.path,
      file: pick.file
    })
    const mimeType = pick.file?.type?.trim() || mimeTypeFromFileName(pick.name)
    stored.push({
      question_id: questionId,
      name: pick.name,
      size_bytes: pick.sizeBytes,
      ref_uri: `pointer-media://${rel}`,
      attachment_id: shortIdFromRel(rel),
      // Same inference the composer runs before it persists: `File.type` on
      // web, extension on desktop. The backend echoes these back to the model
      // instead of re-reading the stored file.
      kind: mediaKindFromFile(pick.file ?? { name: pick.name, type: mimeType }),
      mime_type: mimeType,
      storage_rel_path: rel
    })
  }
  return stored
}
