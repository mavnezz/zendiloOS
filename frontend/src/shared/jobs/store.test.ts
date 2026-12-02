import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { Job } from '@/shared/api/types'
import { useNotifications } from '@/shared/lib/notifications'

import { useJobsStore } from './store'

const calls = vi.hoisted(() => ({
  list: [] as unknown[],
  /** Jobs asked for one by one, by id. */
  one: new Map<number, unknown>(),
  asked: [] as number[],
  live: null as ((job: unknown) => void) | null,
  reconnected: null as (() => void) | null,
  resynced: new Map<string, () => void>(),
}))

vi.mock('@/shared/api/client', () => ({
  api: {
    GET: (path: string, options: { params: { path?: { id: number } } }) => {
      if (path === '/api/v1/jobs') return Promise.resolve(calls.list)
      const id = options.params.path!.id
      calls.asked.push(id)
      return calls.one.has(id)
        ? Promise.resolve(calls.one.get(id))
        : Promise.reject(new Error('not found'))
    },
  },
  unwrap: (value: Promise<unknown>) => value,
}))

vi.mock('@/shared/api/live', () => ({
  live: {
    subscribe: (_topic: string, listener: (job: unknown) => void) => {
      calls.live = listener
      return () => (calls.live = null)
    },
    onReconnect: (listener: () => void) => {
      calls.reconnected = listener
      return () => (calls.reconnected = null)
    },
    onResync: (topic: string, listener: () => void) => {
      calls.resynced.set(topic, listener)
      return () => calls.resynced.delete(topic)
    },
  },
}))

function job(id: number, state: Job['state']): Job {
  return {
    id,
    kind: 'sharing.migrate_permissions',
    target: 'photos',
    state,
    progress: null,
    step: null,
    error_code: null,
    error_detail: null,
    actor: 'admin',
    created_at: id,
    updated_at: id,
    finished_at: state === 'running' ? null : id,
    output: [],
  }
}

beforeEach(() => {
  setActivePinia(createPinia())
  calls.one.clear()
  calls.asked = []
  calls.live = null
  calls.reconnected = null
})

describe('jobs', () => {
  it('learns after a reconnect what ended while the connection was down', async () => {
    calls.list = [job(1, 'running')]
    const jobs = useJobsStore()
    await jobs.start()
    expect(jobs.running).toHaveLength(1)

    calls.list = [job(2, 'running'), job(1, 'succeeded')]
    calls.reconnected?.()
    await vi.waitFor(() => expect(jobs.running.map((j) => j.id)).toEqual([2]))
    expect(useNotifications().items.map((item) => item.kind)).toEqual(['success'])

    jobs.stop()
    expect(calls.reconnected).toBeNull()
    expect(calls.live).toBeNull()
  })

  it('learns what ended among the changes the connection missed', async () => {
    calls.list = [job(1, 'running')]
    const jobs = useJobsStore()
    await jobs.start()

    calls.list = [job(1, 'failed')]
    calls.resynced.get('jobs')?.()
    await vi.waitFor(() => expect(jobs.running).toHaveLength(0))
    expect(useNotifications().items.map((item) => item.kind)).toEqual(['error'])

    jobs.stop()
    expect(calls.resynced.has('jobs')).toBe(false)
  })

  it('asks for a job it knows as running that more recent ones pushed out of the list', async () => {
    calls.list = [job(1, 'running'), job(2, 'running')]
    const jobs = useJobsStore()
    await jobs.start()

    // While the connection lagged, job 1 ended and 50 more started.
    calls.list = Array.from({ length: 50 }, (_, n) => job(100 - n, 'running'))
    calls.one.set(1, job(1, 'succeeded'))
    calls.resynced.get('jobs')?.()
    await vi.waitFor(() => expect(jobs.jobs.get(1)?.state).toBe('succeeded'))
    expect(useNotifications().items.map((item) => item.kind)).toEqual(['success'])
    // Job 2 could not be asked for: it stays as it was, asked for again next time.
    expect(calls.asked.sort()).toEqual([1, 2])
    expect(jobs.jobs.get(2)?.state).toBe('running')
    // Those in the list are not asked for one by one.
    calls.asked = []
    calls.list = [...calls.list, job(2, 'failed')]
    calls.reconnected?.()
    await vi.waitFor(() => expect(jobs.jobs.get(2)?.state).toBe('failed'))
    expect(calls.asked).toEqual([])
    jobs.stop()
  })

  it('keeps a job ended when an answer from before its end still says it runs', async () => {
    calls.list = [job(1, 'running')]
    const jobs = useJobsStore()
    await jobs.start()
    let answer: (value: Job) => void = () => {}
    calls.one.set(1, new Promise<Job>((resolve) => (answer = resolve)))
    calls.list = Array.from({ length: 50 }, (_, n) => job(100 - n, 'running'))
    calls.resynced.get('jobs')?.()
    await vi.waitFor(() => expect(calls.asked).toEqual([1]))

    // Its end comes live while the answer is on its way.
    calls.live?.({ ...job(1, 'succeeded'), updated_at: 5 })
    answer({ ...job(1, 'running'), updated_at: 3 })
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(jobs.jobs.get(1)?.state).toBe('succeeded')

    // A list from before its end neither.
    calls.list = [job(1, 'running')]
    calls.reconnected?.()
    await new Promise((resolve) => setTimeout(resolve, 0))
    expect(jobs.jobs.get(1)?.state).toBe('succeeded')
    expect(useNotifications().items.map((item) => item.kind)).toEqual(['success'])
    jobs.stop()
  })
})
