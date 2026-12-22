import { defineStore } from 'pinia'
import { computed, ref, shallowRef } from 'vue'

export type NotificationKind = 'info' | 'success' | 'warning' | 'error'

export interface AppNotification {
  id: number
  kind: NotificationKind
  title: string
  body?: string
  /** Milliseconds since the epoch. */
  at: number
  read: boolean
}

/** What a message says; asked for again when the language changes. */
type Words = () => { title: string; body?: string }

const KEEP = 50
/** How long a toast stays; an error stays until it is dismissed or read. */
const TOAST_MS = 5000
/** So many toasts at once; older ones are in the center. */
const TOASTS = 5

/** Messages for the notification center; new ones also appear as toasts. */
export const useNotifications = defineStore('notifications', () => {
  const kept = shallowRef<(AppNotification & { words?: Words })[]>([])
  const toastIds = ref<number[]>([])
  const timers = new Map<number, ReturnType<typeof setTimeout>>()
  /** While the pointer or the focus is on a toast, none disappears. */
  let held = false
  let nextId = 1

  const items = computed<AppNotification[]>(() =>
    kept.value.map(({ words, ...item }) => (words ? { ...item, ...words() } : item)),
  )

  const unread = computed(() => items.value.filter((item) => !item.read).length)
  const toasts = computed(() =>
    toastIds.value.flatMap((id) => items.value.filter((item) => item.id === id)),
  )

  /**
   * Adds a message. `at` defaults to now; `toast: false` only adds it to
   * the center, e.g. for what happened while nobody looked, and `read`
   * for what the account has read in another browser. `words` says the
   * same as `title` and `body` in the language of the moment.
   */
  function notify(
    kind: NotificationKind,
    title: string,
    body?: string,
    options: { at?: number; toast?: boolean; read?: boolean; words?: Words } = {},
  ): void {
    const id = nextId++
    const item = {
      id,
      kind,
      title,
      body,
      at: options.at ?? Date.now(),
      read: options.read ?? false,
      words: options.words,
    }
    kept.value = [item, ...kept.value].sort((a, b) => b.at - a.at).slice(0, KEEP)
    if (options.toast === false) return
    toastIds.value = [...toastIds.value, id].slice(-TOASTS)
    if (!held) expire()
  }

  /** Counts down the toasts that go by themselves. */
  function expire(): void {
    for (const { id, kind } of toasts.value) {
      if (kind === 'error' || timers.has(id)) continue
      timers.set(
        id,
        setTimeout(() => remove(id), TOAST_MS),
      )
    }
  }

  function remove(id: number): void {
    clearTimeout(timers.get(id))
    timers.delete(id)
    toastIds.value = toastIds.value.filter((toast) => toast !== id)
  }

  function holdToasts(): void {
    held = true
    for (const timer of timers.values()) clearTimeout(timer)
    timers.clear()
  }

  /** They stay their time again from now. */
  function releaseToasts(): void {
    held = false
    expire()
  }

  function dismissToast(id: number): void {
    remove(id)
    // The pointer was on it and does not leave what is gone.
    releaseToasts()
  }

  function dismissAll(): void {
    for (const id of toastIds.value) remove(id)
    held = false
  }

  function markAllRead(): void {
    kept.value = kept.value.map((item) => ({ ...item, read: true }))
    dismissAll()
  }

  function clear(): void {
    kept.value = []
    dismissAll()
  }

  return {
    items,
    unread,
    toasts,
    notify,
    dismissToast,
    holdToasts,
    releaseToasts,
    markAllRead,
    clear,
  }
})
