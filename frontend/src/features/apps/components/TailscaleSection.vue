<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query'
import { LoaderCircle, Waypoints } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { problemMessage } from '@/shared/i18n'
import { useJobsStore } from '@/shared/jobs/store'
import { useOpenApp } from '@/shared/lib/window-section'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'

import { installTailscale, removeTailscale, useTailscale } from '../tailscale'

const { t } = useI18n()
const client = useQueryClient()
const jobs = useJobsStore()
const openApp = useOpenApp()
const { data: overview, error } = useTailscale()
const installed = computed(() => overview.value?.installed === true)
const failure = ref<string | null>(null)
const asking = ref(false)

/** The latest installation or removal, running or done. */
const job = computed(() =>
  jobs.list.find((job) => job.kind === 'tailscale.install' || job.kind === 'tailscale.remove'),
)
const removing = computed(() => job.value?.kind === 'tailscale.remove')
const running = computed(() => job.value?.state === 'running')
const failed = computed(() => (job.value?.state === 'failed' ? job.value : null))

// Once a run ends, what the plugin is now.
watch(
  () => job.value?.state,
  (state, before) => {
    if (before === 'running' && state !== 'running')
      void client.invalidateQueries({ queryKey: ['tailscale'] })
  },
)

async function start(work: typeof installTailscale): Promise<void> {
  failure.value = null
  try {
    jobs.update(await work())
  } catch (problem) {
    failure.value = problemMessage(problem)
  }
}

const fact = 'grid gap-1 px-3 text-center not-first:border-l'
const heading = 'text-base font-semibold'
</script>

<!-- Tailscale: installed and removed here; signing in and all else is in the control panel. -->
<template>
  <div class="grid gap-6">
    <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>
    <header class="flex flex-wrap items-center gap-5 px-2">
      <span
        class="grid size-20 shrink-0 place-items-center rounded-tile bg-linear-to-br from-slate-500 to-slate-800 text-white shadow-sm"
      >
        <Waypoints class="size-10" />
      </span>
      <div class="grid min-w-0 flex-1 gap-1">
        <h2 class="display text-xl">{{ t('appStore.tailscale.name') }}</h2>
        <p class="text-sm text-muted-foreground">{{ t('appStore.tailscale.subtitle') }}</p>
      </div>
      <span v-if="running" class="flex items-center gap-2 text-sm text-muted-foreground">
        <LoaderCircle class="size-4 animate-spin" />
        {{ removing ? t('appStore.tailscale.removing') : t('appStore.tailscale.installing') }}
      </span>
      <Button
        v-else-if="overview && !installed"
        size="lg"
        class="rounded-full px-6"
        @click="start(installTailscale)"
        >{{ t('appStore.install') }}</Button
      >
      <div v-else-if="installed" class="flex flex-wrap gap-2">
        <Button size="lg" variant="outline" class="rounded-full px-6" @click="asking = true">{{
          t('appStore.tailscale.remove')
        }}</Button>
        <Button
          v-if="openApp"
          size="lg"
          class="rounded-full px-6"
          data-testid="plugin-configure"
          @click="openApp('settings', 'service-tailscale')"
          >{{ t('appStore.plugins.configure') }}</Button
        >
      </div>
    </header>

    <dl class="grid grid-cols-2 gap-y-4 border-y py-4 text-sm">
      <div :class="fact">
        <dt class="text-xs text-muted-foreground">{{ t('appStore.docker.status') }}</dt>
        <dd class="font-medium">
          {{
            !overview
              ? '–'
              : overview.node
                ? t(`appStore.tailscale.states.${overview.node.state}`)
                : t('appStore.tailscale.notInstalled')
          }}
        </dd>
      </div>
      <div :class="fact">
        <dt class="text-xs text-muted-foreground">{{ t('appStore.docker.source') }}</dt>
        <dd>Tailscale</dd>
      </div>
    </dl>

    <Alert v-if="failure" variant="destructive">{{ failure }}</Alert>
    <div v-if="failed" class="grid gap-2">
      <Alert variant="destructive">{{
        removing ? t('appStore.tailscale.removeFailed') : t('appStore.tailscale.installFailed')
      }}</Alert>
      <pre
        v-if="failed.error_detail"
        class="max-h-60 overflow-auto rounded-md bg-zinc-900 p-3 font-mono text-xs whitespace-pre-wrap text-zinc-100"
        >{{ failed.error_detail }}</pre>
    </div>

    <section class="grid gap-2 border-b pb-6">
      <h3 :class="heading">{{ t('appStore.description') }}</h3>
      <p
        v-for="text in ['about', 'aboutLimits', 'aboutPrivacy'] as const"
        :key="text"
        class="text-sm leading-relaxed text-muted-foreground"
      >
        {{ t(`appStore.tailscale.${text}`) }}
      </p>
    </section>
    <section class="grid gap-2 text-sm">
      <h3 :class="heading">{{ t('appStore.needs') }}</h3>
      <ul class="grid list-disc gap-1.5 pl-5 text-muted-foreground">
        <li>{{ t('appStore.tailscale.needsAccount') }}</li>
        <li>{{ t('appStore.tailscale.needsPackages') }}</li>
      </ul>
    </section>

    <ConfirmDialog
      v-model:open="asking"
      :title="t('appStore.tailscale.removeTitle')"
      :description="t('appStore.tailscale.removeText')"
      :confirm-label="t('appStore.tailscale.remove')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @confirm="start(removeTailscale)"
    />
  </div>
</template>
