<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { api, errText } from '../api'
import { useNotice } from '../lib/notice'
import { can } from '../store'

interface ResourceItem {
  id: string
  slug: string
  name: string
  enabled: boolean
}

type ColumnKey = 'skills' | 'experts'

const { t } = useI18n()
const { notice, flash } = useNotice()

const columns: { key: ColumnKey; kind: string; titleKey: string; hintKey: string }[] = [
  {
    key: 'skills',
    kind: 'skill',
    titleKey: 'recommendations.skillsTitle',
    hintKey: 'recommendations.skillsHint',
  },
  {
    key: 'experts',
    kind: 'plugin',
    titleKey: 'recommendations.expertsTitle',
    hintKey: 'recommendations.expertsHint',
  },
]

const selected = ref<Record<ColumnKey, string[]>>({ skills: [], experts: [] })
const resources = ref<Record<ColumnKey, ResourceItem[]>>({ skills: [], experts: [] })
const pick = ref<Record<ColumnKey, string>>({ skills: '', experts: '' })
const loading = ref(true)
const saving = ref(false)
const error = ref('')

const canWrite = computed(() => can('system:write'))

function labelFor(slug: string, col: ColumnKey): string {
  const item = resources.value[col].find((r) => r.slug === slug)
  if (!item) return slug
  return item.name && item.name !== item.slug ? `${item.name}（${item.slug}）` : slug
}

function addable(col: ColumnKey): ResourceItem[] {
  const chosen = new Set(selected.value[col])
  return resources.value[col].filter((r) => !chosen.has(r.slug))
}

function add(col: ColumnKey) {
  const slug = pick.value[col]
  if (!slug || selected.value[col].includes(slug)) return
  selected.value[col] = [...selected.value[col], slug]
  pick.value[col] = ''
}

function remove(col: ColumnKey, index: number) {
  selected.value[col] = selected.value[col].filter((_, i) => i !== index)
}

function move(col: ColumnKey, index: number, delta: number) {
  const list = [...selected.value[col]]
  const next = index + delta
  if (next < 0 || next >= list.length) return
  ;[list[index], list[next]] = [list[next], list[index]]
  selected.value[col] = list
}

async function load() {
  loading.value = true
  error.value = ''
  try {
    const [recs, skillsRes, pluginsRes] = await Promise.all([
      api.get('/api/admin/recommendations'),
      api.get('/api/admin/resources?kind=skill'),
      api.get('/api/admin/resources?kind=plugin'),
    ])
    selected.value = {
      skills: Array.isArray(recs?.skills) ? [...recs.skills] : [],
      experts: Array.isArray(recs?.experts) ? [...recs.experts] : [],
    }
    resources.value = {
      skills: Array.isArray(skillsRes?.items) ? skillsRes.items : [],
      experts: Array.isArray(pluginsRes?.items) ? pluginsRes.items : [],
    }
  } catch (e) {
    error.value = errText(e)
  } finally {
    loading.value = false
  }
}

async function save() {
  saving.value = true
  error.value = ''
  try {
    const res = await api.put('/api/admin/recommendations', {
      skills: selected.value.skills,
      experts: selected.value.experts,
    })
    selected.value = {
      skills: Array.isArray(res?.skills) ? [...res.skills] : [],
      experts: Array.isArray(res?.experts) ? [...res.experts] : [],
    }
    flash(t('recommendations.saved'))
  } catch (e) {
    error.value = errText(e)
  } finally {
    saving.value = false
  }
}

onMounted(load)
</script>

<template>
  <div class="spread">
    <div>
      <p class="muted small" style="margin: 0">{{ t('recommendations.subtitle') }}</p>
    </div>
    <button class="primary" :disabled="saving || loading || !canWrite" @click="save">
      {{ saving ? t('recommendations.saving') : t('recommendations.save') }}
    </button>
  </div>

  <div v-if="error" class="err" style="margin-top: 16px">{{ error }}</div>
  <div v-if="notice" class="okmsg" style="margin-top: 16px">{{ notice }}</div>
  <p v-if="!canWrite" class="small muted" style="margin-top: 12px">
    {{ t('recommendations.readonlyHint') }}
  </p>

  <div v-if="loading" class="muted small" style="margin-top: 16px">
    {{ t('app.loading') }}
  </div>
  <div
    v-else
    style="display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 16px; margin-top: 16px"
  >
    <section v-for="col in columns" :key="col.key" :data-recommendation-column="col.key">
      <h3 style="margin: 0 0 4px">{{ t(col.titleKey) }}</h3>
      <p class="small muted" style="margin: 0 0 12px">{{ t(col.hintKey) }}</p>

      <ol
        v-if="selected[col.key].length"
        style="margin: 0 0 12px; padding: 0; list-style: none"
      >
        <li
          v-for="(slug, index) in selected[col.key]"
          :key="slug"
          :data-recommendation-item="slug"
          style="
            display: flex;
            align-items: center;
            gap: 8px;
            padding: 6px 0;
            border-bottom: 1px solid var(--border, #eee);
          "
        >
          <span class="small muted" style="width: 20px">{{ index + 1 }}</span>
          <span
            style="
              flex: 1;
              min-width: 0;
              overflow: hidden;
              text-overflow: ellipsis;
              white-space: nowrap;
            "
          >{{ labelFor(slug, col.key) }}</span>
          <button
            class="tiny"
            :disabled="!canWrite || index === 0"
            :data-recommendation-move-up="slug"
            @click="move(col.key, index, -1)"
          >
            {{ t('recommendations.moveUp') }}
          </button>
          <button
            class="tiny"
            :disabled="!canWrite || index === selected[col.key].length - 1"
            :data-recommendation-move-down="slug"
            @click="move(col.key, index, 1)"
          >
            {{ t('recommendations.moveDown') }}
          </button>
          <button
            class="tiny"
            :disabled="!canWrite"
            :data-recommendation-remove="slug"
            @click="remove(col.key, index)"
          >
            {{ t('recommendations.remove') }}
          </button>
        </li>
      </ol>
      <p v-else class="small muted" style="margin: 0 0 12px">
        {{ t('recommendations.empty') }}
      </p>

      <div v-if="canWrite" class="row" style="gap: 8px">
        <select
          v-model="pick[col.key]"
          :data-recommendation-picker="col.key"
          style="flex: 1; min-width: 0"
        >
          <option value="">{{ t('recommendations.pickPlaceholder') }}</option>
          <option v-for="item in addable(col.key)" :key="item.slug" :value="item.slug">
            {{ item.name && item.name !== item.slug ? `${item.name}（${item.slug}）` : item.slug }}
          </option>
        </select>
        <button
          class="tiny"
          :disabled="!pick[col.key]"
          :data-recommendation-add="col.key"
          @click="add(col.key)"
        >
          {{ t('recommendations.add') }}
        </button>
      </div>
    </section>
  </div>
</template>
