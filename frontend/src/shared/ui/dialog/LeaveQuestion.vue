<script setup lang="ts">
import { useI18n } from 'vue-i18n'

import { ConfirmDialog } from '@/shared/ui/confirm-dialog'

/** `running`: what closing would end; otherwise it is about what was typed. */
defineProps<{ running?: string | null }>()
const open = defineModel<boolean>('open', { default: false })
const emit = defineEmits<{ leave: [] }>()

const { t } = useI18n()
</script>

<!-- Asks before a dialog is closed with something in it. -->
<template>
  <ConfirmDialog
    v-model:open="open"
    :title="running ? t('common.leave.runningTitle') : t('common.leave.title')"
    :description="running ?? t('common.leave.text')"
    :confirm-label="running ? t('common.leave.stop') : t('common.leave.discard')"
    :cancel-label="t('common.leave.stay')"
    destructive
    @confirm="emit('leave')"
  />
</template>
