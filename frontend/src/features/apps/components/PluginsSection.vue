<script setup lang="ts">
import {
  Container,
  FileBadge,
  HardDriveDownload,
  MonitorCog,
  SquareTerminal,
  Waypoints,
} from 'lucide-vue-next'
import { type Component, computed } from 'vue'
import { useI18n } from 'vue-i18n'

import { useJobsStore } from '@/shared/jobs/store'
import { Badge } from '@/shared/ui/badge'

import { useAcmePlugin, useCertificates } from '../acme'
import { useDocker } from '../api'
import { useBackupPlugin } from '../backup'
import { sandboxesStage, useSandboxPlugin } from '../sandboxes'
import { tailscaleBadge, useTailscale } from '../tailscale'
import { useVmPlugin, vmsReady } from '../vms'

type PluginId = 'docker' | 'acme' | 'vms' | 'sandboxes' | 'backup' | 'tailscale'
/** A plugin's state in a word, and how it is shown. */
interface State {
  text: string
  variant: 'success' | 'secondary' | 'warning'
}

/** What extends the NAS beyond its own functions; one opens its page. */
const emit = defineEmits<{ open: [plugin: PluginId] }>()

const { t } = useI18n()
const { data: docker } = useDocker()
const jobs = useJobsStore()

const { data: acme } = useAcmePlugin()
const acmeInstalled = computed(() => acme.value?.installed === true)
const { data: certificates } = useCertificates(() => acmeInstalled.value)

const running = (kind: string) =>
  jobs.list.some((job) => job.kind === kind && job.state === 'running')
const installing = computed(() => running('apps.docker_install'))
/** Docker's state in a word. */
const dockerState = computed<State>(() => {
  if (installing.value) return { text: t('appStore.plugins.installing'), variant: 'warning' }
  if (!docker.value?.installed)
    return { text: t('appStore.docker.notInstalled'), variant: 'secondary' }
  if (!docker.value.volume) return { text: t('appStore.plugins.needsSetUp'), variant: 'warning' }
  return docker.value.running
    ? { text: t('appStore.docker.running'), variant: 'success' }
    : { text: t('appStore.docker.stopped'), variant: 'secondary' }
})
/** The ACME client's state in a word, with its certificates once installed. */
const acmeState = computed<State>(() => {
  if (running('certificates.acme_install'))
    return { text: t('appStore.plugins.installing'), variant: 'warning' }
  if (!acmeInstalled.value) return { text: t('appStore.acme.notInstalled'), variant: 'secondary' }
  return { text: t('appStore.acme.installed'), variant: 'success' }
})

const { data: vms } = useVmPlugin()
/** The virtual machines' plugin in a word: not possible without KVM, nor
 * on an architecture VMs are not offered on. */
const vmsState = computed<State>(() => {
  if (running('vms.install')) return { text: t('appStore.plugins.installing'), variant: 'warning' }
  if (!vms.value) return { text: '–', variant: 'secondary' }
  if (!vms.value.installed)
    return vms.value.hardware.kvm && vms.value.hardware.architecture_supported
      ? { text: t('appStore.vms.notInstalled'), variant: 'secondary' }
      : { text: t('appStore.vms.notPossible'), variant: 'secondary' }
  if (!vmsReady(vms.value)) return { text: t('appStore.plugins.needsSetUp'), variant: 'warning' }
  return { text: t('appStore.vms.ready'), variant: 'success' }
})

const { data: sandboxes } = useSandboxPlugin()
/** The Sandboxes plugin in a word: not possible without KVM or on another
 * architecture; set up in three steps, each saying it is not done yet. */
const sandboxesState = computed<State>(() => {
  if (running('sandboxes.install'))
    return { text: t('appStore.plugins.installing'), variant: 'warning' }
  switch (sandboxesStage(sandboxes.value)) {
    case 'impossible':
      return { text: t('appStore.vms.notPossible'), variant: 'secondary' }
    case 'install':
      return { text: t('appStore.vms.notInstalled'), variant: 'secondary' }
    case 'storage':
    case 'base':
      return { text: t('appStore.plugins.needsSetUp'), variant: 'warning' }
    case 'ready':
      return { text: t('appStore.vms.ready'), variant: 'success' }
    default:
      return { text: '–', variant: 'secondary' }
  }
})

const { data: backup } = useBackupPlugin()
/** The Backup plugin in a word. */
const backupState = computed<State>(() => {
  if (running('backup.install'))
    return { text: t('appStore.plugins.installing'), variant: 'warning' }
  if (!backup.value) return { text: '–', variant: 'secondary' }
  return backup.value.installed
    ? { text: t('appStore.backup.ready'), variant: 'success' }
    : { text: t('appStore.backup.notInstalled'), variant: 'secondary' }
})

const { data: tailscale } = useTailscale()
/** The Tailscale plugin in a word: where the NAS stands in its network. */
const tailscaleState = computed<State>(() => {
  if (running('tailscale.install'))
    return { text: t('appStore.plugins.installing'), variant: 'warning' }
  if (!tailscale.value) return { text: '–', variant: 'secondary' }
  const node = tailscale.value.node
  return node
    ? { text: t(`appStore.tailscale.states.${node.state}`), variant: tailscaleBadge(node) }
    : { text: t('appStore.tailscale.notInstalled'), variant: 'secondary' }
})

interface Plugin {
  id: PluginId
  name: string
  subtitle: string
  icon: Component
  /** The colours its icon stands on. */
  colours: string
  state: State
  /** What there is of it, once installed. */
  note?: string
}
const plugins = computed<Plugin[]>(() => [
  {
    id: 'docker',
    name: 'Docker',
    subtitle: t('appStore.docker.subtitle'),
    icon: Container,
    colours: 'from-sky-400 to-blue-600',
    state: dockerState.value,
  },
  {
    id: 'acme',
    name: t('appStore.acme.name'),
    subtitle: t('appStore.acme.subtitle'),
    icon: FileBadge,
    colours: 'from-emerald-400 to-teal-600',
    state: acmeState.value,
    note:
      acmeInstalled.value && certificates.value
        ? t('appStore.plugins.certificates', certificates.value.length)
        : undefined,
  },
  {
    id: 'vms',
    name: t('appStore.vms.name'),
    subtitle: t('appStore.vms.subtitle'),
    icon: MonitorCog,
    colours: 'from-violet-400 to-indigo-600',
    state: vmsState.value,
  },
  {
    id: 'sandboxes',
    name: t('appStore.sandboxes.name'),
    subtitle: t('appStore.sandboxes.subtitle'),
    icon: SquareTerminal,
    colours: 'from-zinc-600 to-zinc-900',
    state: sandboxesState.value,
  },
  {
    id: 'backup',
    name: t('appStore.backup.name'),
    subtitle: t('appStore.backup.subtitle'),
    icon: HardDriveDownload,
    colours: 'from-amber-400 to-orange-600',
    state: backupState.value,
  },
  {
    id: 'tailscale',
    name: t('appStore.tailscale.name'),
    subtitle: t('appStore.tailscale.subtitle'),
    icon: Waypoints,
    colours: 'from-slate-500 to-slate-800',
    state: tailscaleState.value,
  },
])
</script>

<!-- The plugins as tiles, as many side by side as the window has room for. -->
<template>
  <div class="grid gap-4">
    <header class="grid gap-1">
      <h2 class="display text-xl">{{ t('appStore.plugins.title') }}</h2>
      <p class="text-sm text-muted-foreground">{{ t('appStore.plugins.description') }}</p>
    </header>
    <ul class="grid gap-4 @xl:grid-cols-2 @4xl:grid-cols-3">
      <li v-for="plugin in plugins" :key="plugin.id">
        <button
          type="button"
          class="flex size-full flex-col gap-3 rounded-xl border bg-card p-4 text-left transition-colors outline-none hover:bg-accent/40 focus-visible:ring-2 focus-visible:ring-ring"
          :data-testid="`plugin-${plugin.id}`"
          @click="emit('open', plugin.id)"
        >
          <span class="flex w-full items-center gap-3">
            <span
              class="grid size-12 shrink-0 place-items-center rounded-xl bg-linear-to-br text-white"
              :class="plugin.colours"
            >
              <component :is="plugin.icon" class="size-6" />
            </span>
            <span class="grid min-w-0 flex-1 gap-1">
              <span class="font-medium">{{ plugin.name }}</span>
              <span class="flex flex-wrap items-center gap-x-2 gap-y-1">
                <Badge :variant="plugin.state.variant">{{ plugin.state.text }}</Badge>
                <span v-if="plugin.note" class="text-xs text-muted-foreground">{{
                  plugin.note
                }}</span>
              </span>
            </span>
          </span>
          <span class="text-sm text-muted-foreground">{{ plugin.subtitle }}</span>
        </button>
      </li>
    </ul>
  </div>
</template>
