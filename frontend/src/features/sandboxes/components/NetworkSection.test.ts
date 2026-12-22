import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { SandboxConnection } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { sandbox, sandboxesOverview } from '@/shared/testing/fixtures'
import { mountApp, page, settle } from '@/shared/test-support/mount'
import { called, on, reset } from '@/shared/test-support/server'

import NetworkSection from './NetworkSection.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}, count?: number) =>
  count === undefined ? i18n.global.t(key, values) : i18n.global.t(key, values, count)

export function connection(id: number, extra: Partial<SandboxConnection> = {}): SandboxConnection {
  return {
    id,
    at_ms: 1_790_000_000_000 + id * 1000,
    sandbox: 'sb-web',
    sandbox_name: 'web',
    cid: 1000,
    service: 'tcp',
    duration_ms: 1200,
    destination: '151.101.2.132:443',
    name: 'deb.debian.org',
    status: null,
    up: 812,
    down: 40_211,
    outcome: 'ok',
    reason: null,
    count: 0,
    opening: null,
    ...extra,
  }
}

const REFUSED = connection(3, {
  destination: '192.168.1.20:445',
  name: null,
  outcome: 'refused',
  reason: 'host_address',
  up: 0,
  down: 0,
  opening: '192.168.1.20:445',
})
const HOST = connection(4, {
  sandbox: null,
  sandbox_name: null,
  cid: 1,
  outcome: 'refused',
  reason: 'unknown_peer',
  count: 41,
})
const LOST = connection(5, {
  sandbox: null,
  sandbox_name: null,
  service: 'lost',
  outcome: 'lost',
  count: 12,
})
const TOO_FAST = connection(6, {
  service: 'lost',
  outcome: 'lost',
  reason: 'too_fast',
  count: 5000,
})

function list(testid: string): HTMLElement {
  return document.querySelector<HTMLElement>(`[data-testid="${testid}"]`)!
}

describe('the network page', () => {
  beforeEach(() => {
    reset()
    i18n.global.locale.value = 'en'
    on('GET', '/api/v1/sandboxes', sandboxesOverview([sandbox('sb-web', 'web')]))
    on('GET', '/api/v1/sandboxes/connections', (call: { query: Record<string, string> }) => ({
      entries:
        call.query.refused === 'true'
          ? [HOST, REFUSED]
          : [
              TOO_FAST,
              LOST,
              HOST,
              REFUSED,
              connection(1),
              connection(2, { service: 'gateway', status: 401 }),
            ],
      older: null,
    }))
  })

  it('says plainly what the sandboxes reach: the internet, never the NAS or the LAN', async () => {
    await mountApp(NetworkSection)
    const reach = (id: string) => document.querySelector(`[data-reach="${id}"]`)?.textContent ?? ''
    expect(reach('internet')).toContain(t('sandboxes.network.open'))
    expect(reach('nas')).toContain(t('sandboxes.network.closed'))
    expect(reach('lan')).toContain(t('sandboxes.network.closed'))
  })

  it('shows the refused first, then every connection, and what was lost', async () => {
    await mountApp(NetworkSection)
    const refused = list('sandbox-network-refused')
    expect(refused.querySelectorAll('[data-outcome="refused"]')).toHaveLength(2)
    expect(refused.textContent).toContain(t('sandboxes.network.reasons.host_address'))
    expect(refused.textContent).toContain(t('sandboxes.network.noSandbox', { cid: 1 }))
    expect(refused.textContent).toContain(t('sandboxes.network.suppressed', { count: 41 }, 41))
    const all = list('sandbox-network-all')
    expect(all.textContent).toContain('deb.debian.org')
    expect(all.textContent).toContain('401')
    expect(all.textContent).toContain(t('sandboxes.network.lost', { count: 12 }, 12))
    // One sandbox's made too fast: whose, and why.
    expect(all.textContent).toContain(
      t('sandboxes.network.lostTooFast', { count: 5000, who: 'web' }, 5000),
    )
    expect(called('GET', '/api/v1/sandboxes/connections').map((call) => call.query)).toContainEqual(
      {
        refused: 'true',
        limit: '50',
      },
    )
  })

  it('shows one sandbox’s connections when it is chosen', async () => {
    await mountApp(NetworkSection)
    const filter = document.querySelector<HTMLSelectElement>('#sandbox-network-filter')!
    filter.value = 'sb-web'
    filter.dispatchEvent(new Event('change'))
    await settle()
    expect(called('GET', '/api/v1/sandboxes/connections').map((call) => call.query)).toContainEqual(
      {
        sandbox: 'sb-web',
        limit: '200',
      },
    )
  })

  it('offers to allow a refused destination for its sandbox, widened if wished', async () => {
    on(
      'PUT',
      '/api/v1/sandboxes/sb-web/openings',
      sandbox('sb-web', 'web', { openings: [], openings_in_force: false }),
    )
    await mountApp(NetworkSection)
    const refused = list('sandbox-network-refused')
    const buttons = refused.querySelectorAll<HTMLButtonElement>(
      '[data-testid="sandbox-connection-allow"]',
    )
    // The NAS's own peer and lost entries offer nothing.
    expect(buttons).toHaveLength(1)
    buttons[0]!.click()
    await settle()
    const input = document.querySelector<HTMLInputElement>('#sandbox-opening-allow-input')!
    expect(input.value).toBe('192.168.1.20:445')
    input.value = '192.168.1.20'
    input.dispatchEvent(new Event('input'))
    await settle()
    document.querySelector<HTMLFormElement>('#sandbox-opening-allow')!.requestSubmit()
    await settle()
    expect(called('PUT', '/api/v1/sandboxes/sb-web/openings').map((call) => call.body)).toEqual([
      { openings: ['192.168.1.20'] },
    ])

    // The relay does not go by it yet: the dialog stays to say so, and
    // allowing it once more tells the relay again.
    expect(page()).toContain(t('sandboxes.openings.notInForce'))
    on(
      'PUT',
      '/api/v1/sandboxes/sb-web/openings',
      sandbox('sb-web', 'web', { openings: ['192.168.1.20'], openings_in_force: true }),
    )
    document.querySelector<HTMLFormElement>('#sandbox-opening-allow')!.requestSubmit()
    await settle()
    expect(called('PUT', '/api/v1/sandboxes/sb-web/openings')).toHaveLength(2)
    expect(document.querySelector('#sandbox-opening-allow')).toBeNull()
  })

  it('says when nothing was refused, in German too', async () => {
    on('GET', '/api/v1/sandboxes/connections', { entries: [], older: null })
    await mountApp(NetworkSection, { before: () => (i18n.global.locale.value = 'de') })
    expect(page()).toContain('Nichts wurde abgewiesen.')
    expect(page()).toContain('Das Internet')
  })
})
