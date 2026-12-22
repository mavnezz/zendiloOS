<script setup lang="ts">
import {
  FolderOpen,
  LoaderCircle,
  PanelTop,
  Play,
  Power,
  RotateCcw,
  RotateCw,
  Settings2,
  Square,
  SquareTerminal,
  Trash2,
  TriangleAlert,
  Zap,
} from 'lucide-vue-next'
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox } from '@/shared/api/types'
import { formatBytes, formatPercent } from '@/shared/lib/format'
import { ActionMenu, type Action } from '@/shared/ui/action-menu'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { Meter } from '@/shared/ui/meter'
import { SplitButton } from '@/shared/ui/split-button'

import {
  type CardAction,
  allowed,
  formatMemory,
  isBusy,
  isOn,
  stateKey,
  stateVariant,
} from '../lib/sandboxes'
import AgentIcon from './AgentIcon.vue'
import MissingNotice from './MissingNotice.vue'
import PausedNotice from './PausedNotice.vue'

/**
 * One sandbox: what it is, what it uses, and what can be done with it.
 * `relay`: the relay is there, so it can start; `fits`: a start leaves
 * the NAS the memory it keeps; `pending`: a change of it is being asked for.
 */
const props = defineProps<{
  sandbox: Sandbox
  relay?: boolean
  fits?: boolean
  pending?: boolean
}>()
const emit = defineEmits<{
  open: []
  terminal: []
  start: []
  stop: []
  action: [id: CardAction]
}>()

const { t } = useI18n()
const can = computed(() => allowed(props.sandbox, props.relay ?? true))
const running = computed(() => props.sandbox.power === 'running')
const turning = computed(() => isBusy(props.sandbox))
const load = computed(() => props.sandbox.load ?? null)
const memoryBytes = computed(() => props.sandbox.resources.memory_mib * 1024 * 1024)
const used = computed(() => load.value?.memory_used_bytes ?? null)

const stops = computed<Action[]>(() => [
  { id: 'restart', label: t('sandboxes.restart'), icon: RotateCw, disabled: !can.value.restart },
  { id: 'stop_now', label: t('sandboxes.stopNow'), icon: Zap, destructive: true },
])

const more = computed<Action[]>(() => [
  { id: 'open', label: t('sandboxes.open'), icon: PanelTop },
  { id: 'settings', label: t('sandboxes.settings'), icon: Settings2 },
  { id: 'reset', label: t('sandboxes.reset'), icon: RotateCcw, disabled: !can.value.reset },
  {
    id: 'remove',
    label: t('sandboxes.remove'),
    icon: Trash2,
    destructive: true,
    disabled: !can.value.remove,
  },
])

/** A click on the card opens it, unless it was on one of its buttons. */
function clicked(event: MouseEvent): void {
  if ((event.target as HTMLElement | null)?.closest('button, a, input')) return
  emit('open')
}
</script>

<!-- One sandbox: what it is, what it uses, and what can be done with it. -->
<template>
  <article
    class="grid cursor-pointer gap-4 rounded-xl border bg-card p-4 transition-colors hover:border-foreground/20"
    :data-sandbox="sandbox.id"
    @click="clicked"
  >
    <header class="flex items-start gap-3">
      <span
        class="grid size-10 shrink-0 place-items-center rounded-lg bg-linear-to-br from-zinc-600 to-zinc-900 text-white"
        aria-hidden="true"
      >
        <AgentIcon :agent="sandbox.agent" class="size-5" />
      </span>
      <div class="grid min-w-0 flex-1 gap-0.5">
        <button
          type="button"
          class="truncate text-left font-semibold outline-none hover:underline focus-visible:underline"
          :title="sandbox.name"
          @click="emit('open')"
        >
          {{ sandbox.name }}
        </button>
        <p class="truncate text-xs text-muted-foreground">
          {{ t(`sandboxes.agents.${sandbox.agent}`) }}
        </p>
      </div>
      <Badge :variant="stateVariant(sandbox)" data-testid="sandbox-state">
        <LoaderCircle v-if="turning" class="animate-spin" />
        {{ t(`sandboxes.${stateKey(sandbox)}`) }}
      </Badge>
    </header>

    <p class="flex min-w-0 items-center gap-2 text-sm" data-testid="sandbox-folder">
      <FolderOpen class="size-4 shrink-0 text-muted-foreground" />
      <template v-if="sandbox.folder">
        <span class="min-w-0 truncate font-mono text-xs" :title="sandbox.folder.path">
          {{ sandbox.share ?? '?' }}/{{ sandbox.folder.path }}
        </span>
        <span class="shrink-0 text-xs text-muted-foreground">
          ·
          {{
            sandbox.folder.read_only
              ? t('sandboxes.folder.readOnly')
              : t('sandboxes.folder.readWrite')
          }}
        </span>
      </template>
      <span v-else class="text-xs text-muted-foreground">{{ t('sandboxes.folder.none') }}</span>
    </p>

    <dl v-if="running" class="grid gap-3 text-sm" data-testid="sandbox-load">
      <div class="grid gap-1">
        <div class="flex items-baseline justify-between gap-2">
          <dt class="text-xs text-muted-foreground">
            {{ t('sandboxes.load.cpu') }} · {{ t('sandboxes.vcpus', sandbox.resources.vcpus) }}
          </dt>
          <dd class="font-medium tabular-nums">
            {{
              load?.cpu_percent !== null && load?.cpu_percent !== undefined
                ? formatPercent(load.cpu_percent)
                : t('sandboxes.load.waiting')
            }}
          </dd>
        </div>
        <Meter :value="(load?.cpu_percent ?? 0) / 100" :label="t('sandboxes.load.cpu')" />
      </div>
      <div class="grid gap-1">
        <div class="flex items-baseline justify-between gap-2">
          <dt class="text-xs text-muted-foreground">{{ t('sandboxes.load.memory') }}</dt>
          <dd class="font-medium tabular-nums">
            {{
              used !== null
                ? t('sandboxes.load.memoryValue', {
                    used: formatBytes(used),
                    total: formatMemory(sandbox.resources.memory_mib),
                  })
                : formatMemory(sandbox.resources.memory_mib)
            }}
          </dd>
        </div>
        <Meter
          :value="used !== null ? used / memoryBytes : 0"
          :label="t('sandboxes.load.memory')"
        />
      </div>
    </dl>
    <dl v-else class="grid grid-cols-3 gap-2 text-sm">
      <div class="grid gap-0.5">
        <dt class="text-xs text-muted-foreground">{{ t('sandboxes.load.cpu') }}</dt>
        <dd class="font-medium tabular-nums">
          {{ t('sandboxes.vcpus', sandbox.resources.vcpus) }}
        </dd>
      </div>
      <div class="grid gap-0.5">
        <dt class="text-xs text-muted-foreground">{{ t('sandboxes.load.memory') }}</dt>
        <dd class="font-medium tabular-nums">{{ formatMemory(sandbox.resources.memory_mib) }}</dd>
      </div>
      <div class="grid gap-0.5">
        <dt class="text-xs text-muted-foreground">{{ t('sandboxes.disks') }}</dt>
        <dd class="font-medium tabular-nums">
          {{ sandbox.resources.system_gib + sandbox.resources.home_gib }} GiB
        </dd>
      </div>
    </dl>

    <MissingNotice v-if="sandbox.missing" :missing="sandbox.missing" compact />
    <PausedNotice
      v-else-if="sandbox.power === 'paused'"
      :disabled="pending || !can.resume"
      @resume="emit('action', 'resume')"
    />
    <div
      v-else-if="sandbox.problem"
      class="grid gap-2 rounded-lg border border-warning/40 bg-warning/5 p-3 text-sm"
      data-testid="sandbox-problem"
    >
      <p class="flex gap-2">
        <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" />
        <span>{{ t('sandboxes.problem') }}</span>
      </p>
      <Button size="sm" variant="outline" class="justify-self-start" @click="emit('open')">
        {{ t('sandboxes.showLog') }}
      </Button>
    </div>
    <p
      v-else-if="can.start && fits === false"
      class="flex gap-2 text-xs text-muted-foreground"
      data-testid="sandbox-no-memory"
    >
      <TriangleAlert class="size-4 shrink-0 text-warning" />
      {{ t('sandboxes.noMemory') }}
    </p>

    <footer class="flex flex-wrap items-center gap-2">
      <Button size="sm" :disabled="!can.terminal" @click="emit('terminal')">
        <SquareTerminal />
        {{ t('sandboxes.terminal') }}
      </Button>
      <SplitButton
        v-if="isOn(sandbox)"
        :label="t('sandboxes.stop')"
        :icon="Square"
        :actions="stops"
        :menu-label="t('sandboxes.stopMenu', { name: sandbox.name })"
        :disabled="pending || !can.stop"
        @click="emit('stop')"
        @select="(id: string) => emit('action', id as CardAction)"
      />
      <Button
        v-else
        size="sm"
        variant="outline"
        :disabled="pending || !can.start"
        @click="emit('start')"
      >
        <Play />
        {{ t('sandboxes.start') }}
      </Button>
      <Badge v-if="sandbox.autostart" variant="outline" class="ml-1">
        <Power />
        {{ t('sandboxes.autostart') }}
      </Badge>
      <span class="ml-auto">
        <ActionMenu
          :actions="more"
          :label="t('sandboxes.more', { name: sandbox.name })"
          @select="(id: string) => emit('action', id as CardAction)"
        />
      </span>
    </footer>
  </article>
</template>
