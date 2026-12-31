<script setup lang="ts">
import { ArrowLeftRight, KeyRound, ScrollText, SquareTerminal } from 'lucide-vue-next'
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import { problemMessage } from '@/shared/i18n'
import { useOpenApp, useWindowSection } from '@/shared/lib/window-section'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { AppFrame, type NavGroup } from '@/shared/ui/frame'

import { useRefreshAfterJobs, useSandboxes, useSandboxPlugin } from '../api'
import KeysSection from './KeysSection.vue'
import LogSection from './LogSection.vue'
import NetworkSection from './NetworkSection.vue'
import SandboxesSection from './SandboxesSection.vue'

const SECTIONS = ['sandboxes', 'network', 'keys', 'log'] as const

const { t } = useI18n()
const openApp = useOpenApp()
const { data: plugin, error } = useSandboxPlugin()
const ready = computed(() => Boolean(plugin.value?.installed && plugin.value.storage))
const { data: overview } = useSandboxes(() => ready.value)
const section = useWindowSection(() => [...SECTIONS])
useRefreshAfterJobs()

const groups = computed<NavGroup[]>(() => [
  {
    id: 'sandboxes',
    items: [
      {
        id: 'sandboxes',
        label: t('sandboxes.sections.sandboxes'),
        icon: SquareTerminal,
        count: overview.value?.sandboxes.length,
      },
      { id: 'network', label: t('sandboxes.sections.network'), icon: ArrowLeftRight },
      { id: 'keys', label: t('sandboxes.sections.keys'), icon: KeyRound },
      { id: 'log', label: t('sandboxes.sections.log'), icon: ScrollText },
    ],
  },
])
</script>

<!-- Sandboxes: small VMs a coding agent works in, what they reach, their keys, and what was done with them. -->
<template>
  <AppFrame v-model:section="section" :groups="ready ? groups : undefined">
    <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>
    <div
      v-if="plugin && !ready"
      class="grid justify-items-start gap-3 rounded-xl border p-6 text-sm"
      data-testid="sandboxes-not-ready"
    >
      <SquareTerminal class="size-8 text-muted-foreground" />
      <p class="text-muted-foreground">
        {{ plugin.installed ? t('sandboxes.notSetUp') : t('sandboxes.notReady') }}
      </p>
      <Button
        v-if="openApp && plugin.installed"
        size="sm"
        variant="outline"
        @click="openApp('settings', 'service-sandboxes')"
      >
        {{ t('sandboxes.toSettings') }}
      </Button>
      <Button v-else-if="openApp" size="sm" variant="outline" @click="openApp('apps', 'sandboxes')">
        {{ t('sandboxes.toAppCenter') }}
      </Button>
    </div>
    <template v-else-if="plugin">
      <LogSection v-if="section === 'log'" />
      <NetworkSection v-else-if="section === 'network'" />
      <KeysSection v-else-if="section === 'keys'" />
      <SandboxesSection v-else :plugin="plugin" />
    </template>
  </AppFrame>
</template>
