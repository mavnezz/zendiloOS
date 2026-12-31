import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { FirewallChange, FirewallSettings, TailscaleNode } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { useJobsStore } from '@/shared/jobs/store'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { click, mountApp, page, settle } from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'

import { access, awaits, limited, tailscaleBadge } from '../tailscale'
import PluginsSection from './PluginsSection.vue'
import TailscalePage from './TailscalePage.vue'
import TailscaleSection from './TailscaleSection.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)
const openApp = vi.fn()
const inWindow = {
  global: {
    provide: {
      [WINDOW_SECTION as symbol]: { section: { value: '' }, navigate: () => {}, openApp },
    },
  },
}
const LINK = 'https://login.tailscale.com/a/1b2c3d'

const node = (change: Partial<TailscaleNode> = {}): TailscaleNode => ({
  state: 'signed_out',
  sign_in_url: null,
  name: null,
  addresses: [],
  network: null,
  account: null,
  key_expires_at: null,
  key_expired: false,
  problems: [],
  devices: [],
  ...change,
})
const connected = (change: Partial<TailscaleNode> = {}) =>
  node({
    state: 'connected',
    name: 'nas.tail1234.ts.net',
    addresses: ['100.64.0.1', 'fd7a:115c:a1e0::1'],
    network: 'someone@example.org',
    account: 'someone@example.org',
    key_expires_at: 1_800_000_000,
    devices: [
      {
        name: 'phone',
        os: 'iOS',
        addresses: ['100.64.0.2'],
        online: false,
        last_seen: 1_790_000_000,
        account: 'someone@example.org',
      },
      {
        name: 'zebra',
        os: 'windows',
        addresses: ['100.64.0.3'],
        online: true,
        last_seen: null,
        account: null,
      },
    ],
    ...change,
  })
const stands = (value: TailscaleNode | null) => ({ installed: value !== null, node: value })

const rules = (change: Partial<FirewallSettings> = {}): FirewallSettings => ({
  enabled: false,
  fallback: 'allow',
  rules: [],
  ...change,
})
const firewall = (current: FirewallSettings, pending: unknown = null) => ({
  current,
  pending,
  confirm_within: 90,
  blocked: [],
  services: [],
  interfaces: ['enp1s0', 'tailscale0'],
  local_networks: [],
  restored: null,
})
const own = {
  enabled: true,
  interface: null,
  service: 'ssh',
  source: '192.168.1.0/24',
  action: 'allow',
} as const

beforeEach(() => {
  reset()
  openApp.mockClear()
  on('GET', '/api/v1/tailscale', stands(null))
  on('GET', '/api/v1/security/firewall', firewall(rules()))
})

/** The dialog's own button, not the page's of the same name. */
async function confirmIt(label: string): Promise<void> {
  const dialog = document.querySelector('[role="alertdialog"]')
  const button = [...(dialog?.querySelectorAll('button') ?? [])].find(
    (candidate) => candidate.textContent?.trim() === label,
  )
  button!.click()
  await settle()
}

describe('the Tailscale plugin in the App Center', () => {
  const job = (kind: string, change = {}) => ({
    id: 5,
    kind,
    target: 'tailscale',
    state: 'running',
    created_at: 1,
    updated_at: 1,
    ...change,
  })

  it('is installed, then leads to its page in the control panel', async () => {
    on('POST', '/api/v1/tailscale/install', job('tailscale.install'))
    await mountApp(TailscaleSection, inWindow)
    expect(page()).toContain(t('appStore.tailscale.aboutPrivacy'))
    await click(t('appStore.install'))
    expect(page()).toContain(t('appStore.tailscale.installing'))

    on('GET', '/api/v1/tailscale', stands(node()))
    useJobsStore().update(job('tailscale.install', { state: 'succeeded' }) as never)
    await settle()
    expect(page()).toContain(t('appStore.tailscale.states.signed_out'))
    await click(t('appStore.plugins.configure'))
    expect(openApp).toHaveBeenCalledWith('settings', 'service-tailscale')
  })

  it('is removed only after the warning, and says why that failed', async () => {
    on('GET', '/api/v1/tailscale', stands(connected()))
    on('POST', '/api/v1/tailscale/remove', job('tailscale.remove'))
    await mountApp(TailscaleSection, inWindow)
    await click(t('appStore.tailscale.remove'))
    expect(page()).toContain(t('appStore.tailscale.removeText'))
    expect(called('POST', '/api/v1/tailscale/remove')).toHaveLength(0)
    await confirmIt(t('appStore.tailscale.remove'))
    expect(called('POST', '/api/v1/tailscale/remove')).toHaveLength(1)
    expect(page()).toContain(t('appStore.tailscale.removing'))

    useJobsStore().update(
      job('tailscale.remove', { state: 'failed', error_detail: 'E: dpkg was busy' }) as never,
    )
    await settle()
    expect(page()).toContain(t('appStore.tailscale.removeFailed'))
    expect(page()).toContain('E: dpkg was busy')
  })

  it('says why an installation did not start', async () => {
    on('POST', '/api/v1/tailscale/install', problem(409, 'tailscale_installed'))
    await mountApp(TailscaleSection)
    await click(t('appStore.install'))
    expect(page()).toContain(t('errors.tailscale_installed'))
  })

  it('is a tile that says where the NAS stands', async () => {
    on('GET', '/api/v1/tailscale', stands(connected()))
    const { wrapper } = await mountApp(PluginsSection)
    const tile = document.querySelector<HTMLElement>('[data-testid="plugin-tailscale"]')!
    expect(tile.textContent).toContain(t('appStore.tailscale.states.connected'))
    tile.click()
    expect(wrapper.emitted('open')?.at(-1)).toEqual(['tailscale'])
  })
})

describe('the Tailscale page', () => {
  it('signs the NAS in with a link and its QR code', async () => {
    on('GET', '/api/v1/tailscale', stands(node()))
    on('POST', '/api/v1/tailscale/connect', stands(node({ sign_in_url: LINK })))
    await mountApp(TailscalePage, inWindow)
    expect(document.querySelector('[data-testid="tailscale-sign-in"]')).toBeNull()
    await click(t('appStore.tailscale.signIn'))
    const link = document.querySelector<HTMLAnchorElement>(`a[href="${LINK}"]`)!
    expect(link.target).toBe('_blank')
    expect(link.rel).toContain('noopener')
    expect(
      document.querySelector(`svg[aria-label="${t('appStore.tailscale.signInCode')}"]`),
    ).not.toBeNull()
  })

  it('shows the NAS and the devices, those there now first', async () => {
    on('GET', '/api/v1/tailscale', stands(connected({ problems: ['No relay is reached.'] })))
    await mountApp(TailscalePage, inWindow)
    expect(page()).toContain('nas.tail1234.ts.net')
    expect(page()).toContain('100.64.0.1, fd7a:115c:a1e0::1')
    expect(page()).toContain(t('appStore.tailscale.keyHint'))
    expect(page()).toContain('No relay is reached.')
    const devices = document.querySelector('[data-testid="tailscale-devices"]')!.textContent ?? ''
    expect(devices.indexOf('zebra')).toBeLessThan(devices.indexOf('phone'))
  })

  it('disconnects and signs out only after the warning', async () => {
    on('GET', '/api/v1/tailscale', stands(connected()))
    on('POST', '/api/v1/tailscale/disconnect', stands(connected({ state: 'disconnected' })))
    on('POST', '/api/v1/tailscale/sign-out', problem(502, 'agent_failed', 'tailscale logout'))
    await mountApp(TailscalePage, inWindow)
    await click(t('appStore.tailscale.disconnect'))
    expect(page()).toContain(t('appStore.tailscale.disconnectText'))
    expect(called('POST', '/api/v1/tailscale/disconnect')).toHaveLength(0)
    await confirmIt(t('appStore.tailscale.disconnect'))
    expect(page()).toContain(t('appStore.tailscale.hints.disconnected'))
    expect(page()).toContain(t('appStore.tailscale.connect'))

    await click(t('appStore.tailscale.signOut'))
    await confirmIt(t('appStore.tailscale.signOut'))
    expect(page()).toContain('tailscale logout')
  })

  it('says that an expired key wants a new sign-in', async () => {
    on('GET', '/api/v1/tailscale', stands(node({ key_expired: true })))
    await mountApp(TailscalePage, inWindow)
    expect(page()).toContain(t('appStore.tailscale.expiredHint'))
    expect(page()).toContain(t('appStore.tailscale.signIn'))
  })

  it('offers to let only the web interface and files through, before the rules there are', async () => {
    on('GET', '/api/v1/tailscale', stands(connected()))
    on('GET', '/api/v1/security/firewall', firewall(rules({ rules: [own] })))
    on('PUT', '/api/v1/security/firewall', (call: { body: unknown }) => {
      const { enabled, fallback, rules } = call.body as FirewallChange
      const settings = { enabled, fallback, rules }
      const changed = firewall(settings, { settings, revert_at: Date.now() / 1000 + 90 })
      on('GET', '/api/v1/security/firewall', changed)
      return changed
    })
    await mountApp(TailscalePage, inWindow)
    expect(page()).toContain(t('appStore.tailscale.access.open'))
    await click(t('appStore.tailscale.access.limit'))
    // Off with rules of its own: those count again too.
    expect(page()).toContain(t('appStore.tailscale.access.turnsOnRules'))
    await confirmIt(t('appStore.tailscale.access.limitConfirm'))
    const sent = called('PUT', '/api/v1/security/firewall')[0]!.body as FirewallChange
    expect(sent.enabled).toBe(true)
    expect(sent.rules.map((r) => [r.interface, r.service, r.action])).toEqual([
      ['tailscale0', 'web_interface', 'allow'],
      ['tailscale0', 'smb', 'allow'],
      ['tailscale0', 'nfs', 'allow'],
      ['tailscale0', 'all', 'deny'],
      [null, 'ssh', 'allow'],
    ])
    // Kept only once confirmed, here on the page.
    expect(page()).toContain(t('firewall.pending.title'))
    expect(page()).toContain(t('appStore.tailscale.access.ruled', { name: 'tailscale0' }))
    on('POST', '/api/v1/security/firewall/confirm', null)
    await click(t('firewall.pending.confirm'))
    expect(called('POST', '/api/v1/security/firewall/confirm')).toHaveLength(1)
  })
})

describe('what the page makes of the answers', () => {
  it('knows what the firewall lets devices reach', () => {
    expect(access(rules())).toBe('open')
    expect(access(rules({ enabled: true }))).toBe('open')
    expect(access(rules({ enabled: true, fallback: 'deny' }))).toBe('denied')
    expect(access(limited(rules()))).toBe('ruled')
    expect(access({ ...limited(rules()), enabled: false })).toBe('open')
  })

  it('looks again soon only while something is awaited', () => {
    expect(awaits(node())).toBe(false)
    expect(awaits(node({ sign_in_url: LINK }))).toBe(true)
    expect(awaits(node({ state: 'needs_approval' }))).toBe(true)
    expect(awaits(connected())).toBe(false)
  })

  it('warns where the owner has to do something', () => {
    expect(tailscaleBadge(connected())).toBe('success')
    expect(tailscaleBadge(node())).toBe('secondary')
    expect(tailscaleBadge(node({ key_expired: true }))).toBe('warning')
    expect(tailscaleBadge(node({ state: 'needs_approval' }))).toBe('warning')
  })
})
