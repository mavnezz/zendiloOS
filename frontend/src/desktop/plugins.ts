import { computed } from 'vue'

import { useSessionStore } from '@/features/auth/store'
import { api, unwrap } from '@/shared/api/client'
import { useQuery } from '@/shared/api/query'

import type { PluginId } from './apps'

/**
 * Which plugins of the App Center are on the NAS: each asked of the server
 * under the key its own pages use, so an installation shows at once.
 */
export function usePlugins() {
  const session = useSessionStore()
  const docker = useQuery({
    queryKey: ['apps', 'docker'],
    queryFn: () => unwrap(api.GET('/api/v1/apps/docker')),
    enabled: computed(() => session.can('containers.manage')),
  })
  const acme = useQuery({
    queryKey: ['certificates', 'plugin'],
    queryFn: () => unwrap(api.GET('/api/v1/certificates/plugin')),
    enabled: computed(() => session.can('system.manage')),
  })
  const vms = useQuery({
    queryKey: ['vms', 'plugin'],
    queryFn: () => unwrap(api.GET('/api/v1/vms/plugin')),
    enabled: computed(() => session.can('vms.manage')),
  })
  const sandboxes = useQuery({
    queryKey: ['sandboxes', 'plugin'],
    queryFn: () => unwrap(api.GET('/api/v1/sandboxes/plugin')),
    enabled: computed(() => session.can('sandboxes.manage')),
  })
  const backup = useQuery({
    queryKey: ['backup', 'plugin'],
    queryFn: () => unwrap(api.GET('/api/v1/backup/plugin')),
    enabled: computed(() => session.can('backup.manage')),
  })
  const tailscale = useQuery({
    queryKey: ['tailscale'],
    queryFn: () => unwrap(api.GET('/api/v1/tailscale')),
    enabled: computed(() => session.can('system.manage')),
  })
  const all = { docker, acme, vms, sandboxes, backup, tailscale }

  /** Installed: its page among the services is there. */
  const installed = (id: PluginId) => Boolean(all[id].data.value?.installed)
  /** What its app works on is there too: the storage of VMs and sandboxes. */
  function ready(id: PluginId): boolean {
    if (id === 'vms') return installed(id) && Boolean(vms.data.value?.storage)
    if (id === 'sandboxes') return installed(id) && Boolean(sandboxes.data.value?.storage)
    return installed(id)
  }
  return { installed, ready }
}
