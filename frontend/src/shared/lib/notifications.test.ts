import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { useNotifications } from './notifications'

beforeEach(() => {
  vi.useFakeTimers()
  setActivePinia(createPinia())
})
afterEach(() => vi.useRealTimers())

const titles = () => useNotifications().toasts.map((toast) => toast.title)

describe('notifications', () => {
  it('disappear by themselves, errors only once they are dismissed or read', () => {
    const notifications = useNotifications()
    notifications.notify('success', 'saved')
    notifications.notify('error', 'disk gone')
    notifications.notify('error', 'pool gone')
    vi.advanceTimersByTime(60_000)
    expect(titles()).toEqual(['disk gone', 'pool gone'])

    notifications.dismissToast(notifications.toasts[0]!.id)
    expect(titles()).toEqual(['pool gone'])
    notifications.markAllRead()
    expect(titles()).toEqual([])
    expect(notifications.items).toHaveLength(3)
    expect(notifications.unread).toBe(0)
  })

  it('stay while the pointer is on one, and their time again afterwards', () => {
    const notifications = useNotifications()
    notifications.notify('info', 'first')
    vi.advanceTimersByTime(4000)
    notifications.holdToasts()
    notifications.notify('info', 'second')
    vi.advanceTimersByTime(60_000)
    expect(titles()).toEqual(['first', 'second'])

    notifications.releaseToasts()
    vi.advanceTimersByTime(4000)
    expect(titles()).toEqual(['first', 'second'])
    vi.advanceTimersByTime(2000)
    expect(titles()).toEqual([])
  })

  it('go on disappearing after the one under the pointer was dismissed', () => {
    const notifications = useNotifications()
    notifications.notify('info', 'first')
    notifications.notify('info', 'second')
    notifications.holdToasts()
    notifications.dismissToast(notifications.toasts[0]!.id)
    vi.advanceTimersByTime(60_000)
    expect(titles()).toEqual([])
  })

  it('show only the newest few at once', () => {
    const notifications = useNotifications()
    for (let n = 1; n <= 8; n++) notifications.notify('error', `error ${n}`)
    expect(titles()).toEqual(['error 4', 'error 5', 'error 6', 'error 7', 'error 8'])
    expect(notifications.items).toHaveLength(8)
  })
})
