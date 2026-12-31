import { useQueryClient } from '@tanstack/vue-query'

import { api, unwrap } from '@/shared/api/client'
import { useQuery } from '@/shared/api/query'
import type { FirewallRule, FirewallSettings, TailscaleNode } from '@/shared/api/types'

/** The NAS's network connection to its Tailscale network, as rules of the firewall name it. */
export const TAILSCALE_INTERFACE = 'tailscale0'
/** Where the owner approves the NAS, renews its key and removes devices. */
export const TAILSCALE_CONSOLE = 'https://login.tailscale.com/admin/machines'

/** How often the page looks again while everything stands. */
const LOOK_EVERY_MS = 15_000
/** And while something is awaited: a sign-in in the browser, an approval, a connection. */
const LOOK_SOON_MS = 3_000

/** Whether something is about to change without anyone doing it here. */
export function awaits(node: TailscaleNode): boolean {
  return Boolean(node.sign_in_url) || node.state === 'connecting' || node.state === 'needs_approval'
}

/** Tailscale: whether it is installed, and the NAS in its network. */
export function useTailscale() {
  return useQuery({
    queryKey: ['tailscale'],
    queryFn: () => unwrap(api.GET('/api/v1/tailscale')),
    refetchInterval: (query) => {
      const node = query.state.data?.node
      if (!node) return false
      return awaits(node) ? LOOK_SOON_MS : LOOK_EVERY_MS
    },
  })
}

/** Installs Tailscale from its own archive, as a job. */
export function installTailscale() {
  return unwrap(api.POST('/api/v1/tailscale/install'))
}

/** Signs the NAS out and removes Tailscale, as a job. */
export function removeTailscale() {
  return unwrap(api.POST('/api/v1/tailscale/remove'))
}

/** Connecting the NAS, disconnecting it and signing it out; each answers with where it stands then. */
export function useTailscaleActions() {
  const client = useQueryClient()
  const keep = <T>(overview: T): T => {
    client.setQueryData(['tailscale'], overview)
    return overview
  }
  return {
    connect: async () => keep(await unwrap(api.POST('/api/v1/tailscale/connect'))),
    disconnect: async () => keep(await unwrap(api.POST('/api/v1/tailscale/disconnect'))),
    signOut: async () => keep(await unwrap(api.POST('/api/v1/tailscale/sign-out'))),
  }
}

/** How a state is shown. */
export function tailscaleBadge(node: TailscaleNode): 'success' | 'secondary' | 'warning' {
  if (node.state === 'connected') return 'success'
  if (node.state === 'disconnected' || (node.state === 'signed_out' && !node.key_expired))
    return 'secondary'
  return 'warning'
}

/** What the firewall lets the devices of the network reach. */
export type Access = 'open' | 'ruled' | 'denied'

export function access(settings: FirewallSettings): Access {
  if (!settings.enabled) return 'open'
  if (settings.rules.some((rule) => rule.enabled && rule.interface === TAILSCALE_INTERFACE))
    return 'ruled'
  return settings.fallback === 'deny' ? 'denied' : 'open'
}

/** The settings with only the web interface and files let through from Tailscale. */
export function limited(settings: FirewallSettings): FirewallSettings {
  const rule = (
    service: FirewallRule['service'],
    action: FirewallRule['action'],
  ): FirewallRule => ({
    enabled: true,
    interface: TAILSCALE_INTERFACE,
    service,
    project: null,
    protocol: null,
    ports: null,
    source: 'any',
    action,
  })
  return {
    ...settings,
    enabled: true,
    rules: [
      rule('web_interface', 'allow'),
      rule('smb', 'allow'),
      rule('nfs', 'allow'),
      rule('all', 'deny'),
      ...settings.rules,
    ],
  }
}
