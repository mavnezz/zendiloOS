<script setup lang="ts">
import { Play, TriangleAlert } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'

import { Button } from '@/shared/ui/button'

/** `disabled`: something is done with the sandbox already. */
defineProps<{ disabled?: boolean }>()
const emit = defineEmits<{ resume: [] }>()
const { t } = useI18n()
</script>

<!-- A sandbox held because its storage took no more: why, and how it goes on. -->
<template>
  <div
    class="grid gap-2 rounded-lg border border-warning/40 bg-warning/5 p-3 text-sm"
    data-testid="sandbox-paused"
  >
    <p class="flex gap-2">
      <TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" />
      <span>{{ t('sandboxes.paused') }}</span>
    </p>
    <Button
      size="sm"
      variant="outline"
      class="justify-self-start"
      :disabled="disabled"
      @click="emit('resume')"
    >
      <Play />
      {{ t('sandboxes.resume') }}
    </Button>
  </div>
</template>
