import { beforeEach, describe, expect, it, vi } from 'vitest'

import { i18n } from '@/shared/i18n'
import { useJobsStore } from '@/shared/jobs/store'
import { account, entry, fileShare, job, sandbox, sandboxPlugin } from '@/shared/testing/fixtures'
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

import NewSandboxDialog from './NewSandboxDialog.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)
vi.mock('@/shared/api/live', async () => ({
  live: (await import('@/shared/test-support/live')).live,
}))

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)

async function mountDialog(taken: string[] = ['api']) {
  return mountApp(NewSandboxDialog, {
    props: { open: true, plugin: sandboxPlugin(), taken },
  })
}

function input(id: string): HTMLInputElement {
  return document.querySelector<HTMLInputElement>(`#${id}`)!
}

function created(): unknown {
  return called('POST', '/api/v1/sandboxes')[0]?.body
}

beforeEach(() => {
  reset()
  on('GET', '/api/v1/files/shares', [
    fileShare(3, 'projects'),
    fileShare(4, 'media', { access: 'read' }),
  ])
  on('GET', '/api/v1/accounts', [
    account(1, 'alice', { role: 'admin' }),
    account(2, 'bob'),
    account(3, 'carol', { disabled: true }),
  ])
  on('POST', '/api/v1/sandboxes', {
    sandbox: sandbox('sb-web', 'web', { power: 'creating', busy: 'creating' }),
    job: job(41, 'sandboxes.create', { target: 'web' }),
  })
})

describe('making a sandbox', () => {
  it('asks for a name and a folder, and makes it for the administrator as a job', async () => {
    const { wrapper } = await mountDialog()
    const create = button(t('sandboxes.form.submit'))
    expect(create.disabled).toBe(true)
    await type('#sandbox-new-name', 'web')
    await type('#sandbox-new-folder', 'projects/web/src')
    expect(create.disabled).toBe(false)
    await submit('#sandbox-new')
    expect(created()).toEqual({
      name: 'web',
      agent: 'claude-code',
      folder: { share_id: 3, path: 'web/src', read_only: false },
      resources: { vcpus: 2, memory_mib: 4096, system_gib: 32, home_gib: 8 },
      autostart: false,
      keys: { anthropic: null, openai: null },
      run_at_start: null,
    })
    expect(useJobsStore().list[0]?.kind).toBe('sandboxes.create')
    expect(wrapper.emitted('created')).toHaveLength(1)
    expect(wrapper.emitted('update:open')?.at(-1)).toEqual([false])
  })

  it('takes another agent, account, a folder read only and other resources', async () => {
    await mountDialog()
    await type('#sandbox-new-name', 'notes')
    document.querySelector<HTMLInputElement>('[data-agent="codex"] input')!.click()
    await settle()
    document
      .querySelector<HTMLInputElement>('input[name="sandbox-new-mode"][value="read_only"]')!
      .click()
    await settle()
    await type('#sandbox-new-folder', 'media/notes')
    // The enabled accounts are offered, after the signed-in one's own.
    const accounts = [...input('sandbox-new-account').querySelectorAll('option')].map((option) =>
      option.textContent?.trim(),
    )
    expect(accounts).toEqual([t('sandboxes.form.accountMine'), 'alice', 'bob'])
    await type('#sandbox-new-account', 'bob')
    // The resources are folded away until asked for.
    expect(input('sandbox-new-vcpus').closest('section')?.style.display).toBe('none')
    await click(t('sandboxes.form.more'))
    expect(input('sandbox-new-vcpus').closest('section')?.style.display).toBe('')
    await type('#sandbox-new-vcpus', '4')
    await type('#sandbox-new-memory', '2.5')
    await type('#sandbox-new-system', '64')
    await type('#sandbox-new-home', '16')
    document.querySelector<HTMLButtonElement>('#sandbox-new-autostart')!.click()
    await settle()
    await submit('#sandbox-new')
    expect(created()).toEqual({
      name: 'notes',
      agent: 'codex',
      account: 'bob',
      folder: { share_id: 4, path: 'notes', read_only: true },
      resources: { vcpus: 4, memory_mib: 2560, system_gib: 64, home_gib: 16 },
      autostart: true,
      keys: { anthropic: null, openai: null },
      run_at_start: null,
    })
  })

  it('may work on no folder at all', async () => {
    await mountDialog()
    await type('#sandbox-new-name', 'scratch')
    expect(page()).toContain(t('sandboxes.form.folderSpeed'))
    document
      .querySelector<HTMLInputElement>('input[name="sandbox-new-mode"][value="none"]')!
      .click()
    await settle()
    expect(document.querySelector('#sandbox-new-folder')).toBeNull()
    expect(page()).toContain(t('sandboxes.form.modeHints.none'))
    expect(page()).not.toContain(t('sandboxes.form.folderSpeed'))
    await submit('#sandbox-new')
    expect(created()).toMatchObject({ name: 'scratch', folder: null })
  })

  it('says what is wrong with a name, a folder or the resources before asking', async () => {
    await mountDialog()
    await type('#sandbox-new-name', 'My_Project')
    expect(page()).toContain(t('sandboxes.form.invalid.name'))
    await type('#sandbox-new-name', 'api')
    expect(page()).toContain(t('sandboxes.form.invalid.nameTaken'))
    await type('#sandbox-new-name', 'web')
    await type('#sandbox-new-folder', 'projects')
    expect(page()).toContain(t('sandboxes.form.invalid.folder'))
    await type('#sandbox-new-folder', 'elsewhere/web')
    expect(page()).toContain(t('sandboxes.form.invalid.folder'))
    await type('#sandbox-new-folder', 'projects/web')
    await click(t('sandboxes.form.more'))
    await type('#sandbox-new-vcpus', '9')
    expect(page()).toContain(t('sandboxes.form.invalid.vcpus', { max: 8 }))
    await type('#sandbox-new-memory', '0.5')
    expect(page()).toContain(t('sandboxes.form.invalid.memory'))
    await type('#sandbox-new-system', '4')
    expect(page()).toContain(t('sandboxes.form.invalid.disk', { min: 8 }))
    await type('#sandbox-new-home', '')
    expect(page()).toContain(t('sandboxes.form.invalid.disk', { min: 1 }))
    expect(button(t('sandboxes.form.submit')).disabled).toBe(true)
    await submit('#sandbox-new')
    expect(created()).toBeUndefined()
  })

  it('starts with no more than a small machine has', async () => {
    const small = sandboxPlugin()
    small.hardware = { ...small.hardware, cores: 1, memory_bytes: 2 * 1024 ** 3 }
    await mountApp(NewSandboxDialog, { props: { open: true, plugin: small, taken: [] } })
    await type('#sandbox-new-name', 'web')
    await type('#sandbox-new-folder', 'projects/web')
    expect(button(t('sandboxes.form.submit')).disabled).toBe(false)
    await submit('#sandbox-new')
    expect(created()).toMatchObject({ resources: { vcpus: 1, memory_mib: 2048 } })
  })

  it('says beside the button what it waits for, first things first', async () => {
    await mountDialog()
    const reason = () =>
      document.querySelector('[role="dialog"] p[role="status"]')?.textContent?.trim()
    expect(reason()).toBe(t('sandboxes.form.missing.name'))
    await type('#sandbox-new-name', 'web')
    expect(reason()).toBe(t('sandboxes.form.missing.folder'))
    await type('#sandbox-new-folder', 'projects/web')
    expect(reason()).toBeUndefined()
    await click(t('sandboxes.form.more'))
    await type('#sandbox-new-vcpus', '9')
    expect(reason()).toBe(t('sandboxes.form.missing.more'))
  })

  it('picks the folder in the shares', async () => {
    on('GET', '/api/v1/files/shares/3/folder', {
      path: '',
      entries: [entry('web', 'directory'), entry('notes.txt')],
      truncated: false,
      writable: true,
    })
    await mountDialog()
    await click(new RegExp(t('sandboxes.form.browse')))
    expect(page()).toContain(t('folderPicker.pickFolder'))
    // Only the shares the agent may write to while it is to write.
    const shares = [...document.querySelectorAll('[role="treeitem"]')].map((row) =>
      row.textContent?.trim(),
    )
    expect(shares).toEqual(['projects'])
    await press(t('folderPicker.expand'))
    const web = [...document.querySelectorAll<HTMLElement>('[role="treeitem"] button')].find(
      (candidate) => candidate.textContent?.trim() === 'web',
    )!
    web.click()
    await settle()
    await click(t('folderPicker.confirm'))
    expect(input('sandbox-new-folder').value).toBe('projects/web')
  })

  it('takes an account by name where the accounts cannot be listed', async () => {
    on('GET', '/api/v1/accounts', problem(403, 'forbidden'))
    await mountDialog()
    expect(input('sandbox-new-account').tagName).toBe('INPUT')
    await type('#sandbox-new-name', 'web')
    await type('#sandbox-new-folder', 'projects/web')
    await type('#sandbox-new-account', 'dave')
    await submit('#sandbox-new')
    expect(created()).toMatchObject({ account: 'dave' })
  })

  it('says why the server refused', async () => {
    on('POST', '/api/v1/sandboxes', problem(409, 'sandbox_no_base'))
    const { wrapper } = await mountDialog()
    await type('#sandbox-new-name', 'web')
    await type('#sandbox-new-folder', 'projects/web')
    await submit('#sandbox-new')
    expect(document.querySelector('[role="dialog"]')?.textContent).toContain(
      t('errors.sandbox_no_base'),
    )
    expect(wrapper.emitted('created')).toBeUndefined()
  })
})
