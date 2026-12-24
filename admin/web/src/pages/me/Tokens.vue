<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { api, errText } from '../../api'
import { when } from '../../lib/format'

const { t } = useI18n()

/**
 * 权限分组：技能与插件各三档（读取 / 上传 / 发布）。
 * 令牌只能申请当前用户自己拥有的权限，后端还会再校验一次。
 */
const SCOPE_GROUPS = [
  {
    key: 'skill',
    labelKey: 'tokens.groupSkill',
    scopes: [
      { scope: 'skill:read', labelKey: 'tokens.scopeRead' },
      { scope: 'skill:write', labelKey: 'tokens.scopeWrite' },
      { scope: 'skill:publish', labelKey: 'tokens.scopePublish' },
    ],
  },
  {
    key: 'plugin',
    labelKey: 'tokens.groupPlugin',
    scopes: [
      { scope: 'plugin:read', labelKey: 'tokens.scopeRead' },
      { scope: 'plugin:write', labelKey: 'tokens.scopeWrite' },
      { scope: 'plugin:publish', labelKey: 'tokens.scopePublish' },
    ],
  },
]

const ALL_SCOPES = SCOPE_GROUPS.flatMap((g) => g.scopes.map((s) => s.scope))

const SCOPE_LABELS: Record<string, string> = {
  'skill:read': 'tokens.scopeSkillRead',
  'skill:write': 'tokens.scopeSkillWrite',
  'skill:publish': 'tokens.scopeSkillPublish',
  'plugin:read': 'tokens.scopePluginRead',
  'plugin:write': 'tokens.scopePluginWrite',
  'plugin:publish': 'tokens.scopePluginPublish',
}

function scopeText(scopes: string[] | undefined): string {
  return (scopes || []).map((s) => (SCOPE_LABELS[s] ? t(SCOPE_LABELS[s]) : s)).join(' / ')
}

interface TokenRow {
  id: string
  name: string
  prefix: string
  scopes: string[]
  createdAt: number
  expiresAt: number | null
  lastUsedAt: number | null
}

const items = ref<TokenRow[]>([])
const loading = ref(true)
const error = ref('')
const notice = ref('')

// 表单：默认全选权限、有效期 90 天。
const formOpen = ref(false)
const name = ref('')
const scopes = ref<string[]>([...ALL_SCOPES])
const expiresInDays = ref(90)
const saving = ref(false)
const formError = ref('')

const canSubmit = computed(
  () => !saving.value && name.value.trim().length > 0 && scopes.value.length > 0
)

// 创建成功后只展示这一次的明文。
const createdToken = ref('')
const copied = ref(false)
const copyError = ref('')

async function load() {
  loading.value = true
  error.value = ''
  try {
    const res = await api.get('/api/admin/tokens')
    items.value = res.items || []
  } catch (e) {
    error.value = errText(e)
  } finally {
    loading.value = false
  }
}

function openForm() {
  formOpen.value = true
  formError.value = ''
  notice.value = ''
  name.value = ''
  scopes.value = [...ALL_SCOPES]
  expiresInDays.value = 90
}

function cancelForm() {
  formOpen.value = false
  formError.value = ''
  name.value = ''
  scopes.value = [...ALL_SCOPES]
  expiresInDays.value = 90
}

function toggleScope(scope: string) {
  const i = scopes.value.indexOf(scope)
  if (i >= 0) scopes.value.splice(i, 1)
  else scopes.value.push(scope)
}

async function submit() {
  formError.value = ''
  notice.value = ''
  if (!name.value.trim()) {
    formError.value = t('tokens.nameRequired')
    return
  }
  if (!scopes.value.length) {
    formError.value = t('tokens.scopeRequired')
    return
  }
  saving.value = true
  try {
    const res = await api.post('/api/admin/tokens', {
      name: name.value.trim(),
      scopes: scopes.value,
      // 0 = 永不过期（后端同义处理缺省与 0）。
      expiresInDays: expiresInDays.value,
    })
    createdToken.value = res.token || ''
    copied.value = false
    copyError.value = ''
    formOpen.value = false
    name.value = ''
    scopes.value = [...ALL_SCOPES]
    expiresInDays.value = 90
    await load()
  } catch (e) {
    formError.value = errText(e)
  } finally {
    saving.value = false
  }
}

function closeCreated() {
  createdToken.value = ''
  copied.value = false
  copyError.value = ''
}

async function copyToken() {
  copyError.value = ''
  try {
    if (!navigator.clipboard?.writeText) throw new Error('clipboard unavailable')
    await navigator.clipboard.writeText(createdToken.value)
    copied.value = true
  } catch {
    copyError.value = t('tokens.copyFailed')
  }
}

async function revoke(row: TokenRow) {
  if (!window.confirm(t('tokens.revokeConfirm', { name: row.name }))) return
  error.value = ''
  notice.value = ''
  try {
    await api.del(`/api/admin/tokens/${row.id}`)
    notice.value = t('tokens.revoked')
    await load()
  } catch (e) {
    error.value = errText(e)
  }
}

onMounted(load)
</script>

<template>
  <div class="me-page">
    <section class="me-card">
      <div class="me-card-head">
        <div>
          <div class="me-card-title">{{ t('tokens.title') }}</div>
          <div class="me-card-sub">{{ t('tokens.subtitle') }}</div>
        </div>
        <button v-if="!formOpen" class="btn primary" type="button" @click="openForm">
          {{ t('tokens.new') }}
        </button>
      </div>

      <form v-if="formOpen" class="token-form" @submit.prevent="submit">
        <label class="token-field">
          <span class="token-label">{{ t('tokens.name') }}</span>
          <input
            v-model="name"
            type="text"
            maxlength="128"
            :placeholder="t('tokens.namePlaceholder')"
          />
        </label>

        <div class="token-field">
          <span class="token-label">{{ t('tokens.scopes') }}</span>
          <div class="token-groups">
            <div v-for="g in SCOPE_GROUPS" :key="g.key" class="token-group">
              <span class="token-group-name">{{ t(g.labelKey) }}</span>
              <label v-for="s in g.scopes" :key="s.scope" class="token-check">
                <input
                  type="checkbox"
                  :checked="scopes.includes(s.scope)"
                  @change="toggleScope(s.scope)"
                />
                <span>{{ t(s.labelKey) }}</span>
              </label>
            </div>
          </div>
        </div>

        <label class="token-field token-expiry">
          <span class="token-label">{{ t('tokens.expires') }}</span>
          <select v-model.number="expiresInDays">
            <option :value="30">{{ t('tokens.days30') }}</option>
            <option :value="90">{{ t('tokens.days90') }}</option>
            <option :value="365">{{ t('tokens.days365') }}</option>
            <option :value="0">{{ t('tokens.never') }}</option>
          </select>
        </label>

        <div v-if="formError" class="err" style="margin: 0">{{ formError }}</div>

        <div class="row" style="gap: 10px">
          <button type="submit" class="btn primary" :disabled="!canSubmit">
            {{ saving ? t('tokens.creating') : t('tokens.create') }}
          </button>
          <button type="button" class="btn" :disabled="saving" @click="cancelForm">
            {{ t('common.cancel') }}
          </button>
        </div>
      </form>

      <div v-if="error" class="err" style="margin-top: 12px">{{ error }}</div>
      <div v-if="notice" class="okmsg" style="margin-top: 12px">{{ notice }}</div>

      <div v-if="loading" class="empty">{{ t('common.loading') }}</div>
      <div v-else-if="!items.length" class="empty me-empty">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden>
          <path d="M12 3l7 3v5c0 4.4-2.9 8.2-7 9.5C7.9 19.2 5 15.4 5 11V6z" stroke-linejoin="round" />
          <path d="M9.5 11.5l1.8 1.8 3.4-3.6" stroke-linecap="round" stroke-linejoin="round" />
        </svg>
        <p>{{ t('tokens.empty') }}</p>
      </div>
      <table v-else class="table me-table">
        <thead>
          <tr>
            <th>{{ t('tokens.colName') }}</th>
            <th>{{ t('tokens.colPrefix') }}</th>
            <th>{{ t('tokens.colScopes') }}</th>
            <th>{{ t('tokens.colCreated') }}</th>
            <th>{{ t('tokens.colLastUsed') }}</th>
            <th>{{ t('tokens.colExpires') }}</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in items" :key="row.id">
            <td>{{ row.name }}</td>
            <td class="mono">{{ row.prefix }}…</td>
            <td class="small">{{ scopeText(row.scopes) }}</td>
            <td class="mono small">{{ when(row.createdAt) }}</td>
            <td class="mono small">
              {{ row.lastUsedAt ? when(row.lastUsedAt) : t('tokens.neverUsed') }}
            </td>
            <td class="mono small">
              {{ row.expiresAt ? when(row.expiresAt) : t('tokens.never') }}
            </td>
            <td>
              <button class="btn tiny danger" type="button" @click="revoke(row)">
                {{ t('tokens.revoke') }}
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </section>

    <div v-if="createdToken" class="modal-mask" @click.self="closeCreated">
      <div class="modal">
        <h2>{{ t('tokens.tokenTitle') }}</h2>
        <p class="muted small">{{ t('tokens.tokenHint') }}</p>
        <pre class="token-plain mono">{{ createdToken }}</pre>
        <div v-if="copyError" class="err" style="margin-top: 8px">{{ copyError }}</div>
        <div class="modal-actions">
          <button class="btn" type="button" @click="copyToken">
            {{ copied ? t('tokens.copied') : t('tokens.copy') }}
          </button>
          <button class="btn primary" type="button" @click="closeCreated">
            {{ t('common.close') }}
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.token-form {
  display: flex;
  flex-direction: column;
  gap: 14px;
  max-width: 520px;
}
.token-field {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin: 0;
}
.token-label {
  font-size: 12px;
  color: var(--muted);
}
.token-field input[type='text'] {
  height: 34px;
}
.token-groups {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.token-group {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 14px;
}
.token-group-name {
  font-size: 13px;
  color: var(--muted);
  min-width: 36px;
}
.token-check {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  margin: 0;
  font-size: 13px;
  color: var(--fg);
  cursor: pointer;
}
.token-check input {
  width: auto;
  margin: 0;
}
.token-expiry select {
  max-width: 180px;
}
.token-plain {
  margin-top: 12px;
  padding: 10px;
  border: 1px solid var(--line);
  border-radius: 8px;
  overflow: auto;
  white-space: pre-wrap;
  word-break: break-all;
}
</style>
