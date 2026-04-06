<template>
  <BaseModal
    :visible="true"
    :title="$t('platform.openai.importDialog.title')"
    :show-close="true"
    :close-on-overlay="!isImporting"
    :close-on-esc="!isImporting"
    :body-scroll="true"
    modal-class="max-w-[600px]"
    @close="handleClose"
  >
    <div class="animate-fade-in">
      <!-- Info -->
      <div class="mb-5 flex items-start gap-3 rounded-lg border border-accent/20 bg-accent/10 p-4">
        <svg class="mt-0.5 h-5 w-5 shrink-0 text-accent" viewBox="0 0 24 24" fill="currentColor">
          <path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-6h2v6zm0-8h-2V7h2v2z"/>
        </svg>
        <p class="text-[13px] leading-relaxed text-text-secondary">{{ $t('platform.openai.importDialog.info') }}</p>
        <button
          @click="showFormatModal = true"
          class="shrink-0 rounded p-1 text-text-muted hover:bg-accent/20 hover:text-accent transition-colors"
          v-tooltip="$t('platform.openai.importDialog.formatExample')"
        >
          <svg class="h-4 w-4" viewBox="0 0 24 24" fill="currentColor">
            <path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 17h-2v-2h2v2zm2.07-7.75l-.9.92C13.45 12.9 13 13.5 13 15h-2v-.5c0-1.1.45-2.1 1.17-2.83l1.24-1.26c.37-.36.59-.86.59-1.41 0-1.1-.9-2-2-2s-2 .9-2 2H8c0-2.21 1.79-4 4-4s4 1.79 4 4c0 .88-.36 1.68-.93 2.25z"/>
          </svg>
        </button>
      </div>

      <!-- 隐藏的文件输入 -->
      <input
        ref="fileInputRef"
        type="file"
        accept=".json"
        multiple
        class="hidden"
        @change="handleFileChange"
      />

      <!-- 文件选择 -->
      <div v-if="!previewTotal" class="form-group">
        <label class="label">{{ $t('platform.openai.importDialog.selectFile') }}</label>
        <div
          class="flex flex-col items-center justify-center gap-3 rounded-lg border-2 border-dashed border-border p-8 cursor-pointer hover:border-accent hover:bg-accent/5 transition-colors"
          @click="selectFile"
        >
          <svg class="h-10 w-10 text-text-muted" viewBox="0 0 24 24" fill="currentColor">
            <path d="M19.35 10.04C18.67 6.59 15.64 4 12 4 9.11 4 6.6 5.64 5.35 8.04 2.34 8.36 0 10.91 0 14c0 3.31 2.69 6 6 6h13c2.76 0 5-2.24 5-5 0-2.64-2.05-4.78-4.65-4.96zM14 13v4h-4v-4H7l5-5 5 5h-3z"/>
          </svg>
          <span class="text-sm text-text-secondary">{{ $t('platform.openai.importDialog.clickToSelect') }}</span>
          <span class="text-xs text-text-muted">{{ $t('platform.openai.importDialog.supportFormat') }}</span>
        </div>
      </div>

      <!-- 预览数据 -->
      <div v-else class="space-y-4">
        <!-- 文件信息 -->
        <div class="flex items-center justify-between rounded-lg bg-surface-alt p-3">
          <div class="flex min-w-0 items-center gap-2">
            <svg class="h-5 w-5 shrink-0 text-accent" viewBox="0 0 24 24" fill="currentColor">
              <path d="M14 2H6c-1.1 0-1.99.9-1.99 2L4 20c0 1.1.89 2 1.99 2H18c1.1 0 2-.9 2-2V8l-6-6zm2 16H8v-2h8v2zm0-4H8v-2h8v2zm-3-5V3.5L18.5 9H13z"/>
            </svg>
            <div class="min-w-0">
              <div class="truncate text-sm text-text">{{ fileName }}</div>
              <div v-if="selectionSummary" class="truncate text-xs text-text-muted">{{ selectionSummary }}</div>
            </div>
          </div>
          <button
            @click="clearFile"
            class="text-xs text-text-muted hover:text-danger transition-colors"
          >
            {{ $t('platform.openai.importDialog.reselect') }}
          </button>
        </div>

        <!-- 预览列表 -->
        <div class="rounded-lg border border-border">
          <div class="flex items-center justify-between border-b border-border px-4 py-2 bg-surface-alt">
            <span class="text-sm font-medium text-text">
              {{ $t('platform.openai.importDialog.previewTitle', { count: previewTotal }) }}
            </span>
            <span v-if="previewTruncated" class="text-xs text-text-muted">
              {{ $t('platform.openai.importDialog.previewSampleNotice', { count: previewItems.length }) }}
            </span>
          </div>
          <div class="max-h-[300px] overflow-y-auto">
            <div
              v-for="(item, index) in previewItems"
              :key="index"
              class="flex items-center gap-2 px-4 py-2.5 border-b border-border last:border-b-0"
            >
              <span class="text-xs text-text-muted shrink-0">#{{ index + 1 }}</span>
              <span v-if="item.type === 'cpa'" class="flex items-center gap-2 text-sm text-text truncate">
                <span class="badge badge--sm bg-accent/15 text-accent">CPA</span>
                <span class="font-mono truncate">{{ item.email }}</span>
              </span>
              <span v-else class="text-sm text-text truncate font-mono">{{ maskToken(item.value) }}</span>
            </div>
          </div>
        </div>

        <div v-if="isImporting && importProgress" class="rounded-lg border border-accent/20 bg-accent/5 p-4">
          <div class="flex items-center justify-between gap-3">
            <span class="text-sm font-medium text-text">{{ $t('platform.openai.importDialog.progressTitle') }}</span>
            <span class="text-xs text-text-muted">
              {{ $t('platform.openai.importDialog.progressCount', {
                processed: importProgress.processed,
                total: importProgress.total
              }) }}
            </span>
          </div>
          <div class="mt-3 h-2 overflow-hidden rounded-full bg-border">
            <div
              class="h-full rounded-full bg-accent transition-[width] duration-200"
              :style="{ width: importProgressPercent + '%' }"
            ></div>
          </div>
          <div class="mt-3 text-xs text-text-muted">
            {{ $t('platform.openai.importDialog.progressSummary', {
              success: importProgress.success_count,
              failed: importProgress.failed_count
            }) }}
          </div>
        </div>

        <div v-if="importResult" class="rounded-lg border border-border p-4">
          <div class="flex items-center justify-between mb-3">
            <span class="text-sm font-medium text-text">{{ $t('platform.openai.importDialog.resultTitle') }}</span>
            <span class="text-xs text-text-muted">
              {{ $t('platform.openai.importDialog.resultSummary', {
                success: importResult.success_count,
                failed: importResult.failed_count,
                total: importResult.total
              }) }}
            </span>
          </div>
          <div v-if="importResult.result_sample_mode === 'failed'" class="mb-2 text-xs text-text-muted">
            {{ $t('platform.openai.importDialog.resultSampleFailedOnly') }}
          </div>
          <div v-if="importResult.results_truncated" class="mb-2 text-xs text-warning">
            {{ $t('platform.openai.importDialog.resultSampleTruncated', { count: importResult.results.length }) }}
          </div>
          <div class="max-h-[200px] overflow-y-auto space-y-1">
            <div
              v-for="(result, index) in importResult.results"
              :key="index"
              class="flex items-center gap-2 text-xs py-1"
            >
              <svg
                v-if="result.success"
                class="h-4 w-4 shrink-0 text-success"
                viewBox="0 0 24 24"
                fill="currentColor"
              >
                <path d="M9 16.17L4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z"/>
              </svg>
              <svg
                v-else
                class="h-4 w-4 shrink-0 text-danger"
                viewBox="0 0 24 24"
                fill="currentColor"
              >
                <path d="M19 6.41L17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z"/>
              </svg>
              <span class="text-text truncate">{{ result.email || `#${index + 1}` }}</span>
              <span v-if="result.error" class="text-danger truncate">{{ result.error }}</span>
            </div>
          </div>
          <div v-if="!importResult.results.length" class="text-xs text-text-muted">
            {{ $t('platform.openai.importDialog.resultNoDetails') }}
          </div>
        </div>
      </div>

      <!-- Error Message -->
      <div v-if="error" class="mt-4 flex items-center gap-2 rounded-lg border border-danger/30 bg-danger/10 p-3 text-[13px] text-danger">
        <svg class="h-4 w-4 shrink-0" viewBox="0 0 24 24" fill="currentColor">
          <path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-2h2v2zm0-4h-2V7h2v6z"/>
        </svg>
        {{ error }}
      </div>
    </div>

    <template #footer>
      <button @click="handleClose" class="btn btn--secondary" :disabled="isImporting">
        {{ importResult ? $t('common.close') : $t('common.cancel') }}
      </button>
      <button
        v-if="previewTotal && !importResult"
        @click="handleImport"
        class="btn btn--primary"
        :disabled="isImporting"
      >
        <span class="relative inline-flex items-center justify-center">
          <span :style="{ visibility: isImporting ? 'hidden' : 'visible' }">
            {{ $t('platform.openai.importDialog.import', { count: previewTotal }) }}
          </span>
          <span v-if="isImporting" class="btn-spinner absolute inset-0 m-auto" aria-hidden="true"></span>
        </span>
      </button>
    </template>
  </BaseModal>

  <!-- 格式说明 Modal -->
  <BaseModal
    :visible="showFormatModal"
    :title="$t('platform.openai.importDialog.formatExample')"
    :show-close="true"
    close-on-overlay
    close-on-esc
    modal-class="max-w-[500px]"
    @close="showFormatModal = false"
  >
    <div class="space-y-4">
      <pre class="rounded-lg bg-surface-alt p-4 text-xs text-text overflow-x-auto">{{ formatExampleJson }}</pre>
    </div>
    <template #footer>
      <button @click="showFormatModal = false" class="btn btn--primary">{{ $t('common.close') }}</button>
    </template>
  </BaseModal>
</template>

<script setup>
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { useI18n } from 'vue-i18n'
import { invoke } from '@tauri-apps/api/core'
import BaseModal from '@/components/common/BaseModal.vue'

const { t: $t } = useI18n()
const emit = defineEmits(['close', 'imported'])

const showFormatModal = ref(false)
const formatExampleJson = `// 格式 1：Refresh Token 数组
[
  "rt_refresh_token_1",
  "rt_refresh_token_2"
]

// 格式 2：CPA 单个对象
{
  "type": "codex",
  "email": "user@example.com",
  "account_id": "861bf615-...",
  "access_token": "eyJ...",
  "refresh_token": "rt_...",
  "id_token": "eyJ..."
}

// 格式 3：CPA 对象数组
[
  {
    "type": "codex",
    "email": "user1@example.com",
    "access_token": "eyJ...",
    "refresh_token": "rt_...",
    ...
  }
]

// 格式 4：ATM 导出格式
[
  {
    "email": "user@example.com",
    "token": {
      "access_token": "eyJ...",
      "refresh_token": "rt_...",
      "id_token": "eyJ..."
    },
    ...
  }
]`

const fileName = ref('')
const selectionSummary = ref('')
const previewItems = ref([])
const previewTotal = ref(0)
const previewTruncated = ref(false)
const importSessionId = ref('')
const importResult = ref(null)
const importProgress = ref(null)
const isImporting = ref(false)
const error = ref('')
const fileInputRef = ref(null)
let unlistenImportProgress = null

const importProgressPercent = computed(() => {
  if (!importProgress.value?.total) return 0
  return Math.min(100, Math.round((importProgress.value.processed / importProgress.value.total) * 100))
})

const handleClose = () => {
  if (isImporting.value) return
  emit('close')
}

const maskToken = (token) => {
  if (!token || token.length < 12) return '***'
  return token.slice(0, 6) + '...' + token.slice(-4)
}

const normalizeSelectedPaths = (selection) => {
  if (!selection) return []
  const entries = Array.isArray(selection) ? selection : [selection]
  return entries
    .map((entry) => {
      if (typeof entry === 'string') return entry
      if (entry && typeof entry === 'object' && typeof entry.path === 'string') return entry.path
      return ''
    })
    .map(path => path.trim())
    .filter(Boolean)
}

const getPathBasename = (path) => {
  if (!path) return 'import.json'
  const normalized = path.replace(/\\/g, '/')
  const segments = normalized.split('/')
  return segments[segments.length - 1] || 'import.json'
}

const previewSelectedPaths = async (paths) => {
  const preview = await invoke('openai_preview_import_paths', { paths })
  applyPreview(preview, paths.map(path => ({ name: getPathBasename(path) })))
}

const selectFile = async () => {
  error.value = ''
  let paths = []

  try {
    const { open } = await import('@tauri-apps/plugin-dialog')
    const selection = await open({
      multiple: true,
      filters: [
        {
          name: 'JSON',
          extensions: ['json']
        }
      ]
    })
    paths = normalizeSelectedPaths(selection)
  } catch (err) {
    console.error('Failed to open native file dialog:', err)
    fileInputRef.value?.click()
    return
  }

  if (!paths.length) return

  try {
    await previewSelectedPaths(paths)
  } catch (err) {
    console.error('Failed to preview selected files:', err)
    error.value = getErrorMessage(err) || $t('platform.openai.importDialog.readError')
  }
}

const getErrorMessage = (err) => {
  if (typeof err === 'string') return err
  if (err instanceof Error) return err.message
  if (err && typeof err === 'object' && typeof err.message === 'string') return err.message
  return String(err || '')
}

const normalizeImportProgress = (payload) => {
  if (!payload || typeof payload !== 'object') {
    return {
      session_id: '',
      processed: 0,
      total: 0,
      success_count: 0,
      failed_count: 0,
      done: false
    }
  }

  return {
    session_id: payload.session_id || payload.sessionId || '',
    processed: Number(payload.processed) || 0,
    total: Number(payload.total) || 0,
    success_count: Number(payload.success_count ?? payload.successCount) || 0,
    failed_count: Number(payload.failed_count ?? payload.failedCount) || 0,
    done: !!payload.done
  }
}

const applyPreview = (preview, files) => {
  const selectedFiles = preview.selected_files || files.length
  const validCount = preview.total_items || preview.items.length
  fileName.value = selectedFiles === 1
    ? files[0].name
    : $t('platform.openai.importDialog.selectedFiles', { count: selectedFiles })
  selectionSummary.value = $t('platform.openai.importDialog.fileSummary', {
    files: selectedFiles,
    valid: validCount,
    duplicates: preview.skipped_duplicates,
    invalid: preview.skipped_invalid
  })
  previewItems.value = preview.items || []
  previewTotal.value = validCount
  previewTruncated.value = !!preview.preview_truncated
  importSessionId.value = preview.session_id || ''
  importResult.value = null
  importProgress.value = null
  error.value = ''
}

const handleFileChange = async (event) => {
  const files = Array.from(event.target.files || [])
  if (!files.length) return

  try {
    const payloads = await Promise.all(
      files.map(async (file) => ({
        name: file.name,
        content: await file.text()
      }))
    )
    const preview = await invoke('openai_preview_import_files', { files: payloads })
    applyPreview(preview, files)
  } catch (err) {
    console.error('Failed to read file:', err)
    error.value = getErrorMessage(err) || $t('platform.openai.importDialog.readError')
  } finally {
    event.target.value = ''
  }
}

const clearFile = () => {
  fileName.value = ''
  selectionSummary.value = ''
  previewItems.value = []
  previewTotal.value = 0
  previewTruncated.value = false
  importSessionId.value = ''
  importResult.value = null
  importProgress.value = null
  error.value = ''
}

const handleImport = async () => {
  if (!previewTotal.value || isImporting.value) return

  error.value = ''
  isImporting.value = true
  importProgress.value = {
    processed: 0,
    total: previewTotal.value,
    success_count: 0,
    failed_count: 0
  }

  try {
    const payload = importSessionId.value
      ? { sessionId: importSessionId.value }
      : { items: previewItems.value }
    importResult.value = await invoke('openai_import_accounts_batch', payload)
    importProgress.value = {
      processed: importResult.value.total,
      total: importResult.value.total,
      success_count: importResult.value.success_count,
      failed_count: importResult.value.failed_count
    }

    if (importResult.value.success_count > 0) {
      emit('imported', {
        ...importResult.value,
        auto_refresh_quota: previewTotal.value <= 20
      })
    }
  } catch (err) {
    console.error('Import error:', err)
    error.value = getErrorMessage(err) || $t('platform.openai.importDialog.importFailed')
  } finally {
    isImporting.value = false
  }
}

onMounted(async () => {
  unlistenImportProgress = await listen('openai-import-progress', (event) => {
    const payload = normalizeImportProgress(event.payload)
    if (!payload.session_id || payload.session_id !== importSessionId.value) {
      return
    }
    importProgress.value = payload
  })
})

onBeforeUnmount(() => {
  if (typeof unlistenImportProgress === 'function') {
    unlistenImportProgress()
    unlistenImportProgress = null
  }
})
</script>

<style scoped>
.animate-fade-in {
  animation: fadeIn 0.3s ease-out;
}

@keyframes fadeIn {
  from {
    opacity: 0;
    transform: translateY(-10px);
  }
  to {
    opacity: 1;
    transform: translateY(0);
  }
}
</style>
