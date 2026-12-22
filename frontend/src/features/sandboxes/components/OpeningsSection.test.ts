import { beforeEach, describe, expect, it, vi } from 'vitest'

import { i18n } from '@/shared/i18n'
import { sandbox } from '@/shared/testing/fixtures'
import { mountApp, page, settle } from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'

import OpeningsSection from './OpeningsSection.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)

async function type(text: string): Promise<void> {
  const input = document.querySelector<HTMLInputElement>('#sandbox-opening')!
  input.value = text
  input.dispatchEvent(new Event('input'))
  await settle()
}

function submit(): HTMLButtonElement {
  return document.querySelector<HTMLButtonElement>(
    '[data-testid="sandbox-openings"] button[type="submit"]',
  )!
}

describe('what a sandbox is allowed in the local network', () => {
  beforeEach(() => {
    reset()
    i18n.global.locale.value = 'en'
  })

  it('says when nothing is allowed, and adds what is typed at once', async () => {
    on(
      'PUT',
      '/api/v1/sandboxes/sb-web/openings',
      sandbox('sb-web', 'web', { openings: ['192.168.1.20'], openings_in_force: true }),
    )
    await mountApp(OpeningsSection, { props: { sandbox: sandbox('sb-web', 'web') } })
    expect(page()).toContain(t('sandboxes.openings.none'))
    expect(page()).toContain(t('sandboxes.openings.live'))
    await type(' 192.168.1.20 ')
    submit().click()
    await settle()
    expect(called('PUT', '/api/v1/sandboxes/sb-web/openings').map((call) => call.body)).toEqual([
      { openings: ['192.168.1.20'] },
    ])
    expect(document.querySelector('[data-testid="sandbox-openings-waiting"]')).toBeNull()
  })

  it('says so when the relay still goes by what was allowed before', async () => {
    on(
      'PUT',
      '/api/v1/sandboxes/sb-web/openings',
      sandbox('sb-web', 'web', { openings_in_force: false }),
    )
    const openings = ['192.168.1.20']
    const { wrapper } = await mountApp(OpeningsSection, {
      props: { sandbox: sandbox('sb-web', 'web', { openings }) },
    })
    document
      .querySelector<HTMLButtonElement>(
        `[aria-label="${t('sandboxes.openings.remove', { opening: '192.168.1.20' })}"]`,
      )!
      .click()
    await settle()
    await wrapper.setProps({ sandbox: sandbox('sb-web', 'web', { openings_in_force: false }) })
    expect(page()).toContain(t('sandboxes.openings.notInForce'))
    expect(page()).not.toContain(t('sandboxes.openings.live'))
  })

  it('lists what is allowed and takes one away', async () => {
    on('PUT', '/api/v1/sandboxes/sb-web/openings', sandbox('sb-web', 'web'))
    const openings = ['192.168.1.0/24', '10.20.30.79:5432']
    await mountApp(OpeningsSection, { props: { sandbox: sandbox('sb-web', 'web', { openings }) } })
    expect(document.querySelectorAll('[data-opening]')).toHaveLength(2)
    document
      .querySelector<HTMLButtonElement>(
        `[aria-label="${t('sandboxes.openings.remove', { opening: '192.168.1.0/24' })}"]`,
      )!
      .click()
    await settle()
    expect(called('PUT', '/api/v1/sandboxes/sb-web/openings').map((call) => call.body)).toEqual([
      { openings: ['10.20.30.79:5432'] },
    ])
  })

  it('says why what is typed cannot be allowed before it is sent', async () => {
    await mountApp(OpeningsSection, {
      props: { sandbox: sandbox('sb-web', 'web', { openings: ['192.168.1.20'] }) },
    })
    for (const [text, why] of [
      ['127.0.0.1:5432', 'invalid'],
      ['nas.local', 'invalid'],
      ['10.0.0.0/7', 'invalid'],
      ['192.168.1.20', 'duplicate'],
    ] as const) {
      await type(text)
      expect(page()).toContain(t(`sandboxes.openings.${why}`))
      expect(submit().disabled).toBe(true)
    }
    await type('192.168.1.21:22')
    expect(document.querySelector('[data-testid="sandbox-opening-problem"]')).toBeNull()
    expect(submit().disabled).toBe(false)
    expect(called('PUT', '/api/v1/sandboxes/sb-web/openings')).toHaveLength(0)
  })

  it('shows what the server refused, in German too', async () => {
    on('PUT', '/api/v1/sandboxes/sb-web/openings', problem(422, 'invalid_input', 'nope'))
    await mountApp(OpeningsSection, {
      props: { sandbox: sandbox('sb-web', 'web') },
      before: () => (i18n.global.locale.value = 'de'),
    })
    expect(page()).toContain('Nichts freigegeben: nur das Internet.')
    await type('192.168.1.20')
    submit().click()
    await settle()
    expect(document.querySelector('[data-testid="sandbox-openings-error"]')).not.toBeNull()
  })
})
