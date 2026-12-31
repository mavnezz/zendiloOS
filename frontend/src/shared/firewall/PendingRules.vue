<script setup lang="ts">
import { computed, onUnmounted, ref } from 'vue'
import { useI18n } from 'vue-i18n'

import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'

import { useFirewall, useFirewallActions } from './api'

const { t } = useI18n()
const { data: setup } = useFirewall()
const actions = useFirewallActions()
const failure = ref<string | null>(null)

async function confirm(): Promise<void> {
  failure.value = null
  try {
    await actions.confirm()
  } catch (error) {
    failure.value = problemMessage(error)
  }
}

// A clock for the countdown.
const now = ref(Date.now())
const ticking = setInterval(() => (now.value = Date.now()), 1000)
onUnmounted(() => clearInterval(ticking))
const secondsLeft = computed(() => {
  const at = setup.value?.pending?.revert_at
  return at ? Math.max(0, Math.round(at - now.value / 1000)) : 0
})
</script>

<!-- A change of the firewall that goes back by itself unless kept in time; nothing while none waits. -->
<template>
  <Alert v-if="failure" variant="destructive">{{ failure }}</Alert>
  <div
    v-if="setup?.pending"
    class="grid gap-2 rounded-xl border border-amber-500/50 bg-amber-500/10 p-4 text-sm"
    role="status"
  >
    <p class="font-medium">{{ t('firewall.pending.title') }}</p>
    <p>{{ t('firewall.pending.hint', { seconds: secondsLeft }) }}</p>
    <div class="flex justify-end">
      <Button size="sm" @click="confirm">{{ t('firewall.pending.confirm') }}</Button>
    </div>
  </div>
</template>
