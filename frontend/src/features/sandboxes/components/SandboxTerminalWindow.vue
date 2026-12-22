<script setup lang="ts">
import { Plus, RefreshCw, X } from 'lucide-vue-next'
import { computed, inject, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox } from '@/shared/api/types'
import { cn } from '@/shared/lib/utils'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { Button } from '@/shared/ui/button'

import { useSandboxes } from '../api'
import { nextSession, parseTerminalSection } from '../lib/sandboxes'
import SandboxTerminal from './SandboxTerminal.vue'

/**
 * The terminal window: windows (tabs) into sandboxes, each its own
 * WebSocket and tmux session (`main`, then `w2`, `w3`, …). The window's
 * page is the sandbox of the tab shown; a sandbox opened here gets a tab,
 * or its tab is shown again. A page `<id>:<session>` asks for the tab of
 * one session (the agent's, its installer's), opened if there is none.
 */
const { t } = useI18n()
const { data: overview } = useSandboxes()
const frame = inject(WINDOW_SECTION, null)

interface Tab {
  key: number
  sandbox: string
  session: string
  state: 'connecting' | 'open' | 'ended' | 'failed'
  /** Counted up to connect again: a new socket on the same session. */
  round: number
  /** How often it was tried again by itself since someone asked for it. */
  retries: number
}
const tabs = ref<Tab[]>([])
const active = ref<number | null>(null)
let next = 1

const sandboxes = computed(() => overview.value?.sandboxes ?? [])
const find = (id: string): Sandbox | undefined => sandboxes.value.find((one) => one.id === id)
const current = computed(() => tabs.value.find((tab) => tab.key === active.value) ?? null)
const shown = computed(() => (current.value ? find(current.value.sandbox) : undefined))
/** Tabs of more than one sandbox: each says whose it is. */
const mixed = computed(() => new Set(tabs.value.map((tab) => tab.sandbox)).size > 1)

/**
 * Whether the sandbox can be reached: it runs, and its system is up. A
 * change of its settings meanwhile leaves its windows open; a stop ends
 * them from the server.
 */
const booting = (id: string) => find(id)?.busy === 'booting'
const reachable = (id: string) => find(id)?.power === 'running' && !booting(id)

function add(sandbox: string, session?: string): void {
  const taken = tabs.value.filter((tab) => tab.sandbox === sandbox).map((tab) => tab.session)
  const tab: Tab = {
    key: next++,
    sandbox,
    session: session ?? nextSession(taken),
    state: 'connecting',
    round: 0,
    retries: 0,
  }
  tabs.value.push(tab)
  active.value = tab.key
}

/** A sandbox asked for: its tab shown, or its first window opened. */
function show(sandbox: string): void {
  if (current.value?.sandbox === sandbox) return
  const tab = tabs.value.find((candidate) => candidate.sandbox === sandbox)
  if (tab) active.value = tab.key
  else add(sandbox)
}

function choose(tab: Tab): void {
  active.value = tab.key
  if (frame && frame.section.value !== tab.sandbox) frame.navigate(tab.sandbox)
}

/** Closes the window only: its tmux session goes on in the sandbox. */
function close(key: number): void {
  const closing = tabs.value.find((tab) => tab.key === key)
  tabs.value = tabs.value.filter((tab) => tab.key !== key)
  if (active.value !== key) return
  const after =
    tabs.value.filter((tab) => tab.sandbox === closing?.sandbox).at(-1) ?? tabs.value.at(-1)
  if (after) choose(after)
  else {
    active.value = null
    // None left: asking for the sandbox again opens a window anew.
    frame?.navigate('')
  }
}

function changed(tab: Tab, state: 'open' | 'ended' | 'failed'): void {
  // An error said first stays, though the socket closes after it.
  if (tab.state !== 'failed' || state === 'open') tab.state = state
  if (state === 'failed' && tab.retries < RETRIES) {
    tab.retries++
    timers.add(setTimeout(() => connect(tab), RETRY_MS))
  }
}

/** Just started, a sandbox may refuse the first tries. */
const RETRIES = 3
const RETRY_MS = 3000
const timers = new Set<ReturnType<typeof setTimeout>>()
onBeforeUnmount(() => timers.forEach(clearTimeout))

function connect(tab: Tab): void {
  if (tab.state !== 'failed' && tab.state !== 'ended') return
  tab.state = 'connecting'
  tab.round++
}

function again(tab: Tab): void {
  tab.retries = 0
  connect(tab)
}

/** One session's tab shown, or opened; the page then names the sandbox alone. */
function showSession(sandbox: string, session: string): void {
  const tab = tabs.value.find(
    (candidate) => candidate.sandbox === sandbox && candidate.session === session,
  )
  if (tab) active.value = tab.key
  else add(sandbox, session)
  frame?.navigate(sandbox)
}

watch(
  () => frame?.section.value,
  (section) => {
    if (!section) return
    const { sandbox, session } = parseTerminalSection(section)
    if (session) showSession(sandbox, session)
    else show(sandbox)
  },
  { immediate: true },
)

const label = (tab: Tab) =>
  mixed.value ? `${find(tab.sandbox)?.name ?? tab.sandbox} · ${tab.session}` : tab.session
const dot = (state: Tab['state']) =>
  state === 'open'
    ? 'bg-success'
    : state === 'connecting'
      ? 'bg-warning'
      : state === 'failed'
        ? 'bg-destructive'
        : 'bg-zinc-500'
</script>

<!-- Terminal windows into sandboxes, a tab each; closing one ends nothing in the sandbox. -->
<template>
  <div class="flex h-full min-h-0 flex-col bg-zinc-950 text-zinc-100">
    <div class="flex flex-wrap items-center gap-2 border-b border-white/10 bg-zinc-900 px-3 py-1.5">
      <p class="truncate text-sm font-medium" data-testid="sandbox-terminal-name">
        {{ shown?.name ?? '' }}
      </p>
      <div
        role="tablist"
        class="flex min-w-0 flex-1 gap-1 overflow-x-auto"
        :aria-label="t('sandboxes.terminalWindow.windows')"
      >
        <div
          v-for="tab in tabs"
          :key="tab.key"
          :class="
            cn(
              'flex shrink-0 items-center gap-1.5 rounded-md py-1 pr-1 pl-2 text-xs',
              active === tab.key ? 'bg-white/10 text-zinc-50' : 'text-zinc-400 hover:bg-white/5',
            )
          "
        >
          <span :class="['size-1.5 shrink-0 rounded-full', dot(tab.state)]" aria-hidden="true" />
          <button
            type="button"
            role="tab"
            class="font-mono outline-none focus-visible:underline"
            :aria-selected="active === tab.key"
            @click="choose(tab)"
          >
            {{ label(tab) }}
          </button>
          <button
            type="button"
            class="rounded p-0.5 text-zinc-400 outline-none hover:text-zinc-50 focus-visible:ring-2 focus-visible:ring-ring"
            :aria-label="t('sandboxes.terminalWindow.close', { session: label(tab) })"
            @click="close(tab.key)"
          >
            <X class="size-3.5" />
          </button>
        </div>
      </div>
      <Button
        v-if="current && (current.state === 'ended' || current.state === 'failed')"
        size="sm"
        variant="secondary"
        :disabled="!reachable(current.sandbox)"
        @click="again(current)"
      >
        <RefreshCw />
        {{ t('sandboxes.terminalWindow.again') }}
      </Button>
      <Button
        v-if="current"
        size="sm"
        variant="secondary"
        :disabled="!reachable(current.sandbox)"
        @click="add(current.sandbox)"
      >
        <Plus />
        {{ t('sandboxes.terminalWindow.add') }}
      </Button>
    </div>

    <div class="relative min-h-0 flex-1">
      <div
        v-for="tab in tabs"
        v-show="active === tab.key"
        :key="tab.key"
        class="absolute inset-0"
        :data-session="tab.session"
      >
        <SandboxTerminal
          v-if="reachable(tab.sandbox)"
          :key="`${tab.key}-${tab.round}`"
          :sandbox="tab.sandbox"
          :session="tab.session"
          :active="active === tab.key"
          @state="(state) => changed(tab, state)"
          @works="tab.retries = 0"
        />
        <p
          v-else-if="overview"
          class="grid h-full place-content-center p-6 text-center text-sm text-zinc-400"
          data-testid="sandbox-terminal-unreachable"
        >
          {{
            !find(tab.sandbox)
              ? t('sandboxes.terminalWindow.gone')
              : booting(tab.sandbox)
                ? t('sandboxes.terminalWindow.booting', { name: find(tab.sandbox)?.name })
                : t('sandboxes.terminalWindow.notRunning', { name: find(tab.sandbox)?.name })
          }}
        </p>
      </div>
      <p
        v-if="!tabs.length"
        class="grid h-full place-content-center p-6 text-center text-sm text-zinc-400"
        data-testid="sandbox-terminal-choose"
      >
        {{ t('sandboxes.terminalWindow.choose') }}
      </p>
    </div>
  </div>
</template>
