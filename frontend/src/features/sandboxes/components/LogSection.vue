<script setup lang="ts">
import { useI18n } from 'vue-i18n'

import type { AuditRecord } from '@/shared/api/types'
import { AuditLog } from '@/shared/audit'

/** What was done with the sandboxes and their plugin: the audit log's `sandboxes.` entries. */
const i18n = useI18n()
const { t } = i18n

function action(record: AuditRecord): string | undefined {
  const key = `sandboxes.log.actions.${record.action.replace(/^sandboxes\./, '')}`
  return i18n.te(key) ? t(key) : undefined
}
</script>

<!-- The sandboxes' log: who did what with which sandbox, and how it ended. -->
<template>
  <div class="grid content-start gap-6">
    <header class="grid gap-0.5">
      <h2 class="display text-xl">{{ t('sandboxes.sections.log') }}</h2>
      <p class="text-sm text-muted-foreground">{{ t('sandboxes.log.description') }}</p>
    </header>
    <AuditLog prefix="sandboxes." :action="action" file="zendiloos-sandboxes-log" />
  </div>
</template>
