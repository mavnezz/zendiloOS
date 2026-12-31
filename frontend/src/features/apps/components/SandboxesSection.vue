<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query'
import {
  Cpu,
  HardDrive,
  LoaderCircle,
  MemoryStick,
  Network,
  RadioTower,
  SquareTerminal,
} from 'lucide-vue-next'
import { computed, nextTick, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { ApiProblem } from '@/shared/api/client'
import type { Job, SandboxBase } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { useJobsStore } from '@/shared/jobs/store'
import { formatBytes, formatDateTime } from '@/shared/lib/format'
import { useOpenApp } from '@/shared/lib/window-section'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { ModalDialog } from '@/shared/ui/dialog'
import { Label } from '@/shared/ui/label'
import { PageHeader } from '@/shared/ui/page'

import {
  buildSandboxBase,
  hardwareChecks,
  installSandboxes,
  needsInstallAgain,
  removeSandboxBase,
  removeSandboxStorage,
  sandboxesStage,
  setUpSandboxStorage,
  useSandboxPlugin,
} from '../sandboxes'

/** Its settings, a page of the control panel, or else what it is and its installation. */
const props = defineProps<{ settings?: boolean }>()

const { t } = useI18n()
const client = useQueryClient()
const jobs = useJobsStore()
const openApp = useOpenApp()
const { data: plugin, error } = useSandboxPlugin()

const stage = computed(() => sandboxesStage(plugin.value))
const failure = ref<string | null>(null)
const busy = ref(false)

const latest = (kind: string) => jobs.list.find((job) => job.kind === kind)
const installJob = computed(() => latest('sandboxes.install'))
const storageJob = computed(() => latest('sandboxes.storage'))
const imageJob = computed(() => latest('sandboxes.image'))
const installing = computed(() => installJob.value?.state === 'running')
const settingUp = computed(() => storageJob.value?.state === 'running')
const building = computed(
  () => imageJob.value?.state === 'running' || plugin.value?.building != null,
)
const failedJob = computed(() => {
  const job = props.settings ? storageJob.value : installJob.value
  return job?.state === 'failed' ? job : null
})
/** The latest build failed, and left no base behind. */
const failedBuild = computed(() => {
  const job = imageJob.value
  if (job?.state !== 'failed') return null
  return plugin.value?.bases.some((base) => `base-${base.number}` === job.target) ? null : job
})

// Once a job of the plugin ends, what the plugin is now.
watch(
  () => [installJob.value?.state, storageJob.value?.state, imageJob.value?.state],
  (states, before) => {
    if (states.some((state, index) => before?.[index] === 'running' && state !== 'running')) {
      void client.invalidateQueries({ queryKey: ['sandboxes'] })
    }
  },
)

const checks = computed(() => (plugin.value ? hardwareChecks(plugin.value) : []))
const icons = {
  kvm: Cpu,
  architecture: Cpu,
  vsock: RadioTower,
  memory: MemoryStick,
  relay: Network,
}
const flag = computed(() => {
  const name = plugin.value?.hardware.cpu_virtualization
  return name === 'vmx' || name === 'svm'
    ? t(`appStore.vms.flags.${name}`)
    : t('appStore.sandboxes.kvmFlagless')
})
/** The badge and the line of explanation of one check. */
function checkText(id: string, state: string): { badge: string; text: string } {
  const hardware = plugin.value?.hardware
  const ok = state === 'ok'
  switch (id) {
    case 'kvm':
      return {
        badge: ok ? flag.value : t('appStore.sandboxes.missing'),
        text: ok ? t('appStore.sandboxes.kvmOn') : t('appStore.vms.kvmOff'),
      }
    case 'architecture':
      return {
        badge: hardware?.architecture ?? '–',
        text: ok
          ? t('appStore.sandboxes.architectureOn')
          : t('appStore.sandboxes.architectureOff', { architecture: hardware?.architecture }),
      }
    case 'vsock':
      return {
        badge: ok ? t('appStore.vms.ready') : t('appStore.sandboxes.missing'),
        text: ok ? t('appStore.sandboxes.vsockOn') : t('appStore.sandboxes.vsockOff'),
      }
    case 'memory':
      return {
        badge: formatBytes(hardware?.memory_bytes ?? 0),
        text: ok ? t('appStore.sandboxes.memoryOk') : t('appStore.sandboxes.memoryLow'),
      }
    default:
      return {
        badge: ok
          ? t('appStore.vms.ready')
          : plugin.value?.relay
            ? t('appStore.sandboxes.notEnabled')
            : t('appStore.sandboxes.missing'),
        text: ok
          ? t('appStore.sandboxes.relayOn')
          : plugin.value?.relay
            ? t('appStore.sandboxes.relayNotEnabled')
            : t('appStore.sandboxes.relayOff'),
      }
  }
}
const badgeVariant = (state: string) =>
  state === 'ok' ? 'success' : state === 'warning' ? 'warning' : 'destructive'

const place = computed(() =>
  plugin.value?.storage
    ? t('appStore.placeVolume', {
        number: plugin.value.storage.volume,
        pool: plugin.value.storage.pool,
      })
    : t('appStore.vms.notSetUp'),
)
const status = computed(() => {
  switch (stage.value) {
    case 'ready':
      return t('appStore.vms.ready')
    case 'impossible':
      return t('appStore.vms.notPossible')
    case 'install':
      return t('appStore.vms.notInstalled')
    case 'storage':
    case 'base':
      return t('appStore.plugins.needsSetUp')
    default:
      return '–'
  }
})

async function run(work: () => Promise<Job>): Promise<void> {
  failure.value = null
  busy.value = true
  try {
    jobs.update(await work())
  } catch (problem) {
    failure.value = problemMessage(problem)
  } finally {
    busy.value = false
  }
}

const install = () => run(installSandboxes)
const installAgain = computed(() => needsInstallAgain(plugin.value))

// The storage: a pool, then its job.
const choosing = ref(false)
const pool = ref('')
// Closed without a pool taken: what it refused is said no more.
watch(choosing, (open) => {
  if (!open) failure.value = null
})
function choose(): void {
  failure.value = null
  const pools = [...(plugin.value?.pools ?? [])].sort((a, b) => a.volume - b.volume)
  pool.value = pools[0]?.pool ?? ''
  choosing.value = true
}
async function putThere(): Promise<void> {
  if (!pool.value) return
  await run(() => setUpSandboxStorage(pool.value))
  if (!failure.value) choosing.value = false
}

// A base image: built with its log, removed once unused.
const logOpen = ref(false)
const logTarget = ref<string | null>(null)
const logJob = computed(() =>
  logTarget.value
    ? jobs.list.find((job) => job.kind === 'sandboxes.image' && job.target === logTarget.value)
    : undefined,
)
const logLines = computed(() => logJob.value?.output ?? [])
const logBox = ref<HTMLElement | null>(null)
watch(
  () => logLines.value.length,
  async () => {
    const element = logBox.value
    const atEnd = !element || element.scrollHeight - element.scrollTop - element.clientHeight < 40
    await nextTick()
    if (atEnd && logBox.value) logBox.value.scrollTop = logBox.value.scrollHeight
  },
)
function showLog(target: string | undefined | null): void {
  logTarget.value = target ?? null
  logOpen.value = true
}
async function build(): Promise<void> {
  await run(buildSandboxBase)
  if (!failure.value && imageJob.value) showLog(imageJob.value.target)
}

// A base, or the storage once nothing is on it: removed after a
// confirmation; what the server refuses is said on the page, as the VMs'
// storage page does, once the dialog is closed.
async function confirmed(work: () => Promise<unknown>, close: () => void): Promise<void> {
  busy.value = true
  failure.value = null
  try {
    await work()
  } catch (problem) {
    failure.value = problemMessage(problem)
  } finally {
    close()
    busy.value = false
    await client.invalidateQueries({ queryKey: ['sandboxes'] })
  }
}
const removing = ref<SandboxBase | null>(null)
async function remove(): Promise<void> {
  const base = removing.value
  if (!base) return
  await confirmed(
    () => removeSandboxBase(base.number),
    () => (removing.value = null),
  )
}
const takingOff = ref(false)
const canTakeOff = computed(
  () => Boolean(plugin.value?.storage) && !plugin.value?.bases.length && !building.value,
)
/** Asked once the storage's pool was found missing: whether it is gone for good. */
const poolMissing = ref(false)
const poolGone = ref(false)
watch(takingOff, () => {
  poolMissing.value = false
  poolGone.value = false
})
async function takeOff(): Promise<void> {
  await confirmed(
    async () => {
      try {
        await removeSandboxStorage(poolGone.value)
        poolMissing.value = false
      } catch (problem) {
        poolMissing.value =
          problem instanceof ApiProblem && problem.code === 'sandbox_storage_missing'
        if (!poolMissing.value) throw problem
      }
    },
    () => (takingOff.value = poolMissing.value),
  )
}
const builtAt = (base: SandboxBase) =>
  base.built_at != null ? formatDateTime(base.built_at * 1000) : '–'

const fact = 'grid gap-1 px-3 text-center not-first:border-l'
const heading = 'text-base font-semibold'
const select =
  'h-10 w-full appearance-none rounded-lg border-transparent bg-foreground/[0.05] px-3 pr-9 text-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50'
</script>

<!-- Sandboxes: the hardware checked, the packages installed, the storage on a pool, the base images. -->
<template>
  <div class="grid gap-6">
    <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>
    <PageHeader
      v-if="settings"
      class="mb-0!"
      :title="t('appStore.sandboxes.name')"
      :description="t('appStore.sandboxes.settings')"
    >
      <span v-if="settingUp" class="flex items-center gap-2 text-sm text-muted-foreground">
        <LoaderCircle class="size-4 animate-spin" />
        {{ t('appStore.sandboxes.settingUp') }}
      </span>
      <Button
        v-else-if="stage === 'storage'"
        data-testid="sandboxes-storage"
        :disabled="!plugin?.pools.length || busy"
        @click="choose"
        >{{ t('appStore.vms.choosePlace') }}</Button
      >
      <Button
        v-else-if="stage === 'base' && !building"
        data-testid="sandboxes-build"
        :disabled="busy"
        @click="build"
        >{{ t('appStore.sandboxes.build') }}</Button
      >
      <Button
        v-else-if="stage === 'ready' && openApp"
        variant="outline"
        data-testid="sandboxes-open"
        @click="openApp('sandboxes')"
        >{{ t('appStore.sandboxes.toApp') }}</Button
      >
    </PageHeader>
    <header v-else class="flex flex-wrap items-center gap-5 px-2">
      <span
        class="grid size-20 shrink-0 place-items-center rounded-tile bg-linear-to-br from-zinc-600 to-zinc-900 text-white shadow-sm"
      >
        <SquareTerminal class="size-10" />
      </span>
      <div class="grid min-w-0 flex-1 gap-1">
        <h2 class="display text-xl">{{ t('appStore.sandboxes.name') }}</h2>
        <p class="text-sm text-muted-foreground">{{ t('appStore.sandboxes.subtitle') }}</p>
      </div>
      <span v-if="installing" class="flex items-center gap-2 text-sm text-muted-foreground">
        <LoaderCircle class="size-4 animate-spin" />
        {{ t('appStore.sandboxes.installing') }}
      </span>
      <Button
        v-else-if="stage === 'install' || stage === 'impossible'"
        size="lg"
        class="rounded-full px-6"
        data-testid="sandboxes-install"
        :disabled="stage === 'impossible' || busy"
        @click="install"
        >{{ t('appStore.install') }}</Button
      >
      <template v-else-if="plugin?.installed && openApp">
        <Button
          v-if="stage === 'ready'"
          size="lg"
          variant="outline"
          class="rounded-full px-6"
          data-testid="sandboxes-open"
          @click="openApp('sandboxes')"
          >{{ t('appStore.sandboxes.toApp') }}</Button
        >
        <Button
          size="lg"
          class="rounded-full px-6"
          data-testid="plugin-configure"
          @click="openApp('settings', 'service-sandboxes')"
          >{{ t('appStore.plugins.configure') }}</Button
        >
      </template>
    </header>

    <section v-if="!settings" class="grid gap-3" aria-labelledby="sandboxes-hardware">
      <h3 id="sandboxes-hardware" :class="heading" class="px-2">
        {{ t('appStore.vms.hardware') }}
      </h3>
      <ul class="grid gap-2 text-sm">
        <li
          v-for="check in checks"
          :key="check.id"
          class="flex items-start gap-3 rounded-lg border p-3"
          :data-testid="`sandboxes-${check.id}`"
        >
          <component :is="icons[check.id]" class="mt-0.5 size-4 shrink-0 text-muted-foreground" />
          <span class="grid min-w-0 flex-1 gap-0.5">
            <span class="flex flex-wrap items-center gap-2 font-medium">
              {{ t(`appStore.sandboxes.checks.${check.id}`) }}
              <Badge :variant="badgeVariant(check.state)">{{
                checkText(check.id, check.state).badge
              }}</Badge>
            </span>
            <span class="text-muted-foreground">{{ checkText(check.id, check.state).text }}</span>
          </span>
        </li>
      </ul>
      <p
        v-if="plugin && !plugin.installed && plugin.missing_packages.length"
        class="px-2 text-xs text-muted-foreground"
        data-testid="sandboxes-missing"
      >
        {{ t('appStore.sandboxes.packagesMissing') }}
        <span class="font-mono">{{ plugin.missing_packages.join(' ') }}</span>
      </p>
    </section>

    <dl class="grid grid-cols-2 gap-y-4 border-y py-4 text-sm @2xl:grid-cols-4">
      <div :class="fact">
        <dt class="text-xs text-muted-foreground">{{ t('appStore.docker.status') }}</dt>
        <dd class="font-medium">{{ status }}</dd>
      </div>
      <div :class="fact">
        <dt class="text-xs text-muted-foreground">{{ t('appStore.vms.host') }}</dt>
        <dd>
          {{
            plugin
              ? t('appStore.vms.hostValue', {
                  cores: plugin.hardware.cores,
                  memory: formatBytes(plugin.hardware.memory_bytes),
                })
              : '–'
          }}
        </dd>
      </div>
      <div :class="fact">
        <dt class="text-xs text-muted-foreground">{{ t('appStore.vms.storage') }}</dt>
        <dd class="truncate">{{ place }}</dd>
      </div>
      <div :class="fact">
        <dt class="text-xs text-muted-foreground">{{ t('appStore.docker.source') }}</dt>
        <dd>Debian</dd>
      </div>
    </dl>

    <Alert v-if="stage === 'impossible'" variant="destructive" data-testid="sandboxes-impossible">{{
      plugin?.hardware.architecture_supported
        ? t('appStore.sandboxes.noKvm')
        : t('appStore.sandboxes.architectureOff', { architecture: plugin?.hardware.architecture })
    }}</Alert>
    <Alert v-if="settings && stage === 'storage' && !plugin?.pools.length">
      <HardDrive />
      {{ t('appStore.sandboxes.noPool') }}
    </Alert>
    <Alert v-if="!settings && installAgain && !installing" data-testid="sandboxes-install-again">
      <span class="flex flex-wrap items-center gap-2">
        {{ t('appStore.sandboxes.hostUnprepared') }}
        <Button size="sm" variant="outline" :disabled="busy" @click="install">{{
          t('appStore.sandboxes.installAgain')
        }}</Button>
      </span>
    </Alert>
    <Alert v-if="settings && plugin?.unused_storage.length" data-testid="sandboxes-unused-storage">
      <HardDrive />
      {{
        t(
          'appStore.sandboxes.unusedStorage',
          { pools: plugin.unused_storage.join(', ') },
          plugin.unused_storage.length,
        )
      }}
    </Alert>
    <!-- Once: a choice of the pool says its refusal in its dialog. -->
    <Alert v-if="failure && !choosing" variant="destructive" data-testid="sandboxes-failure">{{
      failure
    }}</Alert>
    <div v-if="failedJob" class="grid gap-2">
      <Alert variant="destructive">{{
        failedJob.kind === 'sandboxes.install'
          ? t('appStore.sandboxes.installFailed')
          : t('appStore.sandboxes.storageFailed')
      }}</Alert>
      <pre
        v-if="failedJob.error_detail"
        class="max-h-60 overflow-auto rounded-md bg-zinc-900 p-3 font-mono text-xs whitespace-pre-wrap text-zinc-100"
        >{{ failedJob.error_detail }}</pre>
    </div>

    <section
      v-if="settings && plugin?.storage"
      class="grid gap-3"
      aria-labelledby="sandboxes-bases"
      data-testid="sandboxes-bases"
    >
      <div class="flex flex-wrap items-center gap-3">
        <h3 id="sandboxes-bases" :class="heading" class="flex-1">
          {{ t('appStore.sandboxes.bases') }}
        </h3>
        <Button
          v-if="plugin.bases.length && !building"
          size="sm"
          variant="outline"
          data-testid="sandboxes-rebuild"
          :disabled="busy"
          @click="build"
          >{{ t('appStore.sandboxes.rebuild') }}</Button
        >
        <Button
          v-if="canTakeOff"
          size="sm"
          variant="ghost"
          data-testid="sandboxes-storage-remove"
          :disabled="busy"
          @click="takingOff = true"
          >{{ t('appStore.sandboxes.storageRemove') }}</Button
        >
      </div>
      <p class="text-sm text-muted-foreground">{{ t('appStore.sandboxes.basesAbout') }}</p>
      <Alert v-if="failedBuild" variant="destructive" data-testid="sandboxes-build-failed">
        <span class="flex flex-wrap items-center gap-2">
          {{ t('appStore.sandboxes.buildFailed') }}
          <Button size="sm" variant="outline" @click="showLog(failedBuild.target)">{{
            t('appStore.sandboxes.log')
          }}</Button>
        </span>
      </Alert>
      <ul v-if="plugin.bases.length" class="grid gap-2 text-sm">
        <li
          v-for="base in [...plugin.bases].reverse()"
          :key="base.number"
          class="flex flex-wrap items-center gap-3 rounded-lg border p-3"
          :data-testid="`sandboxes-base-${base.number}`"
        >
          <span class="grid min-w-0 flex-1 gap-0.5">
            <span class="flex flex-wrap items-center gap-2 font-medium">
              <span class="font-mono">base-{{ base.number }}</span>
              <Badge v-if="base.state === 'building'" variant="warning">{{
                t('appStore.sandboxes.building')
              }}</Badge>
              <Badge v-else-if="base.newest" variant="success">{{
                t('appStore.sandboxes.newest')
              }}</Badge>
              <Badge v-else variant="secondary">{{ t('appStore.sandboxes.older') }}</Badge>
            </span>
            <span v-if="base.state === 'ready'" class="text-muted-foreground">
              {{
                t('appStore.sandboxes.baseFacts', {
                  debian: base.debian ?? '–',
                  size: base.bytes != null ? formatBytes(base.bytes) : '–',
                  built: builtAt(base),
                })
              }}
              <span v-if="base.kernel" class="block font-mono text-xs">{{ base.kernel }}</span>
            </span>
            <span v-if="base.used_by.length" class="text-xs text-muted-foreground">
              {{ t('appStore.sandboxes.usedBy', { names: base.used_by.join(', ') }) }}
            </span>
          </span>
          <Button size="sm" variant="ghost" @click="showLog(`base-${base.number}`)">{{
            t('appStore.sandboxes.log')
          }}</Button>
          <Button
            v-if="base.state === 'ready' && !base.used_by.length"
            size="sm"
            variant="ghost"
            :data-testid="`sandboxes-remove-${base.number}`"
            :disabled="busy"
            @click="removing = base"
            >{{ t('appStore.sandboxes.remove') }}</Button
          >
        </li>
      </ul>
      <p v-else-if="!building" class="text-sm text-muted-foreground">
        {{ t('appStore.sandboxes.noBase') }}
      </p>
    </section>

    <section v-if="!settings" class="grid gap-2 border-b pb-6">
      <h3 :class="heading">{{ t('appStore.description') }}</h3>
      <p class="text-sm leading-relaxed text-muted-foreground">
        {{ t('appStore.sandboxes.about') }}
      </p>
      <p class="text-sm leading-relaxed text-muted-foreground">
        {{ t('appStore.sandboxes.aboutNetwork') }}
      </p>
      <p class="text-sm leading-relaxed text-muted-foreground">
        {{ t('appStore.sandboxes.aboutLater') }}
      </p>
    </section>
    <section v-if="!settings" class="grid gap-2 text-sm">
      <h3 :class="heading">{{ t('appStore.needs') }}</h3>
      <ul class="grid list-disc gap-1.5 pl-5 text-muted-foreground">
        <li>{{ t('appStore.sandboxes.needsKvm') }}</li>
        <li>{{ t('appStore.sandboxes.needsPackages') }}</li>
        <li>{{ t('appStore.sandboxes.needsPool') }}</li>
        <li>{{ t('appStore.sandboxes.needsMemory') }}</li>
      </ul>
    </section>

    <ModalDialog
      v-model:open="choosing"
      :title="t('appStore.placeTitle')"
      :close-label="t('desktop.close')"
    >
      <form id="sandboxes-place" class="grid gap-3" @submit.prevent="putThere">
        <Label for="sandboxes-pool" class="leading-normal font-normal">{{
          t('appStore.sandboxes.placeQuestion')
        }}</Label>
        <div class="relative">
          <select id="sandboxes-pool" v-model="pool" :class="select">
            <option v-for="choice in plugin?.pools ?? []" :key="choice.pool" :value="choice.pool">
              {{ t('appStore.placeVolume', { number: choice.volume, pool: choice.pool }) }}
            </option>
          </select>
        </div>
        <p class="pb-4 text-xs leading-relaxed text-muted-foreground">
          {{ t('appStore.sandboxes.placeHint') }}
        </p>
        <Alert v-if="failure" variant="destructive">{{ failure }}</Alert>
      </form>
      <template #footer>
        <Button type="button" variant="secondary" @click="choosing = false">{{
          t('desktop.cancel')
        }}</Button>
        <Button type="submit" form="sandboxes-place" :disabled="!pool || busy">{{
          t('appStore.vms.putThere')
        }}</Button>
      </template>
    </ModalDialog>

    <ModalDialog
      v-model:open="logOpen"
      wide
      :title="t('appStore.sandboxes.logTitle')"
      :description="logTarget ?? undefined"
      :close-label="t('desktop.close')"
    >
      <pre
        ref="logBox"
        data-testid="sandboxes-log"
        class="h-72 overflow-auto rounded-lg bg-zinc-900 p-3 font-mono text-xs leading-5 whitespace-pre-wrap text-zinc-100"
        >{{
          logLines.length
            ? logLines.join('\n')
            : logJob?.state === 'running'
              ? t('appStore.sandboxes.logWaiting')
              : t('appStore.sandboxes.logNone')
        }}</pre>
      <p v-if="logJob" class="flex items-center gap-2 text-sm" role="status">
        <template v-if="logJob.state === 'running'">
          <LoaderCircle class="size-4 animate-spin text-primary" />
          {{ t('appStore.sandboxes.logRunning') }}
        </template>
        <span v-else-if="logJob.state === 'failed'" class="text-destructive">
          {{ t('appStore.sandboxes.buildFailed') }}
          <span v-if="logJob.error_detail" class="block font-mono text-xs text-muted-foreground">{{
            logJob.error_detail
          }}</span>
        </span>
      </p>
      <template #footer>
        <Button @click="logOpen = false">{{ t('docker.deploy.ok') }}</Button>
      </template>
    </ModalDialog>

    <ModalDialog
      :open="removing !== null"
      :title="t('appStore.sandboxes.removeTitle', { name: `base-${removing?.number ?? ''}` })"
      :close-label="t('desktop.close')"
      @update:open="(open: boolean) => !open && (removing = null)"
    >
      <p class="text-sm text-muted-foreground">{{ t('appStore.sandboxes.removeText') }}</p>
      <template #footer>
        <Button type="button" variant="secondary" @click="removing = null">{{
          t('desktop.cancel')
        }}</Button>
        <Button
          variant="destructive"
          data-testid="sandboxes-remove-confirm"
          :disabled="busy"
          @click="remove"
          >{{ t('appStore.sandboxes.remove') }}</Button
        >
      </template>
    </ModalDialog>

    <ModalDialog
      v-model:open="takingOff"
      :title="t('appStore.sandboxes.storageRemoveTitle', { pool: plugin?.storage?.pool ?? '' })"
      :close-label="t('desktop.close')"
    >
      <p class="text-sm text-muted-foreground">
        {{ t('appStore.sandboxes.storageRemoveText', { pool: plugin?.storage?.pool ?? '' }) }}
      </p>
      <label v-if="poolMissing" class="mt-3 flex items-start gap-2 text-sm">
        <input v-model="poolGone" type="checkbox" class="mt-0.5 size-4 accent-primary" />
        {{ t('appStore.sandboxes.storageRemoveGone', { pool: plugin?.storage?.pool ?? '' }) }}
      </label>
      <template #footer>
        <Button type="button" variant="secondary" @click="takingOff = false">{{
          t('desktop.cancel')
        }}</Button>
        <Button
          variant="destructive"
          data-testid="sandboxes-storage-remove-confirm"
          :disabled="busy || (poolMissing && !poolGone)"
          @click="takeOff"
          >{{ t('appStore.sandboxes.storageRemove') }}</Button
        >
      </template>
    </ModalDialog>
  </div>
</template>
