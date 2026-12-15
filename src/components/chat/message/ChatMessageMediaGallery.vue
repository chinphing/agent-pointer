<script setup lang="ts">
import { useI18n } from 'vue-i18n'

const { t } = useI18n()

import { computed } from 'vue'
import { Download } from 'lucide-vue-next'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'
import ChatAttachmentActions from './ChatAttachmentActions.vue'
import { useAttachmentActions } from '../../../lib/attachmentActions'
import ChatAudioPlayer from './ChatAudioPlayer.vue'
import ChatAudioTranscript from './ChatAudioTranscript.vue'
import ZoomableImage from './ZoomableImage.vue'
import AttachmentFileIcon from '../AttachmentFileIcon.vue'
import { showsWebDownloadOnly } from '../../../lib/chatAttachmentLoad'
import { useChatAttachmentDisplay } from '../../../composables/useChatAttachmentDisplay'
import {
  isOpenableFileAttachment,
  openAttachmentWithSystemDefault
} from '../../../lib/openAttachment'
import { useChatStore } from '../../../stores/chat'

const props = defineProps<{
  attachments: RenderableAttachment[]
  align?: 'start' | 'end'
}>()

const chat = useChatStore()

const {
  mediaSrc,
  filePath,
  isMissing,
  onDownloadAttachment,
  copyFilePath,
  onRevealInFinder
} = useChatAttachmentDisplay(
  () => props.attachments,
  () => chat.currentId,
  reportAttachmentError
)

/**
 * 后端会给出「文件不存在: /path」这种具体原因。缺文件是已经探测过的主路径
 * （见 `isMissing`），走到这里基本是竞态，用本地化文案；其它错误原样透出。
 */
function reportAttachmentError(message: string) {
  chat.showUiToast(
    message.includes('文件不存在') ? t('chat.attachmentMissing') : message,
    'error'
  )
}

async function onOpenAttachment(att: RenderableAttachment) {
  try {
    await openAttachmentWithSystemDefault(att, mediaSrc(att), chat.currentId)
  } catch (e) {
    reportAttachmentError(e instanceof Error ? e.message : String(e))
  }
}

/**
 * 每种附件都渲染同一组动作：打开 / 下载、复制路径、显示文件位置。
 * 动作组本身在 `lib/attachmentActions` 里，用户消息与助手消息共用一份。
 */
const actionsFor = useAttachmentActions({
  filePath,
  isMissing,
  onOpen: onOpenAttachment,
  onDownload: onDownloadAttachment,
  onCopyPath: copyFilePath,
  onReveal: onRevealInFinder,
  onCopyFailed: () => chat.showUiToast(t('common.copyFailed'), 'error')
})

const alignClass = computed(() =>
  props.align === 'end' ? 'items-end' : 'items-start'
)

type AttachmentLayout = 'image' | 'video' | 'compact'

/**
 * 图片 / 视频是大面积内容，动作浮层压在右上角不影响识别。
 * 音频、文件胶囊、网页端下载胶囊是紧凑行，动作改成排在右侧，不再盖住文件名。
 * 顺序与原渲染分支一致，保证没有预览的图片 / 视频仍然落到紧凑行。
 */
function layoutOf(att: RenderableAttachment): AttachmentLayout {
  if (att.kind === 'image' && mediaSrc(att)) return 'image'
  if (showsWebDownloadOnly(att)) return 'compact'
  if (att.kind === 'audio') return 'compact'
  if (att.kind === 'video' && mediaSrc(att)) return 'video'
  return 'compact'
}

/**
 * 文件胶囊 / 网页端下载胶囊固定 280px：同一条消息里的胶囊右边缘才对得齐，
 * 长文件名在胶囊内部省略而不是把整行撑宽。
 * 音频行按播放器（220–280）自己撑开，保留 min-w 不参与对齐。
 */
function compactRowWidthClass(att: RenderableAttachment): string {
  return !showsWebDownloadOnly(att) && att.kind === 'audio' ? 'min-w-[280px]' : 'w-[280px]'
}

/** 网页端紧凑行的胶囊本身就是下载按钮，菜单里不再重复一个「下载」。 */
function inlineActionsFor(att: RenderableAttachment) {
  const actions = actionsFor(att)
  return showsWebDownloadOnly(att) ? actions.filter(action => action.key !== 'download') : actions
}
</script>

<template>
  <div
    v-if="attachments.length"
    class="flex flex-col gap-2 w-full"
    :class="alignClass"
  >
    <template v-for="att in attachments" :key="att.id">
      <div class="relative group/media-attachment">
        <!-- 图片 / 视频：动作浮层压在右上角，不占布局。 -->
        <template v-if="layoutOf(att) === 'image'">
          <ZoomableImage
            :src="mediaSrc(att)!"
            :alt="att.fileName"
          />
          <ChatAttachmentActions :att="att" :actions="actionsFor(att)" />
        </template>
        <template v-else-if="layoutOf(att) === 'video'">
          <video
            controls
            preload="metadata"
            class="max-h-64 max-w-full rounded-xl border border-border"
            :src="mediaSrc(att)!"
          />
          <ChatAttachmentActions :att="att" :actions="actionsFor(att)" />
        </template>
        <!-- 紧凑行（下载胶囊 / 音频 / 文件胶囊）：内容 + 右侧行内动作，文件类固定 280×38。 -->
        <div
          v-else
          class="attachment-compact-row flex items-center min-h-[38px]"
          :class="compactRowWidthClass(att)"
        >
          <div
            v-if="att.kind === 'audio'"
            class="flex flex-1 min-w-0 items-center gap-2"
          >
            <div
              class="flex flex-1 flex-col gap-1 max-w-sm"
              :class="align === 'end' ? 'items-end' : 'items-start'"
            >
              <ChatAudioPlayer
                :variant="align === 'end' ? 'user' : 'default'"
                :src="mediaSrc(att)"
              />
              <ChatAudioTranscript
                v-if="att.derivedText?.trim()"
                :text="att.derivedText.trim()"
                :align="align === 'end' ? 'end' : 'start'"
              />
            </div>
            <ChatAttachmentActions
              :att="att"
              :actions="inlineActionsFor(att)"
              variant="inline"
            />
          </div>
          <!-- 文件胶囊：⋯ 嵌在胶囊内部，不单独占一列。 -->
          <div
            v-else
            class="attachment-compact-file flex flex-1 min-w-0 items-center rounded-xl border border-border bg-muted/30 pr-1"
            :class="showsWebDownloadOnly(att) || isOpenableFileAttachment(att.kind) ? 'transition-colors hover:bg-muted/50' : ''"
          >
            <button
              v-if="showsWebDownloadOnly(att)"
              type="button"
              class="inline-flex min-w-0 flex-1 items-center gap-2 py-2 pl-3 pr-1 text-xs text-foreground cursor-pointer"
              :title="t('chat.downloadFile', { name: att.fileName })"
              @click="onDownloadAttachment(att)"
            >
              <AttachmentFileIcon :file-name="att.fileName" :mime-type="att.mimeType" />
              <span class="truncate">{{ att.fileName }}</span>
              <Download class="h-3.5 w-3.5 shrink-0 text-muted" />
              <span class="shrink-0 text-muted">{{ t('chat.s_f26ef9') }}</span>
            </button>
            <!-- 文件已经不在了（原位引用被清理）：不再摆一个点了只会失败的按钮。 -->
            <div
              v-else-if="isMissing(att)"
              class="inline-flex min-w-0 flex-1 items-center gap-2 py-2 pl-3 pr-1 text-xs text-muted"
              :title="att.fileName"
            >
              <AttachmentFileIcon :file-name="att.fileName" :mime-type="att.mimeType" />
              <span class="truncate">{{ att.fileName }}</span>
              <span class="shrink-0">{{ t('chat.attachmentMissing') }}</span>
            </div>
            <button
              v-else-if="isOpenableFileAttachment(att.kind)"
              type="button"
              class="inline-flex min-w-0 flex-1 items-center gap-2 py-2 pl-3 pr-1 text-xs text-foreground cursor-pointer"
              :title="t('chat.openFile', { name: att.fileName })"
              @click="onOpenAttachment(att)"
            >
              <AttachmentFileIcon :file-name="att.fileName" :mime-type="att.mimeType" />
              <span class="truncate">{{ att.fileName }}</span>
            </button>
            <div
              v-else
              class="inline-flex min-w-0 flex-1 items-center gap-2 py-2 pl-3 pr-1 text-xs text-foreground"
            >
              <AttachmentFileIcon :file-name="att.fileName" :mime-type="att.mimeType" />
              <span class="truncate" :title="att.fileName">{{ att.fileName }}</span>
            </div>
            <ChatAttachmentActions
              :att="att"
              :actions="inlineActionsFor(att)"
              variant="inline"
            />
          </div>
        </div>
      </div>
    </template>
  </div>
</template>
