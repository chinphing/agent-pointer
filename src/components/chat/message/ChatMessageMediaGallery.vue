<script setup lang="ts">
import { useI18n } from 'vue-i18n'

const { t } = useI18n()

import { computed } from 'vue'
import { Clipboard, Download, ExternalLink, FolderOpen } from 'lucide-vue-next'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'
import ChatAttachmentActions, {
  type ChatAttachmentAction
} from './ChatAttachmentActions.vue'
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
import { isTauriRuntime } from '../../../lib/runtime'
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

/** 复制附件路径：失败要看得见，菜单按钮本身没有别的反馈位。 */
async function onCopyFilePath(att: RenderableAttachment) {
  if (!(await copyFilePath(att))) chat.showUiToast(t('common.copyFailed'), 'error')
}

/**
 * 每种附件都渲染同一组动作：打开 / 下载、复制路径、在 Finder 中显示。
 *
 * 桌面端「下载」本来就是用系统默认程序打开（`downloadAttachment` 与
 * `openAttachmentWithSystemDefault` 同一条路），所以只留一个入口，不重复两个按钮。
 * 复制路径 / 在访达中显示依赖本机绝对路径：没有路径时一开始就不出现。
 */
function actionsFor(att: RenderableAttachment): ChatAttachmentAction[] {
  const desktop = isTauriRuntime()
  const actions: ChatAttachmentAction[] = [
    desktop
      ? {
          key: 'open',
          label: t('chat.open'),
          title: t('chat.openFile', { name: att.fileName }),
          icon: ExternalLink,
          run: () => onOpenAttachment(att)
        }
      : {
          key: 'download',
          label: t('chat.s_f26ef9'),
          title: t('chat.downloadFile', { name: att.fileName }),
          icon: Download,
          run: () => onDownloadAttachment(att)
        }
  ]
  if (filePath(att)) {
    actions.push({
      key: 'copy-path',
      label: t('chat.s_87f5fb'),
      title: t('chat.s_87f5fb'),
      icon: Clipboard,
      run: () => onCopyFilePath(att)
    })
    if (desktop) {
      actions.push({
        key: 'reveal',
        label: t('workspace.revealInFinder'),
        title: t('workspace.revealInFinder'),
        icon: FolderOpen,
        run: () => onRevealInFinder(att)
      })
    }
  }
  return actions
}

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
