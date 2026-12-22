<script setup lang="ts">
import { LoaderCircle } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'

const { t } = useI18n()
</script>

<!-- In an app's window while the app itself is still on its way. -->
<template>
  <div class="grid h-full place-items-center" role="status">
    <LoaderCircle class="size-6 animate-spin text-muted-foreground" />
    <span class="sr-only">{{ t('common.loading') }}</span>
  </div>
</template>
