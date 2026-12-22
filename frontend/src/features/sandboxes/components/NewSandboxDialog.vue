<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { SandboxPlugin } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ModalDialog } from '@/shared/ui/dialog'
import { useShareList } from '@/shared/ui/folder-picker'

import { useSandboxActions } from '../api'
import {
  createRequest,
  FOLDED_PROBLEMS,
  limits,
  newForm,
  problems,
  type SandboxForm,
} from '../lib/sandboxes'
import SandboxFields from './SandboxFields.vue'

/** Makes a sandbox, as a job; `taken`: the names of the sandboxes there are. */
const props = defineProps<{ plugin: SandboxPlugin; taken: string[] }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ created: [] }>()

const { t } = useI18n()
const actions = useSandboxActions()
const { data: shares } = useShareList()

const most = computed(() => limits(props.plugin.hardware.cores, props.plugin.hardware.memory_bytes))
const form = ref<SandboxForm>(newForm(most.value))
const pending = ref(false)
const error = ref<string | null>(null)

watch(open, (isOpen) => {
  if (!isOpen) return
  form.value = newForm(most.value)
  error.value = null
})

const context = computed(() => ({
  taken: props.taken,
  shares: shares.value,
  cores: props.plugin.hardware.cores,
  memoryBytes: props.plugin.hardware.memory_bytes,
}))
const found = computed(() => problems(form.value, context.value))
/** What is still missing or wrong, first things first, beside the button. */
const reason = computed(() => {
  const [first] = found.value
  if (!first) return null
  if (first === 'name' && !form.value.name.trim()) return t('sandboxes.form.missing.name')
  if (first === 'folder' && !form.value.folder.trim()) return t('sandboxes.form.missing.folder')
  return FOLDED_PROBLEMS.includes(first)
    ? t('sandboxes.form.missing.more')
    : t(`sandboxes.form.invalid.${first}`)
})

async function create(): Promise<void> {
  if (found.value.length || pending.value) return
  pending.value = true
  error.value = null
  try {
    await actions.create(createRequest(form.value, context.value))
    emit('created')
    open.value = false
  } catch (problem) {
    error.value = problemMessage(problem)
  } finally {
    pending.value = false
  }
}
</script>

<!-- A new sandbox: its name, agent, folder and account; its resources folded away. -->
<template>
  <ModalDialog
    v-model:open="open"
    keeps-input
    :title="t('sandboxes.create')"
    :description="t('sandboxes.form.description')"
    :close-label="t('desktop.close')"
    wide
  >
    <form id="sandbox-new" class="grid gap-6" @submit.prevent="create">
      <SandboxFields v-model:form="form" :found="found" :most="most" prefix="sandbox-new" folded />
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
    </form>
    <template #footer>
      <p v-if="reason" class="min-w-0 flex-1 text-xs text-muted-foreground" role="status">
        {{ reason }}
      </p>
      <Button type="button" variant="secondary" @click="open = false">{{
        t('desktop.cancel')
      }}</Button>
      <Button type="submit" form="sandbox-new" :disabled="pending || found.length > 0">
        {{ pending ? t('sandboxes.form.creating') : t('sandboxes.form.submit') }}
      </Button>
    </template>
  </ModalDialog>
</template>
