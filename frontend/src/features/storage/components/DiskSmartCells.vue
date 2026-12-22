<script setup lang="ts">
import { useI18n } from 'vue-i18n'

import { formatNumber } from '@/shared/lib/format'

import { useSmartReport } from '../api'
import SmartBadge from './SmartBadge.vue'

const { t } = useI18n()
const props = defineProps<{ disk: string }>()
const { data: report, isPending } = useSmartReport(() => props.disk)

/** Hours powered on as days or years, for a quick read. */
function age(hours: number): string {
  const days = hours / 24
  return days >= 365
    ? t('duration.years', { n: formatNumber(days / 365, 1, true) })
    : t('duration.days', { n: Math.round(days) })
}
</script>

<!-- Temperature, power-on time and the SMART verdict: three cells of a disk's row. -->
<template>
  <td class="h-10 border-b px-3 text-right align-middle whitespace-nowrap tabular-nums">
    <span
      v-if="report?.temperature_celsius != null"
      :class="report.temperature_celsius >= 55 ? 'font-medium text-destructive' : ''"
    >
      {{ report.temperature_celsius }} °C
    </span>
    <span v-else class="text-muted-foreground">–</span>
  </td>
  <td
    class="h-10 border-b px-3 text-right align-middle whitespace-nowrap text-muted-foreground tabular-nums"
  >
    {{ report?.power_on_hours != null ? age(report.power_on_hours) : '–' }}
  </td>
  <td class="h-10 border-b px-3 align-middle">
    <SmartBadge :report="report" :loading="isPending" />
  </td>
</template>
