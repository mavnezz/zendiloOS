<script setup lang="ts">
import { Camera, LoaderCircle, RotateCcw, Trash2 } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type {
  Share,
  ShareSnapshot,
  ShareSnapshotSchedule,
  SnapshotFrequency,
} from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { formatBytes, formatDateTime } from '@/shared/lib/format'
import { DEFAULT_KEEP } from '@/shared/lib/snapshots'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { ModalDialog } from '@/shared/ui/dialog'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'
import { LoadState } from '@/shared/ui/load-state'

import { useAdminSnapshots, useSnapshotActions } from '../../sharing'

const props = defineProps<{ share: Share | null }>()
const open = defineModel<boolean>('open', { default: false })

const { t } = useI18n()
const id = computed(() => props.share?.id ?? null)
const { data, error, refetch } = useAdminSnapshots(id)
const actions = useSnapshotActions()

const FREQUENCIES: SnapshotFrequency[] = ['hourly', 'daily', 'weekly', 'monthly']

interface Plan {
  on: boolean
  /** As typed; a number from 1 to 100. */
  keep: string
}
const plans = ref<Record<SnapshotFrequency, Plan>>(emptyPlans())
const note = ref('')
const deleting = ref<ShareSnapshot | null>(null)
/** What is being carried out; one thing at a time. */
const busy = ref<'schedule' | 'take' | 'delete' | 'rollback' | null>(null)
const failure = ref<string | null>(null)
const saved = ref(false)
/** The snapshot to roll back to, and the share's name as typed. */
const rollingBack = ref<string | null>(null)
const typedName = ref('')
const rolledBack = ref<string | null>(null)

/** Snapshots taken after `label`: they go with a rollback. */
function laterThan(label: string): number {
  const all = data.value?.snapshots ?? []
  const target = all.find((s) => s.label === label)
  return target ? all.filter((s) => s.taken_at > target.taken_at).length : 0
}

function rollback(label: string): Promise<void> {
  const share = props.share
  if (!share) return Promise.resolve()
  return run('rollback', async () => {
    await actions.rollback(share.id, label, typedName.value)
    const taken = data.value?.snapshots.find((s) => s.label === label)
    rolledBack.value = taken ? formatDateTime(taken.taken_at * 1000) : label
    rollingBack.value = null
    typedName.value = ''
  })
}

function emptyPlans(): Record<SnapshotFrequency, Plan> {
  return {
    hourly: { on: false, keep: String(DEFAULT_KEEP.hourly) },
    daily: { on: false, keep: String(DEFAULT_KEEP.daily) },
    weekly: { on: false, keep: String(DEFAULT_KEEP.weekly) },
    monthly: { on: false, keep: String(DEFAULT_KEEP.monthly) },
  }
}

function fill(): void {
  const next = emptyPlans()
  for (const schedule of data.value?.schedules ?? []) {
    next[schedule.frequency] = { on: true, keep: String(schedule.keep) }
  }
  plans.value = next
}
// The form follows the server's schedules whenever they are loaded anew.
watch(() => data.value?.schedules, fill, { immediate: true })

watch(open, (isOpen) => {
  if (!isOpen) return
  // What was changed and not saved the last time is not what holds.
  fill()
  note.value = ''
  deleting.value = null
  failure.value = null
  saved.value = false
  rollingBack.value = null
  typedName.value = ''
  rolledBack.value = null
})

async function run(
  what: NonNullable<typeof busy.value>,
  action: () => Promise<unknown>,
): Promise<void> {
  if (busy.value) return
  busy.value = what
  failure.value = null
  try {
    await action()
  } catch (problem) {
    failure.value = problemMessage(problem)
  } finally {
    busy.value = null
  }
}

function saveSchedules(): Promise<void> {
  const share = props.share
  if (!share) return Promise.resolve()
  const body: ShareSnapshotSchedule[] = FREQUENCIES.filter((f) => plans.value[f].on).map((f) => ({
    frequency: f,
    keep: Math.round(Number(plans.value[f].keep)),
  }))
  saved.value = false
  return run('schedule', async () => {
    await actions.schedule(share.id, body)
    saved.value = true
  })
}

function take(): Promise<void> {
  const share = props.share
  if (!share) return Promise.resolve()
  return run('take', async () => {
    await actions.take(share.id, note.value)
    note.value = ''
  })
}

function remove(): void {
  const share = props.share
  const label = deleting.value?.label
  if (share && label) void run('delete', () => actions.remove(share.id, label))
}
</script>

<!-- A share's snapshots: schedules, one taken by hand, the list. -->
<template>
  <ModalDialog
    v-model:open="open"
    :title="t('shares.snapshots.title', { name: share?.name ?? '' })"
    :description="t('shares.snapshots.description')"
    :close-label="t('desktop.close')"
  >
    <Alert v-if="failure" variant="destructive">{{ failure }}</Alert>
    <Alert v-if="rolledBack">{{ t('shares.snapshots.rolledBack', { time: rolledBack }) }}</Alert>

    <form class="grid gap-2" @submit.prevent="saveSchedules">
      <h3 class="text-sm font-medium">{{ t('shares.snapshots.schedules') }}</h3>
      <div
        v-for="frequency in FREQUENCIES"
        :key="frequency"
        class="flex items-center gap-3 text-sm"
      >
        <label class="flex flex-1 items-center gap-2">
          <input v-model="plans[frequency].on" type="checkbox" class="size-4" />
          {{ t(`shares.snapshots.frequency.${frequency}`) }}
        </label>
        <Label :for="`keep-${frequency}`" class="text-xs text-muted-foreground">
          {{ t('shares.snapshots.keep') }}
        </Label>
        <Input
          :id="`keep-${frequency}`"
          v-model="plans[frequency].keep"
          type="number"
          min="1"
          max="100"
          class="h-8 w-20"
          :disabled="!plans[frequency].on"
        />
      </div>
      <div class="flex items-center justify-end gap-2">
        <span v-if="saved" class="text-xs text-muted-foreground">{{
          t('shares.snapshots.saved')
        }}</span>
        <Button type="submit" size="sm" variant="outline" :disabled="!data || busy !== null">{{
          t('shares.snapshots.save')
        }}</Button>
      </div>
    </form>

    <form class="grid gap-2" @submit.prevent="take">
      <Label for="snapshot-note">{{ t('shares.snapshots.note') }}</Label>
      <div class="flex gap-2">
        <Input id="snapshot-note" v-model="note" maxlength="200" autocomplete="off" />
        <Button type="submit" size="sm" :disabled="busy !== null">
          <LoaderCircle v-if="busy === 'take'" class="animate-spin" />
          <Camera v-else />
          {{ busy === 'take' ? t('shares.snapshots.taking') : t('shares.snapshots.take') }}
        </Button>
      </div>
    </form>

    <div class="grid gap-1">
      <h3 class="text-sm font-medium">{{ t('shares.snapshots.list') }}</h3>
      <LoadState
        :loaded="data !== undefined"
        :error="error"
        :retry="refetch"
        :empty="!data?.snapshots.length"
        :empty-text="t('shares.snapshots.none')"
        class="h-24"
      >
        <ul class="divide-y rounded-md border">
          <li
            v-for="snapshot in data?.snapshots ?? []"
            :key="snapshot.label"
            class="grid gap-2 px-3 py-2 text-sm"
          >
            <div class="flex items-center gap-2">
              <div class="min-w-0 flex-1">
                <p class="font-medium tabular-nums">
                  {{ formatDateTime(snapshot.taken_at * 1000) }}
                </p>
                <p class="truncate text-xs text-muted-foreground">
                  <template v-if="snapshot.note">{{ snapshot.note }} · </template>
                  {{ formatBytes(snapshot.used_bytes) }}
                </p>
              </div>
              <Badge v-if="!snapshot.schedules.length" variant="outline">
                {{ t('shares.snapshots.byHand') }}
              </Badge>
              <Badge v-for="frequency in snapshot.schedules" :key="frequency" variant="secondary">
                {{ t(`shares.snapshots.frequency.${frequency}`) }}
              </Badge>
              <Button
                variant="ghost"
                size="icon"
                :disabled="busy !== null"
                :title="t('shares.snapshots.rollback')"
                :aria-label="t('shares.snapshots.rollback')"
                @click="((rollingBack = snapshot.label), (typedName = ''))"
              >
                <RotateCcw />
              </Button>
              <Button
                variant="ghost"
                size="icon"
                :disabled="busy !== null"
                :title="t('shares.snapshots.delete')"
                :aria-label="t('shares.snapshots.delete')"
                @click="deleting = snapshot"
              >
                <Trash2 />
              </Button>
            </div>
            <form
              v-if="rollingBack === snapshot.label"
              class="grid gap-2 rounded-md border border-destructive/40 bg-destructive/5 p-3"
              @submit.prevent="rollback(snapshot.label)"
            >
              <p>
                {{
                  t('shares.snapshots.rollbackWarning', {
                    share: share?.name ?? '',
                    time: formatDateTime(snapshot.taken_at * 1000),
                  })
                }}
                <template v-if="laterThan(snapshot.label)">
                  {{
                    t(
                      'shares.snapshots.rollbackLater',
                      { count: laterThan(snapshot.label) },
                      laterThan(snapshot.label),
                    )
                  }}
                </template>
              </p>
              <Label :for="`rollback-${snapshot.label}`">
                {{ t('shares.snapshots.rollbackConfirm', { share: share?.name ?? '' }) }}
              </Label>
              <div class="flex gap-2">
                <Input :id="`rollback-${snapshot.label}`" v-model="typedName" autocomplete="off" />
                <Button
                  type="submit"
                  size="sm"
                  variant="destructive"
                  :disabled="typedName !== share?.name || busy !== null"
                >
                  <LoaderCircle v-if="busy === 'rollback'" class="animate-spin" />
                  {{
                    busy === 'rollback'
                      ? t('shares.snapshots.rollingBack')
                      : t('shares.snapshots.rollback')
                  }}
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  :disabled="busy === 'rollback'"
                  @click="rollingBack = null"
                >
                  {{ t('desktop.cancel') }}
                </Button>
              </div>
            </form>
          </li>
        </ul>
      </LoadState>
    </div>

    <ConfirmDialog
      :open="deleting !== null"
      :title="
        t('shares.snapshots.deleteTitle', {
          time: deleting ? formatDateTime(deleting.taken_at * 1000) : '',
        })
      "
      :description="t('shares.snapshots.deleteText')"
      :confirm-label="t('shares.snapshots.delete')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @update:open="(isOpen: boolean) => !isOpen && (deleting = null)"
      @confirm="remove"
    />
  </ModalDialog>
</template>
