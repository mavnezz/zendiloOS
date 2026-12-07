<script setup lang="ts">
import { History, ListTree } from 'lucide-vue-next'
import { computed, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { SandboxCheckpoint } from '@/shared/api/types'
import { formatBytes, formatDateTime } from '@/shared/lib/format'
import { Button } from '@/shared/ui/button'

import { useCheckpointChanges } from '../api'
import { whyKey } from '../lib/checkpoints'

/**
 * One checkpoint: when and why it was taken, and how many files changed
 * since (counted once `count` says so: one row after another, as each
 * `zfs diff` reads all the share's changes since).
 */
const props = defineProps<{
  sandbox: string
  checkpoint: SandboxCheckpoint
  count: boolean
  undoable: boolean
}>()
const emit = defineEmits<{ counted: []; changes: []; undo: [] }>()

const { t } = useI18n()
const { data, error, isFetched } = useCheckpointChanges(
  () => props.sandbox,
  () => props.checkpoint.label,
  0,
  () => props.count,
)
watch(
  () => isFetched.value || Boolean(error.value),
  (done) => {
    if (done) emit('counted')
  },
  { immediate: true },
)
const changed = computed(() => {
  const total = data.value?.total
  if (total === undefined) return error.value ? '' : '…'
  return total ? t('sandboxes.checkpoints.changed', total) : t('sandboxes.checkpoints.unchanged')
})
</script>

<!-- A row of the Checkpoints tab. -->
<template>
  <li
    class="flex flex-wrap items-center gap-3 rounded-lg border p-3"
    :data-checkpoint="checkpoint.label"
  >
    <div class="grid min-w-0 flex-1 gap-0.5 text-sm">
      <span class="font-medium">{{ formatDateTime(checkpoint.taken_at * 1000) }}</span>
      <span class="text-xs text-muted-foreground">
        {{ t(`sandboxes.checkpoints.why.${whyKey(checkpoint.why)}`) }} ·
        <span class="font-mono">{{ checkpoint.label }}</span> ·
        {{ formatBytes(checkpoint.used_bytes) }}
      </span>
      <span class="text-xs text-muted-foreground" data-testid="checkpoint-count">{{
        changed
      }}</span>
    </div>
    <Button size="sm" variant="ghost" @click="emit('changes')">
      <ListTree />
      {{ t('sandboxes.checkpoints.changes') }}
    </Button>
    <Button
      size="sm"
      variant="outline"
      :disabled="!undoable"
      :title="undoable ? undefined : t('sandboxes.checkpoints.stopFirst')"
      @click="emit('undo')"
    >
      <History />
      {{ t('sandboxes.checkpoints.undo') }}
    </Button>
  </li>
</template>
