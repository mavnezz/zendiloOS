import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'

import type { VmPlugin } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { useJobsStore } from '@/shared/jobs/store'
import { formatBytes } from '@/shared/lib/format'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { button, click, mountApp, page, submit } from '@/shared/test-support/mount'
import { called, on, reset } from '@/shared/test-support/server'

import VmsSection from './VmsSection.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)

function plugin(extra: Partial<VmPlugin> = {}): VmPlugin {
  return {
    hardware: {
      architecture: 'amd64',
      architecture_supported: true,
      kvm: true,
      cpu_virtualization: 'svm',
      iommu: true,
      swtpm: true,
      secure_boot: true,
      secure_boot_2023: true,
    },
    installed: false,
    storage: null,
    locations: [],
    pools: [
      { pool: 'cold', volume: 2, health: 'online', used_bytes: 0, available_bytes: 1 << 30 },
      { pool: 'tank', volume: 1, health: 'online', used_bytes: 0, available_bytes: 1 << 30 },
    ],
    cores: 8,
    memory_bytes: 16 * 1024 ** 3,
    bridges: [],
    internal_networks: [],
    cards: [],
    image_upload_max_bytes: 32 * 1024 ** 3,
    recorded_vms: 0,
    ...extra,
  }
}

function text(id: string): string {
  return document.querySelector(`[data-testid="${id}"]`)?.textContent ?? ''
}

beforeEach(() => {
  reset()
})

describe('the Virtual machines plugin', () => {
  it('checks the hardware and installs as a job', async () => {
    on('GET', '/api/v1/vms/plugin', plugin())
    on('POST', '/api/v1/vms/plugin/install', {
      id: 9,
      kind: 'vms.install',
      target: 'libvirt',
      state: 'running',
      step: 'packages',
      progress: 0.05,
      error_code: null,
      error_detail: null,
      created_at: 0,
      updated_at: 0,
      finished_at: null,
      output: [],
    })
    await mountApp(VmsSection)
    const flag = t('appStore.vms.flags.svm')
    expect(text('vms-kvm')).toContain(t('appStore.vms.kvmOn', { flag }))
    expect(text('vms-iommu')).toContain(t('appStore.vms.iommuOn'))
    expect(page()).toContain(
      t('appStore.vms.hostValue', { cores: 8, memory: formatBytes(16 * 1024 ** 3) }),
    )
    await click(t('appStore.install'))
    expect(called('POST', '/api/v1/vms/plugin/install')).toHaveLength(1)
    expect(useJobsStore().list[0]?.kind).toBe('vms.install')
    expect(page()).toContain(t('appStore.vms.installing'))
  })

  it('refuses to install where there is no KVM, and says why', async () => {
    on(
      'GET',
      '/api/v1/vms/plugin',
      plugin({
        hardware: {
          architecture: 'amd64',
          architecture_supported: true,
          kvm: false,
          cpu_virtualization: null,
          iommu: false,
          swtpm: true,
          secure_boot: true,
          secure_boot_2023: true,
        },
      }),
    )
    await mountApp(VmsSection)
    expect(button(t('appStore.install')).disabled).toBe(true)
    expect(text('vms-kvm')).toContain(t('appStore.vms.kvmOff'))
    expect(text('vms-iommu')).toContain(t('appStore.vms.iommuOff'))
    expect(text('vms-iommu')).toContain(t('appStore.vms.iommuHint'))
    expect(page()).toContain(t('appStore.vms.noKvm'))
  })

  it('says whether VMs can have a TPM and Secure Boot, and installs again for swtpm', async () => {
    on(
      'GET',
      '/api/v1/vms/plugin',
      plugin({
        installed: true,
        storage: { pool: 'tank', volume: 1 },
        hardware: {
          architecture: 'amd64',
          architecture_supported: true,
          kvm: true,
          cpu_virtualization: 'vmx',
          iommu: true,
          swtpm: false,
          secure_boot: true,
          secure_boot_2023: true,
        },
      }),
    )
    on('POST', '/api/v1/vms/plugin/install', {
      id: 10,
      kind: 'vms.install',
      target: 'libvirt',
      state: 'running',
      created_at: 0,
      updated_at: 0,
      output: [],
    })
    await mountApp(VmsSection)
    expect(text('vms-tpm')).toContain(t('appStore.vms.tpmOff'))
    expect(text('vms-secure-boot')).toContain(t('appStore.vms.secureBootOn'))
    expect(page()).toContain(t('appStore.vms.reinstallHint'))
    await click(t('appStore.vms.reinstall'))
    expect(called('POST', '/api/v1/vms/plugin/install')).toHaveLength(1)
    expect(document.querySelector('[data-testid="vms-reinstall"]')).toBeNull()
  })

  it('says that new VMs get Microsoft’s keys of 2011 only, and installs again for virt-firmware', async () => {
    on(
      'GET',
      '/api/v1/vms/plugin',
      plugin({
        installed: true,
        storage: { pool: 'tank', volume: 1 },
        hardware: {
          architecture: 'amd64',
          architecture_supported: true,
          kvm: true,
          cpu_virtualization: 'vmx',
          iommu: true,
          swtpm: true,
          secure_boot: true,
          secure_boot_2023: false,
        },
      }),
    )
    on('POST', '/api/v1/vms/plugin/install', {
      id: 11,
      kind: 'vms.install',
      target: 'libvirt',
      state: 'running',
      created_at: 0,
      updated_at: 0,
      output: [],
    })
    await mountApp(VmsSection)
    expect(text('vms-tpm')).toContain(t('appStore.vms.tpmOn'))
    expect(text('vms-secure-boot')).toContain(t('appStore.vms.secureBoot2011'))
    expect(page()).toContain(t('appStore.vms.reinstallHint'))
    expect(document.querySelectorAll('[data-testid="vms-reinstall"]')).toHaveLength(1)
    await click(t('appStore.vms.reinstall'))
    expect(called('POST', '/api/v1/vms/plugin/install')).toHaveLength(1)
  })

  it('refuses to install on an architecture VMs are not offered on, and says why', async () => {
    on(
      'GET',
      '/api/v1/vms/plugin',
      plugin({
        hardware: {
          architecture: 'arm64',
          architecture_supported: false,
          kvm: true,
          cpu_virtualization: null,
          iommu: false,
          swtpm: false,
          secure_boot: false,
          secure_boot_2023: false,
        },
      }),
    )
    await mountApp(VmsSection)
    expect(button(t('appStore.install')).disabled).toBe(true)
    expect(page()).toContain(t('appStore.vms.notOnArchitecture', { architecture: 'arm64' }))
    expect(page()).not.toContain(t('appStore.vms.noKvm'))
  })

  it('puts the storage on the pool picked once installed', async () => {
    on('GET', '/api/v1/vms/plugin', plugin({ installed: true }))
    on(
      'POST',
      '/api/v1/vms/plugin/storage',
      plugin({ installed: true, storage: { pool: 'tank', volume: 1 } }),
    )
    await mountApp(VmsSection, { props: { settings: true } })
    expect(page()).toContain(t('appStore.vms.notSetUp'))
    await click(t('appStore.vms.choosePlace'))
    expect(document.querySelector<HTMLSelectElement>('#vms-pool')?.value).toBe('tank')
    await submit('#vms-place')
    expect(called('POST', '/api/v1/vms/plugin/storage')[0]?.body).toEqual({ pool: 'tank' })
    expect(page()).toContain(t('appStore.placeVolume', { number: 1, pool: 'tank' }))
  })

  it('leads to its settings once installed, and to the app once its storage is chosen', async () => {
    const openApp = vi.fn()
    const options = {
      global: {
        provide: {
          [WINDOW_SECTION as symbol]: { section: ref(undefined), navigate: () => {}, openApp },
        },
      },
    }
    on('GET', '/api/v1/vms/plugin', plugin({ installed: true }))
    const before = await mountApp(VmsSection, options)
    expect(page()).not.toContain(t('appStore.vms.choosePlace'))
    expect(page()).not.toContain(t('appStore.vms.toApp'))
    await click(t('appStore.plugins.configure'))
    expect(openApp).toHaveBeenCalledWith('settings', 'service-vms')
    before.wrapper.unmount()
    on(
      'GET',
      '/api/v1/vms/plugin',
      plugin({ installed: true, storage: { pool: 'tank', volume: 1 } }),
    )
    await mountApp(VmsSection, options)
    await click(t('appStore.vms.toApp'))
    expect(openApp).toHaveBeenCalledWith('vms')
  })
})
