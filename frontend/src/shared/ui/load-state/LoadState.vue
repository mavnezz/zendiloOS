<script setup lang="ts">
import type { HTMLAttributes } from 'vue'
import { useI18n } from 'vue-i18n'

import { problemMessage } from '@/shared/i18n'
import { cn } from '@/shared/lib/utils'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'

withDefaults(
  defineProps<{
    /** Whether the content is there: a query's `data !== undefined`. */
    loaded: boolean
    /** Why it could not be read, or not read again. */
    error?: unknown
    /** There, and nothing in it. */
    empty?: boolean
    /** What to say then; or the `empty` slot. */
    emptyText?: string
    /** There is something, but what is searched for matches none of it. */
    noMatch?: boolean
    /** Reads it again; offered beside the error. */
    retry?: () => unknown
    /** The placeholder's height, and what else it needs. */
    class?: HTMLAttributes['class']
  }>(),
  { error: undefined, emptyText: undefined, retry: undefined, class: undefined },
)

const { t } = useI18n()
</script>

<!--
  What a list or page shows while it loads, when that failed, when there is
  nothing in it and when a search finds nothing; otherwise its content (the
  slot). "Nothing" is only said once it is known. What was read before stays
  below the error when it cannot be read again.
-->
<template>
  <Alert v-if="error" variant="destructive" class="flex flex-wrap items-center gap-3">
    <span class="min-w-0 flex-1">{{ problemMessage(error) }}</span>
    <Button v-if="retry" size="sm" variant="outline" @click="retry()">{{
      t('common.tryAgain')
    }}</Button>
  </Alert>
  <!-- Not at once: most answers are there before one could see it. -->
  <div v-if="!loaded && !error" class="animate-late" role="status" data-testid="loading">
    <span class="sr-only">{{ t('common.loading') }}</span>
    <div :class="cn('h-40 animate-pulse rounded-xl bg-muted', $props.class)" />
  </div>
  <template v-else-if="loaded">
    <slot v-if="empty" name="empty">
      <p class="text-sm text-muted-foreground">{{ emptyText }}</p>
    </slot>
    <p v-else-if="noMatch" class="text-sm text-muted-foreground">{{ t('common.noMatch') }}</p>
    <slot v-else />
  </template>
</template>
