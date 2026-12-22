<script setup lang="ts">
import {
  ArrowUpCircle,
  FileText,
  Info,
  LoaderCircle,
  RotateCw,
  Search,
  Trash2,
} from 'lucide-vue-next'
import { computed, reactive, ref } from 'vue'
import { useI18n } from 'vue-i18n'

import type { DockerContainer } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { type Action, ActionMenu } from '@/shared/ui/action-menu'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { ModalDialog } from '@/shared/ui/dialog'
import { Input } from '@/shared/ui/input'
import { LoadState } from '@/shared/ui/load-state'
import { Switch } from '@/shared/ui/switch'
import { DeployLogDialog } from '@/shared/ui/deploy-log'

import { useContainerAction, useContainers, useLogs, useUpdatable } from '../api'
import { isUp } from '../lib/status'
import { useContainerUpdates } from '../updating'
import ContainerRow from './ContainerRow.vue'
import LogView from './LogView.vue'
import UpdateDialog from './UpdateDialog.vue'

const { t } = useI18n()
const { data: containers, error, refetch } = useContainers()
const act = useContainerAction()
const updatable = useUpdatable()
const updates = useContainerUpdates()
/** Containers with a newer image under their tag, not being updated already. */
const outdated = computed(() =>
  (containers.value ?? []).filter(
    (c) => updatable.value.has(c.name) && !updates.updating.value.has(c.name),
  ),
)
const filter = ref('')
const removing = ref<DockerContainer | null>(null)
const reading = ref<DockerContainer | null>(null)
const readingId = computed(() => reading.value?.id ?? '')
const {
  data: logs,
  error: logsError,
  refetch: readLogs,
} = useLogs('containers', readingId, () => reading.value !== null)

const shown = computed(() => {
  const term = filter.value.trim().toLowerCase()
  return (containers.value ?? []).filter(
    (c) => !term || c.name.toLowerCase().includes(term) || c.image.toLowerCase().includes(term),
  )
})

function actions(container: DockerContainer): Action[] {
  return [
    { id: 'logs', label: t('docker.containers.logs'), icon: FileText },
    {
      id: 'update',
      label: t('docker.update.action'),
      icon: ArrowUpCircle,
      disabled: !updatable.value.has(container.name) || updates.updating.value.has(container.name),
    },
    {
      id: 'restart',
      label: t('docker.actions.restart'),
      icon: RotateCw,
      disabled: !isUp(container) || busy.has(container.id),
    },
    {
      id: 'remove',
      label: t('docker.actions.delete'),
      icon: Trash2,
      destructive: true,
      disabled: isUp(container) || busy.has(container.id),
    },
  ]
}

function run(container: DockerContainer, action: string): void {
  if (action === 'logs') reading.value = container
  else if (action === 'update') updates.ask(container)
  else if (action === 'remove') removing.value = container
  else void control(container.id, 'restart')
}

/** Containers being started, stopped, restarted or deleted now: only their rows wait. */
const busy = reactive(new Set<string>())
async function control(id: string, action: 'start' | 'stop' | 'restart' | 'remove'): Promise<void> {
  busy.add(id)
  try {
    await act.mutateAsync({ id, action })
  } catch {
    // Shown through the action's error.
  } finally {
    busy.delete(id)
  }
}

function toggle(container: DockerContainer, on: boolean): void {
  void control(container.id, on ? 'start' : 'stop')
}
function confirmRemove(): void {
  if (removing.value) void control(removing.value.id, 'remove')
  removing.value = null
}
</script>

<!-- Every container on the engine, whoever started it. -->
<template>
  <div class="grid gap-3">
    <div class="flex flex-wrap items-center gap-2">
      <div class="relative w-full max-w-60">
        <Search class="absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
        <Input
          v-model="filter"
          class="pl-8"
          :placeholder="t('docker.search')"
          :aria-label="t('docker.search')"
        />
      </div>
    </div>
    <div
      v-if="outdated.length"
      role="status"
      class="flex flex-wrap items-center gap-3 rounded-xl bg-info/10 px-4 py-3 text-sm"
    >
      <Info class="size-4 shrink-0 text-info" />
      <span class="flex-1">{{
        t('docker.update.banner', { n: outdated.length }, outdated.length)
      }}</span>
      <Button size="sm" variant="outline" @click="updates.askAll()">
        <ArrowUpCircle />
        {{ t('docker.update.allAction') }}
      </Button>
    </div>
    <Alert v-if="act.error.value || updates.failure.value" variant="destructive">{{
      problemMessage(act.error.value ?? updates.failure.value)
    }}</Alert>
    <LoadState
      :loaded="containers !== undefined"
      :error="error"
      :retry="refetch"
      :empty="!containers?.length"
      :empty-text="t('docker.containers.none')"
      :no-match="!shown.length"
    >
      <ul class="grid gap-3">
        <li v-for="container in shown" :key="container.id" class="rounded-xl border bg-card p-4">
          <ContainerRow
            :container="container"
            show-project
            :updatable="updatable.has(container.name)"
            :updating="updates.updating.value.has(container.name)"
            @update="updates.ask(container)"
          >
            <div class="flex items-center gap-1">
              <LoaderCircle
                v-if="busy.has(container.id)"
                class="size-4 animate-spin text-muted-foreground"
                role="status"
                :aria-label="t('docker.containers.working', { name: container.name })"
              />
              <ActionMenu
                :actions="actions(container)"
                :label="t('docker.actions.more')"
                @select="run(container, $event)"
              />
              <Switch
                :model-value="isUp(container)"
                :aria-label="t('docker.containers.running', { name: container.name })"
                :disabled="busy.has(container.id)"
                @update:model-value="toggle(container, $event)"
              />
            </div>
          </ContainerRow>
        </li>
      </ul>
    </LoadState>
    <ConfirmDialog
      :open="removing !== null"
      :title="t('docker.containers.removeTitle', { name: removing?.name })"
      :description="t('docker.containers.removeText')"
      :confirm-label="t('docker.actions.delete')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @update:open="(open: boolean) => !open && (removing = null)"
      @confirm="confirmRemove"
    />
    <DeployLogDialog v-model:open="updates.showing.value" :job-id="updates.shown.value" />
    <UpdateDialog
      :open="updates.asking.value !== null"
      :container="updates.asking.value"
      @update:open="(open: boolean) => !open && (updates.asking.value = null)"
      @confirm="updates.asking.value && updates.start(updates.asking.value)"
    />
    <UpdateDialog
      v-model:open="updates.askingAll.value"
      :count="outdated.length"
      @confirm="updates.startAll()"
    />
    <ModalDialog
      :open="reading !== null"
      :title="t('docker.containers.logsTitle', { name: reading?.name })"
      :close-label="t('desktop.close')"
      wide
      @update:open="(open: boolean) => !open && (reading = null)"
    >
      <LoadState :loaded="logs !== undefined" :error="logsError" :retry="readLogs" class="h-48">
        <LogView :text="logs?.text" />
      </LoadState>
    </ModalDialog>
  </div>
</template>
