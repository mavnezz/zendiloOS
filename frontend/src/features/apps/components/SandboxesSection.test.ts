import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'

import type { Job, SandboxPlugin } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { useJobsStore } from '@/shared/jobs/store'
import { formatBytes } from '@/shared/lib/format'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { button, click, mountApp, page, settle, submit } from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'

import SandboxesSection from './SandboxesSection.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)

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

function job(kind: string, target: string, extra: Partial<Job> = {}): Job {
  return {
    id: 9,
    kind,
    target,
    state: 'running',
    step: null,
    progress: null,
    error_code: null,
    error_detail: null,
    created_at: 0,
    updated_at: 0,
    finished_at: null,
    output: [],
    ...extra,
  }
}

function text(id: string): string {
  return document.querySelector(`[data-testid="${id}"]`)?.textContent ?? ''
}

const installed = {
  installed: true,
  missing_packages: [],
  relay: true,
  relay_enabled: true,
  host_prepared: true,
}
const tank = { pool: 'tank', volume: 1 }

beforeEach(() => {
  reset()
})

describe('the Sandboxes page', () => {
  it('checks the hardware, names what is missing and installs as a job', async () => {
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin())
    on('POST', '/api/v1/sandboxes/plugin/install', job('sandboxes.install', 'sandboxes'))
    await mountApp(SandboxesSection)
    expect(text('sandboxes-kvm')).toContain(t('appStore.vms.flags.vmx'))
    expect(text('sandboxes-kvm')).toContain(t('appStore.sandboxes.kvmOn'))
    expect(text('sandboxes-vsock')).toContain(t('appStore.sandboxes.vsockOn'))
    expect(text('sandboxes-memory')).toContain(formatBytes(16 * 1024 ** 3))
    expect(text('sandboxes-missing')).toContain('libvirt-daemon mmdebstrap')
    expect(document.querySelector('[data-testid="sandboxes-relay"]')).toBeNull()
    await click(t('appStore.install'))
    expect(called('POST', '/api/v1/sandboxes/plugin/install')).toHaveLength(1)
    expect(useJobsStore().list[0]?.kind).toBe('sandboxes.install')
    expect(page()).toContain(t('appStore.sandboxes.installing'))
  })

  it('refuses where the machine cannot run sandboxes, and warns of what is short', async () => {
    const plugin = sandboxPlugin()
    plugin.hardware = { ...plugin.hardware, kvm: false, vsock: false, memory_low: true }
    on('GET', '/api/v1/sandboxes/plugin', plugin)
    await mountApp(SandboxesSection)
    expect(button(t('appStore.install')).disabled).toBe(true)
    expect(text('sandboxes-impossible')).toContain(t('appStore.sandboxes.noKvm'))
    expect(text('sandboxes-vsock')).toContain(t('appStore.sandboxes.vsockOff'))
    expect(text('sandboxes-memory')).toContain(t('appStore.sandboxes.memoryLow'))
  })

  it('says when the relay is missing', async () => {
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({ ...installed, relay: false, relay_enabled: false }),
    )
    await mountApp(SandboxesSection)
    expect(text('sandboxes-relay')).toContain(t('appStore.sandboxes.relayOff'))
    expect(document.querySelector('[data-testid="sandboxes-install-again"]')).toBeNull()
    // The storage is a setting: the control panel's.
    expect(page()).not.toContain(t('appStore.vms.choosePlace'))
  })

  it('puts the storage on a chosen pool as a job', async () => {
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin(installed))
    on('POST', '/api/v1/sandboxes/plugin/storage', job('sandboxes.storage', 'tank'))
    await mountApp(SandboxesSection, { props: { settings: true } })
    expect(document.querySelector('[data-testid="sandboxes-kvm"]')).toBeNull()
    await click(t('appStore.vms.choosePlace'))
    const select = document.querySelector<HTMLSelectElement>('#sandboxes-pool')
    expect(select?.value).toBe('tank')
    await submit('#sandboxes-place')
    expect(called('POST', '/api/v1/sandboxes/plugin/storage')[0]?.body).toEqual({ pool: 'tank' })
    expect(page()).toContain(t('appStore.sandboxes.settingUp'))
  })

  it('builds a base image and shows its log as it comes', async () => {
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin({ ...installed, storage: tank }))
    on(
      'POST',
      '/api/v1/sandboxes/bases',
      job('sandboxes.image', 'base-1', { output: ['I: downloading packages with apt...'] }),
    )
    await mountApp(SandboxesSection, { props: { settings: true } })
    expect(text('sandboxes-bases')).toContain(t('appStore.sandboxes.noBase'))
    await click(t('appStore.sandboxes.build'))
    expect(called('POST', '/api/v1/sandboxes/bases')).toHaveLength(1)
    expect(text('sandboxes-log')).toContain('I: downloading packages with apt...')
    expect(page()).toContain(t('appStore.sandboxes.logRunning'))
  })

  it('lists the bases, newest first, and removes one no sandbox uses', async () => {
    const base = (number: number, newest: boolean, used_by: string[] = []) => ({
      number,
      state: 'ready' as const,
      debian: '13.2',
      kernel: '6.12.57+deb13-cloud-amd64',
      bytes: 812 * 1024 ** 2,
      started_at: 1_700_000_000,
      built_at: 1_700_000_300,
      newest,
      used_by,
    })
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({
        ...installed,
        storage: tank,
        ready: true,
        bases: [base(1, false, ['website']), base(2, false), base(3, true)],
      }),
    )
    on('POST', '/api/v1/sandboxes/bases/2/delete', null)
    await mountApp(SandboxesSection, { props: { settings: true } })
    expect(text('sandboxes-base-3')).toContain(t('appStore.sandboxes.newest'))
    expect(text('sandboxes-base-3')).toContain('6.12.57+deb13-cloud-amd64')
    expect(text('sandboxes-base-1')).toContain(t('appStore.sandboxes.usedBy', { names: 'website' }))
    expect(document.querySelector('[data-testid="sandboxes-remove-1"]')).toBeNull()
    const order = [...document.querySelectorAll('[data-testid^="sandboxes-base-"]')].map((row) =>
      row.getAttribute('data-testid'),
    )
    expect(order).toEqual(['sandboxes-base-3', 'sandboxes-base-2', 'sandboxes-base-1'])
    document.querySelector<HTMLButtonElement>('[data-testid="sandboxes-remove-2"]')?.click()
    await settle()
    document.querySelector<HTMLButtonElement>('[data-testid="sandboxes-remove-confirm"]')?.click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/bases/2/delete')).toHaveLength(1)
  })

  it('leads to its settings once installed, and to the Sandboxes app once a base image is ready', async () => {
    const openApp = vi.fn()
    const mountIn = () =>
      mountApp(SandboxesSection, {
        global: {
          provide: {
            [WINDOW_SECTION as symbol]: { section: ref(undefined), navigate: () => {}, openApp },
          },
        },
      })
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin({ ...installed, storage: tank }))
    const before = await mountIn()
    expect(document.querySelector('[data-testid="sandboxes-open"]')).toBeNull()
    await click(t('appStore.plugins.configure'))
    expect(openApp).toHaveBeenCalledWith('settings', 'service-sandboxes')
    before.wrapper.unmount()
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({ ...installed, storage: tank, ready: true }),
    )
    await mountIn()
    await click(t('appStore.sandboxes.toApp'))
    expect(openApp).toHaveBeenCalledWith('sandboxes')
  })

  it('offers to install again where a step of the host’s is missing, the relay’s among them', async () => {
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({ ...installed, relay_enabled: false, host_prepared: false, storage: tank }),
    )
    on('POST', '/api/v1/sandboxes/plugin/install', job('sandboxes.install', 'sandboxes'))
    await mountApp(SandboxesSection)
    expect(text('sandboxes-relay')).toContain(t('appStore.sandboxes.relayNotEnabled'))
    expect(text('sandboxes-relay')).toContain(t('appStore.sandboxes.notEnabled'))
    expect(text('sandboxes-install-again')).toContain(t('appStore.sandboxes.hostUnprepared'))
    await click(t('appStore.sandboxes.installAgain'))
    expect(called('POST', '/api/v1/sandboxes/plugin/install')).toHaveLength(1)
  })

  it('says a second pool’s sandbox storage is not used', async () => {
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({ ...installed, storage: tank, unused_storage: ['cold'] }),
    )
    await mountApp(SandboxesSection, { props: { settings: true } })
    expect(text('sandboxes-unused-storage')).toContain(
      i18n.global.t('appStore.sandboxes.unusedStorage', { pools: 'cold' }, 1),
    )
  })

  it('takes the storage off its pool once no base is on it, and says a refusal once', async () => {
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin({ ...installed, storage: tank }))
    on(
      'POST',
      '/api/v1/sandboxes/plugin/storage/delete',
      problem(409, 'sandboxes_storage_in_use', 'base-1'),
    )
    await mountApp(SandboxesSection, { props: { settings: true } })
    document.querySelector<HTMLButtonElement>('[data-testid="sandboxes-storage-remove"]')?.click()
    await settle()
    expect(page()).toContain(t('appStore.sandboxes.storageRemoveTitle', { pool: 'tank' }))
    document
      .querySelector<HTMLButtonElement>('[data-testid="sandboxes-storage-remove-confirm"]')
      ?.click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/plugin/storage/delete')).toHaveLength(1)
    // Said on the page, the dialog closed: once.
    expect(document.querySelector('[data-testid="sandboxes-storage-remove-confirm"]')).toBeNull()
    expect(text('sandboxes-failure')).toContain('base-1')
    expect(page().split(t('errors.sandboxes_storage_in_use')).length - 1).toBe(1)
  })

  it('asks whether the pool is gone for good before the storage goes without it', async () => {
    const path = '/api/v1/sandboxes/plugin/storage/delete'
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin({ ...installed, storage: tank }))
    on('POST', path, problem(409, 'sandbox_storage_missing', 'tank'))
    await mountApp(SandboxesSection, { props: { settings: true } })
    document.querySelector<HTMLButtonElement>('[data-testid="sandboxes-storage-remove"]')?.click()
    await settle()
    const confirm = () =>
      document.querySelector<HTMLButtonElement>('[data-testid="sandboxes-storage-remove-confirm"]')
    confirm()!.click()
    await settle()
    expect(page()).toContain(t('appStore.sandboxes.storageRemoveGone', { pool: 'tank' }))
    expect(confirm()!.disabled).toBe(true)
    on('POST', path, job('sandboxes.storage', 'tank'))
    document.querySelector<HTMLInputElement>('[role="dialog"] input[type="checkbox"]')!.click()
    await settle()
    confirm()!.click()
    await settle()
    expect(called('POST', path).at(-1)?.query).toEqual({ pool_gone: 'true' })
    expect(confirm()).toBeNull()
  })

  it('offers no removal of the storage while a base is on it', async () => {
    const base = {
      number: 1,
      state: 'ready' as const,
      debian: '13.2',
      kernel: null,
      bytes: 1,
      started_at: 0,
      built_at: 0,
      newest: true,
      used_by: [],
    }
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({ ...installed, storage: tank, bases: [base] }),
    )
    await mountApp(SandboxesSection, { props: { settings: true } })
    expect(document.querySelector('[data-testid="sandboxes-storage-remove"]')).toBeNull()
  })

  it('says a base’s refused removal once, on the page', async () => {
    const base = {
      number: 2,
      state: 'ready' as const,
      debian: '13.2',
      kernel: null,
      bytes: 1,
      started_at: 0,
      built_at: 0,
      newest: true,
      used_by: [],
    }
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({ ...installed, storage: tank, bases: [base] }),
    )
    on(
      'POST',
      '/api/v1/sandboxes/bases/2/delete',
      problem(409, 'refused', 'a disk is cloned from it'),
    )
    await mountApp(SandboxesSection, { props: { settings: true } })
    document.querySelector<HTMLButtonElement>('[data-testid="sandboxes-remove-2"]')?.click()
    await settle()
    document.querySelector<HTMLButtonElement>('[data-testid="sandboxes-remove-confirm"]')?.click()
    await settle()
    expect(document.querySelector('[data-testid="sandboxes-remove-confirm"]')).toBeNull()
    expect(page().split('a disk is cloned from it').length - 1).toBe(1)
  })

  it('says why a build is refused, in the server’s words', async () => {
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin({ ...installed, storage: tank }))
    on('POST', '/api/v1/sandboxes/bases', problem(409, 'sandbox_base_building'))
    await mountApp(SandboxesSection, { props: { settings: true } })
    await click(t('appStore.sandboxes.build'))
    expect(page()).toContain(t('errors.sandbox_base_building'))
  })
})
