<script setup lang="ts">
import { FileMinus, FilePen, FilePlus, FileSymlink } from 'lucide-vue-next'
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import type { SandboxChange, SandboxCheckpoint } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { formatDateTime } from '@/shared/lib/format'
import { Alert } from '@/shared/ui/alert'
import { ModalDialog } from '@/shared/ui/dialog'

import { useCheckpointChanges } from '../api'
import { changePath } from '../lib/checkpoints'

/** What changed in a sandbox's folder since one of its checkpoints. */
const props = defineProps<{ sandbox: string; checkpoint: SandboxCheckpoint | null }>()
const open = defineModel<boolean>('open', { default: false })

const { t } = useI18n()
/** As many as a look takes in; the rest are counted. */
const SHOWN = 500
const { data, error, isLoading } = useCheckpointChanges(
  () => props.sandbox,
  () => props.checkpoint?.label ?? '',
  SHOWN,
  () => open.value && Boolean(props.checkpoint),
)
const icons = { added: FilePlus, changed: FilePen, removed: FileMinus, renamed: FileSymlink }
const tone = {
  added: 'text-foreground',
  changed: 'text-foreground',
  removed: 'text-destructive',
  renamed: 'text-foreground',
}
const changes = computed<SandboxChange[]>(() => data.value?.changes ?? [])
</script>

<!-- The files and folders added, changed, removed or renamed since a checkpoint. -->
<template>
  <ModalDialog
    v-model:open="open"
    wide
    :title="
      t('sandboxes.checkpoints.changesTitle', {
        at: checkpoint ? formatDateTime(checkpoint.taken_at * 1000) : '',
      })
    "
    :description="t('sandboxes.checkpoints.changesDescription')"
    :close-label="t('desktop.close')"
  >
    <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>
    <p v-else-if="isLoading" class="text-sm text-muted-foreground">
      {{ t('sandboxes.checkpoints.reading') }}
    </p>
    <p v-else-if="!changes.length" class="text-sm text-muted-foreground" data-testid="no-changes">
      {{ t('sandboxes.checkpoints.noChanges') }}
    </p>
    <template v-else>
      <p class="text-sm text-muted-foreground">
        {{ t('sandboxes.checkpoints.changed', data?.total ?? 0) }}
      </p>
      <ul class="grid max-h-[60dvh] gap-1 overflow-y-auto" data-testid="checkpoint-changes">
        <li
          v-for="(change, index) in changes"
          :key="index"
          class="flex items-start gap-2 text-sm"
          :data-kind="change.kind"
        >
          <component
            :is="icons[change.kind]"
            class="mt-0.5 size-4 shrink-0"
            :class="tone[change.kind]"
            :aria-label="t(`sandboxes.checkpoints.kinds.${change.kind}`)"
          />
          <span class="font-mono text-xs break-all">{{ changePath(change) }}</span>
        </li>
      </ul>
      <p v-if="data?.more" class="text-xs text-muted-foreground" data-testid="changes-more">
        {{ t('sandboxes.checkpoints.more', { shown: changes.length, total: data.total }) }}
      </p>
    </template>
  </ModalDialog>
</template>
