import { focusManager } from '@tanstack/vue-query'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { Sandbox } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { formatDateTime, formatPercent } from '@/shared/lib/format'
import {
  account,
  fileShare,
  job,
  sandbox,
  sandboxCheckpoint,
  sandboxesOverview,
  sandboxPlugin,
} from '@/shared/testing/fixtures'
import {
  button,
  click,
  mountApp,
  page,
  press,
  settle,
  submit,
  type,
} from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'

import SandboxPage from './SandboxPage.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)
vi.mock('@/shared/api/live', async () => ({
  live: (await import('@/shared/test-support/live')).live,
}))

const t = (key: string, values: Record<string, unknown> | number = {}) =>
  typeof values === 'number' ? i18n.global.t(key, values) : i18n.global.t(key, values)

const STOPPED = sandbox('sb-api', 'api', { stopped_at: 1_790_000_500 })
const RUNNING = sandbox('sb-web', 'web', {
  power: 'running',
  started_at: 1_790_000_200,
  load: { cpu_percent: 12.5, memory_used_bytes: 2 * 1024 ** 3 },
})

async function mountPage(shown: Sandbox, tab = 'overview', relay = true) {
  return mountApp(SandboxPage, {
    props: {
      sandbox: shown,
      overview: sandboxesOverview([shown], { relay }),
      taken: ['other'],
      plugin: sandboxPlugin(),
      tab,
    },
  })
}

function facts(): string {
  return document.querySelector('[data-testid="sandbox-facts"]')?.textContent ?? ''
}

function input(id: string): HTMLInputElement {
  return document.querySelector<HTMLInputElement>(`#${id}`)!
}

/** Opens a reka menu the way a pointer does, and picks `item`. */
async function menu(label: string, item: string): Promise<void> {
  const trigger = document.querySelector(`button[aria-label="${label}"]`)!
  for (const kind of ['pointerdown', 'pointerup', 'click'])
    trigger.dispatchEvent(new MouseEvent(kind, { bubbles: true, button: 0 }))
  await settle()
  const entry = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((element) =>
    element.textContent?.includes(item),
  )
  if (!entry) throw new Error(`no menu item ${item}`)
  entry.click()
  await settle()
}

async function confirmAlert(label: string): Promise<void> {
  const buttons = [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')]
  buttons.find((candidate) => candidate.textContent?.trim() === label)!.click()
  await settle()
}

beforeEach(() => {
  reset()
  on('GET', '/api/v1/files/shares', [fileShare(3, 'projects'), fileShare(4, 'media')])
  on('GET', '/api/v1/accounts', [account(1, 'alice'), account(2, 'bob')])
})

describe('a sandbox’s page', () => {
  it('says how a stopped sandbox is set up, and since when it is stopped', async () => {
    await mountPage(STOPPED)
    expect(page()).toContain(
      t('sandboxes.page.since', { at: formatDateTime(1_790_000_500 * 1000) }),
    )
    expect(document.querySelector('[data-testid="sandbox-page-state"]')?.textContent).toContain(
      t('sandboxes.power.stopped'),
    )
    const listed = facts()
    for (const text of [
      t('sandboxes.agents.claude-code'),
      'alice',
      'projects/api/src',
      t('sandboxes.folder.readWrite'),
      t('sandboxes.vcpus', 2),
      '4 GiB',
      '32 GiB',
      '8 GiB',
      'base-1',
      t('sandboxes.page.no'),
      formatDateTime(1_790_000_000 * 1000),
    ])
      expect(listed, text).toContain(text)
    expect(document.querySelector('[data-testid="sandbox-page-load"]')).toBeNull()
    expect(button(new RegExp(t('sandboxes.terminal'))).disabled).toBe(true)
  })

  it('shows what a running one uses, and no folder where it has none', async () => {
    await mountPage({ ...RUNNING, folder: null, share: null, autostart: true })
    const load = document.querySelector('[data-testid="sandbox-page-load"]')?.textContent ?? ''
    expect(load).toContain(formatPercent(12.5))
    expect(load).toContain(t('sandboxes.load.memoryValue', { used: '2 GiB', total: '4 GiB' }))
    expect(facts()).toContain(t('sandboxes.folder.none'))
    expect(facts()).toContain(t('sandboxes.page.yes'))
    expect(page()).toContain(t('sandboxes.page.since', { at: formatDateTime(1_790_000_200_000) }))
  })

  it('shows the serial log of one whose system did not come up', async () => {
    on('GET', '/api/v1/sandboxes/sb-web/serial-log', {
      text: '[  OK  ] Reached target Basic System.',
    })
    await mountPage({ ...RUNNING, problem: 'no ready signal within 180 s' })
    const log = document.querySelector('[data-testid="sandbox-serial-log"]')?.textContent ?? ''
    expect(log).toContain(t('sandboxes.page.problem'))
    expect(log).toContain('no ready signal within 180 s')
    expect(log).toContain('Reached target Basic System.')
    expect(called('GET', '/api/v1/sandboxes/sb-web/serial-log')).toHaveLength(1)
  })

  it('says when the serial console wrote nothing, or could not be read', async () => {
    on('GET', '/api/v1/sandboxes/sb-web/serial-log', { text: '' })
    const first = await mountPage({ ...RUNNING, problem: 'x' })
    expect(page()).toContain(t('sandboxes.page.serialEmpty'))
    first.wrapper.unmount()
    reset()
    on('GET', '/api/v1/sandboxes/sb-web/serial-log', problem(404, 'not_found'))
    await mountPage({ ...RUNNING, problem: 'x' })
    expect(page()).toContain(t('errors.not_found'))
  })

  it('asks for no serial log while all is well', async () => {
    await mountPage(RUNNING)
    expect(document.querySelector('[data-testid="sandbox-serial-log"]')).toBeNull()
    expect(called('GET', '/api/v1/sandboxes/sb-web/serial-log')).toHaveLength(0)
  })

  it('starts, stops, restarts and stops at once from its header', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/start', job(51, 'sandboxes.start'))
    on('POST', '/api/v1/sandboxes/sb-web/stop', job(52, 'sandboxes.stop'))
    on('POST', '/api/v1/sandboxes/sb-web/restart', job(53, 'sandboxes.restart'))
    const stopped = await mountPage(STOPPED)
    await click(new RegExp(t('sandboxes.start')))
    expect(called('POST', '/api/v1/sandboxes/sb-api/start')).toHaveLength(1)
    stopped.wrapper.unmount()

    const { wrapper } = await mountPage(RUNNING)
    await click(t('sandboxes.stop'))
    expect(called('POST', '/api/v1/sandboxes/sb-web/stop')[0]?.body).toEqual({ force: false })
    await menu(t('sandboxes.stopMenu', { name: 'web' }), t('sandboxes.restart'))
    expect(called('POST', '/api/v1/sandboxes/sb-web/restart')).toHaveLength(1)
    await menu(t('sandboxes.stopMenu', { name: 'web' }), t('sandboxes.stopNow'))
    await confirmAlert(t('sandboxes.stopNow'))
    expect(called('POST', '/api/v1/sandboxes/sb-web/stop')[1]?.body).toEqual({ force: true })
    await click(new RegExp(t('sandboxes.terminal')))
    expect(wrapper.emitted('terminal')).toHaveLength(1)
    await press(t('sandboxes.page.back'))
    expect(wrapper.emitted('back')).toHaveLength(1)
    wrapper.unmount()

    // Its start waits for its guest: it may be stopped, nothing else.
    await mountPage({ ...RUNNING, busy: 'booting' })
    expect(page()).toContain(t('sandboxes.busy.booting'))
    expect(button(new RegExp(t('sandboxes.terminal'))).disabled).toBe(true)
    await click(t('sandboxes.stop'))
    expect(called('POST', '/api/v1/sandboxes/sb-web/stop')[2]?.body).toEqual({ force: false })
  })

  it('says why a start was refused, and that nothing starts without the relay', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/start', problem(409, 'sandbox_relay_absent'))
    const first = await mountPage(STOPPED)
    await click(new RegExp(t('sandboxes.start')))
    expect(document.querySelector('[data-testid="sandbox-page-failure"]')?.textContent).toContain(
      t('errors.sandbox_relay_absent'),
    )
    first.wrapper.unmount()
    await mountPage(STOPPED, 'overview', false)
    expect(page()).toContain(t('sandboxes.relayAbsent'))
    expect(button(new RegExp(t('sandboxes.start'))).disabled).toBe(true)
  })

  it('changes a stopped sandbox’s settings, its folder and resources among them', async () => {
    on('PUT', '/api/v1/sandboxes/sb-api', STOPPED)
    await mountPage(STOPPED, 'settings')
    const save = button(t('sandboxes.page.save'))
    expect(save.disabled).toBe(true)
    expect(input('sandbox-settings-name').value).toBe('api')
    expect(input('sandbox-settings-folder').value).toBe('projects/api/src')
    // The folder is slow for many small files: the page says so, quietly.
    expect(page()).toContain(t('sandboxes.form.folderSpeed'))
    // The account it works for is chosen among the accounts; none is "yours".
    expect(
      [...input('sandbox-settings-account').querySelectorAll('option')].map((o) => o.value),
    ).toEqual(['alice', 'bob'])
    await type('#sandbox-settings-name', 'api-2')
    await type('#sandbox-settings-account', 'bob')
    document
      .querySelector<HTMLInputElement>('input[name="sandbox-settings-mode"][value="read_only"]')!
      .click()
    await settle()
    await type('#sandbox-settings-folder', 'media/api')
    await type('#sandbox-settings-memory', '8')
    await type('#sandbox-settings-home', '20')
    expect(save.disabled).toBe(false)
    await submit('#sandbox-settings')
    expect(called('PUT', '/api/v1/sandboxes/sb-api')[0]?.body).toEqual({
      name: 'api-2',
      agent: 'claude-code',
      account: 'bob',
      folder: { share_id: 4, path: 'api', read_only: true },
      resources: { vcpus: 2, memory_mib: 8192, system_gib: 32, home_gib: 20 },
      autostart: false,
      keys: { anthropic: null, openai: null },
      run_at_start: null,
      checkpoints_keep: 10,
    })
    expect(page()).toContain(t('sandboxes.page.saved'))
  })

  it('lets its disks only grow, and its name be no other’s', async () => {
    await mountPage(STOPPED, 'settings')
    await type('#sandbox-settings-system', '16')
    expect(page()).toContain(t('sandboxes.form.invalid.disk', { min: 32 }))
    await type('#sandbox-settings-system', '32')
    await type('#sandbox-settings-name', 'other')
    expect(page()).toContain(t('sandboxes.form.invalid.nameTaken'))
    expect(button(t('sandboxes.page.save')).disabled).toBe(true)
  })

  it('keeps the folder and resources of a running one, but changes its name', async () => {
    on('PUT', '/api/v1/sandboxes/sb-web', RUNNING)
    await mountPage(RUNNING, 'settings')
    expect(document.querySelector('[data-testid="sandbox-settings-running"]')).not.toBeNull()
    expect(input('sandbox-settings-folder').disabled).toBe(true)
    expect(input('sandbox-settings-vcpus').disabled).toBe(true)
    expect(input('sandbox-settings-name').disabled).toBe(false)
    await type('#sandbox-settings-name', 'web-2')
    document.querySelector<HTMLButtonElement>('#sandbox-settings-autostart')!.click()
    await settle()
    await submit('#sandbox-settings')
    expect(called('PUT', '/api/v1/sandboxes/sb-web')[0]?.body).toMatchObject({
      name: 'web-2',
      autostart: true,
      folder: { share_id: 3, path: 'web/src', read_only: false },
      resources: RUNNING.resources,
    })
  })

  it('says why a change was refused', async () => {
    on('PUT', '/api/v1/sandboxes/sb-api', problem(409, 'name_taken'))
    await mountPage(STOPPED, 'settings')
    await type('#sandbox-settings-name', 'api-2')
    await submit('#sandbox-settings')
    expect(page()).toContain(t('errors.name_taken'))
    expect(page()).not.toContain(t('sandboxes.page.saved'))
  })

  it('resets a stopped one’s system once confirmed, and never a running one’s', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/reset', job(54, 'sandboxes.reset'))
    const stopped = await mountPage(STOPPED, 'settings')
    await click(t('sandboxes.reset'))
    expect(page()).toContain(t('sandboxes.resetDialog.title', { name: 'api' }))
    await confirmAlert(t('sandboxes.reset'))
    expect(called('POST', '/api/v1/sandboxes/sb-api/reset')).toHaveLength(1)
    stopped.wrapper.unmount()

    await mountPage(RUNNING, 'settings')
    expect(button(t('sandboxes.reset')).disabled).toBe(true)
  })

  it('removes it once its name is typed again, and says so', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/delete', job(55, 'sandboxes.remove'))
    const { wrapper } = await mountPage(STOPPED, 'settings')
    await click(t('sandboxes.remove'))
    await type('#sandbox-remove-confirm', 'api')
    await submit('#sandbox-remove')
    expect(called('POST', '/api/v1/sandboxes/sb-api/delete')[0]?.body).toEqual({
      confirm: 'api',
      pool_gone: false,
    })
    expect(wrapper.emitted('removed')).toHaveLength(1)
  })

  it('asks whether the pool is gone for good before it goes without its disks', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/delete', problem(409, 'sandbox_storage_missing', 'tank'))
    await mountPage(STOPPED, 'settings')
    await click(t('sandboxes.remove'))
    expect(page()).not.toContain(t('sandboxes.removeDialog.poolGone'))
    await type('#sandbox-remove-confirm', 'api')
    await submit('#sandbox-remove')
    expect(page()).toContain(t('sandboxes.removeDialog.poolGone'))
    on('POST', '/api/v1/sandboxes/sb-api/delete', job(55, 'sandboxes.remove'))
    document.querySelector<HTMLInputElement>('#sandbox-remove input[type="checkbox"]')!.click()
    await submit('#sandbox-remove')
    expect(called('POST', '/api/v1/sandboxes/sb-api/delete').at(-1)?.body).toEqual({
      confirm: 'api',
      pool_gone: true,
    })
  })

  it('switches between its overview and its settings', async () => {
    const { wrapper } = await mountPage(STOPPED)
    await click(t('sandboxes.page.tabs.settings'))
    expect(wrapper.emitted('update:tab')?.at(-1)).toEqual(['settings'])
  })

  it('keeps what was typed in its settings while another tab is looked at', async () => {
    const { wrapper } = await mountPage(STOPPED, 'settings')
    await type('#sandbox-settings-keep', '25')
    await wrapper.setProps({ tab: 'overview' })
    await settle()
    await wrapper.setProps({ tab: 'settings' })
    await settle()
    expect(input('sandbox-settings-keep').value).toBe('25')
  })

  it('keeps as many checkpoints as its settings say', async () => {
    on('PUT', '/api/v1/sandboxes/sb-api', STOPPED)
    await mountPage(STOPPED, 'settings')
    expect(input('sandbox-settings-keep').value).toBe('10')
    await type('#sandbox-settings-keep', '0')
    expect(page()).toContain(t('sandboxes.form.invalid.keep', { max: 100 }))
    expect(button(t('sandboxes.page.save')).disabled).toBe(true)
    await type('#sandbox-settings-keep', '25')
    await submit('#sandbox-settings')
    expect(called('PUT', '/api/v1/sandboxes/sb-api')[0]?.body).toMatchObject({
      checkpoints_keep: 25,
    })
  })

  it('says a sandbox whose disks are gone after a restore can only be removed', async () => {
    await mountPage({
      ...STOPPED,
      power: 'missing',
      missing: { reason: 'disks', detail: 'sb-api-home' },
    })
    const notice = document.querySelector('[data-testid="sandbox-missing"]')
    expect(notice?.textContent).toContain(t('sandboxes.missing.disks'))
    expect(button(new RegExp(t('sandboxes.start'))).disabled).toBe(true)
  })
})

describe('a sandbox’s checkpoints', () => {
  const HAND = sandboxCheckpoint('zdl-2026-12-07_10.00.02', {
    why: 'hand',
    taken_at: 1_790_000_400,
  })
  const START = sandboxCheckpoint('zdl-2026-12-07_10.00.01')
  const listed = (extra: Record<string, unknown> = {}) => ({
    checkpoints: [HAND, START],
    keep: 10,
    share: 'projects',
    folder: 'api/src',
    at_start: true,
    ...extra,
  })
  const changes = (label: string) => `/api/v1/sandboxes/sb-api/checkpoints/${label}/changes`

  beforeEach(() => {
    on('GET', '/api/v1/sandboxes/sb-api/checkpoints', listed())
    on('GET', '/api/v1/sandboxes/sb-web/checkpoints', listed())
    on('GET', changes(HAND.label), { changes: [], total: 0, more: false })
    on('GET', changes(START.label), {
      changes: [
        { kind: 'changed', path: 'index.html', to: null, folder: false },
        { kind: 'renamed', path: 'a.txt', to: 'b.txt', folder: false },
      ],
      total: 3,
      more: true,
    })
  })

  it('lists them with when, why and how much changed since, counted one after another', async () => {
    await mountPage(STOPPED, 'checkpoints')
    await settle()
    const rows = [...document.querySelectorAll('[data-checkpoint]')]
    expect(rows.map((row) => row.getAttribute('data-checkpoint'))).toEqual([
      HAND.label,
      START.label,
    ])
    expect(rows[0]?.textContent).toContain(formatDateTime(1_790_000_400_000))
    expect(rows[0]?.textContent).toContain(t('sandboxes.checkpoints.why.hand'))
    expect(rows[1]?.textContent).toContain(t('sandboxes.checkpoints.why.start'))
    expect(rows[0]?.textContent).toContain(t('sandboxes.checkpoints.unchanged'))
    expect(rows[1]?.textContent).toContain(t('sandboxes.checkpoints.changed', 3))
    expect(page()).toContain('projects/api/src')
    expect(page()).toContain(t('sandboxes.checkpoints.description', { keep: 10 }))
    // Counted, not listed: each with a limit of none.
    expect(called('GET', changes(START.label))[0]?.query).toEqual({ limit: '0' })
  })

  it('takes one by hand, running too', async () => {
    on('POST', '/api/v1/sandboxes/sb-web/checkpoints', HAND)
    await mountPage(RUNNING, 'checkpoints')
    await click(new RegExp(t('sandboxes.checkpoints.now')))
    expect(called('POST', '/api/v1/sandboxes/sb-web/checkpoints')).toHaveLength(1)
  })

  it('counts each once: neither a checkpoint taken nor the window’s focus counts them again', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/checkpoints', HAND)
    await mountPage(STOPPED, 'checkpoints')
    await settle()
    const counted = () =>
      called('GET', changes(HAND.label)).length + called('GET', changes(START.label)).length
    expect(counted()).toBe(2)
    await click(new RegExp(t('sandboxes.checkpoints.now')))
    await settle()
    expect(called('GET', '/api/v1/sandboxes/sb-api/checkpoints').length).toBeGreaterThan(1)
    expect(counted()).toBe(2)
    // Long after, the window gets the focus back: still not asked again.
    const later = Date.now() + 10 * 60_000
    const now = vi.spyOn(Date, 'now').mockReturnValue(later)
    try {
      focusManager.setFocused(false)
      focusManager.setFocused(true)
      await settle()
      expect(counted()).toBe(2)
    } finally {
      focusManager.setFocused(undefined)
      now.mockRestore()
    }
  })

  it('shows what changed since one', async () => {
    await mountPage(STOPPED, 'checkpoints')
    await settle()
    const row = document.querySelector(`[data-checkpoint="${START.label}"]`)!
    ;[...row.querySelectorAll('button')]
      .find((candidate) => candidate.textContent?.includes(t('sandboxes.checkpoints.changes')))!
      .click()
    await settle()
    const list = document.querySelector('[data-testid="checkpoint-changes"]')?.textContent ?? ''
    expect(list).toContain('index.html')
    expect(list).toContain('a.txt → b.txt')
    expect(page()).toContain(t('sandboxes.checkpoints.more', { shown: 2, total: 3 }))
  })

  it('undoes its folder to one once stopped and its name is typed again', async () => {
    on(
      'POST',
      `/api/v1/sandboxes/sb-api/checkpoints/${START.label}/undo`,
      job(61, 'sandboxes.undo'),
    )
    await mountPage(STOPPED, 'checkpoints')
    await settle()
    const row = document.querySelector(`[data-checkpoint="${START.label}"]`)!
    ;[...row.querySelectorAll('button')]
      .find((candidate) => candidate.textContent?.includes(t('sandboxes.checkpoints.undo')))!
      .click()
    await settle()
    expect(page()).toContain(t('sandboxes.undoDialog.description'))
    await type('#sandbox-undo-confirm', 'api')
    await submit('#sandbox-undo')
    expect(
      called('POST', `/api/v1/sandboxes/sb-api/checkpoints/${START.label}/undo`)[0]?.body,
    ).toEqual({ confirm: 'api' })
  })

  it('undoes nothing while it runs, and says a sandbox without a folder has none', async () => {
    const running = await mountPage(RUNNING, 'checkpoints')
    await settle()
    const undo = [
      ...document.querySelectorAll<HTMLButtonElement>('[data-checkpoint] button'),
    ].filter((candidate) => candidate.textContent?.includes(t('sandboxes.checkpoints.undo')))
    expect(undo.length).toBe(2)
    expect(undo.every((candidate) => candidate.disabled)).toBe(true)
    expect(page()).toContain(t('sandboxes.checkpoints.stopFirst'))
    running.wrapper.unmount()
    await mountPage({ ...STOPPED, folder: null, share: null }, 'checkpoints')
    expect(page()).toContain(t('sandboxes.checkpoints.noFolder'))
  })
})

describe('a sandbox’s agent, keys and network', () => {
  const KEYS = [
    {
      id: 1,
      name: 'Team',
      kind: 'anthropic_api_key' as const,
      provider: 'anthropic' as const,
      used_by: [],
      created_at: 1_790_000_000,
      replaced_at: 1_790_000_000,
    },
    {
      id: 2,
      name: 'Codex',
      kind: 'openai_api_key' as const,
      provider: 'openai' as const,
      used_by: [],
      created_at: 1_790_000_000,
      replaced_at: 1_790_000_000,
    },
  ]

  beforeEach(() => on('GET', '/api/v1/sandboxes/keys', KEYS))

  function agentCard(): string {
    return document.querySelector('[data-testid="sandbox-agent"]')?.textContent ?? ''
  }

  it('starts its agent in its tmux session and says a login inside puts a token on its disk', async () => {
    const { wrapper } = await mountPage({
      ...RUNNING,
      agent_status: { state: 'installed', detail: '2.1.400 (Claude Code)' },
    })
    expect(agentCard()).toContain(t('sandboxes.agentState.installed'))
    // Its version as the sandbox reports it, not as zendiloOS's own words.
    expect(document.querySelector('[data-testid="sandbox-agent-version"]')?.textContent).toBe(
      t('sandboxes.page.reported', { detail: '2.1.400 (Claude Code)' }),
    )
    // Installed, it can be installed again over itself (a repair).
    expect(document.querySelector('[data-testid="sandbox-agent-again"]')?.textContent?.trim()).toBe(
      t('sandboxes.page.installAgain'),
    )
    expect(agentCard()).toContain(t('sandboxes.page.loginNote'))
    document.querySelector<HTMLButtonElement>('[data-testid="sandbox-agent-start"]')!.click()
    await settle()
    expect(wrapper.emitted('terminal')?.at(-1)).toEqual(['agent'])
    document.querySelector<HTMLButtonElement>('[data-testid="sandbox-agent-watch"]')!.click()
    await settle()
    expect(wrapper.emitted('terminal')?.at(-1)).toEqual(['install'])
  })

  it('says why its installer failed and asks for it again', async () => {
    on('POST', '/api/v1/sandboxes/sb-web/agent/install', null)
    await mountPage({
      ...RUNNING,
      agent: 'codex',
      agent_status: { state: 'failed', detail: 'npm error network ETIMEDOUT' },
    })
    expect(document.querySelector('[data-testid="sandbox-agent-failure"]')?.textContent).toContain(
      t('sandboxes.page.installFailed', { detail: 'npm error network ETIMEDOUT' }),
    )
    document.querySelector<HTMLButtonElement>('[data-testid="sandbox-agent-again"]')!.click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/sb-web/agent/install')).toHaveLength(1)
  })

  it('has no agent card for a shell, and cannot start an agent while stopped', async () => {
    const shell = await mountPage({ ...STOPPED, agent: 'shell' })
    expect(document.querySelector('[data-testid="sandbox-agent"]')).toBeNull()
    shell.wrapper.unmount()
    await mountPage(STOPPED)
    expect(
      document.querySelector<HTMLButtonElement>('[data-testid="sandbox-agent-start"]')!.disabled,
    ).toBe(true)
    expect(agentCard()).toContain(t('sandboxes.page.agentHint'))
  })

  it('names its keys and its command run at start', async () => {
    await mountPage({
      ...STOPPED,
      keys: {
        anthropic: { id: 1, name: 'Team', kind: 'anthropic_api_key', provider: 'anthropic' },
      },
      run_at_start: 'claude -p "go on"',
    })
    const listed = facts()
    expect(listed).toContain(`Team · ${t('sandboxes.keys.kinds.anthropic_api_key')}`)
    expect(listed).toContain(t('sandboxes.page.noKey'))
    expect(listed).toContain('claude -p "go on"')
  })

  it('gives a running one another key, its provider’s only, and a command run at start', async () => {
    on('PUT', '/api/v1/sandboxes/sb-web', RUNNING)
    await mountPage(RUNNING, 'settings')
    const anthropic = document.querySelector<HTMLSelectElement>('#sandbox-settings-key-anthropic')!
    const options = [...anthropic.options].map((option) => option.textContent?.trim())
    expect(options).toEqual([
      t('sandboxes.form.noKey'),
      `Team · ${t('sandboxes.keys.kinds.anthropic_api_key')}`,
    ])
    anthropic.value = '1'
    anthropic.dispatchEvent(new Event('change'))
    await settle()
    await type('#sandbox-settings-run-at-start', 'claude -p "go on"')
    await submit('#sandbox-settings')
    expect(called('PUT', '/api/v1/sandboxes/sb-web')[0]?.body).toMatchObject({
      keys: { anthropic: 1, openai: null },
      run_at_start: 'claude -p "go on"',
    })
  })

  it('shows its connections, refused ones marked', async () => {
    on('GET', '/api/v1/sandboxes/connections', {
      entries: [
        {
          id: 2,
          at_ms: 1_790_000_000_000,
          sandbox: 'sb-web',
          sandbox_name: 'web',
          cid: 1000,
          service: 'tcp',
          duration_ms: 3,
          destination: '192.168.1.20:445',
          name: null,
          status: null,
          up: 0,
          down: 0,
          outcome: 'refused',
          reason: 'host_address',
          count: 0,
        },
      ],
      older: null,
    })
    await mountPage(RUNNING, 'network')
    expect(page()).toContain(t('sandboxes.network.summary'))
    const list = document.querySelector('[data-testid="sandbox-page-connections"]')!
    expect(list.querySelector('[data-outcome="refused"]')?.textContent).toContain(
      '192.168.1.20:445',
    )
    expect(called('GET', '/api/v1/sandboxes/connections')[0]?.query).toEqual({
      sandbox: 'sb-web',
      limit: '100',
    })
  })
})
