import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { h, ref } from 'vue'

import type { VirtualMachine } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { mountApp, page } from '@/shared/test-support/mount'
import { on, reset } from '@/shared/test-support/server'

import VmConsoleWindow from './VmConsoleWindow.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)
vi.mock('@/shared/api/live', async () => ({
  live: (await import('@/shared/test-support/live')).live,
}))
// The console itself has its own tests: here only whether it is shown.
vi.mock('./VmConsole.vue', () => ({
  default: { props: ['vm'], render: () => h('div', { 'data-testid': 'console' }) },
}))

const t = (key: string) => i18n.global.t(key)

function vm(extra: Partial<VirtualMachine> = {}): VirtualMachine {
  return {
    id: '0a1b2c3d4e5f',
    name: 'debian',
    os: 'linux',
    cpus: 2,
    memory_mib: 2048,
    firmware: 'uefi',
    disks: [{ slot: 0, size_gib: 20, bus: 'virtio', pool: 'tank', volume: 1 }],
    nics: [{ slot: 0, model: 'virtio', network: { kind: 'user' }, mac: '52:54:00:00:00:01' }],
    drives: [{ slot: 0, image: null }],
    boot: [{ kind: 'disk', slot: 0 }],
    autostart: false,
    usb: [],
    pci: [],
    tpm: false,
    secure_boot: false,
    created_at: 1_790_000_000,
    state: 'running',
    ...extra,
  }
}

async function open(machine: VirtualMachine | null, at = '0a1b2c3d4e5f') {
  on('GET', '/api/v1/vms', machine ? [machine] : [])
  return mountApp(VmConsoleWindow, {
    global: {
      provide: { [WINDOW_SECTION as symbol]: { section: ref(at), navigate: () => undefined } },
    },
  })
}

const console_ = () => document.querySelector('[data-testid="console"]')
const hint = () => document.querySelector('[data-testid="vm-console-access-denied"]')

beforeEach(reset)
afterEach(() => vi.clearAllMocks())

describe('the console window', () => {
  it('shows a running VM’s console, and nothing about it not running', async () => {
    await open(vm())
    expect(page()).toContain('debian')
    expect(console_()).not.toBeNull()
    expect(page()).not.toContain(t('vms.consoleWindow.notRunning'))
    expect(hint()).toBeNull()
  })

  it('says under the console what “Access Denied” means with Secure Boot', async () => {
    await open(vm({ secure_boot: true }))
    expect(console_()).not.toBeNull()
    expect(hint()?.textContent).toContain(t('vms.consoleWindow.accessDenied'))
    expect(page()).not.toContain(t('vms.consoleWindow.notRunning'))
  })

  it('says that a VM switched off is not running, with Secure Boot or without', async () => {
    await open(vm({ state: 'shut_off' }))
    expect(console_()).toBeNull()
    expect(page()).toContain(t('vms.consoleWindow.notRunning'))
    document.body.innerHTML = ''
    await open(vm({ state: 'shut_off', secure_boot: true }))
    expect(console_()).toBeNull()
    expect(hint()).toBeNull()
    expect(page()).toContain(t('vms.consoleWindow.notRunning'))
  })

  it('asks for a VM when the window names none it knows', async () => {
    await open(null)
    expect(page()).toContain(t('vms.consoleWindow.choose'))
  })
})
