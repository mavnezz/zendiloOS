<script setup lang="ts">
import { ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox } from '@/shared/api/types'
import { ApiProblem } from '@/shared/api/client'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ModalDialog } from '@/shared/ui/dialog'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'

import { useSandboxActions } from '../api'

/** `unrecorded`: zendiloOS has no record of it, only the NAS has it. */
const props = defineProps<{ sandbox: Pick<Sandbox, 'id' | 'name'>; unrecorded?: boolean }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ removed: [] }>()

const { t } = useI18n()
const actions = useSandboxActions()
const confirm = ref('')
const error = ref<string | null>(null)
const pending = ref(false)
/** Asked once the storage's pool was found missing: whether it is gone for good. */
const poolMissing = ref(false)
const poolGone = ref(false)

watch(
  open,
  () => {
    confirm.value = ''
    error.value = null
    poolMissing.value = false
    poolGone.value = false
  },
  { immediate: true },
)

async function remove(): Promise<void> {
  pending.value = true
  error.value = null
  try {
    const remove = props.unrecorded ? actions.removeUnrecorded : actions.remove
    await remove(props.sandbox.id, confirm.value.trim(), poolGone.value)
    emit('removed')
    open.value = false
  } catch (failure) {
    error.value = problemMessage(failure)
    poolMissing.value = failure instanceof ApiProblem && failure.code === 'sandbox_storage_missing'
  } finally {
    pending.value = false
  }
}
</script>

<!-- Removing a sandbox with its disks: its name typed again. -->
<template>
  <ModalDialog
    v-model:open="open"
    :title="t('sandboxes.removeDialog.title', { name: sandbox.name })"
    :description="t('sandboxes.removeDialog.description')"
    :close-label="t('desktop.close')"
  >
    <form id="sandbox-remove" class="grid gap-4" @submit.prevent="remove">
      <Alert v-if="error" variant="destructive">{{ error }}</Alert>
      <div class="grid gap-2">
        <Label for="sandbox-remove-confirm">{{
          t('sandboxes.removeDialog.confirm', { name: sandbox.name })
        }}</Label>
        <Input
          id="sandbox-remove-confirm"
          v-model="confirm"
          class="font-mono"
          autocomplete="off"
          spellcheck="false"
          required
        />
      </div>
      <label v-if="poolMissing" class="flex items-start gap-2 text-sm">
        <input v-model="poolGone" type="checkbox" class="mt-0.5 size-4 accent-primary" />
        {{ t('sandboxes.removeDialog.poolGone') }}
      </label>
    </form>
    <template #footer>
      <Button type="button" variant="secondary" @click="open = false">
        {{ t('desktop.cancel') }}
      </Button>
      <Button
        type="submit"
        form="sandbox-remove"
        variant="destructive"
        :disabled="pending || confirm.trim() !== sandbox.name"
      >
        {{ t('sandboxes.removeDialog.submit') }}
      </Button>
    </template>
  </ModalDialog>
</template>
