import { defineStore } from 'pinia'
import { computed, ref } from 'vue'

import { api, unwrap } from '@/shared/api/client'
import { live } from '@/shared/api/live'
import type { Job } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { useNotifications } from '@/shared/lib/notifications'

/** How the interface names a job, e.g. "Create pool tank". */
export function jobTitle(job: Job): string {
  const key = `jobs.kinds.${job.kind.replaceAll('.', '_')}`
  const name = i18n.global.te(key) ? i18n.global.t(key) : job.kind
  return job.target ? `${name}: ${job.target}` : name
}

/** How many of the most recent jobs a reload asks for. */
const RECENT = 50

/** Moves that left part of their sources. */
const LEFT_BEHIND = ['partly_moved', 'copied_not_moved']
/** Neither a success nor a plain failure: done in part, or stopped by someone. */
const IN_PART = [...LEFT_BEHIND, 'partial', 'stopped']
/** The detail names what could not be done, in the server's or a tool's words. */
const WITH_DETAIL = ['invalid_operation', 'partial']

/**
 * The detail of a move that left part of its source: how many entries
 * stayed, a space, and one of them (`photos/album/new.txt`).
 */
export function leftBehind(detail?: string | null): { count: number; example: string } {
  const match = /^(\d+) (.*)$/s.exec(detail ?? '')
  return match ? { count: Number(match[1]), example: match[2] ?? '' } : { count: 0, example: '' }
}

/**
 * Whether `job` is older news than `known`: changed before it, or running
 * while `known` ended. Answers cross on the way (a list or a job asked for
 * before its end came live); a job that ended never runs again.
 */
function older(job: Job, known: Job): boolean {
  return job.updated_at < known.updated_at || (known.state !== 'running' && job.state === 'running')
}

/**
 * Why `job` failed, in words where the reason is known; `detailed` adds the
 * server's own words, where there is room for them.
 */
export function jobFailure(job: Job, detailed = false): string {
  const { t } = i18n.global
  const code = job.error_code
  if (!code) return ''
  if (LEFT_BEHIND.includes(code)) {
    // Only whoever started it and administrators are told what stayed.
    if (!job.error_detail) return t(`jobs.errors.${code}_unnamed`)
    const { count, example } = leftBehind(job.error_detail)
    return t(`jobs.errors.${code}`, { count, example }, count)
  }
  // A job can fail for what a request is refused for.
  const key = [`jobs.errors.${code}`, `errors.${code}`].find((known) => i18n.global.te(known))
  const message = key ? t(key) : t('jobs.failedBecause', { code })
  return (detailed || WITH_DETAIL.includes(code)) && job.error_detail
    ? `${message} (${job.error_detail})`
    : message
}

/**
 * Long-running operations, kept current over the live socket. Every
 * browser hears about every job, so a second administrator sees what the
 * first one started.
 */
export const useJobsStore = defineStore('jobs', () => {
  const jobs = ref(new Map<number, Job>())
  let unsubscribe: (() => void) | null = null
  let offReconnect: (() => void) | null = null
  let offResync: (() => void) | null = null

  const list = computed(() => [...jobs.value.values()].sort((a, b) => b.id - a.id))
  const running = computed(() => list.value.filter((job) => job.state === 'running'))

  function update(job: Job): void {
    const previous = jobs.value.get(job.id)
    if (previous && older(job, previous)) return
    jobs.value.set(job.id, job)
    if (previous && previous.state === 'running' && job.state !== 'running') announce(job)
  }

  function announce(job: Job): void {
    const { t } = i18n.global
    const notifications = useNotifications()
    if (job.state === 'succeeded') {
      notifications.notify('success', jobTitle(job), t('jobs.succeeded'))
    } else if (job.error_code && IN_PART.includes(job.error_code)) {
      notifications.notify('warning', jobTitle(job), jobFailure(job))
    } else {
      notifications.notify(
        'error',
        jobTitle(job),
        `${t(`jobs.state.${job.state}`)} ${jobFailure(job)}`.trim(),
      )
    }
  }

  /**
   * The recent jobs as the server has them. After a reconnect, or changes
   * the connection missed, a job known as running that ended meanwhile is
   * announced as if its end had come live. One no longer among the recent
   * (more of them started while the connection lagged) is asked for by
   * itself.
   */
  async function reload(): Promise<void> {
    let recent: Job[]
    try {
      recent = await unwrap(api.GET('/api/v1/jobs', { params: { query: { limit: RECENT } } }))
    } catch {
      // Without the list, live updates still arrive.
      return
    }
    const listed = new Set(recent.map((job) => job.id))
    for (const job of recent) update(job)
    const missing = [...jobs.value.values()].filter(
      (job) => job.state === 'running' && !listed.has(job.id),
    )
    await Promise.all(
      missing.map(async ({ id }) => {
        try {
          update(await unwrap(api.GET('/api/v1/jobs/{id}', { params: { path: { id } } })))
        } catch {
          // Asked again at the next reconnect or resync.
        }
      }),
    )
  }

  /** Loads recent jobs and follows changes, also across reconnects; idempotent. */
  async function start(): Promise<void> {
    if (unsubscribe) return
    unsubscribe = live.subscribe('jobs', update)
    offReconnect = live.onReconnect(() => void reload())
    offResync = live.onResync('jobs', () => void reload())
    await reload()
  }

  function stop(): void {
    unsubscribe?.()
    unsubscribe = null
    offReconnect?.()
    offReconnect = null
    offResync?.()
    offResync = null
    jobs.value.clear()
  }

  /** Waits for `id` to finish; resolves with the final job. */
  function settled(id: number): Promise<Job> {
    return new Promise((resolve) => {
      const check = () => {
        const job = jobs.value.get(id)
        if (job && job.state !== 'running') {
          off()
          resolve(job)
        }
      }
      const off = live.subscribe('jobs', check)
      check()
    })
  }

  return { jobs, list, running, update, start, stop, settled }
})
