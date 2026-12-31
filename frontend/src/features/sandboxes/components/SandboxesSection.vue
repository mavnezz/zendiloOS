<script setup lang="ts">
import { Plus, SquareTerminal, TriangleAlert } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox, SandboxPlugin } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { formatBytes } from '@/shared/lib/format'
import { useOpenApp } from '@/shared/lib/window-section'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { LoadState } from '@/shared/ui/load-state'

import { useSandboxActions, useSandboxes } from '../api'
import { type CardAction, fitsInMemory, summary, terminalSection } from '../lib/sandboxes'
import NewSandboxDialog from './NewSandboxDialog.vue'
import RemoveSandboxDialog from './RemoveSandboxDialog.vue'
import SandboxCard from './SandboxCard.vue'
import SandboxPage from './SandboxPage.vue'
import UnrecordedSandboxes from './UnrecordedSandboxes.vue'

/** The sandboxes: what they take of the machine, a card each, one opened, and making one. */
const props = defineProps<{ plugin: SandboxPlugin }>()

const { t } = useI18n()
const openApp = useOpenApp()
const actions = useSandboxActions()
const { data: overview, error, refetch } = useSandboxes()

const creating = ref(false)
const opened = ref<{ id: string; tab: string } | null>(null)
const resetting = ref<Sandbox | null>(null)
const removing = ref<Sandbox | null>(null)
const forcing = ref<Sandbox | null>(null)
const busy = ref<string | null>(null)
const failure = ref<string | null>(null)

const sandboxes = computed(() => overview.value?.sandboxes ?? [])
const relay = computed(() => overview.value?.relay ?? true)
const totals = computed(() => (overview.value ? summary(overview.value) : null))
const taken = computed(() => sandboxes.value.map((sandbox) => sandbox.name))
/** No base image to make one from yet. */
const noBase = computed(() => !props.plugin.ready)
const shown = computed(() =>
  opened.value ? sandboxes.value.find((sandbox) => sandbox.id === opened.value?.id) : undefined,
)
const fits = (sandbox: Sandbox) => (overview.value ? fitsInMemory(overview.value, sandbox) : true)

// One removed meanwhile (here or elsewhere): back to the list.
watch(shown, (sandbox) => {
  if (opened.value && overview.value && !sandbox) opened.value = null
})

/** Runs a change of one sandbox, saying why it was refused. */
async function act(sandbox: Sandbox, change: (id: string) => Promise<unknown>): Promise<void> {
  busy.value = sandbox.id
  failure.value = null
  try {
    await change(sandbox.id)
  } catch (problem) {
    failure.value = problemMessage(problem)
  } finally {
    busy.value = null
  }
}

function menu(sandbox: Sandbox, id: CardAction): void {
  if (id === 'open' || id === 'settings')
    opened.value = { id: sandbox.id, tab: id === 'open' ? 'overview' : 'settings' }
  else if (id === 'restart') void act(sandbox, actions.restart)
  else if (id === 'resume') void act(sandbox, actions.resume)
  else if (id === 'stop_now') forcing.value = sandbox
  else if (id === 'reset') resetting.value = sandbox
  else removing.value = sandbox
}

function stopNow(): void {
  const sandbox = forcing.value
  if (sandbox) void act(sandbox, (id) => actions.stop(id, true))
}

function reset(): void {
  const sandbox = resetting.value
  if (sandbox) void act(sandbox, actions.reset)
}
</script>

<!-- The sandboxes: what they take of the machine, a card each, and making one. -->
<template>
  <SandboxPage
    v-if="shown && opened"
    v-model:tab="opened.tab"
    :sandbox="shown"
    :overview="overview ?? null"
    :taken="taken.filter((name) => name !== shown?.name)"
    :plugin="plugin"
    @back="opened = null"
    @terminal="
      (session?: string) => openApp?.('sandbox-terminal', terminalSection(shown!.id, session))
    "
    @removed="opened = null"
  />
  <div v-else class="grid content-start gap-6">
    <header class="flex flex-wrap items-center gap-3">
      <div class="grid min-w-0 flex-1 gap-0.5">
        <h2 class="display text-xl">{{ t('sandboxes.sections.sandboxes') }}</h2>
        <p v-if="totals" class="text-sm text-muted-foreground" data-testid="sandboxes-summary">
          {{
            t(
              'sandboxes.summary',
              {
                running: totals.running,
                given: formatBytes(totals.given),
                total: formatBytes(totals.total),
              },
              totals.running,
            )
          }}
        </p>
      </div>
      <Button v-if="sandboxes.length" :disabled="noBase" @click="creating = true">
        <Plus />
        {{ t('sandboxes.create') }}
      </Button>
    </header>

    <LoadState :loaded="!!overview" :error="error" :retry="refetch" />
    <Alert
      v-if="overview && !relay"
      class="border-warning/40 bg-warning/5"
      data-testid="sandboxes-relay"
    >
      <TriangleAlert class="text-warning" />
      {{ t('sandboxes.relayAbsent') }}
    </Alert>
    <Alert v-if="noBase" data-testid="sandboxes-no-base">
      <span class="flex flex-wrap items-center gap-2">
        {{ t('sandboxes.noBase') }}
        <Button
          v-if="openApp"
          size="sm"
          variant="outline"
          @click="openApp('settings', 'service-sandboxes')"
          >{{ t('sandboxes.toSettings') }}</Button
        >
      </span>
    </Alert>
    <Alert v-if="failure" variant="destructive" data-testid="sandboxes-failure">{{
      failure
    }}</Alert>

    <div
      v-if="overview && !sandboxes.length"
      class="grid justify-items-center gap-3 rounded-xl border border-dashed p-10 text-center"
      data-testid="sandboxes-empty"
    >
      <SquareTerminal class="size-10 text-muted-foreground" />
      <p class="font-medium">{{ t('sandboxes.empty') }}</p>
      <p class="max-w-md text-sm text-muted-foreground">{{ t('sandboxes.emptyHint') }}</p>
      <Button :disabled="noBase" @click="creating = true">
        <Plus />
        {{ t('sandboxes.create') }}
      </Button>
    </div>
    <ul v-else-if="overview" class="grid gap-4 @2xl:grid-cols-2 @5xl:grid-cols-3">
      <li v-for="sandbox in sandboxes" :key="sandbox.id">
        <SandboxCard
          :sandbox="sandbox"
          :relay="relay"
          :fits="fits(sandbox)"
          :pending="busy === sandbox.id"
          @open="opened = { id: sandbox.id, tab: 'overview' }"
          @terminal="openApp?.('sandbox-terminal', sandbox.id)"
          @start="act(sandbox, actions.start)"
          @stop="act(sandbox, (id) => actions.stop(id))"
          @action="(id) => menu(sandbox, id)"
        />
      </li>
    </ul>
    <p v-if="totals && sandboxes.length" class="text-xs text-muted-foreground">
      {{ t('sandboxes.reserve', { reserve: formatBytes(totals.reserve) }) }}
    </p>
    <UnrecordedSandboxes v-if="overview?.unrecorded.length" :sandboxes="overview.unrecorded" />

    <NewSandboxDialog v-model:open="creating" :plugin="plugin" :taken="taken" />
    <RemoveSandboxDialog
      v-if="removing"
      :sandbox="removing"
      :open="Boolean(removing)"
      @update:open="(open: boolean) => !open && (removing = null)"
    />
    <ConfirmDialog
      :open="Boolean(resetting)"
      :title="t('sandboxes.resetDialog.title', { name: resetting?.name ?? '' })"
      :description="t('sandboxes.resetDialog.description')"
      :confirm-label="t('sandboxes.reset')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @update:open="(open: boolean) => !open && (resetting = null)"
      @confirm="reset"
    />
    <ConfirmDialog
      :open="Boolean(forcing)"
      :title="t('sandboxes.stopNowDialog.title', { name: forcing?.name ?? '' })"
      :description="t('sandboxes.stopNowDialog.description')"
      :confirm-label="t('sandboxes.stopNow')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @update:open="(open: boolean) => !open && (forcing = null)"
      @confirm="stopNow"
    />
  </div>
</template>
