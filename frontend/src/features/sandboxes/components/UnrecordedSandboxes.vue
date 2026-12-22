<script setup lang="ts">
import { LoaderCircle, Square, Trash2 } from 'lucide-vue-next'
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'

import type { UnrecordedSandbox } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'

import { useSandboxActions } from '../api'
import { isOn, stateKey } from '../lib/sandboxes'
import RemoveSandboxDialog from './RemoveSandboxDialog.vue'

/** Sandboxes the NAS has and zendiloOS has no record of: they can be stopped and removed. */
defineProps<{ sandboxes: UnrecordedSandbox[] }>()

const { t } = useI18n()
const actions = useSandboxActions()
const removing = ref<UnrecordedSandbox | null>(null)
const pending = ref(false)
const error = ref<string | null>(null)

const called = (sandbox: UnrecordedSandbox) => sandbox.name ?? sandbox.id

async function stop(sandbox: UnrecordedSandbox): Promise<void> {
  pending.value = true
  error.value = null
  try {
    await actions.stopUnrecorded(sandbox.id)
  } catch (problem) {
    error.value = problemMessage(problem)
  } finally {
    pending.value = false
  }
}
</script>

<!-- What is on the NAS without a record: a line each, stopped or removed from here. -->
<template>
  <section
    class="grid gap-3"
    aria-labelledby="sandboxes-unrecorded-title"
    data-testid="sandboxes-unrecorded"
  >
    <header class="grid gap-0.5">
      <h3 id="sandboxes-unrecorded-title" class="text-base font-semibold">
        {{ t('sandboxes.unrecorded.title') }}
      </h3>
      <p class="max-w-2xl text-xs text-muted-foreground">
        {{ t('sandboxes.unrecorded.description') }}
      </p>
    </header>
    <Alert v-if="error" variant="destructive">{{ error }}</Alert>
    <ul class="grid gap-2">
      <li
        v-for="sandbox in sandboxes"
        :key="sandbox.id"
        class="flex flex-wrap items-center gap-3 rounded-lg border p-3"
        :data-unrecorded="sandbox.id"
      >
        <span class="min-w-0 flex-1 truncate font-mono text-sm">{{ called(sandbox) }}</span>
        <Badge variant="secondary">
          <LoaderCircle v-if="sandbox.busy" class="animate-spin" />
          {{ t(`sandboxes.${stateKey(sandbox)}`) }}
        </Badge>
        <Button
          v-if="isOn(sandbox)"
          size="sm"
          variant="outline"
          :disabled="pending || Boolean(sandbox.busy)"
          @click="stop(sandbox)"
        >
          <Square />
          {{ t('sandboxes.stop') }}
        </Button>
        <Button
          size="sm"
          variant="outline"
          class="text-destructive"
          :disabled="Boolean(sandbox.busy)"
          @click="removing = sandbox"
        >
          <Trash2 />
          {{ t('sandboxes.remove') }}
        </Button>
      </li>
    </ul>
    <RemoveSandboxDialog
      v-if="removing"
      :sandbox="{ id: removing.id, name: called(removing) }"
      unrecorded
      :open="Boolean(removing)"
      @update:open="(open: boolean) => !open && (removing = null)"
    />
  </section>
</template>
