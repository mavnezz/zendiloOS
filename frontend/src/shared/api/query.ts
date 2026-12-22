import { useQuery as useVueQuery } from '@tanstack/vue-query'
import { computed, toValue, unref } from 'vue'

import { useWindowVisible } from '@/shared/lib/window-section'

/**
 * vue-query's `useQuery` for what runs in a window: while that is minimized
 * nothing is asked for, also not now and then. What is there stays, and is
 * read again when the window shows and it is old. Outside a window it is
 * the plain one.
 */
export const useQuery: typeof useVueQuery = ((options: object, client?: never) => {
  const visible = useWindowVisible()
  if (!visible) return useVueQuery(options as never, client)
  const paused = computed(() => {
    const given = unref(options) as { enabled?: unknown }
    return { ...given, enabled: visible.value && (toValue(given.enabled) ?? true) }
  })
  return useVueQuery(paused as never, client)
}) as never
