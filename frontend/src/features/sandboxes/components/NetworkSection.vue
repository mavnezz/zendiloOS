<script setup lang="ts">
import { Ban, Globe, HardDrive, Network } from 'lucide-vue-next'
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'

import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Label } from '@/shared/ui/label'
import { NativeSelect } from '@/shared/ui/native-select'

import { useConnections, useSandboxes } from '../api'
import ConnectionList from './ConnectionList.vue'

/**
 * What the sandboxes may reach, said plainly (the internet, never the NAS
 * or its LAN), and the relay's connection log across them: the refused
 * first, then all, for one sandbox or every one.
 */
const { t } = useI18n()
const { data: overview } = useSandboxes()
const chosen = ref('')

const sandboxes = computed(() => overview.value?.sandboxes ?? [])
const { data: refused, error: refusedError } = useConnections(() => ({
  sandbox: chosen.value || null,
  refused: true,
  limit: 50,
}))
const { data: all, error: allError } = useConnections(() => ({
  sandbox: chosen.value || null,
  limit: 200,
}))
const error = computed(() => refusedError.value ?? allError.value)

const reach = computed(() => [
  { id: 'internet', icon: Globe, open: true },
  { id: 'nas', icon: HardDrive, open: false },
  { id: 'lan', icon: Network, open: false },
])
</script>

<!-- What sandboxes reach, and every connection they made, refused ones first. -->
<template>
  <div class="grid content-start gap-6">
    <header class="grid gap-0.5">
      <h2 class="display text-xl">{{ t('sandboxes.sections.network') }}</h2>
      <p class="max-w-2xl text-sm text-muted-foreground">
        {{ t('sandboxes.network.description') }}
      </p>
    </header>

    <ul class="grid gap-3 @2xl:grid-cols-3" data-testid="sandbox-reach">
      <li
        v-for="place in reach"
        :key="place.id"
        class="grid content-start gap-1.5 rounded-xl border bg-card p-4"
        :data-reach="place.id"
      >
        <span class="flex items-center gap-2 text-sm font-medium">
          <component :is="place.icon" class="size-4 text-muted-foreground" />
          {{ t(`sandboxes.network.reach.${place.id}.title`) }}
          <span
            :class="[
              'ml-auto text-xs font-normal',
              place.open ? 'text-muted-foreground' : 'text-foreground',
            ]"
          >
            <Ban v-if="!place.open" class="inline size-3.5 align-[-2px]" />
            {{ place.open ? t('sandboxes.network.open') : t('sandboxes.network.closed') }}
          </span>
        </span>
        <p class="text-xs text-muted-foreground">
          {{ t(`sandboxes.network.reach.${place.id}.text`) }}
        </p>
      </li>
    </ul>
    <p class="max-w-2xl text-xs text-muted-foreground">{{ t('sandboxes.network.logged') }}</p>

    <div class="grid max-w-xs gap-2">
      <Label for="sandbox-network-filter">{{ t('sandboxes.network.filter') }}</Label>
      <NativeSelect id="sandbox-network-filter" v-model="chosen">
        <option value="">{{ t('sandboxes.network.everySandbox') }}</option>
        <option v-for="sandbox in sandboxes" :key="sandbox.id" :value="sandbox.id">
          {{ sandbox.name }}
        </option>
      </NativeSelect>
    </div>

    <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>

    <section class="grid gap-2" aria-labelledby="sandbox-network-refused">
      <h3 id="sandbox-network-refused" class="text-base font-semibold">
        {{ t('sandboxes.network.refusedTitle') }}
      </h3>
      <ConnectionList
        :entries="refused?.entries ?? []"
        :across="!chosen"
        :empty="t('sandboxes.network.noneRefused')"
        data-testid="sandbox-network-refused"
      />
    </section>
    <section class="grid gap-2" aria-labelledby="sandbox-network-all">
      <h3 id="sandbox-network-all" class="text-base font-semibold">
        {{ t('sandboxes.network.allTitle') }}
      </h3>
      <ConnectionList
        :entries="all?.entries ?? []"
        :across="!chosen"
        :empty="t('sandboxes.network.none')"
        data-testid="sandbox-network-all"
      />
    </section>
  </div>
</template>
