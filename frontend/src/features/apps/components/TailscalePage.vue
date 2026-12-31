<script setup lang="ts">
import { ExternalLink, LoaderCircle, MonitorSmartphone, Shield, Waypoints } from 'lucide-vue-next'
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'

import type { TailscaleDevice } from '@/shared/api/types'
import { PendingRules, useFirewall, useFirewallActions } from '@/shared/firewall'
import { problemMessage } from '@/shared/i18n'
import { formatDateTime } from '@/shared/lib/format'
import { useOpenApp } from '@/shared/lib/window-section'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button, buttonVariants } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { LoadState } from '@/shared/ui/load-state'
import { PageCard, PageDescription, PageHeader } from '@/shared/ui/page'
import { QrCode } from '@/shared/ui/qr-code'

import {
  access,
  limited,
  TAILSCALE_CONSOLE,
  TAILSCALE_INTERFACE,
  tailscaleBadge,
  useTailscale,
  useTailscaleActions,
} from '../tailscale'

const { t } = useI18n()
const openApp = useOpenApp()
const { data: overview, error, refetch } = useTailscale()
const actions = useTailscaleActions()
const node = computed(() => overview.value?.node ?? null)
const failure = ref<string | null>(null)
const busy = ref(false)

async function run(work: () => Promise<unknown>): Promise<void> {
  busy.value = true
  failure.value = null
  try {
    await work()
  } catch (problem) {
    failure.value = problemMessage(problem)
  } finally {
    busy.value = false
  }
}

const asking = ref<'disconnect' | 'signOut'>('disconnect')
const askOpen = ref(false)
function ask(what: 'disconnect' | 'signOut'): void {
  asking.value = what
  askOpen.value = true
}

const state = computed(() => node.value?.state)
const signedIn = computed(
  () =>
    state.value === 'connected' ||
    state.value === 'connecting' ||
    state.value === 'disconnected' ||
    state.value === 'needs_approval',
)
const hint = computed(() => {
  if (!node.value) return ''
  return node.value.key_expired
    ? t('appStore.tailscale.expiredHint')
    : t(`appStore.tailscale.hints.${node.value.state}`)
})
const key = computed(() => {
  if (node.value?.key_expired) return t('appStore.tailscale.keyExpired')
  const at = node.value?.key_expires_at
  return at
    ? t('appStore.tailscale.keyUntil', { date: date(at) })
    : t('appStore.tailscale.keyForever')
})
/** The web interface under the name the NAS has in the network, on the port it is open on here. */
const url = computed(() => {
  if (state.value !== 'connected' || !node.value?.name) return null
  const port = window.location.port ? `:${window.location.port}` : ''
  return `${window.location.protocol}//${node.value.name}${port}`
})
/** Those that are there first, then by name. */
const devices = computed(() =>
  [...(node.value?.devices ?? [])].sort(
    (a, b) => Number(b.online) - Number(a.online) || a.name.localeCompare(b.name),
  ),
)
const date = (seconds: number) => formatDateTime(seconds * 1000)
function presence(device: TailscaleDevice): string {
  if (device.online) return t('appStore.tailscale.online')
  return device.last_seen
    ? t('appStore.tailscale.lastSeen', { date: date(device.last_seen) })
    : t('appStore.tailscale.offline')
}

// What the devices reach: the firewall decides, open unless it has rules.
const { data: firewall } = useFirewall()
const firewallActions = useFirewallActions()
const settings = computed(() => firewall.value?.pending?.settings ?? firewall.value?.current)
const reach = computed(() => (settings.value ? access(settings.value) : null))
const limitOpen = ref(false)
const limitText = computed(() => {
  const text = t('appStore.tailscale.access.limitText', { name: TAILSCALE_INTERFACE })
  if (!settings.value || settings.value.enabled) return text
  const own = settings.value.rules.length > 0 || settings.value.fallback === 'deny'
  return `${text} ${own ? t('appStore.tailscale.access.turnsOnRules') : t('appStore.tailscale.access.turnsOn')}`
})
function limit(): Promise<void> {
  const current = settings.value
  if (!current) return Promise.resolve()
  return run(() => firewallActions.apply(limited(current)))
}

const term = 'text-muted-foreground'
</script>

<!--
  The NAS in its Tailscale network: signed in at Tailscale's own page (a
  link and its QR code), what it is called there, its devices, and what
  they reach. Installed and removed in the App Center.
-->
<template>
  <div>
    <PageHeader
      :title="t('appStore.tailscale.name')"
      :description="t('appStore.tailscale.subtitle')"
    />
    <PageDescription>
      <p>{{ t('appStore.tailscale.aboutLimits') }}</p>
      <p>{{ t('appStore.tailscale.restoredHint') }}</p>
    </PageDescription>
    <LoadState v-if="!overview" :loaded="false" :error="error" :retry="refetch" class="h-48" />
    <div v-else-if="node" class="grid max-w-3xl gap-4">
      <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>
      <Alert v-if="failure" variant="destructive">{{ failure }}</Alert>

      <PageCard
        :title="t('appStore.tailscale.thisNas')"
        :icon="Waypoints"
        data-testid="tailscale-nas"
      >
        <template #actions>
          <Badge :variant="tailscaleBadge(node)">{{
            t(`appStore.tailscale.states.${node.state}`)
          }}</Badge>
        </template>
        <div class="grid gap-4">
          <p>{{ hint }}</p>
          <dl v-if="signedIn" class="grid grid-cols-[auto_1fr] gap-x-6 gap-y-2 wrap-anywhere">
            <template v-if="node.name">
              <dt :class="term">{{ t('appStore.tailscale.nameInNetwork') }}</dt>
              <dd class="font-mono text-dense">{{ node.name }}</dd>
            </template>
            <template v-if="node.addresses.length">
              <dt :class="term">{{ t('appStore.tailscale.addresses') }}</dt>
              <dd class="font-mono text-dense">{{ node.addresses.join(', ') }}</dd>
            </template>
            <template v-if="node.network">
              <dt :class="term">{{ t('appStore.tailscale.network') }}</dt>
              <dd>{{ node.network }}</dd>
            </template>
            <template v-if="node.account">
              <dt :class="term">{{ t('appStore.tailscale.account') }}</dt>
              <dd>{{ node.account }}</dd>
            </template>
            <dt :class="term">{{ t('appStore.tailscale.key') }}</dt>
            <dd class="grid gap-1">
              {{ key }}
              <span
                v-if="node.key_expires_at && !node.key_expired"
                class="text-xs text-muted-foreground"
              >
                {{ t('appStore.tailscale.keyHint') }}
              </span>
            </dd>
          </dl>
          <p v-if="url" class="wrap-anywhere">
            {{ t('appStore.tailscale.reachAt', { url }) }}
          </p>
          <Alert v-if="node.problems.length">
            <span class="grid gap-1">
              <span class="font-medium">{{ t('appStore.tailscale.problems') }}</span>
              <span v-for="problem in node.problems" :key="problem">{{ problem }}</span>
            </span>
          </Alert>

          <div class="flex flex-wrap items-center gap-2 empty:hidden">
            <Button
              v-if="state === 'signed_out' && !node.sign_in_url"
              :disabled="busy"
              @click="run(actions.connect)"
              >{{ t('appStore.tailscale.signIn') }}</Button
            >
            <Button
              v-if="state === 'disconnected' || state === 'not_running'"
              :disabled="busy"
              @click="run(actions.connect)"
              >{{ t('appStore.tailscale.connect') }}</Button
            >
            <Button
              v-if="state === 'connected' || state === 'connecting'"
              variant="outline"
              :disabled="busy"
              @click="ask('disconnect')"
              >{{ t('appStore.tailscale.disconnect') }}</Button
            >
            <Button v-if="signedIn" variant="outline" :disabled="busy" @click="ask('signOut')">{{
              t('appStore.tailscale.signOut')
            }}</Button>
            <a
              v-if="signedIn"
              :href="TAILSCALE_CONSOLE"
              target="_blank"
              rel="noopener noreferrer"
              :class="buttonVariants({ variant: 'ghost' })"
            >
              <ExternalLink />
              {{ t('appStore.tailscale.console') }}
            </a>
            <span v-if="busy" class="flex items-center gap-2 text-muted-foreground">
              <LoaderCircle class="size-4 animate-spin" />
              {{ t('appStore.tailscale.working') }}
            </span>
          </div>
        </div>
      </PageCard>

      <PageCard
        v-if="node.sign_in_url"
        :title="t('appStore.tailscale.signInTitle')"
        data-testid="tailscale-sign-in"
      >
        <div class="flex flex-wrap items-center gap-6">
          <QrCode
            :value="node.sign_in_url"
            :label="t('appStore.tailscale.signInCode')"
            class="size-44 shrink-0"
          />
          <div class="grid min-w-56 flex-1 justify-items-start gap-3">
            <p>{{ t('appStore.tailscale.signInText') }}</p>
            <a
              :href="node.sign_in_url"
              target="_blank"
              rel="noopener noreferrer"
              :class="buttonVariants()"
            >
              <ExternalLink />
              {{ t('appStore.tailscale.signInOpen') }}
            </a>
            <span class="font-mono text-xs wrap-anywhere text-muted-foreground">{{
              node.sign_in_url
            }}</span>
          </div>
        </div>
      </PageCard>

      <PendingRules />
      <PageCard
        v-if="reach"
        :title="t('appStore.tailscale.access.title')"
        :icon="Shield"
        data-testid="tailscale-access"
      >
        <div class="grid gap-4">
          <p>{{ t(`appStore.tailscale.access.${reach}`, { name: TAILSCALE_INTERFACE }) }}</p>
          <div class="flex flex-wrap gap-2">
            <Button
              v-if="reach === 'open'"
              variant="secondary"
              :disabled="busy || Boolean(firewall?.pending)"
              @click="limitOpen = true"
              >{{ t('appStore.tailscale.access.limit') }}</Button
            >
            <Button v-if="openApp" variant="ghost" @click="openApp('settings', 'security')">{{
              t('appStore.tailscale.access.rules')
            }}</Button>
          </div>
        </div>
      </PageCard>

      <PageCard
        v-if="state === 'connected'"
        :title="t('appStore.tailscale.devices')"
        :icon="MonitorSmartphone"
        data-testid="tailscale-devices"
      >
        <p v-if="!devices.length" class="text-muted-foreground">
          {{ t('appStore.tailscale.noDevices') }}
        </p>
        <ul v-else class="divide-y">
          <li
            v-for="device in devices"
            :key="device.addresses[0] ?? device.name"
            class="flex flex-wrap items-center gap-x-4 gap-y-1 py-2 first:pt-0 last:pb-0"
          >
            <span class="grid min-w-40 flex-1">
              <span class="font-medium wrap-anywhere">{{ device.name }}</span>
              <span class="text-xs text-muted-foreground">
                {{ [device.os, device.account].filter(Boolean).join(' · ') }}
              </span>
            </span>
            <span class="font-mono text-xs text-muted-foreground">{{ device.addresses[0] }}</span>
            <Badge :variant="device.online ? 'success' : 'secondary'">{{ presence(device) }}</Badge>
          </li>
        </ul>
      </PageCard>
    </div>

    <ConfirmDialog
      v-model:open="askOpen"
      :title="t(`appStore.tailscale.${asking}Title`)"
      :description="t(`appStore.tailscale.${asking}Text`)"
      :confirm-label="t(`appStore.tailscale.${asking}`)"
      :cancel-label="t('desktop.cancel')"
      destructive
      @confirm="run(asking === 'signOut' ? actions.signOut : actions.disconnect)"
    />
    <ConfirmDialog
      v-model:open="limitOpen"
      :title="t('appStore.tailscale.access.limitTitle')"
      :description="limitText"
      :confirm-label="t('appStore.tailscale.access.limitConfirm')"
      :cancel-label="t('desktop.cancel')"
      @confirm="limit"
    />
  </div>
</template>
