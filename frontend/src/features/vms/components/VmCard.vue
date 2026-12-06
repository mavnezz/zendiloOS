<script setup lang="ts">
import {
  Archive,
  Camera,
  CirclePower,
  HardDrive,
  Info,
  LoaderCircle,
  Monitor,
  Pencil,
  Play,
  Power,
  RotateCcw,
  Square,
  Trash2,
  TriangleAlert,
  Zap,
} from 'lucide-vue-next'
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Job, VirtualMachine, VmLoad } from '@/shared/api/types'
import { formatBytes, formatDateTime, formatPercent, formatRate } from '@/shared/lib/format'
import { ActionMenu, type Action } from '@/shared/ui/action-menu'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { Meter } from '@/shared/ui/meter'
import { SplitButton } from '@/shared/ui/split-button'

import {
  type CardAction,
  formatMemory,
  fromNetwork,
  isOn,
  stateVariant,
  totalDiskGib,
} from '../lib/vms'

/**
 * One VM; `load`: what it uses now, while it runs and is looked at;
 * `work`: the backup or restore it is in, if one runs, which keeps it from
 * starting; `cutOff`: not made yet, and no job makes it any more, so it
 * can only be deleted.
 */
const props = defineProps<{
  vm: VirtualMachine
  load?: VmLoad | null
  busy?: boolean
  work?: Job | null
  cutOff?: boolean
}>()
const emit = defineEmits<{
  console: []
  start: []
  shutDown: []
  cancel: []
  action: [id: CardAction]
  /** The pools its disks are on, to import. */
  storage: []
  dismissNote: []
}>()

const i18n = useI18n()
const { t } = i18n
const on = computed(() => isOn(props.vm.state))
const creating = computed(() => props.vm.state === 'creating')
/** libvirt has no domain of it (a restore onto a system disk installed afresh). */
const missing = computed(() => props.vm.missing ?? null)
const missingText = computed(() => {
  const why = missing.value
  if (!why) return ''
  if (why.reason === 'disks_missing') return t('vms.missing.disks', { pools: why.pools.join(', ') })
  if (why.reason === 'failed') return t('vms.missing.failed', { detail: why.detail })
  return t('vms.missing.notInstalled')
})
/** Defined again from its settings: what is lost here with its firmware's state. */
const definedAgain = computed(() => {
  const at = props.vm.defined_again_at
  if (at === null || at === undefined) return null
  const lost =
    props.vm.firmware === 'uefi' && props.vm.tpm
      ? 'uefiTpm'
      : props.vm.firmware === 'uefi'
        ? 'uefi'
        : props.vm.tpm
          ? 'tpm'
          : 'nothing'
  return t(`vms.definedAgain.${lost}`, { at: formatDateTime(at * 1000) })
})
const unusable = computed(() => creating.value || Boolean(missing.value))

const stops = computed<Action[]>(() => [
  { id: 'restart', label: t('vms.restart'), icon: RotateCcw },
  { id: 'force_off', label: t('vms.forceOff'), icon: Zap, destructive: true },
])

const more = computed<Action[]>(() => [
  { id: 'edit', label: t('vms.editVm'), icon: Pencil, disabled: unusable.value },
  { id: 'snapshots', label: t('vms.snapshots.action'), icon: Camera, disabled: unusable.value },
  {
    id: 'backup',
    label: t('vms.backup.action'),
    icon: Archive,
    disabled: unusable.value || Boolean(props.work),
  },
  {
    id: 'autostart',
    label: props.vm.autostart ? t('vms.autostartOff') : t('vms.autostartOn'),
    icon: CirclePower,
    disabled: unusable.value,
  },
  {
    id: 'delete',
    label: t('vms.delete'),
    icon: Trash2,
    destructive: true,
    disabled: creating.value && !props.cutOff,
  },
])

const network = computed(() => {
  if (!props.vm.nics.length) return t('vms.noNetwork')
  const ways = props.vm.nics.map((nic) => {
    const { kind, device } = fromNetwork(nic.network)
    return kind === 'user' ? t('vms.userNetwork') : t(`vms.networks.on.${kind}`, { device })
  })
  return [...new Set(ways)].join(', ')
})

const memoryBytes = computed(() => props.vm.memory_mib * 1024 * 1024)
const used = computed(() => props.load?.memory_used_bytes ?? null)
const workStep = computed(() => {
  const step = props.work?.step ?? 'working'
  const key = `vms.jobSteps.${step}`
  return i18n.te(key) ? t(key) : t('vms.jobSteps.working')
})
const counted = computed(
  () =>
    props.load?.received_bytes_per_second !== null &&
    props.load?.received_bytes_per_second !== undefined,
)
</script>

<!-- One VM: what it is, what it uses, and what can be done with it. -->
<template>
  <article class="grid gap-4 rounded-xl border bg-card p-4" :data-vm="vm.id">
    <header class="flex items-start gap-3">
      <span
        class="grid size-10 shrink-0 place-items-center rounded-lg bg-linear-to-br from-violet-400 to-indigo-600 text-white"
        aria-hidden="true"
      >
        <Monitor class="size-5" />
      </span>
      <div class="grid min-w-0 flex-1 gap-0.5">
        <h3 class="truncate font-semibold" :title="vm.name">{{ vm.name }}</h3>
        <p class="truncate text-xs text-muted-foreground">
          {{ t(`vms.os.${vm.os}`) }} · {{ network }}
        </p>
      </div>
      <Badge :variant="stateVariant(vm.state)" data-testid="vm-state">
        <LoaderCircle v-if="creating || vm.state === 'shutting_down'" class="animate-spin" />
        {{ t(`vms.states.${vm.state}`) }}
      </Badge>
    </header>

    <dl v-if="on" class="grid gap-3 text-sm" data-testid="vm-load">
      <div class="grid gap-1">
        <div class="flex items-baseline justify-between gap-2">
          <dt class="text-xs text-muted-foreground">
            {{ t('vms.load.cpu') }} · {{ t('vms.cpus', vm.cpus) }}
          </dt>
          <dd class="font-medium tabular-nums">
            {{
              load?.cpu_percent !== null && load?.cpu_percent !== undefined
                ? formatPercent(load.cpu_percent)
                : t('vms.load.waiting')
            }}
          </dd>
        </div>
        <Meter :value="(load?.cpu_percent ?? 0) / 100" :label="t('vms.load.cpu')" />
      </div>
      <div class="grid gap-1">
        <div class="flex items-baseline justify-between gap-2">
          <dt class="text-xs text-muted-foreground">{{ t('vms.load.memory') }}</dt>
          <dd class="font-medium tabular-nums">
            {{
              used !== null
                ? t('vms.overview.memoryValue', {
                    assigned: formatBytes(used),
                    total: formatMemory(vm.memory_mib),
                  })
                : formatMemory(vm.memory_mib)
            }}
          </dd>
        </div>
        <Meter :value="used !== null ? used / memoryBytes : 0" :label="t('vms.load.memory')" />
      </div>
      <div class="flex items-baseline justify-between gap-2">
        <dt class="text-xs text-muted-foreground">{{ t('vms.load.network') }}</dt>
        <dd v-if="counted && load" class="flex gap-3 font-medium tabular-nums">
          <span>↓ {{ formatRate(load.received_bytes_per_second ?? 0) }}</span>
          <span>↑ {{ formatRate(load.sent_bytes_per_second ?? 0) }}</span>
        </dd>
        <dd v-else class="text-xs text-muted-foreground">
          {{ load ? t('vms.load.notCounted') : t('vms.load.waiting') }}
        </dd>
      </div>
    </dl>
    <dl v-else class="grid grid-cols-3 gap-2 text-sm">
      <div class="grid gap-0.5">
        <dt class="text-xs text-muted-foreground">CPU</dt>
        <dd class="font-medium tabular-nums">{{ t('vms.cpus', vm.cpus) }}</dd>
      </div>
      <div class="grid gap-0.5">
        <dt class="text-xs text-muted-foreground">{{ t('vms.memory') }}</dt>
        <dd class="font-medium tabular-nums">{{ formatMemory(vm.memory_mib) }}</dd>
      </div>
      <div class="grid gap-0.5">
        <dt class="text-xs text-muted-foreground">{{ t('vms.disks', vm.disks.length) }}</dt>
        <dd class="font-medium tabular-nums">{{ totalDiskGib(vm) }} GiB</dd>
      </div>
    </dl>

    <div
      v-if="missing"
      class="grid gap-2 rounded-lg border border-warning/40 bg-warning/5 p-3 text-sm"
      data-testid="vm-missing"
    >
      <p class="flex gap-2">
        <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" />
        <span>{{ missingText }}</span>
      </p>
      <Button
        v-if="missing.reason === 'disks_missing'"
        size="sm"
        variant="outline"
        class="justify-self-start"
        @click="emit('storage')"
      >
        <HardDrive />
        {{ t('vms.missing.toStorage') }}
      </Button>
    </div>
    <div
      v-else-if="definedAgain"
      class="grid gap-2 rounded-lg border border-info/30 bg-info/5 p-3 text-sm"
      data-testid="vm-defined-again"
    >
      <p class="flex gap-2">
        <Info class="mt-0.5 size-4 shrink-0 text-info" />
        <span>{{ definedAgain }}</span>
      </p>
      <Button
        size="sm"
        variant="outline"
        class="justify-self-start"
        :disabled="busy"
        @click="emit('dismissNote')"
      >
        {{ t('vms.definedAgain.dismiss') }}
      </Button>
    </div>

    <div
      v-if="work"
      class="grid gap-2 rounded-lg border border-info/30 bg-info/5 p-3 text-sm"
      data-testid="vm-work"
    >
      <div class="flex items-center gap-2">
        <LoaderCircle class="size-4 animate-spin text-info" />
        <span class="flex-1 font-medium">
          {{ work.kind === 'vms.restore' ? t('vms.work.restore') : t('vms.work.backup') }}
          · {{ workStep }}
        </span>
        <span v-if="work.progress !== null && work.progress !== undefined" class="tabular-nums">
          {{ formatPercent(work.progress * 100) }}
        </span>
        <Button
          size="sm"
          variant="outline"
          :aria-label="t('vms.work.cancelLabel', { name: vm.name })"
          @click="emit('cancel')"
        >
          {{ t('vms.work.cancel') }}
        </Button>
      </div>
      <Meter :value="work.progress ?? 0" :label="workStep" />
    </div>

    <footer class="flex flex-wrap items-center gap-2">
      <Button size="sm" :disabled="!on" @click="emit('console')">
        <Monitor />
        {{ t('vms.console') }}
      </Button>
      <SplitButton
        v-if="on"
        :label="t('vms.shutDown')"
        :icon="Square"
        :actions="stops"
        :menu-label="t('vms.shutDownMenu', { name: vm.name })"
        :disabled="busy || vm.state === 'shutting_down'"
        @click="emit('shutDown')"
        @select="(id: string) => emit('action', id as CardAction)"
      />
      <Button
        v-else
        size="sm"
        variant="outline"
        :disabled="busy || unusable || Boolean(work)"
        @click="emit('start')"
      >
        <Play />
        {{ t('vms.start') }}
      </Button>
      <Badge v-if="vm.autostart" variant="outline" class="ml-1">
        <Power />
        {{ t('vms.autostart') }}
      </Badge>
      <span class="ml-auto">
        <ActionMenu
          :actions="more"
          :label="t('vms.more', { name: vm.name })"
          @select="(id: string) => emit('action', id as CardAction)"
        />
      </span>
    </footer>
  </article>
</template>
