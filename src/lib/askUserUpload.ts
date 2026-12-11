import { saveChatAttachment } from './api'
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
    stored.push({
      question_id: questionId,
      name: pick.name,
      size_bytes: pick.sizeBytes,
      ref_uri: `pointer-media://${rel}`
    })
  }
  return stored
}
