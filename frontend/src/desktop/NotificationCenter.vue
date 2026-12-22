<script setup lang="ts">
import { Bell, CircleAlert, CircleCheck, Info, TriangleAlert } from 'lucide-vue-next'
import { PopoverContent, PopoverPortal, PopoverRoot, PopoverTrigger } from 'reka-ui'
import { useI18n } from 'vue-i18n'

import { formatMoment } from '@/shared/lib/format'
import { type NotificationKind, useNotifications } from '@/shared/lib/notifications'
import { useServerNotices } from '@/shared/notices/store'

/** Where the panel opens from the bell: beside the bar, below it on a phone's home screen. */
withDefaults(defineProps<{ side?: 'right' | 'bottom' }>(), { side: 'right' })

const { t } = useI18n()
const notifications = useNotifications()
const notices = useServerNotices()

const icons: Record<NotificationKind, unknown> = {
  info: Info,
  success: CircleCheck,
  warning: TriangleAlert,
  error: CircleAlert,
}
const tones: Record<NotificationKind, string> = {
  info: 'text-primary',
  success: 'text-emerald-600 dark:text-emerald-400',
  warning: 'text-amber-600 dark:text-amber-400',
  error: 'text-destructive',
}

/** The time, with the date unless it was today. */
function time(at: number): string {
  const today = new Date(at).toDateString() === new Date().toDateString()
  return formatMoment(at, today ? undefined : 'short', 'short')
}

function opened(open: boolean): void {
  if (open) return
  notifications.markAllRead()
  void notices.markRead()
}

function clear(): void {
  notifications.clear()
  void notices.clear()
}
</script>

<template>
  <PopoverRoot @update:open="opened">
    <PopoverTrigger
      class="relative flex size-11 items-center justify-center rounded-tile text-foreground/75 outline-none transition hover:bg-foreground/10 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring data-[state=open]:bg-foreground/10"
      :aria-label="
        notifications.unread
          ? t('desktop.unreadNotifications', { count: notifications.unread })
          : t('desktop.notifications')
      "
    >
      <Bell class="size-5" />
      <span
        v-if="notifications.unread"
        class="absolute top-1.5 right-1.5 flex min-w-4 items-center justify-center rounded-full bg-destructive px-1 text-2xs leading-4 font-medium text-white tabular-nums"
      >
        {{ notifications.unread }}
      </span>
    </PopoverTrigger>
    <PopoverPortal>
      <PopoverContent
        :side="side"
        align="end"
        :side-offset="12"
        :collision-padding="8"
        class="surface z-[900] bg-popover flex max-h-[70vh] w-80 max-w-[calc(100vw-1rem)] flex-col rounded-panel"
      >
        <div class="flex items-center justify-between border-b px-4 py-2.5">
          <h2 class="text-sm font-semibold">{{ t('desktop.notifications') }}</h2>
          <button
            v-if="notifications.items.length"
            type="button"
            class="text-xs text-muted-foreground hover:text-foreground"
            @click="clear"
          >
            {{ t('desktop.clearNotifications') }}
          </button>
        </div>
        <ul v-if="notifications.items.length" class="divide-y overflow-auto">
          <li v-for="item in notifications.items" :key="item.id" class="flex gap-3 px-4 py-3">
            <component
              :is="icons[item.kind]"
              :class="['mt-0.5 size-4 shrink-0', tones[item.kind]]"
            />
            <div class="min-w-0 flex-1">
              <p class="text-sm font-medium">{{ item.title }}</p>
              <p v-if="item.body" class="text-sm text-muted-foreground">{{ item.body }}</p>
            </div>
            <time class="shrink-0 text-xs text-muted-foreground">{{ time(item.at) }}</time>
          </li>
        </ul>
        <p v-else class="px-4 py-8 text-center text-sm text-muted-foreground">
          {{ t('desktop.noNotifications') }}
        </p>
      </PopoverContent>
    </PopoverPortal>
  </PopoverRoot>
</template>
