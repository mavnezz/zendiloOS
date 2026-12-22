import { beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, h, ref } from 'vue'

import type { BackupTask } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'
import { button, click, mountApp, page, settle, type } from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'

import TaskDialog from './TaskDialog.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)
const picks = ['photos/albums', 'backups']
vi.mock('@/shared/ui/folder-picker', () => ({
  useShareList: () => ({
    data: ref([
      { id: 1, name: 'photos', writable: true },
      { id: 2, name: 'backups', writable: true },
    ]),
  }),
  // Offers a button per folder to pick.
  FolderPicker: defineComponent({
    props: { open: Boolean, value: String, writable: Boolean },
    emits: ['pick', 'update:open'],
    setup:
      (props, { emit }) =>
      () =>
        props.open
          ? h(
              'div',
              picks.map((path) =>
                h('button', { type: 'button', onClick: () => emit('pick', path) }, `pick:${path}`),
              ),
            )
          : null,
  }),
}))

const t = (key: string, values: Record<string, unknown> | number = {}) =>
  typeof values === 'number' ? i18n.global.t(key, values) : i18n.global.t(key, values)

const KEY = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl'
const PLUGIN = { installed: true, ssh: true, rclone: true, public_key: null }

async function wizard() {
  const open = ref(true)
  const mounted = await mountApp(TaskDialog, {
    props: {
      open: true,
      plugin: PLUGIN,
      taken: ['Existing'],
      'onUpdate:open': (value: boolean) => (open.value = value),
    },
  })
  return { ...mounted, open }
}

function radio(text: string): HTMLInputElement {
  const found = [...document.querySelectorAll<HTMLInputElement>('input[type="radio"]')].find(
    (input) => input.closest('label')?.textContent?.includes(text),
  )
  if (!found) throw new Error(`no choice ${text}`)
  return found
}

async function choose(text: string): Promise<void> {
  const input = radio(text)
  input.click()
  input.dispatchEvent(new Event('change'))
  await settle()
}

function problems(): string[] {
  return [...document.querySelectorAll('[data-problem]')].map((item) =>
    item.getAttribute('data-problem')!,
  )
}

beforeEach(() => {
  reset()
  on('GET', '/api/v1/storage/removable', [
    {
      id: '1A2B-3C4D',
      label: 'STICK',
      filesystem: 'fat',
      state: 'mounted',
      device: 'sdf1',
      disk: 'sdf',
      read_only: false,
      size_bytes: 1,
      path: '/run/zendiloos-removable/1A2B-3C4D',
    },
  ])
  on('GET', '/api/v1/backup/shares/2/readers', {
    accounts: ['alice'],
    groups: ['family'],
    nfs: ['192.168.1.0/24'],
  })
  on('POST', '/api/v1/backup/tasks', (call: { body: unknown }) => ({
    id: 5,
    ...(call.body as object),
  }))
})

describe('the new task wizard', () => {
  it('backs up a share to another pool in four steps, warning who reads the target', async () => {
    await wizard()
    expect(page()).toContain(t('backup.later'))
    await click(t('backup.wizard.next'))
    expect(button(t('backup.wizard.next')).disabled).toBe(true)
    expect(problems()).toEqual(['name', 'source', 'target'])
    await type('#backup-name', 'Existing')
    expect(problems()).toContain('nameTaken')
    await type('#backup-name', 'Albums nightly')
    await click(new RegExp(`${t('backup.wizard.choose')}`))
    await click('pick:photos/albums')
    const choosers = [...document.querySelectorAll<HTMLButtonElement>('button')].filter((b) =>
      b.textContent?.includes(t('backup.wizard.choose')),
    )
    choosers.at(-1)!.click()
    await settle()
    await click('pick:backups')
    expect(page()).toContain(t('backup.wizard.targetHint', { folder: 'Albums nightly' }))
    expect(document.querySelector('[data-testid="backup-readers"]')?.textContent).toContain(
      'alice, @family, 192.168.1.0/24',
    )
    expect(problems()).toEqual([])
    await click(t('backup.wizard.next'))

    // Options: versions kept by number and age, a pattern added and one taken away.
    expect(page()).toContain(t('backup.modeHints.versioned'))
    await type('#backup-pattern', '- bad')
    await click(t('backup.wizard.add'))
    expect(page()).toContain(t('backup.wizard.badPattern'))
    await type('#backup-pattern', '/cache')
    document
      .querySelector<HTMLInputElement>('#backup-pattern')!
      .dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }))
    await settle()
    document
      .querySelector<HTMLButtonElement>(
        `button[aria-label="${t('backup.wizard.removePattern', { pattern: 'Thumbs.db' })}"]`,
      )!
      .click()
    await settle()
    await type('#backup-frequency', 'weekly')
    await type('#backup-weekday', '6')
    await type('#backup-time', '22:30')
    await choose(t('backup.wizard.bandwidths.custom'))
    await type(`input[aria-label="${t('backup.wizard.kibPerSecond')}"]`, '2048')
    await click(t('backup.wizard.next'))

    const review = document.querySelector('[data-testid="backup-review"]')?.textContent ?? ''
    expect(review).toContain('photos › albums')
    expect(review).toContain('Sunday at 22:30')
    expect(review).toContain('/cache')
    expect(review).toContain('2048')
    await click(t('backup.wizard.create'))
    const body = called('POST', '/api/v1/backup/tasks')[0]?.body as Record<string, unknown>
    expect(body).toMatchObject({
      name: 'Albums nightly',
      source: { kind: 'share', share_id: 1, path: 'albums' },
      target: { kind: 'share', share_id: 2, path: '' },
      server: null,
      schedule: { frequency: 'weekly', weekday: 6, hour: 22, minute: 30 },
      bwlimit_kib: 2048,
    })
    expect(body.excludes).toContain('/cache')
    expect(body.excludes).not.toContain('Thumbs.db')
  })

  it('pushes over SSH once the NAS’s key is shown and the server’s host key pinned', async () => {
    on('POST', '/api/v1/backup/key', { public_key: 'ssh-ed25519 AAAAPUBLIC zendiloos-backup' })
    on('POST', '/api/v1/backup/servers/host-keys', [
      { line: KEY, fingerprint: 'SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU' },
    ])
    on('POST', '/api/v1/backup/servers/check', [])
    await wizard()
    await choose(t('backup.kinds.push'))
    await click(t('backup.wizard.next'))
    await type('#backup-name', 'Offsite')
    await click(new RegExp(`${t('backup.wizard.choose')}`))
    await click('pick:photos/albums')
    await type('#backup-host', 'nas2.lan')
    await type('#backup-user', 'backup')
    await type('#backup-server-path', '/srv/backups')
    expect(problems()).toEqual(['hostKey'])
    await click(t('backup.server.makeKey'))
    expect(document.querySelector('[data-testid="backup-public-key"]')?.textContent).toContain(
      'AAAAPUBLIC',
    )
    await click(new RegExp(t('backup.server.fetchHostKey')))
    expect(called('POST', '/api/v1/backup/servers/host-keys')[0]?.body).toEqual({
      host: 'nas2.lan',
      port: 22,
    })
    expect(page()).toContain('SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU')
    await click(t('backup.server.confirmKey'))
    expect(document.querySelector('[data-testid="backup-pinned"]')?.textContent).toContain(
      'SHA256:+DiY3',
    )
    await click(new RegExp(t('backup.server.check')))
    expect(page()).toContain(t('backup.server.checkEmpty'))
    expect(problems()).toEqual([])
    await click(t('backup.wizard.next'))
    await choose(t('backup.modes.mirror'))
    await click(t('backup.wizard.next'))
    await click(t('backup.wizard.create'))
    expect(called('POST', '/api/v1/backup/tasks')[0]?.body).toMatchObject({
      target: { kind: 'server', path: '/srv/backups' },
      server: { transport: 'ssh', host: 'nas2.lan', port: 22, user: 'backup', host_key: KEY },
      mode: { kind: 'mirror', keep_changed_days: 30 },
    })
  })

  it('forgets a pinned host key when the server or its port changes', async () => {
    on('POST', '/api/v1/backup/servers/host-keys', [{ line: KEY, fingerprint: 'SHA256:one' }])
    await wizard()
    await choose(t('backup.kinds.push'))
    await click(t('backup.wizard.next'))
    await type('#backup-host', 'nas2.lan')
    await type('#backup-user', 'backup')
    await click(new RegExp(t('backup.server.fetchHostKey')))
    await click(t('backup.server.confirmKey'))
    expect(problems()).not.toContain('hostKey')

    await type('#backup-user', 'other')
    expect(problems()).not.toContain('hostKey')
    await type('#backup-host', 'nas3.lan')
    expect(problems()).toContain('hostKey')
    expect(document.querySelector('[data-testid="backup-pinned"]')).toBeNull()
  })

  it('does not offer the key of a server that is no longer entered', async () => {
    let answered!: (keys: unknown) => void
    on('POST', '/api/v1/backup/servers/host-keys', () => new Promise((done) => (answered = done)))
    await wizard()
    await choose(t('backup.kinds.push'))
    await click(t('backup.wizard.next'))
    await type('#backup-host', 'nas2.lan')
    await click(new RegExp(t('backup.server.fetchHostKey')))
    await type('#backup-host', 'nas3.lan')
    answered([{ line: KEY, fingerprint: 'SHA256:one' }])
    await settle()
    expect(page()).not.toContain('SHA256:one')
  })

  it('pulls a server through a daemon onto a drive, and says what the API refused', async () => {
    on(
      'POST',
      '/api/v1/backup/servers/check',
      problem(502, 'agent_failed', 'rsync: failed to connect'),
    )
    on('POST', '/api/v1/backup/tasks', problem(409, 'folder_taken', 'Albums'))
    await wizard()
    await choose(t('backup.kinds.pull'))
    await click(t('backup.wizard.next'))
    await type('#backup-name', 'Web server')
    await choose(t('backup.server.transports.daemon'))
    expect(page()).toContain(t('backup.server.daemonWarning'))
    expect(document.querySelector<HTMLInputElement>('#backup-port')?.value).toBe('873')
    await type('#backup-host', 'www.lan')
    await type('#backup-user', 'nas')
    await type('#backup-module', 'www')
    await type('#backup-password', 's3cret')
    await click(new RegExp(t('backup.server.check')))
    expect(page()).toContain('rsync: failed to connect')
    await choose(t('backup.wizard.targetDrive'))
    await type('select', '1A2B-3C4D')
    expect(page()).toContain(t('backup.wizard.driveNoLinks', { filesystem: 'fat' }))
    await type('#backup-drive-path', 'servers')
    await click(t('backup.wizard.next'))
    await choose(t('backup.modes.mirror'))
    const plug = [...document.querySelectorAll('label')].find((label) =>
      label.textContent?.includes(t('backup.wizard.onPlug')),
    )!
    plug.querySelector<HTMLButtonElement>('button')!.click()
    await settle()
    await click(t('backup.wizard.next'))
    await click(t('backup.wizard.create'))
    expect(called('POST', '/api/v1/backup/tasks')[0]?.body).toMatchObject({
      source: { kind: 'server', path: '' },
      target: { kind: 'drive', drive: '1A2B-3C4D', path: 'servers' },
      server: { transport: 'daemon', module: 'www' },
      password: 's3cret',
      on_plug: true,
    })
    expect(page()).toContain(t('errors.folder_taken'))
    await click(t('backup.wizard.back'))
    expect(page()).toContain(t('backup.wizard.filters'))
  })
})

const FAMILY = {
  id: 3,
  name: 'Family Drive',
  provider: 'google_drive',
  client_id: null,
  created_at: 1,
}
const WORK = { id: 4, name: 'Work OneDrive', provider: 'onedrive', client_id: 'own', created_at: 2 }

function toggle(text: string): Promise<void> {
  const label = [...document.querySelectorAll('label')].find((candidate) =>
    candidate.textContent?.includes(text),
  )
  if (!label) throw new Error(`no switch ${text}`)
  label.querySelector<HTMLButtonElement>('button')!.click()
  return settle()
}

describe('a task to a cloud', () => {
  it('signs in to an account on the way and encrypts, warning that the password is needed', async () => {
    on('GET', '/api/v1/backup/accounts', [FAMILY])
    on('POST', '/api/v1/backup/accounts/sign-in', {
      flow: 's1',
      url: 'https://consent.test/onedrive?state=s1',
    })
    on('POST', '/api/v1/backup/accounts/sign-in/s1', () => {
      on('GET', '/api/v1/backup/accounts', [FAMILY, WORK])
      return WORK
    })
    await wizard()
    await choose(t('backup.kinds.cloud'))
    await click(t('backup.wizard.next'))
    await type('#backup-name', 'To the cloud')
    await click(new RegExp(`${t('backup.wizard.choose')}`))
    await click('pick:photos/albums')
    expect(problems()).toEqual(['account'])
    await type('#backup-account', '3')
    expect(page()).toContain(t('backup.wizard.googleScope'))
    expect(problems()).toEqual([])

    await click(new RegExp(t('backup.wizard.signIn')))
    expect(document.querySelector<HTMLInputElement>('#backup-account-name')?.value).toBe(
      'Google Drive',
    )
    await choose('OneDrive')
    expect(document.querySelector<HTMLInputElement>('#backup-account-name')?.value).toBe('OneDrive')
    await type('#backup-account-name', 'Work OneDrive')
    await toggle(t('backup.signIn.own'))
    await type('#backup-client-id', 'own')
    await type('#backup-client-secret', 'shh')
    await click(t('backup.signIn.begin'))
    expect(called('POST', '/api/v1/backup/accounts/sign-in')[0]?.body).toEqual({
      provider: 'onedrive',
      name: 'Work OneDrive',
      client_id: 'own',
      client_secret: 'shh',
    })
    expect(document.querySelector('[data-testid="backup-consent"]')?.getAttribute('href')).toBe(
      'https://consent.test/onedrive?state=s1',
    )
    expect(button(t('backup.signIn.finish')).disabled).toBe(true)
    await type('#backup-sign-in-address', ' http://localhost:53682/?code=c&state=s1 ')
    await click(t('backup.signIn.finish'))
    expect(called('POST', '/api/v1/backup/accounts/sign-in/s1')[0]?.body).toEqual({
      address: 'http://localhost:53682/?code=c&state=s1',
    })
    expect(document.querySelector<HTMLSelectElement>('#backup-account')?.value).toBe('4')
    await click(t('backup.wizard.next'))

    expect(page()).toContain(t('backup.wizard.fullCopiesCloud'))
    expect(document.querySelector('[data-testid="backup-crypt-warning"]')).toBeNull()
    await toggle(t('backup.wizard.encrypt'))
    expect(document.querySelector('[data-testid="backup-crypt-warning"]')?.textContent).toContain(
      t('backup.wizard.cryptWarning'),
    )
    await type('#backup-crypt-password', 'correct horse')
    await type('#backup-crypt-confirm', 'correct')
    expect(problems()).toEqual(['cryptConfirm'])
    expect(button(t('backup.wizard.next')).disabled).toBe(true)
    await type('#backup-crypt-confirm', 'correct horse')
    await click(t('backup.wizard.next'))
    const review = document.querySelector('[data-testid="backup-review"]')?.textContent ?? ''
    expect(review).toContain('Work OneDrive › zendiloOS')
    expect(review).toContain(t('backup.wizard.encrypted'))
    await click(t('backup.wizard.create'))
    expect(called('POST', '/api/v1/backup/tasks')[0]?.body).toMatchObject({
      target: { kind: 'cloud', account_id: 4, path: 'zendiloOS' },
      server: null,
      encrypted: true,
      crypt_password: 'correct horse',
      crypt_salt: null,
    })
  })

  it('needs rclone, and keeps an encrypted task’s password as it is', async () => {
    await mountApp(TaskDialog, {
      props: { open: true, plugin: { ...PLUGIN, rclone: false }, taken: [] },
    })
    expect(radio(t('backup.kinds.cloud')).disabled).toBe(true)
    expect(page()).toContain(t('backup.wizard.needsRclone'))
    await choose(t('backup.kinds.cloud'))
    expect(radio(t('backup.kinds.local')).checked).toBe(true)
    await click(t('backup.wizard.next'))
    await click(t('backup.wizard.next'))
    expect(page()).not.toContain(t('backup.wizard.encrypt'))
  })

  it('keeps an encrypted task’s password as it is when it changes', async () => {
    on('GET', '/api/v1/backup/accounts', [FAMILY])
    on('PUT', '/api/v1/backup/tasks/9', (call: { body: unknown }) => ({
      id: 9,
      ...(call.body as object),
    }))
    const task = {
      id: 9,
      name: 'Drive',
      kind: 'cloud',
      folder: 'Drive',
      source: { kind: 'share', share_id: 1, path: 'albums' },
      target: { kind: 'cloud', account_id: 3, path: 'nas' },
      server: null,
      password_set: false,
      encrypted: true,
      mode: { kind: 'mirror', keep_changed_days: 30 },
      schedule: null,
      on_plug: false,
      excludes: [],
      hidden: true,
      bwlimit_kib: null,
      notify_success: false,
      created_at: 1,
      running: false,
      reachable: true,
      next_at: null,
      last_run: null,
    } satisfies BackupTask
    await mountApp(TaskDialog, { props: { open: true, plugin: PLUGIN, taken: [], task } })
    expect(document.querySelector<HTMLSelectElement>('#backup-account')?.value).toBe('3')
    await click(t('backup.wizard.tabs.options'))
    expect(page()).toContain(t('backup.wizard.cryptKept'))
    expect(document.querySelector('#backup-crypt-password')).toBeNull()
    await click(t('backup.wizard.save'))
    expect(called('PUT', '/api/v1/backup/tasks/9')[0]?.body).toMatchObject({
      target: { kind: 'cloud', account_id: 3, path: 'nas' },
      encrypted: true,
      crypt_password: null,
    })
  })
})
