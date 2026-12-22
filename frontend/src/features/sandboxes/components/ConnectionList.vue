<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'

import type { SandboxConnection } from '@/shared/api/types'
import { formatBytes, formatDateTime } from '@/shared/lib/format'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'

/**
 * Entries of the connection log, newest first: when, which sandbox
 * (`across`: the log of several), where to and by what name, how much went
 * each way, and how it ended; refused ones marked, lost ones said. With
 * `allow`, a refused one that an opening would let through offers to
 * allow it (`allow`).
 */
const props = defineProps<{
  entries: SandboxConnection[]
  across?: boolean
  empty: string
  allow?: boolean
}>()
const emit = defineEmits<{ allow: [entry: SandboxConnection] }>()

const i18n = useI18n()
const { t } = i18n

/** The relay's word for a refusal or failure, said plainly where there is a text for it. */
function reason(entry: SandboxConnection): string | null {
  if (!entry.reason) return null
  const key = `sandboxes.network.reasons.${entry.reason}`
  return i18n.te(key) ? t(key) : entry.reason
}

function who(entry: SandboxConnection): string {
  if (entry.sandbox_name) return entry.sandbox_name
  if (entry.sandbox) return entry.sandbox
  return t('sandboxes.network.noSandbox', { cid: entry.cid })
}

const rows = computed(() => props.entries)
</script>

<!-- The connection log's entries; refused ones stand out, what went through stays quiet. -->
<template>
  <p v-if="!rows.length" class="rounded-lg border border-dashed p-4 text-sm text-muted-foreground">
    {{ empty }}
  </p>
  <ul v-else class="grid divide-y rounded-lg border text-sm" data-testid="sandbox-connections">
    <li
      v-for="entry in rows"
      :key="entry.id"
      class="grid gap-1 px-3 py-2"
      :data-outcome="entry.outcome"
    >
      <template v-if="entry.outcome === 'lost'">
        <span class="text-muted-foreground">
          {{ formatDateTime(entry.at_ms) }} ·
          <template v-if="entry.reason === 'too_fast'">{{
            t('sandboxes.network.lostTooFast', { count: entry.count, who: who(entry) }, entry.count)
          }}</template>
          <template v-else>{{
            t('sandboxes.network.lost', { count: entry.count }, entry.count)
          }}</template>
        </span>
      </template>
      <template v-else>
        <div class="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
          <span class="text-xs text-muted-foreground tabular-nums">{{
            formatDateTime(entry.at_ms)
          }}</span>
          <span v-if="across" class="text-xs font-medium">{{ who(entry) }}</span>
          <span class="text-xs text-muted-foreground">{{
            t(`sandboxes.network.services.${entry.service}`)
          }}</span>
          <span class="min-w-0 truncate font-mono text-xs">{{ entry.destination ?? '' }}</span>
          <span v-if="entry.name" class="min-w-0 truncate font-mono text-xs text-muted-foreground">
            {{ entry.name }}
          </span>
          <span class="flex-1" />
          <Button
            v-if="allow && entry.opening"
            size="sm"
            variant="outline"
            class="h-6 px-2 text-xs"
            :aria-label="
              t('sandboxes.network.allowLabel', { destination: entry.opening, name: who(entry) })
            "
            data-testid="sandbox-connection-allow"
            @click="emit('allow', entry)"
          >
            {{ t('sandboxes.network.allow') }}
          </Button>
          <Badge v-if="entry.outcome === 'refused'" variant="destructive">
            {{ t('sandboxes.network.refused') }}
          </Badge>
          <Badge v-else-if="entry.outcome === 'failed'" variant="warning">
            {{ t('sandboxes.network.failed') }}
          </Badge>
          <span v-else class="text-xs text-muted-foreground tabular-nums">
            <template v-if="entry.status">{{ entry.status }} · </template>
            ↑ {{ formatBytes(entry.up) }} ↓ {{ formatBytes(entry.down) }}
          </span>
        </div>
        <p v-if="reason(entry) || entry.count" class="text-xs text-muted-foreground">
          {{ reason(entry) }}
          <template v-if="entry.count">
            <template v-if="reason(entry)">·</template>
            {{ t('sandboxes.network.suppressed', { count: entry.count }, entry.count) }}
          </template>
        </p>
      </template>
    </li>
  </ul>
</template>
