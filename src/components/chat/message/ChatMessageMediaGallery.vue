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
  onDownloadAttachment,
  copyFilePath,
  onRevealInFinder
} = useChatAttachmentDisplay(() => props.attachments, () => chat.currentId)

async function onOpenAttachment(att: RenderableAttachment) {
  try {
    await openAttachmentWithSystemDefault(att, mediaSrc(att), chat.currentId)
  } catch (e) {
    console.warn('open attachment failed', e)
  }
}

/**
 * 每种附件都渲染同一组动作：打开 / 下载、复制路径、显示文件位置。
 * 动作组本身在 `lib/attachmentActions` 里，用户消息与助手消息共用一份。
 */
const actionsFor = useAttachmentActions({
  filePath,
  onOpen: onOpenAttachment,
  onDownload: onDownloadAttachment,
  onCopyPath: copyFilePath,
  onReveal: onRevealInFinder,
  onCopyFailed: () => chat.showUiToast(t('common.copyFailed'), 'error')
})

const alignClass = computed(() =>
  props.align === 'end' ? 'items-end' : 'items-start'
)
</script>

<template>
  <div
    v-if="attachments.length"
    class="flex flex-col gap-2 w-full"
    :class="alignClass"
  >
    <template v-for="att in attachments" :key="att.id">
      <div class="relative group/media-attachment">
        <ZoomableImage
          v-if="att.kind === 'image' && mediaSrc(att)"
          :src="mediaSrc(att)!"
          :alt="att.fileName"
        />
        <button
          v-else-if="showsWebDownloadOnly(att)"
          type="button"
          class="inline-flex max-w-full items-center gap-2 rounded-xl border border-border bg-muted/30 px-3 py-2 text-xs text-foreground cursor-pointer transition-colors hover:bg-muted/50"
          :title="t('chat.downloadFile', { name: att.fileName })"
          @click="onDownloadAttachment(att)"
        >
          <AttachmentFileIcon :file-name="att.fileName" :mime-type="att.mimeType" />
          <span class="truncate max-w-[200px]">{{ att.fileName }}</span>
          <Download class="h-3.5 w-3.5 shrink-0 text-muted" />
          <span class="shrink-0 text-muted">{{ t('chat.s_f26ef9') }}</span>
        </button>
        <div
          v-else-if="att.kind === 'audio'"
          class="flex flex-col gap-1 max-w-sm"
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
        <video
          v-else-if="att.kind === 'video' && mediaSrc(att)"
          controls
          preload="metadata"
          class="max-h-64 max-w-full rounded-xl border border-border"
          :src="mediaSrc(att)!"
        />
        <button
          v-else-if="isOpenableFileAttachment(att.kind)"
          type="button"
          class="inline-flex items-center gap-2 rounded-xl border border-border bg-muted/30 px-3 py-2 text-xs text-foreground cursor-pointer transition-colors hover:bg-muted/50"
          :title="t('chat.openFile', { name: att.fileName })"
          @click="onOpenAttachment(att)"
        >
          <AttachmentFileIcon :file-name="att.fileName" :mime-type="att.mimeType" />
          <span class="truncate max-w-[240px]">{{ att.fileName }}</span>
        </button>
        <div
          v-else
          class="inline-flex items-center gap-2 rounded-xl border border-border bg-muted/30 px-3 py-2 text-xs text-foreground"
        >
          <AttachmentFileIcon :file-name="att.fileName" :mime-type="att.mimeType" />
          <span class="truncate max-w-[240px]" :title="att.fileName">{{ att.fileName }}</span>
        </div>
        <ChatAttachmentActions :att="att" :actions="actionsFor(att)" />
      </div>
    </template>
  </div>
</template>
