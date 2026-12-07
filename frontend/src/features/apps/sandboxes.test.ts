import { describe, expect, it } from 'vitest'

import type { SandboxPlugin } from '@/shared/api/types'

import { hardwareChecks, needsInstallAgain, newestBase, sandboxesStage } from './sandboxes'

function sandboxPlugin(extra: Partial<SandboxPlugin> = {}): SandboxPlugin {
  return {
    hardware: {
      architecture: 'amd64',
      architecture_supported: true,
      kvm: true,
      cpu_virtualization: 'vmx',
      vsock: true,
      cores: 8,
      memory_bytes: 16 * 1024 ** 3,
      memory_low: false,
    },
    installed: false,
    missing_packages: ['libvirt-daemon', 'mmdebstrap'],
    relay: false,
    relay_enabled: false,
    host_prepared: false,
    storage: null,
    unused_storage: [],
    pools: [
      { pool: 'cold', volume: 2, health: 'online', used_bytes: 0, available_bytes: 1 << 30 },
      { pool: 'tank', volume: 1, health: 'online', used_bytes: 0, available_bytes: 1 << 30 },
    ],
    bases: [],
    building: null,
    ready: false,
    ...extra,
  }
}

describe('the Sandboxes plugin', () => {
  it('is set up in three steps, unless the machine cannot run sandboxes', () => {
    expect(sandboxesStage(undefined)).toBeNull()
    expect(sandboxesStage(sandboxPlugin())).toBe('install')
    const noKvm = sandboxPlugin()
    noKvm.hardware.kvm = false
    expect(sandboxesStage(noKvm)).toBe('impossible')
    const riscv = sandboxPlugin()
    riscv.hardware.architecture_supported = false
    expect(sandboxesStage(riscv)).toBe('impossible')
    const installed = { installed: true, missing_packages: [] }
    expect(sandboxesStage(sandboxPlugin(installed))).toBe('storage')
    const storage = { ...installed, storage: { pool: 'tank', volume: 1 } }
    expect(sandboxesStage(sandboxPlugin(storage))).toBe('base')
    expect(sandboxesStage(sandboxPlugin({ ...storage, ready: true }))).toBe('ready')
  })

  it('stops for KVM and the architecture, and only warns of vsock, memory and the relay', () => {
    const states = (plugin: SandboxPlugin) =>
      Object.fromEntries(hardwareChecks(plugin).map((check) => [check.id, check.state]))
    expect(states(sandboxPlugin())).toEqual({
      kvm: 'ok',
      architecture: 'ok',
      vsock: 'ok',
      memory: 'ok',
    })
    const poor = sandboxPlugin({ installed: true, missing_packages: [] })
    poor.hardware = {
      ...poor.hardware,
      kvm: false,
      architecture_supported: false,
      vsock: false,
      memory_low: true,
    }
    expect(states(poor)).toEqual({
      kvm: 'missing',
      architecture: 'missing',
      vsock: 'warning',
      memory: 'warning',
      relay: 'warning',
    })
  })

  it('counts the relay once it is there and enabled, and asks to install again for a missing step', () => {
    const relay = (plugin: SandboxPlugin) =>
      hardwareChecks(plugin).find((check) => check.id === 'relay')
    const installed = { installed: true, missing_packages: [] }
    expect(relay(sandboxPlugin({ ...installed, relay: true, relay_enabled: true }))?.state).toBe(
      'ok',
    )
    expect(relay(sandboxPlugin({ ...installed, relay: true }))?.state).toBe('warning')
    expect(needsInstallAgain(undefined)).toBe(false)
    expect(needsInstallAgain(sandboxPlugin())).toBe(false)
    expect(needsInstallAgain(sandboxPlugin({ ...installed, host_prepared: false }))).toBe(true)
    expect(needsInstallAgain(sandboxPlugin({ ...installed, host_prepared: true }))).toBe(false)
  })

  it('makes new sandboxes from the newest ready base', () => {
    const base = (number: number, newest: boolean) => ({
      number,
      state: 'ready' as const,
      debian: '13.2',
      kernel: null,
      bytes: 1,
      started_at: 0,
      built_at: 0,
      newest,
      used_by: [],
    })
    expect(newestBase(sandboxPlugin({ bases: [base(1, false), base(2, true)] }))?.number).toBe(2)
    expect(newestBase(sandboxPlugin())).toBeUndefined()
  })
})
