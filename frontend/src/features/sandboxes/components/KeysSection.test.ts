import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { SandboxKey } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { button, mountApp, page, settle, submit, type } from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'

import KeysSection from './KeysSection.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)

function key(id: number, name: string, extra: Partial<SandboxKey> = {}): SandboxKey {
  return {
    id,
    name,
    kind: 'anthropic_api_key',
    provider: 'anthropic',
    used_by: [],
    created_at: 1_790_000_000,
    replaced_at: 1_790_000_000,
    ...extra,
  }
}

const TEAM = key(1, 'Team', { used_by: ['website', 'api'] })
const CODEX = key(2, 'Codex', { kind: 'openai_api_key', provider: 'openai' })

function row(name: string): HTMLElement {
  return document.querySelector<HTMLElement>(`[data-key="${name}"]`)!
}

async function openDialog(label: string): Promise<void> {
  document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!.click()
  await settle()
}

describe('the keys', () => {
  beforeEach(() => {
    reset()
    i18n.global.locale.value = 'en'
    on('GET', '/api/v1/sandboxes/keys', [CODEX, TEAM])
  })

  it('lists each with its kind and the sandboxes that use it, its secret only as set', async () => {
    await mountApp(KeysSection)
    expect(row('Team').textContent).toContain(t('sandboxes.keys.kinds.anthropic_api_key'))
    expect(row('Team').textContent).toContain('website, api')
    expect(row('Team').textContent).toContain(t('sandboxes.keys.set'))
    expect(row('Codex').textContent).toContain(t('sandboxes.keys.unused'))
    expect(page()).toContain(t('sandboxes.keys.howTheyGo'))
  })

  it('says when there is none', async () => {
    on('GET', '/api/v1/sandboxes/keys', [])
    await mountApp(KeysSection)
    expect(document.querySelector('[data-testid="sandbox-keys-empty"]')).not.toBeNull()
  })

  it('adds a key: its secret typed once into a password field and sent, never shown', async () => {
    on('POST', '/api/v1/sandboxes/keys', key(3, 'Max', { kind: 'claude_token' }))
    await mountApp(KeysSection)
    document.querySelector<HTMLButtonElement>('[data-testid="sandbox-key-add"]')!.click()
    await settle()
    const secret = document.querySelector<HTMLInputElement>('#sandbox-key-secret')!
    expect(secret.type).toBe('password')
    expect(button(t('sandboxes.keys.add')).disabled).toBe(false)
    await type('#sandbox-key-name', 'Max')
    const kind = document.querySelector<HTMLSelectElement>('#sandbox-key-kind')!
    kind.value = 'claude_token'
    kind.dispatchEvent(new Event('change'))
    await settle()
    expect(page()).toContain(t('sandboxes.keys.kindHints.claude_token'))
    await type('#sandbox-key-secret', 'sk with space')
    expect(page()).toContain(t('sandboxes.keys.invalidSecret'))
    await type('#sandbox-key-secret', '  sk-ant-oat01-SECRET  ')
    await submit('#sandbox-key')
    expect(called('POST', '/api/v1/sandboxes/keys')[0]?.body).toEqual({
      name: 'Max',
      kind: 'claude_token',
      secret: 'sk-ant-oat01-SECRET',
    })
    expect(page()).not.toContain('sk-ant-oat01-SECRET')
  })

  it('renames a key and replaces its secret only when a new one is typed', async () => {
    on('PUT', '/api/v1/sandboxes/keys/1', TEAM)
    await mountApp(KeysSection)
    await openDialog(t('sandboxes.keys.replace', { name: 'Team' }))
    expect(document.querySelector<HTMLSelectElement>('#sandbox-key-kind')!.disabled).toBe(true)
    expect(button(t('sandboxes.keys.save')).disabled).toBe(true)
    await type('#sandbox-key-name', 'Claude')
    await submit('#sandbox-key')
    expect(called('PUT', '/api/v1/sandboxes/keys/1')[0]?.body).toEqual({ name: 'Claude' })
    await openDialog(t('sandboxes.keys.replace', { name: 'Team' }))
    await type('#sandbox-key-secret', 'sk-ant-api03-NEW')
    await submit('#sandbox-key')
    expect(called('PUT', '/api/v1/sandboxes/keys/1')[1]?.body).toEqual({
      name: 'Team',
      secret: 'sk-ant-api03-NEW',
    })
  })

  it('removes a key no sandbox uses, and says which use one that stays', async () => {
    on('POST', '/api/v1/sandboxes/keys/2/delete', null)
    on(
      'POST',
      '/api/v1/sandboxes/keys/1/delete',
      problem(409, 'key_used_by_sandboxes', 'website, api'),
    )
    await mountApp(KeysSection)
    await openDialog(t('sandboxes.keys.remove', { name: 'Team' }))
    expect(page()).toContain(t('sandboxes.keys.inUse', { names: 'website, api' }))
    button(t('sandboxes.keys.removeConfirm')).click()
    await settle()
    expect(document.querySelector('[data-testid="sandbox-keys-failure"]')?.textContent).toContain(
      '(website, api)',
    )
    await openDialog(t('sandboxes.keys.remove', { name: 'Codex' }))
    expect(page()).toContain(t('sandboxes.keys.removeDescription'))
    button(t('sandboxes.keys.removeConfirm')).click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/keys/2/delete')).toHaveLength(1)
  })

  it('speaks German', async () => {
    await mountApp(KeysSection, { before: () => (i18n.global.locale.value = 'de') })
    expect(page()).toContain('Anthropic-API-Schlüssel')
    expect(page()).toContain('Gesetzt')
  })
})
