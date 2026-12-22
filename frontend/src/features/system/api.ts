import { useMutation, useQueryClient } from '@tanstack/vue-query'
import { computed } from 'vue'

import { api, unwrap } from '@/shared/api/client'
import { useQuery } from '@/shared/api/query'
import type {
  HostNameRenamed,
  PowerAction,
  SshRequest,
  TimeRequest,
  WebServer,
} from '@/shared/api/types'

export function useSystemInfo() {
  return useQuery({
    queryKey: ['system', 'info'],
    queryFn: () => unwrap(api.GET('/api/v1/system/info')),
  })
}

/** The machine's name as the system keeps it, and how long a new one may be. */
export function useHostName() {
  return useQuery({
    queryKey: ['system', 'hostname'],
    queryFn: () => unwrap(api.GET('/api/v1/system/hostname')),
  })
}

/** Renames the machine; what derives from the name follows on the server. */
export function useSetHostName() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (name: string): Promise<HostNameRenamed> =>
      unwrap(api.PUT('/api/v1/system/hostname', { body: { name } })),
    onSuccess: async (renamed) => {
      client.setQueryData(['system', 'hostname'], (state: { max_length: number } | undefined) =>
        state ? { ...state, name: renamed.name } : state,
      )
      await client.invalidateQueries({ queryKey: ['system', 'info'] })
    },
  })
}

export async function requestPowerAction(action: PowerAction): Promise<void> {
  await unwrap(api.POST('/api/v1/system/power', { body: { action } }))
}

/** Whether zendiloosd answers at all, e.g. while waiting for a restart. */
export async function isServerReachable(): Promise<boolean> {
  try {
    const response = await fetch('/api/v1/health', { cache: 'no-store' })
    return response.ok
  } catch {
    return false
  }
}

/** The NAS's time zone and how its clock is kept. */
export function useTime(enabled: () => boolean = () => true) {
  return useQuery({
    queryKey: ['system', 'time'],
    queryFn: () => unwrap(api.GET('/api/v1/system/time')),
    enabled: computed(enabled),
  })
}

export function useSetTime() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: TimeRequest) => unwrap(api.PUT('/api/v1/system/time', { body })),
    onSuccess: (state) => client.setQueryData(['system', 'time'], state),
  })
}

/** The SSH server; looked at again while a timer is to turn it off. */
export function useSsh() {
  return useQuery({
    queryKey: ['system', 'ssh'],
    queryFn: () => unwrap(api.GET('/api/v1/system/ssh')),
    refetchInterval: (query) => (query.state.data?.off_at ? 30_000 : false),
  })
}

export function useSetSsh() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (body: SshRequest) => unwrap(api.PUT('/api/v1/system/ssh', { body })),
    onSuccess: (state) => client.setQueryData(['system', 'ssh'], state),
  })
}

/** The web interface's ports and certificate, and a change waiting to be confirmed. */
export function useWebServer() {
  return useQuery({
    queryKey: ['system', 'web-server'],
    queryFn: () => unwrap(api.GET('/api/v1/system/web-server')),
    // While a change waits, its time runs out on the server.
    refetchInterval: (query) => (query.state.data?.pending ? 3_000 : false),
  })
}

/** Certificates from the ACME client, for the web interface to show. */
export function useWebCertificates(enabled: () => boolean) {
  return useQuery({
    queryKey: ['certificates', 'list'],
    queryFn: () => unwrap(api.GET('/api/v1/certificates')),
    enabled,
    retry: false,
  })
}

/** Applying new settings (they go back unless confirmed) and confirming them. */
export function useWebServerActions() {
  const client = useQueryClient()
  const refresh = () => client.invalidateQueries({ queryKey: ['system', 'web-server'] })
  return {
    apply: async (body: WebServer) => {
      try {
        return await unwrap(api.PUT('/api/v1/system/web-server', { body }))
      } finally {
        await refresh()
      }
    },
    confirm: async () => {
      try {
        await unwrap(api.POST('/api/v1/system/web-server/confirm'))
      } finally {
        await refresh()
      }
    },
  }
}
