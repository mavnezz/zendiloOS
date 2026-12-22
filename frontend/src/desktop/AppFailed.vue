<script setup lang="ts">
import { useI18n } from 'vue-i18n'

import { Button } from '@/shared/ui/button'

const { t } = useI18n()
const reload = () => window.location.reload()
</script>

<!-- In an app's window when the app did not load: the line broke, or an update replaced its files. -->
<template>
  <div class="grid h-full place-content-center justify-items-center gap-3 p-6 text-center text-sm">
    <p role="alert">{{ t('desktop.appFailed') }}</p>
    <Button size="sm" variant="outline" @click="reload">{{ t('desktop.reload') }}</Button>
  </div>
</template>
