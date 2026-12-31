import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'

import { i18n } from '@/shared/i18n'
import { useJobsStore } from '@/shared/jobs/store'
import { formatBytes, formatPercent } from '@/shared/lib/format'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { job, sandbox, sandboxesOverview, sandboxPlugin } from '@/shared/testing/fixtures'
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

import SandboxesApp from './SandboxesApp.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)
vi.mock('@/shared/api/live', async () => ({
  live: (await import('@/shared/test-support/live')).live,
}))

const t = (key: string, values: Record<string, unknown> | number = {}) =>
  typeof values === 'number' ? i18n.global.t(key, values) : i18n.global.t(key, values)

const GIB = 1024 ** 3
const WEB = sandbox('sb-web', 'web', {
  power: 'running',
  autostart: true,
  started_at: 1_790_000_200,
  load: { cpu_percent: 37.5, memory_used_bytes: 1 * GIB },
})
const API = sandbox('sb-api', 'api', {
  agent: 'shell',
  folder: { share_id: 3, path: 'api', read_only: true },
})
const NOTES = sandbox('sb-notes', 'notes', { agent: 'codex', folder: null, share: null })

const openApp = vi.fn()
const section = ref<string | undefined>(undefined)

async function mountSandboxes() {
  return mountApp(SandboxesApp, {
    global: {
      provide: {
        [WINDOW_SECTION as symbol]: {
          section,
          navigate: (next: string) => (section.value = next),
          openApp,
        },
      },
    },
  })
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

function card(id: string): string {
  return document.querySelector(`[data-sandbox="${id}"]`)?.textContent ?? ''
}

function within(id: string, text: string): HTMLButtonElement {
  const found = [
    ...document.querySelectorAll<HTMLButtonElement>(`[data-sandbox="${id}"] button`),
  ].find((candidate) => candidate.textContent?.trim() === text)
  if (!found) throw new Error(`no button ${text} on ${id}`)
  return found
}

beforeEach(() => {
  reset()
  openApp.mockClear()
  section.value = undefined
  on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin())
  on('GET', '/api/v1/sandboxes', sandboxesOverview([WEB, API, NOTES]))
  on('GET', '/api/v1/files/shares', [])
  on('GET', '/api/v1/accounts', [])
})

describe('the Sandboxes app', () => {
  it('points to the App Center until the plugin is installed', async () => {
    on(
      'GET',
      '/api/v1/sandboxes/plugin',
      sandboxPlugin({ installed: false, storage: null, ready: false }),
    )
    await mountSandboxes()
    expect(page()).toContain(t('sandboxes.notReady'))
    expect(called('GET', '/api/v1/sandboxes')).toHaveLength(0)
    expect(document.querySelector('nav')).toBeNull()
    await click(t('sandboxes.toAppCenter'))
    expect(openApp).toHaveBeenCalledWith('apps', 'sandboxes')
  })

  it('points to its page in the control panel until its storage is set up', async () => {
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin({ storage: null, ready: false }))
    await mountSandboxes()
    expect(page()).toContain(t('sandboxes.notSetUp'))
    await click(t('sandboxes.toSettings'))
    expect(openApp).toHaveBeenCalledWith('settings', 'service-sandboxes')
  })

  it('says what the sandboxes take of the machine, and has them and their log in its sidebar', async () => {
    await mountSandboxes()
    const nav = document.querySelector('nav')?.textContent ?? ''
    expect(nav).toMatch(new RegExp(`${t('sandboxes.sections.sandboxes')}\\s*3`))
    expect(nav).toContain(t('sandboxes.sections.log'))
    expect(document.querySelector('[data-testid="sandboxes-summary"]')?.textContent).toContain(
      t('sandboxes.summary', {
        running: 1,
        given: formatBytes(4 * GIB),
        total: formatBytes(32 * GIB),
      }),
    )
    expect(page()).toContain(t('sandboxes.reserve', { reserve: formatBytes(6 * GIB) }))
    expect(page()).not.toContain(t('sandboxes.relayAbsent'))
  })

  it('shows each sandbox with its state, agent, folder and what it uses', async () => {
    await mountSandboxes()
    const web = card('sb-web')
    expect(web).toContain(t('sandboxes.power.running'))
    expect(web).toContain(t('sandboxes.agents.claude-code'))
    expect(web).toContain('projects/web/src')
    expect(web).toContain(t('sandboxes.folder.readWrite'))
    expect(web).toContain(formatPercent(37.5))
    expect(web).toContain(t('sandboxes.load.memoryValue', { used: '1 GiB', total: '4 GiB' }))
    expect(web).toContain(t('sandboxes.autostart'))
    const api = card('sb-api')
    expect(api).toContain(t('sandboxes.power.stopped'))
    expect(api).toContain(t('sandboxes.agents.shell'))
    expect(api).toContain(t('sandboxes.folder.readOnly'))
    expect(api).toContain('40 GiB')
    expect(card('sb-notes')).toContain(t('sandboxes.folder.none'))
    expect(within('sb-api', t('sandboxes.terminal')).disabled).toBe(true)
    expect(within('sb-web', t('sandboxes.terminal')).disabled).toBe(false)
  })

  it('turns the badge of a busy sandbox and keeps its buttons back', async () => {
    on(
      'GET',
      '/api/v1/sandboxes',
      sandboxesOverview([sandbox('sb-api', 'api', { busy: 'resetting' })]),
    )
    await mountSandboxes()
    expect(card('sb-api')).toContain(t('sandboxes.busy.resetting'))
    expect(document.querySelector('[data-sandbox="sb-api"] .animate-spin')).not.toBeNull()
    expect(within('sb-api', t('sandboxes.start')).disabled).toBe(true)
  })

  it('opens a running sandbox’s terminal', async () => {
    await mountSandboxes()
    within('sb-web', t('sandboxes.terminal')).click()
    expect(openApp).toHaveBeenCalledWith('sandbox-terminal', 'sb-web')
  })

  it('starts, stops and restarts sandboxes as jobs', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/start', job(31, 'sandboxes.start', { target: 'api' }))
    on('POST', '/api/v1/sandboxes/sb-web/stop', job(32, 'sandboxes.stop', { target: 'web' }))
    on('POST', '/api/v1/sandboxes/sb-web/restart', job(33, 'sandboxes.restart'))
    await mountSandboxes()
    within('sb-api', t('sandboxes.start')).click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/sb-api/start')).toHaveLength(1)
    within('sb-web', t('sandboxes.stop')).click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/sb-web/stop')[0]?.body).toEqual({ force: false })
    await menu(t('sandboxes.stopMenu', { name: 'web' }), t('sandboxes.restart'))
    expect(called('POST', '/api/v1/sandboxes/sb-web/restart')).toHaveLength(1)
    expect(useJobsStore().list.map((one) => one.kind)).toEqual([
      'sandboxes.restart',
      'sandboxes.stop',
      'sandboxes.start',
    ])
    // Each asks for the list again.
    expect(called('GET', '/api/v1/sandboxes').length).toBeGreaterThan(3)
  })

  it('stops one at once only once that is confirmed', async () => {
    on('POST', '/api/v1/sandboxes/sb-web/stop', job(34, 'sandboxes.stop'))
    await mountSandboxes()
    await menu(t('sandboxes.stopMenu', { name: 'web' }), t('sandboxes.stopNow'))
    expect(page()).toContain(t('sandboxes.stopNowDialog.title', { name: 'web' }))
    expect(called('POST', '/api/v1/sandboxes/sb-web/stop')).toHaveLength(0)
    const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')]
    confirm.find((candidate) => candidate.textContent?.trim() === t('sandboxes.stopNow'))!.click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/sb-web/stop')[0]?.body).toEqual({ force: true })
  })

  it('says why a start was refused', async () => {
    on(
      'POST',
      '/api/v1/sandboxes/sb-api/start',
      problem(409, 'sandbox_memory', 'it needs 4 GiB, 2 GiB are free'),
    )
    await mountSandboxes()
    within('sb-api', t('sandboxes.start')).click()
    await settle()
    expect(document.querySelector('[data-testid="sandboxes-failure"]')?.textContent).toContain(
      `${t('errors.sandbox_memory')} (it needs 4 GiB, 2 GiB are free)`,
    )
  })

  it('reads them again once a job on one has ended', async () => {
    await mountSandboxes()
    const jobs = useJobsStore()
    jobs.update(job(9, 'sandboxes.start', { target: 'api' }))
    await settle()
    const before = called('GET', '/api/v1/sandboxes').length
    jobs.update(job(9, 'sandboxes.start', { target: 'api', state: 'succeeded', finished_at: 5 }))
    await settle()
    expect(called('GET', '/api/v1/sandboxes').length).toBeGreaterThan(before)
  })

  it('says that the sandboxes cannot be read, not that there are none', async () => {
    on('GET', '/api/v1/sandboxes', problem(502, 'agent_failed', 'libvirt hung up'))
    await mountSandboxes()
    expect(page()).toContain('libvirt hung up')
    on('GET', '/api/v1/sandboxes', sandboxesOverview([WEB]))
    await click(t('common.tryAgain'))
    expect(page()).not.toContain('libvirt hung up')
    expect(card('sb-web')).toContain('web')
  })

  it('warns that nothing can start without the relay', async () => {
    on('GET', '/api/v1/sandboxes', sandboxesOverview([WEB, API], { relay: false }))
    await mountSandboxes()
    expect(document.querySelector('[data-testid="sandboxes-relay"]')?.textContent).toContain(
      t('sandboxes.relayAbsent'),
    )
    expect(within('sb-api', t('sandboxes.start')).disabled).toBe(true)
    expect(card('sb-api')).not.toContain(t('sandboxes.noMemory'))
  })

  it('says when a start would leave the NAS too little memory, and leaves the server to refuse', async () => {
    on('GET', '/api/v1/sandboxes', sandboxesOverview([WEB, API], { given_bytes: 24 * GIB }))
    await mountSandboxes()
    expect(card('sb-api')).toContain(t('sandboxes.noMemory'))
    expect(within('sb-api', t('sandboxes.start')).disabled).toBe(false)
  })

  it('makes none until a base image is built, and points to the control panel for it', async () => {
    on('GET', '/api/v1/sandboxes/plugin', sandboxPlugin({ ready: false }))
    await mountSandboxes()
    expect(page()).toContain(t('sandboxes.noBase'))
    expect(button(new RegExp(t('sandboxes.create'))).disabled).toBe(true)
    const alert = document.querySelector('[data-testid="sandboxes-no-base"]')!
    ;[...alert.querySelectorAll('button')][0]!.click()
    expect(openApp).toHaveBeenCalledWith('settings', 'service-sandboxes')
  })

  it('offers to make the first one', async () => {
    on('GET', '/api/v1/sandboxes', sandboxesOverview([]))
    await mountSandboxes()
    expect(document.querySelector('[data-testid="sandboxes-empty"]')?.textContent).toContain(
      t('sandboxes.empty'),
    )
    await click(new RegExp(t('sandboxes.create')))
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain(
      t('sandboxes.form.description'),
    )
  })

  it('resets a stopped one’s system once confirmed', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/reset', job(35, 'sandboxes.reset'))
    await mountSandboxes()
    await menu(t('sandboxes.more', { name: 'api' }), t('sandboxes.reset'))
    expect(page()).toContain(t('sandboxes.resetDialog.description'))
    const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')]
    confirm.find((candidate) => candidate.textContent?.trim() === t('sandboxes.reset'))!.click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/sb-api/reset')).toHaveLength(1)
  })

  it('removes one once its name is typed again', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/delete', job(36, 'sandboxes.remove'))
    await mountSandboxes()
    await menu(t('sandboxes.more', { name: 'api' }), t('sandboxes.remove'))
    const submitButton = button(t('sandboxes.removeDialog.submit'))
    expect(submitButton.disabled).toBe(true)
    await type('#sandbox-remove-confirm', 'api')
    expect(submitButton.disabled).toBe(false)
    await submit('#sandbox-remove')
    expect(called('POST', '/api/v1/sandboxes/sb-api/delete')[0]?.body).toEqual({
      confirm: 'api',
      pool_gone: false,
    })
    expect(document.querySelector('#sandbox-remove')).toBeNull()
  })

  it('says that one is held for want of space, and lets it go on', async () => {
    on(
      'GET',
      '/api/v1/sandboxes',
      sandboxesOverview([sandbox('sb-web', 'web', { power: 'paused' }), API]),
    )
    on('POST', '/api/v1/sandboxes/sb-web/resume', null)
    await mountSandboxes()
    expect(card('sb-web')).toContain(t('sandboxes.power.paused'))
    expect(card('sb-web')).toContain(t('sandboxes.paused'))
    expect(within('sb-web', t('sandboxes.terminal')).disabled).toBe(true)
    expect(within('sb-web', t('sandboxes.stop')).disabled).toBe(false)
    within('sb-web', t('sandboxes.resume')).click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/sb-web/resume')).toHaveLength(1)
  })

  it('lists those without a record, to be stopped and removed', async () => {
    on(
      'GET',
      '/api/v1/sandboxes',
      sandboxesOverview([], {
        unrecorded: [
          { id: 'sb-later', name: 'later', power: 'running', busy: null },
          { id: 'sb-old', name: null, power: 'stopped', busy: null },
        ],
      }),
    )
    on('POST', '/api/v1/sandboxes/unrecorded/sb-later/stop', job(37, 'sandboxes.stop'))
    on('POST', '/api/v1/sandboxes/unrecorded/sb-old/delete', job(38, 'sandboxes.remove'))
    await mountSandboxes()
    expect(page()).toContain(t('sandboxes.unrecorded.description'))
    const line = (id: string) => [
      ...document.querySelectorAll<HTMLButtonElement>(`[data-unrecorded="${id}"] button`),
    ]
    expect(line('sb-old')).toHaveLength(1)
    line('sb-later')[0]!.click()
    await settle()
    expect(called('POST', '/api/v1/sandboxes/unrecorded/sb-later/stop')).toHaveLength(1)
    line('sb-old')[0]!.click()
    await settle()
    await type('#sandbox-remove-confirm', 'sb-old')
    await submit('#sandbox-remove')
    expect(called('POST', '/api/v1/sandboxes/unrecorded/sb-old/delete')[0]?.body).toEqual({
      confirm: 'sb-old',
      pool_gone: false,
    })
  })

  it('says why a removal was refused, in its dialog', async () => {
    on('POST', '/api/v1/sandboxes/sb-api/delete', problem(422, 'confirmation_mismatch'))
    await mountSandboxes()
    await menu(t('sandboxes.more', { name: 'api' }), t('sandboxes.remove'))
    await type('#sandbox-remove-confirm', 'api')
    await submit('#sandbox-remove')
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain(
      t('errors.confirmation_mismatch'),
    )
  })

  it('opens a sandbox’s page from its card, its menu or its problem, and goes back', async () => {
    on(
      'GET',
      '/api/v1/sandboxes',
      sandboxesOverview([
        sandbox('sb-web', 'web', { power: 'running', problem: 'no ready signal in 180 s' }),
        API,
      ]),
    )
    on('GET', '/api/v1/sandboxes/sb-web/serial-log', { text: 'Booting Debian …' })
    await mountSandboxes()
    expect(card('sb-web')).toContain(t('sandboxes.problem'))
    within('sb-web', t('sandboxes.showLog')).click()
    await settle()
    expect(document.querySelector('[data-sandbox-page="sb-web"]')).not.toBeNull()
    expect(page()).toContain('Booting Debian …')
    await press(t('sandboxes.page.back'))
    expect(document.querySelector('[data-sandbox-page]')).toBeNull()

    // A click on the card (not on its buttons) opens it as well.
    document
      .querySelector<HTMLElement>('[data-sandbox="sb-api"] [data-testid="sandbox-folder"]')!
      .click()
    await settle()
    expect(document.querySelector('[data-sandbox-page="sb-api"]')).not.toBeNull()
  })

  it('opens a sandbox’s settings from its menu', async () => {
    await mountSandboxes()
    await menu(t('sandboxes.more', { name: 'api' }), t('sandboxes.settings'))
    expect(document.querySelector<HTMLInputElement>('#sandbox-settings-name')?.value).toBe('api')
  })

  it('has the sandboxes’ log as a page of its own, its actions in words', async () => {
    on('GET', '/api/v1/logs/audit', {
      entries: [
        {
          id: 9,
          at: 1_790_000_000,
          actor: 'alice',
          client_ip: null,
          action: 'sandboxes.reset',
          target: 'api',
          outcome: 'success',
          reason: null,
          request_id: null,
        },
      ],
      older: null,
    })
    await mountSandboxes()
    section.value = 'log'
    await settle()
    expect(called('GET', '/api/v1/logs/audit').at(-1)?.query).toMatchObject({
      prefix: 'sandboxes.',
    })
    expect(page()).toContain(t('sandboxes.log.description'))
    expect(page()).toContain(t('sandboxes.log.actions.reset'))
  })
})
