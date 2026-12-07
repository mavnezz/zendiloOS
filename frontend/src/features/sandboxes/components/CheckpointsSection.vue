<script setup lang="ts">
import { Camera } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox, SandboxCheckpoint } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'

import { useSandboxActions, useSandboxCheckpoints } from '../api'
import { canCheckpoint, canUndo } from '../lib/checkpoints'
import CheckpointChanges from './CheckpointChanges.vue'
import CheckpointRow from './CheckpointRow.vue'
import UndoDialog from './UndoDialog.vue'

/**
 * A sandbox's checkpoints: snapshots of its folder's share, newest first,
 * each with how many files changed since; what changed, and its folder
 * copied back from one while it is stopped.
 */
const props = defineProps<{ sandbox: Sandbox }>()

const { t } = useI18n()
const actions = useSandboxActions()
const { data, error, isLoading } = useSandboxCheckpoints(() => props.sandbox.id)
const checkpoints = computed<SandboxCheckpoint[]>(() => data.value?.checkpoints ?? [])
const pending = ref(false)
const failure = ref<string | null>(null)
const looking = ref<SandboxCheckpoint | null>(null)
const showing = ref(false)
const undoing = ref(false)

/**
 * How many rows' counts may be asked for: one after another, as each
 * `zfs diff` reads all the share's changes since.
 */
const counted = ref(1)
watch(
  () => props.sandbox.id,
  () => (counted.value = 1),
)

async function takeNow(): Promise<void> {
  pending.value = true
  failure.value = null
  try {
    await actions.checkpoint(props.sandbox.id)
  } catch (problem) {
    failure.value = problemMessage(problem)
  } finally {
    pending.value = false
  }
}

function changes(checkpoint: SandboxCheckpoint): void {
  looking.value = checkpoint
  showing.value = true
}

function undo(checkpoint: SandboxCheckpoint): void {
  looking.value = checkpoint
  undoing.value = true
}
</script>

<!-- The Checkpoints tab of a sandbox's page. -->
<template>
  <div class="grid content-start gap-4" data-testid="sandbox-checkpoints">
    <template v-if="!sandbox.folder">
      <p class="text-sm text-muted-foreground" data-testid="checkpoints-no-folder">
        {{ t('sandboxes.checkpoints.noFolder') }}
      </p>
    </template>
    <template v-else>
      <div class="flex flex-wrap items-start gap-3">
        <div class="grid min-w-0 flex-1 gap-0.5">
          <h3 class="text-base font-semibold">
            {{ t('sandboxes.checkpoints.title') }}
            <span v-if="data?.share" class="font-mono text-sm font-normal text-muted-foreground"
              >{{ data.share }}/{{ data.folder }}</span
            >
          </h3>
          <p class="text-sm text-muted-foreground">
            {{
              data?.at_start === false
                ? t('sandboxes.checkpoints.readOnly', { keep: data.keep })
                : t('sandboxes.checkpoints.description', {
                    keep: data?.keep ?? sandbox.checkpoints_keep,
                  })
            }}
          </p>
        </div>
        <Button
          size="sm"
          variant="outline"
          :disabled="pending || !canCheckpoint(sandbox)"
          @click="takeNow"
        >
          <Camera />
          {{ t('sandboxes.checkpoints.now') }}
        </Button>
      </div>

      <Alert v-if="failure" variant="destructive" data-testid="checkpoints-failure">{{
        failure
      }}</Alert>
      <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>
      <p v-else-if="isLoading" class="text-sm text-muted-foreground">…</p>
      <p
        v-else-if="!checkpoints.length"
        class="text-sm text-muted-foreground"
        data-testid="checkpoints-empty"
      >
        {{
          data?.at_start === false
            ? t('sandboxes.checkpoints.emptyByHand')
            : t('sandboxes.checkpoints.empty')
        }}
      </p>
      <ul v-else class="grid gap-2" data-testid="checkpoint-list">
        <CheckpointRow
          v-for="(checkpoint, index) in checkpoints"
          :key="checkpoint.label"
          :sandbox="sandbox.id"
          :checkpoint="checkpoint"
          :count="index < counted"
          :undoable="canUndo(sandbox)"
          @counted="counted = Math.max(counted, index + 2)"
          @changes="changes(checkpoint)"
          @undo="undo(checkpoint)"
        />
      </ul>
      <p v-if="checkpoints.length && !canUndo(sandbox)" class="text-xs text-muted-foreground">
        {{ t('sandboxes.checkpoints.stopFirst') }}
      </p>
    </template>

    <CheckpointChanges v-model:open="showing" :sandbox="sandbox.id" :checkpoint="looking" />
    <UndoDialog v-model:open="undoing" :sandbox="sandbox" :checkpoint="looking" />
  </div>
</template>
