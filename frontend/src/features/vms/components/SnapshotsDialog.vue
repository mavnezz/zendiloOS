<script setup lang="ts">
import { Camera, History, Info, LoaderCircle, Trash2 } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { VirtualMachine, VmSnapshot } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { formatBytes, formatDateTime } from '@/shared/lib/format'
import { DEFAULT_KEEP } from '@/shared/lib/snapshots'
import { ActionMenu, type Action } from '@/shared/ui/action-menu'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { ModalDialog } from '@/shared/ui/dialog'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'
import { LoadState } from '@/shared/ui/load-state'

import { useSnapshotActions, useVmSnapshots } from '../api'
import {
  FREQUENCIES,
  KEEP_MAX,
  consistencyVariant,
  newerThan,
  scheduleDraft,
  scheduleList,
  snapshotNameValid,
  type ScheduleDraft,
} from '../lib/backups'
import { isOn } from '../lib/vms'

/** A VM's snapshots: taken, rolled back while it is off, deleted, and on schedules. */
const props = defineProps<{ vm: VirtualMachine }>()
const open = defineModel<boolean>('open', { default: false })

const { t } = useI18n()
const actions = useSnapshotActions()
const { data, error, refetch } = useVmSnapshots(() => (open.value ? props.vm.id : null))

const name = ref('')
/** What is being carried out; one thing at a time. */
const busy = ref<'schedule' | 'take' | 'delete' | 'rollback' | null>(null)
/** When the snapshot the disks went back to was taken. */
const rolledBack = ref<string | null>(null)
const failure = ref<string | null>(null)
const rolling = ref<VmSnapshot | null>(null)
const deleting = ref<VmSnapshot | null>(null)
const draft = ref<ScheduleDraft>(scheduleDraft([]))
const savedSchedules = ref(false)

watch(open, (isOpen) => {
  if (!isOpen) return
  name.value = ''
  failure.value = null
  rolledBack.value = null
  savedSchedules.value = false
})
watch(
  () => data.value?.schedules,
  (schedules) => {
    if (schedules) draft.value = scheduleDraft(schedules)
  },
  { immediate: true },
)

const snapshots = computed(() => data.value?.snapshots ?? [])
const off = computed(() => props.vm.state === 'shut_off')
const later = computed(() => (rolling.value ? newerThan(snapshots.value, rolling.value.label) : []))
const schedules = computed(() => scheduleList(draft.value))
const when = (snapshot: VmSnapshot | null) =>
  snapshot ? formatDateTime(snapshot.taken_at * 1000) : ''

async function run(
  what: NonNullable<typeof busy.value>,
  work: () => Promise<unknown>,
): Promise<void> {
  if (busy.value) return
  busy.value = what
  failure.value = null
  try {
    await work()
  } catch (problem) {
    failure.value = problemMessage(problem)
  } finally {
    busy.value = null
  }
}

async function take(): Promise<void> {
  if (!snapshotNameValid(name.value)) return
  await run('take', async () => {
    await actions.take(props.vm.id, name.value.trim())
    name.value = ''
  })
}

function rollback(): void {
  const snapshot = rolling.value
  const newer = later.value.length > 0
  if (!snapshot) return
  rolledBack.value = null
  void run('rollback', async () => {
    await actions.rollback(props.vm.id, snapshot.label, newer)
    rolledBack.value = when(snapshot)
  })
}

function remove(): void {
  const snapshot = deleting.value
  if (snapshot) void run('delete', () => actions.remove(props.vm.id, snapshot.label))
}

async function saveSchedules(): Promise<void> {
  const list = schedules.value
  if (!list) return
  savedSchedules.value = false
  await run('schedule', async () => {
    await actions.setSchedules(props.vm.id, list)
    savedSchedules.value = true
  })
}

function toggle(frequency: keyof ScheduleDraft, on: boolean): void {
  draft.value = { ...draft.value, [frequency]: on ? DEFAULT_KEEP[frequency] : null }
}

function setKeep(frequency: keyof ScheduleDraft, value: string | number): void {
  draft.value = { ...draft.value, [frequency]: Number(value) }
}

function menu(): Action[] {
  return [
    {
      id: 'rollback',
      label: off.value ? t('vms.snapshots.rollback') : t('vms.snapshots.rollbackOff'),
      icon: History,
      disabled: !off.value || busy.value !== null,
    },
    {
      id: 'delete',
      label: t('vms.snapshots.delete'),
      icon: Trash2,
      destructive: true,
      disabled: busy.value !== null,
    },
  ]
}

function select(snapshot: VmSnapshot, id: string): void {
  if (id === 'rollback') rolling.value = snapshot
  else deleting.value = snapshot
}

const hint = 'text-xs text-muted-foreground'
</script>

<!-- A VM's snapshots: every disk at one moment, by hand and on schedules. -->
<template>
  <ModalDialog
    v-model:open="open"
    :title="t('vms.snapshots.title', { name: vm.name })"
    :description="t('vms.snapshots.description')"
    :close-label="t('desktop.close')"
    wide
  >
    <div class="grid gap-5">
      <Alert v-if="isOn(vm.state)" data-testid="vm-snapshot-running">
        <Info />
        {{ t('vms.snapshots.running') }}
      </Alert>
      <Alert v-if="failure" variant="destructive" data-testid="vm-snapshot-failure">{{
        failure
      }}</Alert>
      <p
        v-if="busy === 'rollback'"
        class="flex items-center gap-2 text-sm text-muted-foreground"
        role="status"
      >
        <LoaderCircle class="size-4 animate-spin" />
        {{ t('vms.snapshots.rollingBack') }}
      </p>
      <Alert v-if="rolledBack" data-testid="vm-rolled-back">{{
        t('vms.snapshots.rolledBack', { name: vm.name, when: rolledBack })
      }}</Alert>

      <form id="vm-snapshot-take" class="flex flex-wrap items-end gap-2" @submit.prevent="take">
        <div class="grid min-w-48 flex-1 gap-2">
          <Label for="vm-snapshot-name">{{ t('vms.snapshots.name') }}</Label>
          <Input
            id="vm-snapshot-name"
            v-model="name"
            maxlength="64"
            autocomplete="off"
            :placeholder="t('vms.snapshots.namePlaceholder')"
            :aria-invalid="!snapshotNameValid(name)"
          />
        </div>
        <Button type="submit" :disabled="busy !== null || !snapshotNameValid(name)">
          <LoaderCircle v-if="busy === 'take'" class="animate-spin" />
          <Camera v-else />
          {{ busy === 'take' ? t('vms.snapshots.taking') : t('vms.snapshots.take') }}
        </Button>
      </form>

      <LoadState
        :loaded="data !== undefined"
        :error="error"
        :retry="refetch"
        :empty="!snapshots.length"
        class="h-24"
      >
        <template #empty>
          <p class="text-sm text-muted-foreground" data-testid="vm-snapshots-empty">
            {{ t('vms.snapshots.empty') }}
          </p>
        </template>
        <ul class="grid gap-2">
          <li
            v-for="snapshot in snapshots"
            :key="snapshot.label"
            :data-snapshot="snapshot.label"
            class="flex flex-wrap items-center gap-3 rounded-xl border p-3"
          >
            <div class="grid min-w-0 flex-1 gap-0.5">
              <span class="truncate font-medium">{{
                snapshot.name ?? t('vms.snapshots.unnamed')
              }}</span>
              <span :class="hint">
                {{ when(snapshot) }} ·
                {{
                  t(
                    'vms.snapshots.disks',
                    { disks: snapshot.disks.map((slot) => slot + 1).join(', ') },
                    snapshot.disks.length,
                  )
                }}
                ·
                {{
                  t('vms.snapshots.size', {
                    used: formatBytes(snapshot.used_bytes),
                    referenced: formatBytes(snapshot.referenced_bytes),
                  })
                }}
              </span>
            </div>
            <span class="flex flex-wrap gap-1">
              <Badge
                :variant="consistencyVariant(snapshot.consistency)"
                :title="t(`vms.snapshots.consistencyHint.${snapshot.consistency}`)"
                >{{ t(`vms.snapshots.consistency.${snapshot.consistency}`) }}</Badge
              >
              <Badge v-for="frequency in snapshot.schedules" :key="frequency" variant="outline">{{
                t(`vms.snapshots.frequencies.${frequency}`)
              }}</Badge>
              <Badge v-if="!snapshot.schedules.length" variant="outline">{{
                t('vms.snapshots.byHand')
              }}</Badge>
            </span>
            <ActionMenu
              :actions="menu()"
              :label="t('vms.snapshots.more', { when: when(snapshot) })"
              @select="(id: string) => select(snapshot, id)"
            />
          </li>
        </ul>
      </LoadState>
      <p v-if="snapshots.some((s) => s.consistency === 'crash')" :class="hint">
        {{ t('vms.snapshots.consistencyHint.crash') }}
      </p>

      <form
        id="vm-snapshot-schedules"
        class="grid gap-3 border-t pt-4"
        @submit.prevent="saveSchedules"
      >
        <div class="grid gap-0.5">
          <h3 class="text-sm font-medium">{{ t('vms.snapshots.schedules') }}</h3>
          <p :class="hint">{{ t('vms.snapshots.schedulesHint') }}</p>
        </div>
        <div class="grid gap-2 sm:grid-cols-2">
          <div
            v-for="frequency in FREQUENCIES"
            :key="frequency"
            class="flex items-center gap-3 rounded-lg border p-2 text-sm"
            :data-frequency="frequency"
          >
            <label class="flex flex-1 items-center gap-2">
              <input
                type="checkbox"
                class="size-4 accent-primary"
                :checked="draft[frequency] !== null"
                @change="toggle(frequency, ($event.target as HTMLInputElement).checked)"
              />
              {{ t(`vms.snapshots.frequencies.${frequency}`) }}
            </label>
            <Input
              v-if="draft[frequency] !== null"
              :id="`vm-keep-${frequency}`"
              :model-value="draft[frequency] ?? ''"
              type="number"
              min="1"
              :max="KEEP_MAX"
              class="w-20 tabular-nums"
              :aria-label="
                t('vms.snapshots.keepFor', {
                  frequency: t(`vms.snapshots.frequencies.${frequency}`),
                })
              "
              @update:model-value="(value) => setKeep(frequency, value)"
            />
          </div>
        </div>
        <p v-if="!schedules" class="text-xs text-destructive">
          {{ t('vms.snapshots.keepInvalid') }}
        </p>
        <p v-if="savedSchedules" :class="hint" data-testid="vm-schedules-saved">
          {{ t('vms.snapshots.saved') }}
        </p>
        <div>
          <Button type="submit" variant="outline" :disabled="!schedules || !data || busy !== null">
            {{ t('vms.snapshots.saveSchedules') }}
          </Button>
        </div>
      </form>
    </div>

    <ConfirmDialog
      :open="Boolean(rolling)"
      :title="t('vms.snapshots.rollbackTitle', { name: vm.name, when: when(rolling) })"
      :description="
        [
          t('vms.snapshots.rollbackText'),
          later.length
            ? t('vms.snapshots.rollbackNewer', { labels: later.join(', ') }, later.length)
            : '',
        ]
          .filter(Boolean)
          .join(' ')
      "
      :confirm-label="t('vms.snapshots.rollback')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @update:open="(isOpen: boolean) => !isOpen && (rolling = null)"
      @confirm="rollback"
    />
    <ConfirmDialog
      :open="Boolean(deleting)"
      :title="t('vms.snapshots.deleteTitle', { when: when(deleting) })"
      :description="t('vms.snapshots.deleteText')"
      :confirm-label="t('vms.snapshots.delete')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @update:open="(isOpen: boolean) => !isOpen && (deleting = null)"
      @confirm="remove"
    />
  </ModalDialog>
</template>
