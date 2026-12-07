<script setup lang="ts">
import { ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox, SandboxCheckpoint } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { formatDateTime } from '@/shared/lib/format'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ModalDialog } from '@/shared/ui/dialog'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'

import { useSandboxActions } from '../api'

/** Copies a stopped sandbox's folder back from one of its checkpoints, its name typed again. */
const props = defineProps<{ sandbox: Sandbox; checkpoint: SandboxCheckpoint | null }>()
const open = defineModel<boolean>('open', { default: false })

const { t } = useI18n()
const actions = useSandboxActions()
const confirm = ref('')
const error = ref<string | null>(null)
const pending = ref(false)

watch(
  open,
  () => {
    confirm.value = ''
    error.value = null
  },
  { immediate: true },
)

async function undo(): Promise<void> {
  if (!props.checkpoint) return
  pending.value = true
  error.value = null
  try {
    await actions.undo(props.sandbox.id, props.checkpoint.label, confirm.value.trim())
    open.value = false
  } catch (failure) {
    error.value = problemMessage(failure)
  } finally {
    pending.value = false
  }
}
</script>

<!-- Undo to a checkpoint: what the folder had then comes back, what it lacked goes. -->
<template>
  <ModalDialog
    v-model:open="open"
    :title="
      t('sandboxes.undoDialog.title', {
        at: checkpoint ? formatDateTime(checkpoint.taken_at * 1000) : '',
      })
    "
    :description="t('sandboxes.undoDialog.description')"
    :close-label="t('desktop.close')"
  >
    <form id="sandbox-undo" class="grid gap-4" @submit.prevent="undo">
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
      <div class="grid gap-2">
        <Label for="sandbox-undo-confirm">{{
          t('sandboxes.removeDialog.confirm', { name: sandbox.name })
        }}</Label>
        <Input
          id="sandbox-undo-confirm"
          v-model="confirm"
          class="font-mono"
          autocomplete="off"
          spellcheck="false"
          required
        />
      </div>
    </form>
    <template #footer>
      <Button type="button" variant="secondary" @click="open = false">
        {{ t('desktop.cancel') }}
      </Button>
      <Button
        type="submit"
        form="sandbox-undo"
        variant="destructive"
        :disabled="pending || confirm.trim() !== sandbox.name"
      >
        {{ t('sandboxes.undoDialog.submit') }}
      </Button>
    </template>
  </ModalDialog>
</template>
