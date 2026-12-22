import { useQueryClient } from '@tanstack/vue-query'
import { computed, watch } from 'vue'

import { api, unwrap } from '@/shared/api/client'
import { useQuery } from '@/shared/api/query'
import type {
  AddSandboxKeyRequest,
  ChangeSandboxKeyRequest,
  CreateSandboxRequest,
  CreatedSandbox,
  EditSandboxRequest,
  Job,
  Sandbox,
  SandboxKey,
} from '@/shared/api/types'
import { useJobsStore } from '@/shared/jobs/store'

import { pollInterval } from './lib/sandboxes'

/** The plugin: installed, its storage set up, a base image ready (the App Center's question). */
export function useSandboxPlugin() {
  return useQuery({
    queryKey: ['sandboxes', 'plugin'],
    queryFn: () => unwrap(api.GET('/api/v1/sandboxes/plugin')),
  })
}

/**
 * The sandboxes and what they take of the machine: asked again every few
 * seconds while one is busy or runs (what it uses changes), and every half
 * minute otherwise.
 */
export function useSandboxes(enabled: () => boolean = () => true) {
  return useQuery({
    queryKey: ['sandboxes', 'list'],
    queryFn: () => unwrap(api.GET('/api/v1/sandboxes')),
    enabled: computed(enabled),
    refetchInterval: (query) => pollInterval(query.state.data),
  })
}

/** What a sandbox's serial console wrote since its last start, while it is looked at. */
export function useSerialLog(id: () => string, enabled: () => boolean = () => true) {
  return useQuery({
    queryKey: computed(() => ['sandboxes', 'serial-log', id()]),
    queryFn: () =>
      unwrap(api.GET('/api/v1/sandboxes/{id}/serial-log', { params: { path: { id: id() } } })),
    enabled: computed(enabled),
    refetchInterval: 10_000,
  })
}

/** A sandbox's checkpoints, newest first, while its tab is open. */
export function useSandboxCheckpoints(id: () => string, enabled: () => boolean = () => true) {
  return useQuery({
    queryKey: computed(() => ['sandboxes', 'checkpoints', id()]),
    queryFn: () =>
      unwrap(api.GET('/api/v1/sandboxes/{id}/checkpoints', { params: { path: { id: id() } } })),
    enabled: computed(enabled),
  })
}

/**
 * What changed in a sandbox's folder since one of its checkpoints, the
 * first `limit` (0: only counted). Asked once per checkpoint, and not again
 * when the window gets the focus back nor when a change to sandboxes reads
 * them again (its key is outside `['sandboxes']`): each `zfs diff` reads
 * the whole share's changes, and a page holds up to a hundred.
 */
export function useCheckpointChanges(
  id: () => string,
  label: () => string,
  limit: number,
  enabled: () => boolean = () => true,
) {
  return useQuery({
    queryKey: computed(() => ['sandbox-changes', id(), label(), limit]),
    queryFn: () =>
      unwrap(
        api.GET('/api/v1/sandboxes/{id}/checkpoints/{label}/changes', {
          params: { path: { id: id(), label: label() }, query: { limit } },
        }),
      ),
    enabled: computed(enabled),
    staleTime: 60_000,
    refetchOnWindowFocus: false,
  })
}

/** The keys the gateway adds, with the sandboxes that use each: never a secret. */
export function useSandboxKeys(enabled: () => boolean = () => true) {
  return useQuery({
    queryKey: ['sandboxes', 'keys'],
    queryFn: () => unwrap(api.GET('/api/v1/sandboxes/keys')),
    enabled: computed(enabled),
  })
}

/**
 * The connection log, newest first: across the sandboxes or one's
 * (`sandbox`), or the refused only; asked again every few seconds while
 * it is looked at.
 */
export function useConnections(
  filter: () => { sandbox?: string | null; refused?: boolean; limit?: number },
  enabled: () => boolean = () => true,
) {
  return useQuery({
    queryKey: computed(() => ['sandboxes', 'connections', filter()]),
    queryFn: () => {
      const { sandbox, refused, limit } = filter()
      const query = {
        ...(sandbox ? { sandbox } : {}),
        ...(refused ? { refused: true } : {}),
        ...(limit ? { limit } : {}),
      }
      return unwrap(api.GET('/api/v1/sandboxes/connections', { params: { query } }))
    },
    enabled: computed(enabled),
    refetchInterval: 5000,
  })
}

/** The accounts a sandbox can work for, by name; only for those who may list them. */
export function useAccountNames(enabled: () => boolean = () => true) {
  return useQuery({
    queryKey: ['accounts'],
    queryFn: () => unwrap(api.GET('/api/v1/accounts')),
    enabled: computed(enabled),
    select: (accounts) =>
      accounts.filter((account) => !account.disabled).map((account) => account.name),
  })
}

/**
 * Reads the sandboxes again when a job of theirs ends, also one started
 * elsewhere: only then is its checkpoint made, and what changed since the
 * others counts anew.
 */
export function useRefreshAfterJobs(): void {
  const client = useQueryClient()
  const jobs = useJobsStore()
  watch(
    () => jobs.list.filter((job) => job.kind.startsWith('sandboxes.') && job.finished_at).length,
    () => {
      void client.invalidateQueries({ queryKey: ['sandboxes'] })
      void client.invalidateQueries({ queryKey: ['sandbox-changes'] })
    },
  )
}

/**
 * Changes to sandboxes; each reads them again. What runs as a job goes to
 * the jobs store, which follows it and says how it ended.
 */
export function useSandboxActions() {
  const client = useQueryClient()
  const jobs = useJobsStore()
  async function refreshing<T>(request: Promise<T>): Promise<T> {
    try {
      return await request
    } finally {
      await client.invalidateQueries({ queryKey: ['sandboxes'] })
    }
  }
  async function job(request: Promise<Job>): Promise<Job> {
    return refreshing(
      request.then((started) => {
        jobs.update(started)
        return started
      }),
    )
  }
  const id = (id: string) => ({ params: { path: { id } } })
  return {
    create: (body: CreateSandboxRequest): Promise<CreatedSandbox> =>
      refreshing(
        unwrap(api.POST('/api/v1/sandboxes', { body })).then((made) => {
          jobs.update(made.job)
          return made
        }),
      ),
    edit: (sandbox: string, body: EditSandboxRequest): Promise<Sandbox> =>
      refreshing(unwrap(api.PUT('/api/v1/sandboxes/{id}', { ...id(sandbox), body }))),
    start: (sandbox: string) => job(unwrap(api.POST('/api/v1/sandboxes/{id}/start', id(sandbox)))),
    stop: (sandbox: string, force = false) =>
      job(unwrap(api.POST('/api/v1/sandboxes/{id}/stop', { ...id(sandbox), body: { force } }))),
    restart: (sandbox: string) =>
      job(unwrap(api.POST('/api/v1/sandboxes/{id}/restart', id(sandbox)))),
    reset: (sandbox: string) => job(unwrap(api.POST('/api/v1/sandboxes/{id}/reset', id(sandbox)))),
    remove: (sandbox: string, confirm: string, poolGone = false) =>
      job(
        unwrap(
          api.POST('/api/v1/sandboxes/{id}/delete', {
            ...id(sandbox),
            body: { confirm, pool_gone: poolGone },
          }),
        ),
      ),
    resume: (sandbox: string): Promise<unknown> =>
      refreshing(unwrap(api.POST('/api/v1/sandboxes/{id}/resume', id(sandbox)))),
    stopUnrecorded: (sandbox: string) =>
      job(unwrap(api.POST('/api/v1/sandboxes/unrecorded/{id}/stop', id(sandbox)))),
    removeUnrecorded: (sandbox: string, confirm: string, poolGone = false) =>
      job(
        unwrap(
          api.POST('/api/v1/sandboxes/unrecorded/{id}/delete', {
            ...id(sandbox),
            body: { confirm, pool_gone: poolGone },
          }),
        ),
      ),
    setOpenings: (sandbox: string, openings: string[]): Promise<Sandbox> =>
      refreshing(
        unwrap(api.PUT('/api/v1/sandboxes/{id}/openings', { ...id(sandbox), body: { openings } })),
      ),
    installAgent: (sandbox: string): Promise<unknown> =>
      refreshing(unwrap(api.POST('/api/v1/sandboxes/{id}/agent/install', id(sandbox)))),
    addKey: (body: AddSandboxKeyRequest): Promise<SandboxKey> =>
      refreshing(unwrap(api.POST('/api/v1/sandboxes/keys', { body }))),
    changeKey: (key: number, body: ChangeSandboxKeyRequest): Promise<SandboxKey> =>
      refreshing(
        unwrap(api.PUT('/api/v1/sandboxes/keys/{id}', { params: { path: { id: key } }, body })),
      ),
    removeKey: (key: number): Promise<unknown> =>
      refreshing(
        unwrap(api.POST('/api/v1/sandboxes/keys/{id}/delete', { params: { path: { id: key } } })),
      ),
    checkpoint: (sandbox: string) =>
      refreshing(unwrap(api.POST('/api/v1/sandboxes/{id}/checkpoints', id(sandbox)))),
    undo: (sandbox: string, label: string, confirm: string) =>
      job(
        unwrap(
          api.POST('/api/v1/sandboxes/{id}/checkpoints/{label}/undo', {
            params: { path: { id: sandbox, label } },
            body: { confirm },
          }),
        ),
      ),
  }
}

/**
 * The WebSocket of one terminal window in a sandbox, on this page's own
 * origin: `session` names its tmux session, which outlives the window.
 */
export function sandboxTerminalUrl(
  id: string,
  columns: number,
  rows: number,
  session: string,
  page: Pick<Location, 'protocol' | 'host'> = window.location,
): string {
  const scheme = page.protocol === 'https:' ? 'wss' : 'ws'
  const query = new URLSearchParams({ columns: String(columns), rows: String(rows), session })
  return `${scheme}://${page.host}/api/v1/sandboxes/${encodeURIComponent(id)}/terminal?${query.toString()}`
}
