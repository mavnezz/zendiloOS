import { useQuery } from '@tanstack/vue-query'

import { api, unwrap } from '@/shared/api/client'
import type { Job, SandboxBase, SandboxPlugin } from '@/shared/api/types'

/** The Sandboxes plugin: the hardware check, its packages, its storage and base images. */
export function useSandboxPlugin() {
  return useQuery({
    queryKey: ['sandboxes', 'plugin'],
    queryFn: () => unwrap(api.GET('/api/v1/sandboxes/plugin')),
  })
}

/** Installs libvirt, QEMU, virtiofsd and mmdebstrap from Debian, as a job. */
export function installSandboxes(): Promise<Job> {
  return unwrap(api.POST('/api/v1/sandboxes/plugin/install'))
}

/** Puts the sandboxes' storage on a pool, as a job. */
export function setUpSandboxStorage(pool: string): Promise<Job> {
  return unwrap(api.POST('/api/v1/sandboxes/plugin/storage', { body: { pool } }))
}

/** Builds the next base image from Debian's newest packages, as a job with its log. */
export function buildSandboxBase(): Promise<Job> {
  return unwrap(api.POST('/api/v1/sandboxes/bases'))
}

/** Removes a base image no sandbox uses. */
export function removeSandboxBase(number: number): Promise<unknown> {
  return unwrap(
    api.POST('/api/v1/sandboxes/bases/{number}/delete', { params: { path: { number } } }),
  )
}

/** How far the plugin is, in the order it is set up. */
export type SandboxesStage = 'impossible' | 'install' | 'storage' | 'base' | 'ready'

/**
 * The next thing to do: nothing where the machine cannot run sandboxes;
 * otherwise install, set up the storage, build a base image, or done.
 */
export function sandboxesStage(plugin: SandboxPlugin | undefined): SandboxesStage | null {
  if (!plugin) return null
  if (!plugin.installed) {
    return plugin.hardware.kvm && plugin.hardware.architecture_supported ? 'install' : 'impossible'
  }
  if (!plugin.storage) return 'storage'
  return plugin.ready ? 'ready' : 'base'
}

/** One line of the hardware check: fine, worth a warning, or in the way. */
export interface HardwareCheck {
  id: 'kvm' | 'architecture' | 'vsock' | 'memory' | 'relay'
  state: 'ok' | 'warning' | 'missing'
}

/**
 * What the page says of the machine. KVM and the architecture stop the
 * installation; vsock, the memory and the relay are said, not refused.
 * The relay is looked at once the plugin is installed.
 */
export function hardwareChecks(plugin: SandboxPlugin): HardwareCheck[] {
  const { hardware } = plugin
  const checks: HardwareCheck[] = [
    { id: 'kvm', state: hardware.kvm ? 'ok' : 'missing' },
    { id: 'architecture', state: hardware.architecture_supported ? 'ok' : 'missing' },
    { id: 'vsock', state: hardware.vsock ? 'ok' : 'warning' },
    { id: 'memory', state: hardware.memory_low ? 'warning' : 'ok' },
  ]
  if (plugin.installed) checks.push({ id: 'relay', state: plugin.relay ? 'ok' : 'warning' })
  return checks
}

/** The newest ready base image: new sandboxes are made from it. */
export function newestBase(plugin: SandboxPlugin | undefined): SandboxBase | undefined {
  return plugin?.bases.find((base) => base.newest)
}
