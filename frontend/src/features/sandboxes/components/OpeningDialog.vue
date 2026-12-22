<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ModalDialog } from '@/shared/ui/dialog'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'

import { useSandboxActions } from '../api'
import { openingValid } from '../lib/sandboxes'

/**
 * Allowing a destination a sandbox was refused: the address and port the
 * log suggests, which may be widened (its port taken away, a network
 * named) before it is allowed.
 */
const props = defineProps<{ sandbox: Sandbox | null; suggested: string }>()
const open = defineModel<boolean>('open', { default: false })

const { t } = useI18n()
const actions = useSandboxActions()
const typed = ref('')
const error = ref<string | null>(null)
/** Allowed, but the relay could not be told yet. */
const waiting = ref(false)
const pending = ref(false)

watch(
  open,
  () => {
    typed.value = props.suggested
    error.value = null
    waiting.value = false
  },
  { immediate: true },
)

const valid = computed(() => openingValid(typed.value))
const canSave = computed(() => Boolean(props.sandbox) && valid.value && !pending.value)

async function save(): Promise<void> {
  const sandbox = props.sandbox
  if (!sandbox || !canSave.value) return
  pending.value = true
  error.value = null
  try {
    const opening = typed.value.trim()
    // One allowed already is sent again: the relay may not know of it yet.
    const others = sandbox.openings.filter((other) => other !== opening)
    const set = await actions.setOpenings(sandbox.id, [...others, opening])
    waiting.value = !set.openings_in_force
    open.value = waiting.value
  } catch (failure) {
    error.value = problemMessage(failure)
  } finally {
    pending.value = false
  }
}
</script>

<!-- A refused destination allowed for its sandbox, as suggested or widened. -->
<template>
  <ModalDialog
    v-model:open="open"
    :title="t('sandboxes.openings.dialogTitle')"
    :description="t('sandboxes.openings.dialogDescription', { name: sandbox?.name ?? '' })"
    :close-label="t('desktop.close')"
  >
    <form id="sandbox-opening-allow" class="grid gap-4" @submit.prevent="save">
      <Alert v-if="error" variant="destructive" data-testid="sandbox-opening-allow-error">
        {{ error }}
      </Alert>
      <Alert
        v-if="waiting"
        class="border-warning/40 bg-warning/5"
        data-testid="sandbox-opening-allow-waiting"
      >
        {{ t('sandboxes.openings.notInForce') }}
      </Alert>
      <div class="grid gap-2">
        <Label for="sandbox-opening-allow-input">{{ t('sandboxes.openings.label') }}</Label>
        <Input
          id="sandbox-opening-allow-input"
          v-model="typed"
          class="font-mono"
          autocomplete="off"
          spellcheck="false"
          :aria-invalid="!valid || undefined"
        />
        <p class="text-xs" :class="valid ? 'text-muted-foreground' : 'text-destructive'">
          {{ valid ? t('sandboxes.openings.dialogHint') : t('sandboxes.openings.invalid') }}
        </p>
      </div>
    </form>
    <template #footer>
      <Button type="button" variant="secondary" @click="open = false">
        {{ t('desktop.cancel') }}
      </Button>
      <Button type="submit" form="sandbox-opening-allow" :disabled="!canSave">
        {{ t('sandboxes.openings.add') }}
      </Button>
    </template>
  </ModalDialog>
</template>
