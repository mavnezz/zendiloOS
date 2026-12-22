<script setup lang="ts">
import {
  ArrowLeft,
  Download,
  LoaderCircle,
  Play,
  RotateCcw,
  RotateCw,
  ScrollText,
  Square,
  SquareTerminal,
  Trash2,
  TriangleAlert,
  Zap,
} from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox, SandboxPlugin, SandboxesOverview } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { formatBytes, formatDateTime, formatPercent } from '@/shared/lib/format'
import type { Action } from '@/shared/ui/action-menu'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { useShareList } from '@/shared/ui/folder-picker'
import { InfoList, type InfoItem } from '@/shared/ui/info-list'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'
import { LoadState } from '@/shared/ui/load-state'
import { Meter } from '@/shared/ui/meter'
import { PageTabs } from '@/shared/ui/page'
import { SplitButton } from '@/shared/ui/split-button'

import { useConnections, useSandboxActions, useSerialLog } from '../api'
import {
  AGENT_SESSION,
  INSTALL_SESSION,
  agentActions,
  allowed,
  editRequest,
  formatMemory,
  fromSandbox,
  hardwareChanged,
  isBusy,
  isOn,
  limits,
  problems,
  stateKey,
  stateVariant,
  type SandboxForm,
} from '../lib/sandboxes'
import { MAX_KEEP } from '../lib/checkpoints'
import AgentIcon from './AgentIcon.vue'
import CheckpointsSection from './CheckpointsSection.vue'
import ConnectionList from './ConnectionList.vue'
import MissingNotice from './MissingNotice.vue'
import OpeningDialog from './OpeningDialog.vue'
import OpeningsSection from './OpeningsSection.vue'
import PausedNotice from './PausedNotice.vue'
import RemoveSandboxDialog from './RemoveSandboxDialog.vue'
import SandboxFields from './SandboxFields.vue'

/**
 * One sandbox's page: how it is and what it uses, and its settings.
 * `taken`: the other sandboxes' names.
 */
const props = defineProps<{
  sandbox: Sandbox
  overview: SandboxesOverview | null
  taken: string[]
  plugin: SandboxPlugin
}>()
const tab = defineModel<string>('tab', { default: 'overview' })
/** `terminal`: its terminal, on a tmux session of its own where one is named (the agent's, its installer's). */
const emit = defineEmits<{ back: []; terminal: [session?: string]; removed: [] }>()

const { t } = useI18n()
const actions = useSandboxActions()
const { data: shares } = useShareList()

const can = computed(() => allowed(props.sandbox, props.overview?.relay ?? true))
const running = computed(() => props.sandbox.power === 'running')
const pending = ref(false)
const failure = ref<string | null>(null)
const resetting = ref(false)
const removing = ref(false)
const forcing = ref(false)

const tabs = computed(() => [
  { id: 'overview', label: t('sandboxes.page.tabs.overview') },
  { id: 'checkpoints', label: t('sandboxes.page.tabs.checkpoints') },
  { id: 'network', label: t('sandboxes.page.tabs.network') },
  { id: 'settings', label: t('sandboxes.page.tabs.settings') },
])

// Its agent: where it stands, started in its tmux session, its installer
// watched and asked for again.
const agent = computed(() => agentActions(props.sandbox))
const agentState = computed(() => props.sandbox.agent_status?.state ?? null)
const agentVariant = computed(() => {
  switch (agentState.value) {
    case 'installed':
      return 'success'
    case 'failed':
      return 'destructive'
    default:
      return 'secondary'
  }
})

// Its connections, while the tab shows them; a refused one allowed from there.
const {
  data: connections,
  error: connectionsError,
  refetch: readConnections,
} = useConnections(
  () => ({ sandbox: props.sandbox.id, limit: 100 }),
  () => tab.value === 'network',
)
const allowing = ref('')
const allowOpen = ref(false)
function allow(entry: { opening?: string | null }): void {
  allowing.value = entry.opening ?? ''
  allowOpen.value = true
}

/** Runs a change, saying why it was refused. */
async function act(change: (id: string) => Promise<unknown>): Promise<boolean> {
  pending.value = true
  failure.value = null
  try {
    await change(props.sandbox.id)
    return true
  } catch (problem) {
    failure.value = problemMessage(problem)
    return false
  } finally {
    pending.value = false
  }
}

const stops = computed<Action[]>(() => [
  { id: 'restart', label: t('sandboxes.restart'), icon: RotateCw, disabled: !can.value.restart },
  { id: 'stop_now', label: t('sandboxes.stopNow'), icon: Zap, destructive: true },
])
function stopMenu(id: string): void {
  if (id === 'restart') void act(actions.restart)
  else forcing.value = true
}

// Overview: since when, what it uses, its serial log when its guest did not come up.
const since = computed(() => {
  const at = isOn(props.sandbox) ? props.sandbox.started_at : props.sandbox.stopped_at
  return at ? t('sandboxes.page.since', { at: formatDateTime(at * 1000) }) : null
})
const load = computed(() => props.sandbox.load ?? null)
const used = computed(() => load.value?.memory_used_bytes ?? null)
const memoryBytes = computed(() => props.sandbox.resources.memory_mib * 1024 * 1024)
const { data: serial, error: serialError } = useSerialLog(
  () => props.sandbox.id,
  () => Boolean(props.sandbox.problem) && tab.value === 'overview',
)

const facts = computed<InfoItem[]>(() => {
  const sandbox = props.sandbox
  const items: InfoItem[] = [
    { label: t('sandboxes.page.agent'), value: t(`sandboxes.agents.${sandbox.agent}`) },
    { label: t('sandboxes.page.account'), value: sandbox.account, mono: true },
  ]
  if (sandbox.folder) {
    items.push(
      {
        label: t('sandboxes.page.folder'),
        value: `${sandbox.share ?? '?'}/${sandbox.folder.path}`,
        mono: true,
      },
      {
        label: t('sandboxes.page.access'),
        value: sandbox.folder.read_only
          ? t('sandboxes.folder.readOnly')
          : t('sandboxes.folder.readWrite'),
      },
    )
  } else {
    items.push({ label: t('sandboxes.page.folder'), value: t('sandboxes.folder.none') })
  }
  for (const provider of ['anthropic', 'openai'] as const) {
    const key = sandbox.keys[provider]
    items.push({
      label: t('sandboxes.page.key', { provider: t(`sandboxes.providers.${provider}`) }),
      value: key
        ? `${key.name} · ${t(`sandboxes.keys.kinds.${key.kind}`)}`
        : t('sandboxes.page.noKey'),
    })
  }
  items.push({
    label: t('sandboxes.page.runAtStart'),
    value: sandbox.run_at_start ?? t('sandboxes.page.none'),
    mono: Boolean(sandbox.run_at_start),
  })
  items.push(
    { label: t('sandboxes.load.cpu'), value: t('sandboxes.vcpus', sandbox.resources.vcpus) },
    { label: t('sandboxes.load.memory'), value: formatMemory(sandbox.resources.memory_mib) },
    { label: t('sandboxes.page.system'), value: `${sandbox.resources.system_gib} GiB` },
    { label: t('sandboxes.page.home'), value: `${sandbox.resources.home_gib} GiB` },
    { label: t('sandboxes.page.base'), value: `base-${sandbox.base}`, mono: true },
    {
      label: t('sandboxes.page.autostart'),
      value: sandbox.autostart ? t('sandboxes.page.yes') : t('sandboxes.page.no'),
    },
    { label: t('sandboxes.page.created'), value: formatDateTime(sandbox.created_at * 1000) },
  )
  return items
})

// Settings: the form, saved; resetting the system and removing it.
const form = ref<SandboxForm>(fromSandbox(props.sandbox))
const saved = ref(false)
// What was changed and not saved stays, also while another tab is looked at.
watch(
  () => props.sandbox,
  (sandbox, before) => {
    const another = sandbox.id !== before.id
    if (another) saved.value = false
    if (another || JSON.stringify(form.value) === JSON.stringify(fromSandbox(before)))
      form.value = fromSandbox(sandbox)
  },
)
const context = computed(() => ({
  taken: props.taken,
  shares: shares.value,
  cores: props.plugin.hardware.cores,
  memoryBytes: props.plugin.hardware.memory_bytes,
  before: props.sandbox,
}))
const most = computed(() => limits(context.value.cores, context.value.memoryBytes))
const found = computed(() => problems(form.value, context.value))
/** Running or busy: its resources and folder stay as they are. */
const fixed = computed(() => !can.value.editHardware)
const changed = computed(
  () => JSON.stringify(form.value) !== JSON.stringify(fromSandbox(props.sandbox)),
)
const canSave = computed(
  () =>
    changed.value &&
    can.value.edit &&
    !found.value.length &&
    !(fixed.value && hardwareChanged(form.value, props.sandbox)) &&
    !pending.value,
)

async function save(): Promise<void> {
  if (!canSave.value) return
  const request = editRequest(form.value, context.value)
  if (await act((id) => actions.edit(id, request))) saved.value = true
}
watch(
  form,
  () => {
    if (changed.value) saved.value = false
  },
  { deep: true },
)

const row = 'flex flex-wrap items-center gap-3 rounded-lg border p-3'
</script>

<!-- One sandbox: its state, what it uses, its settings, and resetting or removing it. -->
<template>
  <div class="grid content-start gap-4" :data-sandbox-page="sandbox.id">
    <div class="flex flex-wrap items-center gap-3">
      <Button
        variant="ghost"
        size="icon"
        :aria-label="t('sandboxes.page.back')"
        @click="emit('back')"
      >
        <ArrowLeft />
      </Button>
      <span
        class="grid size-12 place-items-center rounded-xl bg-linear-to-br from-zinc-600 to-zinc-900 text-white"
        aria-hidden="true"
      >
        <AgentIcon :agent="sandbox.agent" class="size-6" />
      </span>
      <div class="grid min-w-40 flex-1 gap-0.5">
        <span class="flex flex-wrap items-center gap-2">
          <h2 class="display truncate text-xl">{{ sandbox.name }}</h2>
          <Badge :variant="stateVariant(sandbox)" data-testid="sandbox-page-state">
            <LoaderCircle v-if="isBusy(sandbox)" class="animate-spin" />
            {{ t(`sandboxes.${stateKey(sandbox)}`) }}
          </Badge>
        </span>
        <span class="truncate text-xs text-muted-foreground">
          {{ t(`sandboxes.agents.${sandbox.agent}`) }}
          <template v-if="since"> · {{ since }}</template>
        </span>
      </div>
      <div class="flex items-center gap-3">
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
          @click="act((id) => actions.stop(id))"
          @select="stopMenu"
        />
        <Button
          v-else
          size="sm"
          variant="outline"
          :disabled="pending || !can.start"
          @click="act(actions.start)"
        >
          <Play />
          {{ t('sandboxes.start') }}
        </Button>
      </div>
    </div>

    <Alert v-if="failure" variant="destructive" data-testid="sandbox-page-failure">{{
      failure
    }}</Alert>
    <Alert
      v-if="overview && !overview.relay"
      class="border-warning/40 bg-warning/5"
      data-testid="sandbox-page-relay"
    >
      <TriangleAlert class="text-warning" />
      {{ t('sandboxes.relayAbsent') }}
    </Alert>

    <MissingNotice v-if="sandbox.missing" :missing="sandbox.missing" />
    <PausedNotice
      v-else-if="sandbox.power === 'paused'"
      :disabled="pending || !can.resume"
      @resume="act(actions.resume)"
    />

    <PageTabs v-model="tab" :tabs="tabs" :label="sandbox.name" />

    <CheckpointsSection v-if="tab === 'checkpoints'" :sandbox="sandbox" />

    <template v-else-if="tab === 'overview'">
      <section
        v-if="sandbox.problem"
        class="grid gap-3 rounded-lg border border-warning/40 bg-warning/5 p-4 text-sm"
        data-testid="sandbox-serial-log"
      >
        <p class="flex gap-2">
          <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" />
          <span>{{ t('sandboxes.page.problem') }}</span>
        </p>
        <p class="font-mono text-xs break-all text-muted-foreground">{{ sandbox.problem }}</p>
        <Alert v-if="serialError" variant="destructive">{{ problemMessage(serialError) }}</Alert>
        <pre
          v-else
          class="max-h-80 overflow-auto rounded-md bg-zinc-900 p-3 font-mono text-xs leading-5 whitespace-pre-wrap text-zinc-100"
          >{{ serial ? serial.text || t('sandboxes.page.serialEmpty') : '…' }}</pre>
      </section>

      <dl v-if="running" class="grid gap-4 sm:grid-cols-2" data-testid="sandbox-page-load">
        <div class="grid gap-1.5 rounded-xl border bg-card p-4">
          <dt class="text-xs text-muted-foreground">
            {{ t('sandboxes.load.cpu') }} · {{ t('sandboxes.vcpus', sandbox.resources.vcpus) }}
          </dt>
          <dd class="display text-xl tabular-nums">
            {{
              load?.cpu_percent !== null && load?.cpu_percent !== undefined
                ? formatPercent(load.cpu_percent)
                : t('sandboxes.load.waiting')
            }}
          </dd>
          <Meter :value="(load?.cpu_percent ?? 0) / 100" :label="t('sandboxes.load.cpu')" />
        </div>
        <div class="grid gap-1.5 rounded-xl border bg-card p-4">
          <dt class="text-xs text-muted-foreground">{{ t('sandboxes.load.memory') }}</dt>
          <dd class="display text-xl tabular-nums">
            {{
              used !== null
                ? t('sandboxes.load.memoryValue', {
                    used: formatBytes(used),
                    total: formatMemory(sandbox.resources.memory_mib),
                  })
                : formatMemory(sandbox.resources.memory_mib)
            }}
          </dd>
          <Meter
            :value="used !== null ? used / memoryBytes : 0"
            :label="t('sandboxes.load.memory')"
          />
        </div>
      </dl>

      <section
        v-if="sandbox.agent !== 'shell'"
        class="grid gap-3 rounded-xl border bg-card p-4 text-sm"
        data-testid="sandbox-agent"
      >
        <div class="flex flex-wrap items-center gap-3">
          <AgentIcon :agent="sandbox.agent" class="size-4 text-muted-foreground" />
          <span class="font-medium">{{ t(`sandboxes.agents.${sandbox.agent}`) }}</span>
          <Badge v-if="agentState" :variant="agentVariant" data-testid="sandbox-agent-state">
            <LoaderCircle
              v-if="agentState === 'installing' || agentState === 'updating'"
              class="animate-spin"
            />
            {{ t(`sandboxes.agentState.${agentState}`) }}
          </Badge>
          <span
            v-if="agentState === 'installed' && sandbox.agent_status?.detail"
            class="text-xs text-muted-foreground"
            data-testid="sandbox-agent-version"
            >{{ t('sandboxes.page.reported', { detail: sandbox.agent_status.detail }) }}</span
          >
          <span class="flex-1" />
          <Button
            v-if="agent.watch"
            size="sm"
            variant="ghost"
            data-testid="sandbox-agent-watch"
            @click="emit('terminal', INSTALL_SESSION)"
          >
            <ScrollText />
            {{ t('sandboxes.page.watchInstaller') }}
          </Button>
          <Button
            v-if="agent.again"
            size="sm"
            variant="outline"
            :disabled="pending"
            :title="t('sandboxes.page.installAgainHint')"
            data-testid="sandbox-agent-again"
            @click="act(actions.installAgent)"
          >
            <Download />
            {{ t('sandboxes.page.installAgain') }}
          </Button>
          <Button
            size="sm"
            :disabled="!agent.start"
            data-testid="sandbox-agent-start"
            @click="emit('terminal', AGENT_SESSION)"
          >
            <Play />
            {{ t('sandboxes.page.startAgent') }}
          </Button>
        </div>
        <p
          v-if="agentState === 'failed'"
          class="flex gap-2 text-xs text-destructive"
          data-testid="sandbox-agent-failure"
        >
          <TriangleAlert class="mt-0.5 size-3.5 shrink-0" />
          {{ t('sandboxes.page.installFailed', { detail: sandbox.agent_status?.detail ?? '' }) }}
        </p>
        <p v-else-if="!running" class="text-xs text-muted-foreground">
          {{ t('sandboxes.page.agentHint') }}
        </p>
        <p class="text-xs text-muted-foreground" data-testid="sandbox-login-note">
          {{ t('sandboxes.page.loginNote') }}
        </p>
      </section>

      <InfoList :items="facts" data-testid="sandbox-facts" />
    </template>

    <template v-else-if="tab === 'network'">
      <p class="text-sm" data-testid="sandbox-network-summary">
        {{ t('sandboxes.network.summary') }}
      </p>
      <OpeningsSection :sandbox="sandbox" />
      <section class="grid gap-2" aria-labelledby="sandbox-page-connections-title">
        <h3 id="sandbox-page-connections-title" class="text-base font-semibold">
          {{ t('sandboxes.network.connections') }}
        </h3>
        <LoadState :loaded="!!connections" :error="connectionsError" :retry="readConnections" />
        <ConnectionList
          v-if="connections"
          :entries="connections.entries"
          :empty="t('sandboxes.network.noneOfIts')"
          allow
          data-testid="sandbox-page-connections"
          @allow="allow"
        />
      </section>
      <OpeningDialog v-model:open="allowOpen" :sandbox="sandbox" :suggested="allowing" />
    </template>

    <template v-else>
      <form id="sandbox-settings" class="grid gap-6" @submit.prevent="save">
        <SandboxFields
          v-model:form="form"
          :found="found"
          :most="most"
          :before="sandbox"
          :fixed="fixed"
          prefix="sandbox-settings"
        />
        <div class="grid max-w-xs gap-2">
          <Label for="sandbox-settings-keep">{{ t('sandboxes.checkpoints.keep') }}</Label>
          <Input
            id="sandbox-settings-keep"
            v-model.number="form.checkpointsKeep"
            type="number"
            min="1"
            :max="MAX_KEEP"
            step="1"
            :aria-invalid="found.includes('keep') || undefined"
          />
          <p
            class="text-xs"
            :class="found.includes('keep') ? 'text-destructive' : 'text-muted-foreground'"
          >
            {{
              found.includes('keep')
                ? t('sandboxes.form.invalid.keep', { max: MAX_KEEP })
                : t('sandboxes.checkpoints.keepHint')
            }}
          </p>
        </div>
        <div class="flex flex-wrap items-center gap-3">
          <Button type="submit" :disabled="!canSave">
            {{ pending ? t('sandboxes.page.saving') : t('sandboxes.page.save') }}
          </Button>
          <span v-if="saved" class="text-sm text-muted-foreground" role="status">
            {{ t('sandboxes.page.saved') }}
          </span>
        </div>
      </form>

      <section class="grid gap-3 border-t pt-6" aria-labelledby="sandbox-danger">
        <h3 id="sandbox-danger" class="text-base font-semibold">
          {{ t('sandboxes.page.maintenance') }}
        </h3>
        <div :class="row">
          <div class="grid min-w-0 flex-1 gap-0.5 text-sm">
            <span class="font-medium">{{ t('sandboxes.reset') }}</span>
            <span class="text-muted-foreground">{{ t('sandboxes.page.resetHint') }}</span>
          </div>
          <Button
            variant="outline"
            size="sm"
            :disabled="pending || !can.reset"
            @click="resetting = true"
          >
            <RotateCcw />
            {{ t('sandboxes.reset') }}
          </Button>
        </div>
        <div :class="row">
          <div class="grid min-w-0 flex-1 gap-0.5 text-sm">
            <span class="font-medium">{{ t('sandboxes.remove') }}</span>
            <span class="text-muted-foreground">{{ t('sandboxes.page.removeHint') }}</span>
          </div>
          <Button
            variant="outline"
            size="sm"
            class="text-destructive"
            :disabled="pending || !can.remove"
            @click="removing = true"
          >
            <Trash2 />
            {{ t('sandboxes.remove') }}
          </Button>
        </div>
      </section>
    </template>

    <ConfirmDialog
      v-model:open="resetting"
      :title="t('sandboxes.resetDialog.title', { name: sandbox.name })"
      :description="t('sandboxes.resetDialog.description')"
      :confirm-label="t('sandboxes.reset')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @confirm="act(actions.reset)"
    />
    <ConfirmDialog
      v-model:open="forcing"
      :title="t('sandboxes.stopNowDialog.title', { name: sandbox.name })"
      :description="t('sandboxes.stopNowDialog.description')"
      :confirm-label="t('sandboxes.stopNow')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @confirm="act((id) => actions.stop(id, true))"
    />
    <RemoveSandboxDialog v-model:open="removing" :sandbox="sandbox" @removed="emit('removed')" />
  </div>
</template>
