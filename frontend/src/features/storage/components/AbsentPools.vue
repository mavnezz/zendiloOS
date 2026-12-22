<script setup lang="ts">
import { DatabaseBackup, Import, LoaderCircle, Trash2 } from 'lucide-vue-next'
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'

import type { FoundPool, NamedPool, OtherPool } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { LoadState } from '@/shared/ui/load-state'

import { claimPool, forgetPool, useAbsentPools, useRefreshStorage } from '../api'
import ImportPoolDialog from './ImportPoolDialog.vue'

/**
 * The pools the configuration names that are not imported, as after a
 * restore on a machine installed afresh, and the other pools on the disks:
 * imported only when asked. A pool imported under a name the configuration
 * names, but another pool than that one, is taken as the configuration's
 * once confirmed. A pool on no disk here can be forgotten, with its shares,
 * once it is gone for good. For administrators (`storage.manage`) only.
 */
const i18n = useI18n()
const { t } = i18n
const { data: absent, error, refetch } = useAbsentPools(true)
const refresh = useRefreshStorage()
const importing = ref<{ found: FoundPool; known: NamedPool | null } | null>(null)
const claiming = ref<OtherPool | null>(null)
const claimError = ref<string | null>(null)
const forgetting = ref<NamedPool | null>(null)
const forgetError = ref<string | null>(null)

/** The pool being claimed or forgotten now: its button waits. */
const working = ref<string | null>(null)

const others = computed(() => absent.value?.not_the_configurations ?? [])
const shown = computed(
  () =>
    !!absent.value &&
    (absent.value.known.length > 0 ||
      absent.value.missing.length > 0 ||
      absent.value.foreign.length > 0 ||
      others.value.length > 0),
)

/** ZFS's word for a pool's state, in ours. */
function state(found: FoundPool): string {
  const word = found.state.toLowerCase()
  const key = `storage.vdevState.${word === 'unavail' ? 'unavailable' : word}`
  return i18n.te(key) ? t(key) : found.state
}

async function claim(other: OtherPool): Promise<void> {
  claimError.value = null
  working.value = other.pool.name
  try {
    await claimPool(other.pool.name)
    await refresh()
  } catch (failure) {
    claimError.value = problemMessage(failure)
  } finally {
    working.value = null
  }
}

async function forget(pool: NamedPool): Promise<void> {
  forgetError.value = null
  working.value = pool.name
  try {
    await forgetPool(pool.name, pool.docker)
    await refresh()
  } catch (failure) {
    forgetError.value = problemMessage(failure)
  } finally {
    working.value = null
  }
}
</script>

<template>
  <LoadState v-if="error" :loaded="absent !== undefined" :error="error" :retry="refetch" />
  <section
    v-if="shown && absent"
    class="grid gap-3 rounded-lg border border-dashed p-4"
    aria-labelledby="absent-pools-title"
  >
    <header class="flex items-center gap-2">
      <DatabaseBackup class="size-4 shrink-0 text-muted-foreground" />
      <h3 id="absent-pools-title" class="text-sm font-semibold">
        {{ t('storage.imports.title') }}
      </h3>
    </header>
    <template v-if="absent.known.length">
      <p class="text-xs text-muted-foreground">{{ t('storage.imports.intro') }}</p>
      <p class="text-xs text-muted-foreground">{{ t('storage.imports.hostId') }}</p>
      <ul class="grid gap-2">
        <li
          v-for="entry in absent.known"
          :key="entry.found.id"
          class="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-md bg-muted/50 px-3 py-2"
        >
          <span class="font-mono text-sm font-semibold">{{ entry.pool.name }}</span>
          <span class="text-xs text-muted-foreground">
            {{
              t('storage.imports.volume', {
                volume: entry.pool.volume,
                path: entry.pool.mount_point,
              })
            }}
            ·
            {{
              entry.pool.shares.length
                ? t('storage.imports.shares', { names: entry.pool.shares.join(', ') })
                : t('storage.imports.noShares')
            }}
          </span>
          <span class="flex-1" />
          <Badge v-if="entry.found.other_host" variant="warning">
            {{ t('storage.imports.otherHost') }}
          </Badge>
          <Badge v-if="!entry.found.can_import" variant="destructive">
            {{ t('storage.imports.cannotImport') }}
          </Badge>
          <Button v-else size="sm" @click="importing = { found: entry.found, known: entry.pool }">
            <Import />
            {{ t('storage.imports.import') }}
          </Button>
          <p
            v-if="!entry.found.can_import && entry.found.action"
            class="basis-full text-xs text-muted-foreground"
          >
            {{ entry.found.action }}
          </p>
        </li>
      </ul>
    </template>
    <template v-if="others.length">
      <h4 class="text-xs font-semibold">{{ t('storage.imports.othersTitle') }}</h4>
      <p class="text-xs text-muted-foreground">{{ t('storage.imports.othersIntro') }}</p>
      <Alert v-if="claimError" variant="destructive">{{ claimError }}</Alert>
      <ul class="grid gap-2">
        <li
          v-for="other in others"
          :key="other.pool.name"
          class="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-md bg-muted/50 px-3 py-2"
        >
          <span class="font-mono text-sm font-semibold">{{ other.pool.name }}</span>
          <span class="text-xs text-muted-foreground">
            {{
              t('storage.imports.volume', {
                volume: other.pool.volume,
                path: other.pool.mount_point,
              })
            }}
          </span>
          <span class="flex-1" />
          <Button
            size="sm"
            variant="outline"
            :disabled="working !== null"
            @click="claiming = other"
          >
            <LoaderCircle v-if="working === other.pool.name" class="animate-spin" />
            {{ t('storage.imports.claim') }}
          </Button>
        </li>
      </ul>
    </template>
    <template v-if="absent.missing.length">
      <h4 class="text-xs font-semibold">{{ t('storage.imports.missingTitle') }}</h4>
      <Alert v-if="forgetError" variant="destructive">{{ forgetError }}</Alert>
      <ul class="grid gap-2">
        <li
          v-for="pool in absent.missing"
          :key="pool.name"
          class="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-md bg-muted/50 px-3 py-2"
          data-testid="missing-pool"
        >
          <span class="min-w-0 flex-1 text-xs text-muted-foreground">
            {{ t('storage.imports.missing', { name: pool.name, volume: pool.volume }) }}
            <template v-if="pool.shares.length">
              {{ t('storage.imports.missingShares', { names: pool.shares.join(', ') }) }}
            </template>
          </span>
          <Button
            size="sm"
            variant="outline"
            :disabled="working !== null"
            @click="forgetting = pool"
          >
            <LoaderCircle v-if="working === pool.name" class="animate-spin" />
            <Trash2 v-else />
            {{ t('storage.imports.forget') }}
          </Button>
        </li>
      </ul>
    </template>
    <template v-if="absent.foreign.length">
      <h4 class="text-xs font-semibold">{{ t('storage.imports.foreignTitle') }}</h4>
      <p class="text-xs text-muted-foreground">{{ t('storage.imports.foreignIntro') }}</p>
      <ul class="grid gap-2">
        <li
          v-for="found in absent.foreign"
          :key="found.id"
          class="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-md bg-muted/50 px-3 py-2"
        >
          <span class="font-mono text-sm font-semibold">{{ found.name }}</span>
          <span class="text-xs text-muted-foreground">{{ state(found) }}</span>
          <span class="flex-1" />
          <Badge v-if="found.other_host" variant="warning">
            {{ t('storage.imports.otherHost') }}
          </Badge>
          <Badge v-if="!found.can_import" variant="destructive">
            {{ t('storage.imports.cannotImport') }}
          </Badge>
          <Button v-else size="sm" variant="outline" @click="importing = { found, known: null }">
            <Import />
            {{ t('storage.imports.adopt') }}
          </Button>
          <p
            v-if="!found.can_import && found.action"
            class="basis-full text-xs text-muted-foreground"
          >
            {{ found.action }}
          </p>
        </li>
      </ul>
    </template>
    <ConfirmDialog
      v-if="claiming"
      :open="true"
      :title="t('storage.imports.claimTitle', { name: claiming.pool.name })"
      :description="t('storage.imports.claimDescription', { name: claiming.pool.name })"
      :confirm-label="t('storage.imports.claim')"
      :cancel-label="t('desktop.cancel')"
      @confirm="claiming && claim(claiming)"
      @update:open="(open) => !open && (claiming = null)"
    />
    <ConfirmDialog
      v-if="forgetting"
      :open="true"
      destructive
      :title="t('storage.imports.forgetTitle', { name: forgetting.name })"
      :description="
        t(
          forgetting.docker
            ? 'storage.imports.forgetDescriptionDocker'
            : 'storage.imports.forgetDescription',
          { name: forgetting.name },
        )
      "
      :confirm-label="t('storage.imports.forget')"
      :cancel-label="t('desktop.cancel')"
      @confirm="forgetting && forget(forgetting)"
      @update:open="(open) => !open && (forgetting = null)"
    />
    <ImportPoolDialog
      v-if="importing"
      :open="true"
      :found="importing.found"
      :known="importing.known"
      :free-volume="absent.free_volume ?? null"
      @update:open="(open) => !open && (importing = null)"
    />
  </section>
</template>
