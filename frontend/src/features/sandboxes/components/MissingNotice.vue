<script setup lang="ts">
import { TriangleAlert } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'

import type { SandboxMissing } from '@/shared/api/types'

/**
 * Why a sandbox has no virtual machine after a configuration was restored
 * onto a NAS installed afresh: its disks are gone (it can only be
 * removed), its storage's pool is not imported, or libvirt refused.
 */
defineProps<{ missing: SandboxMissing; compact?: boolean }>()
const { t } = useI18n()
</script>

<!-- A sandbox whose disks or storage are not there. -->
<template>
  <p
    class="flex gap-2 rounded-lg border border-warning/40 bg-warning/5 text-sm"
    :class="compact ? 'p-2 text-xs' : 'p-3'"
    data-testid="sandbox-missing"
    :data-reason="missing.reason"
  >
    <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" />
    <span>
      {{ t(`sandboxes.missing.${missing.reason}`, { detail: missing.detail ?? '' }) }}
    </span>
  </p>
</template>
