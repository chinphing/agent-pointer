<script setup lang="ts">
import { useI18n } from 'vue-i18n'

const { t } = useI18n()

import { computed, ref } from 'vue'
import { parseMarkdown } from '../../../lib/markdownConfig'
import { Clock, Download, Flag, User } from 'lucide-vue-next'
import type { ChatMessage } from '../../../types/chat'
import type { RenderableAttachment } from '../../../lib/messageNormalizer'
import ChatAttachmentActions from './ChatAttachmentActions.vue'
import ChatAudioPlayer from './ChatAudioPlayer.vue'
import ChatAudioTranscript from './ChatAudioTranscript.vue'
import ZoomableImage from './ZoomableImage.vue'
import AttachmentFileIcon from '../AttachmentFileIcon.vue'
import SummonChip from '../SummonChip.vue'
import { skillAvatarSrc, skillOrgAvatarSrc } from '../../../lib/summonAvatars'
import {
  cronPromptParts,
  splitSkillInjections,
  userMessageDisplayContent
} from '../../../lib/messageNormalizer'
import MessageFooterActions from './MessageFooterActions.vue'
import { useMarkdownCodeCopy } from '../../../composables/useMarkdownCodeCopy'
import { useMarkdownCharts } from '../../../composables/useMarkdownCharts'
import { useMarkdownSvgs } from '../../../composables/useMarkdownSvgs'
import { useMarkdownMermaid } from '../../../composables/useMarkdownMermaid'
import { useMarkdownExternalLinks } from '../../../composables/useMarkdownExternalLinks'
import { attachmentsForMessageRender } from '../../../lib/messageNormalizer'
import { showsWebDownloadOnly } from '../../../lib/chatAttachmentLoad'
import { useChatAttachmentDisplay } from '../../../composables/useChatAttachmentDisplay'
import {
  isOpenableFileAttachment,
  openAttachmentWithSystemDefault
} from '../../../lib/openAttachment'
import { useAttachmentActions } from '../../../lib/attachmentActions'
import { isConversationNavUserMessage } from '../../../lib/conversationNav'
import { useChatStore } from '../../../stores/chat'
import { useMessageMilestoneStore } from '../../../stores/messageMilestones'
import { useSkillsStore } from '../../../stores/skills'

const props = defineProps<{ message: ChatMessage }>()
const chat = useChatStore()
const milestones = useMessageMilestoneStore()
const skillsStore = useSkillsStore()

/**
 * 引用的技能 chip：合并 `uiBindings.skillIds`（发送时记录）与消息末尾的
 * `<skill>` 注入块（历史消息 / 后端注入后也有正文块），展示中文名并去重。
 */
const skillRefs = computed(() => {
  const out: { id: string; name: string; avatarSrc: string | null }[] = []
  const seenIds = new Set<string>()
  const seenNames = new Set<string>()
  const localFor = (id: string, fallback: string) =>
    skillsStore.skills.find(
      skill => skill.id === id || skill.name === fallback || skill.displayName === fallback
    )
  const availableFor = (id: string, fallback: string) =>
    skillsStore.available.find(
      skill => skill.id === id || skill.slug === id || skill.name === fallback
    )
  const displayNameOf = (id: string, fallback: string): string => {
    const local = localFor(id, fallback)
    const available = availableFor(id, fallback)
    return local?.displayName?.trim() || local?.name || available?.name || fallback || id
  }
  const avatarSrcOf = (id: string, fallback: string): string | null => {
    const local = localFor(id, fallback)
    if (local?.avatar) return skillAvatarSrc(local.id, local.avatar)
    const available = availableFor(id, fallback)
    if (available && (available.avatarUrl ?? '').trim()) {
      return skillOrgAvatarSrc(available.slug)
    }
    return null
  }
  const push = (id: string, fallback: string) => {
    const key = id.trim()
    if (!key || seenIds.has(key)) return
    const name = displayNameOf(key, fallback)
    if (seenNames.has(name)) return
    seenIds.add(key)
    seenNames.add(name)
    out.push({ id: key, name, avatarSrc: avatarSrcOf(key, fallback) })
  }
  for (const id of props.message.uiBindings?.skillIds ?? []) push(id, id)
  for (const skill of splitSkillInjections(props.message.content).skills) {
    const local = skillsStore.skills.find(
      item => item.name === skill.name || item.displayName === skill.name || item.id === skill.name
    )
    push(local?.id ?? skill.name, skill.name)
  }
  return out
})

const canMarkMilestone = computed(() => isConversationNavUserMessage(props.message))
const milestoneOn = computed(() => {
  const convId = chat.currentId?.trim() ?? ''
  if (!convId) return false
  return milestones.isMilestone(convId, props.message.id)
})
const milestonePending = computed(() => {
  const convId = chat.currentId?.trim() ?? ''
  if (!convId) return false
  return milestones.isPending(convId, props.message.id)
})

function onToggleMilestone() {
  const convId = chat.currentId?.trim() ?? ''
  if (!convId || !canMarkMilestone.value || milestonePending.value) return
  void milestones.setMilestone(convId, props.message.id, !milestoneOn.value)
}

const bodyRef = ref<HTMLElement | null>(null)

const displayContent = computed(() => userMessageDisplayContent(props.message))

/** 定时任务消息：固定提示词折叠成只读 chip，任务自己的提示词仍走正文。 */
const cronParts = computed(() => cronPromptParts(props.message))

const html = computed(() => parseMarkdown(displayContent.value))

const attachments = computed(() => attachmentsForMessageRender(props.message))

const {
  mediaSrc,
  filePath,
  isMissing,
  onDownloadAttachment,
  copyFilePath,
  onRevealInFinder
} = useChatAttachmentDisplay(attachments, () => chat.currentId, reportAttachmentError)

/**
 * 缺文件是已经探测过的主路径（`isMissing`），走到这里基本是竞态，用本地化文案；
 * 其它错误（权限、后端拒绝）原样透出，别把有用的原因吞掉。
 */
function reportAttachmentError(message: string) {
  chat.showUiToast(
    message.includes('文件不存在') ? t('chat.attachmentMissing') : message,
    'error'
  )
}

useMarkdownCodeCopy(bodyRef, () => html.value)
useMarkdownCharts(bodyRef, () => html.value)
useMarkdownSvgs(bodyRef, () => html.value)
useMarkdownMermaid(bodyRef, () => html.value)
useMarkdownExternalLinks(bodyRef, () => html.value)

async function onOpenAttachment(att: RenderableAttachment) {
  try {
    await openAttachmentWithSystemDefault(att, mediaSrc(att), chat.currentId)
  } catch (e) {
    reportAttachmentError(e instanceof Error ? e.message : String(e))
  }
}

/**
 * 每种附件都渲染同一组动作：打开 / 下载、复制路径、显示文件位置。
 * 与助手消息共用 `lib/attachmentActions` 里的同一份实现。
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

type AttachmentLayout = 'image' | 'video' | 'compact'

/**
 * 图片 / 视频是大面积内容，动作浮层压在右上角不影响识别。
 * 音频、文件胶囊、网页端下载胶囊是紧凑行，动作改成排在右侧，不再盖住文件名。
 * 顺序与原渲染分支一致（用户气泡的视频不看预览地址，直接整块渲染）。
 */
function layoutOf(att: RenderableAttachment): AttachmentLayout {
  if (att.kind === 'image' && mediaSrc(att)) return 'image'
  if (showsWebDownloadOnly(att)) return 'compact'
  if (att.kind === 'audio') return 'compact'
  if (att.kind === 'video') return 'video'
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
  <div class="chat-hover-root relative chat-column flex justify-end">
    <div class="relative max-w-[85%] min-w-0 w-fit flex flex-col items-end gap-2">
      <div
        class="message-avatar-slot absolute left-full ml-2 top-0 w-8 h-8 rounded-lg shrink-0 flex items-center justify-center bg-hover border border-border"
        :title="t('skills.sourceUser')"
      >
        <User class="w-4 h-4 text-muted" />
      </div>

      <div
        v-if="attachments.length"
        class="flex flex-col items-end gap-2 w-full"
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
              <div
                class="w-full max-w-sm rounded-xl border border-border bg-muted/30 px-3 py-2"
              >
                <p class="text-[11px] text-muted mb-1 truncate" :title="att.fileName">{{ att.fileName }}</p>
                <video
                  v-if="mediaSrc(att)"
                  controls
                  preload="metadata"
                  class="w-full max-h-64 rounded-lg"
                  :src="mediaSrc(att)!"
                />
              </div>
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
                  class="flex flex-1 flex-col gap-1 items-end max-w-sm"
                >
                  <ChatAudioPlayer
                    variant="user"
                    :src="mediaSrc(att)"
                  />
                  <ChatAudioTranscript
                    v-if="att.derivedText?.trim()"
                    :text="att.derivedText.trim()"
                    align="end"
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

      <div
        v-if="skillRefs.length || cronParts || displayContent"
        class="message-user-stamp w-fit max-w-full"
      >
        <div
          class="message-user-bubble w-fit max-w-full rounded-2xl panel-elevated break-words text-foreground"
        >
          <!-- 引用的技能 chip：与输入框 chip 一致，只读展示在气泡内正文上方。 -->
          <div
            v-if="skillRefs.length"
            class="skill-ref-chips flex max-w-full flex-wrap items-center gap-1.5"
            :class="displayContent || cronParts ? 'mb-1.5' : ''"
          >
            <SummonChip
              v-for="ref in skillRefs"
              :key="ref.id"
              kind="skill"
              :label="ref.name"
              :title="ref.name"
              :seed="ref.id"
              :avatar-src="ref.avatarSrc"
              readonly
            />
          </div>
          <!-- 定时任务固定提示词：只读 chip，不再展开。 -->
          <div
            v-if="cronParts"
            class="flex flex-col items-end gap-2"
          >
            <span
              class="cron-fixed-prompt-chip inline-flex max-w-[220px] items-center gap-1.5 rounded-lg border border-border bg-muted/40 px-2 py-1 text-xs text-foreground"
            >
              <span
                class="flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-[4px] bg-muted text-muted"
              >
                <Clock class="h-3 w-3" />
              </span>
              <span class="min-w-0 truncate">{{ t('chat.cronFixedPrompt') }}</span>
            </span>
          </div>
          <div
            v-if="displayContent"
            ref="bodyRef"
            class="md-body md-body-flow"
            v-html="html"
          />
        </div>
        <MessageFooterActions
          class="justify-end"
          :created-at="message.createdAt"
          :copy-text="displayContent"
          :show-copy="true"
        >
          <template #extra>
            <button
              v-if="canMarkMilestone"
              type="button"
              class="message-action-btn disabled:opacity-40"
              :class="milestoneOn ? 'text-accent' : 'text-muted hover:text-foreground'"
              :title="milestoneOn ? t('chat.unmarkMilestone') : t('chat.markMilestone')"
              :aria-pressed="milestoneOn"
              :disabled="milestonePending"
              @click="onToggleMilestone"
            >
              <Flag class="w-3 h-3" :fill="milestoneOn ? 'currentColor' : 'none'" />
            </button>
          </template>
        </MessageFooterActions>
      </div>
      <div
        v-else-if="canMarkMilestone"
        class="message-user-stamp"
      >
        <div class="message-footer-actions justify-end">
          <button
            type="button"
            class="message-action-btn disabled:opacity-40"
            :class="milestoneOn ? 'text-accent' : 'text-muted hover:text-foreground'"
            :title="milestoneOn ? t('chat.unmarkMilestone') : t('chat.markMilestone')"
            :aria-pressed="milestoneOn"
            :disabled="milestonePending"
            @click="onToggleMilestone"
          >
            <Flag class="w-3 h-3" :fill="milestoneOn ? 'currentColor' : 'none'" />
          </button>
        </div>
      </div>
    </div>
  </div>
</template>
