import {
  answer,
  callsTo,
  cleanup,
  click,
  mountApp,
  on,
  page,
  press,
  problem,
  settle,
  type,
} from '@/shared/testing/server'

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { FileVolumeDto } from '@/shared/api/types'
import { useJobsStore } from '@/shared/jobs/store'
import { useNotifications } from '@/shared/lib/notifications'
import { entry, fileShare, job, share } from '@/shared/testing/fixtures'

import { FOLDER_POLL_MS, VOLUMES_POLL_MS } from '../api'
import FileExplorer from './FileExplorer.vue'

/** XMLHttpRequest as uploads use it, answered by the test. */
class FakeUpload {
  static sent: FakeUpload[] = []
  upload: { onprogress: ((event: ProgressEvent) => void) | null } = { onprogress: null }
  onload: (() => void) | null = null
  onerror: (() => void) | null = null
  onabort: (() => void) | null = null
  status = 0
  responseText = ''
  url = ''
  open(_method: string, url: string): void {
    this.url = url
  }
  setRequestHeader(): void {}
  send(): void {
    FakeUpload.sent.push(this)
  }
  abort(): void {
    this.onabort?.()
  }
  answer(status: number, body = ''): void {
    this.status = status
    this.responseText = body
    this.onload?.()
  }
}

function folder(path: string, entries = [entry('b.txt')], extra = {}) {
  return { path, entries, truncated: false, writable: true, ...extra }
}

function volumes(admin = false): FileVolumeDto[] {
  const folders = [
    {
      id: 1,
      name: 'photos',
      description: null,
      shared: true,
      access: 'read_write',
      recycle_bin: true,
    },
    { id: 3, name: 'media', description: null, shared: false, access: 'read', recycle_bin: false },
  ] as FileVolumeDto['folders']
  if (admin) {
    folders.push({
      id: 4,
      name: 'secret',
      description: null,
      shared: true,
      access: null,
      recycle_bin: true,
    })
  }
  // Those who manage shares see every account's personal folder, their own among them.
  const personal_folders = admin
    ? [
        { account_id: 7, name: 'anna', own: true },
        { account_id: 8, name: 'bob', own: false },
      ]
    : []
  return [{ volume: 1, pool: 'tank', mounted: true, folders, personal_folders }]
}

const SNAPSHOT = 'zdl-2026-11-01_10.00.00'

function serve(admin = false): void {
  answer('GET', '/api/v1/files/shares', [
    fileShare(0, 'home', { home: true }),
    fileShare(1, 'photos'),
    fileShare(3, 'media', { access: 'read', recycle_bin: false }),
  ])
  answer('GET', '/api/v1/files/volumes', volumes(admin))
  answer('GET', '/api/v1/files/favourites', [])
  on('PUT', '/api/v1/files/favourites', ({ body }) =>
    (body as { favourites: { share_id: number; path: string }[] }).favourites.map((f) => ({
      ...f,
      share_name: 'photos',
    })),
  )
  answer('GET', '/api/v1/files/shares/1/snapshots', [
    { label: SNAPSHOT, taken_at: 1_700_000_000, note: 'before' },
  ])
  answer('GET', '/api/v1/files/shares/3/snapshots', [])
  on('GET', '/api/v1/files/shares/0/folder', ({ query }) =>
    query.get('path') === ''
      ? folder('', [entry('Docs', 'directory'), entry('notes.txt')])
      : problem(404, 'not_found'),
  )
  on('GET', '/api/v1/files/shares/1/folder', ({ query }) => {
    const path = query.get('path') ?? ''
    if (path === '') {
      return folder('', [
        entry('b.txt', 'file', { size: 10 }),
        entry('Album', 'directory'),
        entry('a.jpg', 'file', { size: 5000 }),
        entry('.hidden'),
        entry('link', 'symlink'),
        entry('data.bin', 'file', { size: 1 }),
        entry('bad-�.txt', 'file', { unreadable: true }),
      ])
    }
    if (path === 'Album') return folder('Album', [entry('c.png')])
    if (path === '.recycle/anna') return folder(path, [entry('old.txt')])
    return folder(path, [])
  })
  on('GET', '/api/v1/files/shares/3/folder', () =>
    folder('', [entry('film.mkv')], { writable: false }),
  )
  on('POST', '/api/v1/files/shares/1/folders', () => ({}))
  on('POST', '/api/v1/files/shares/1/rename', () => ({}))
  on('POST', '/api/v1/files/shares/1/delete', () => job(5, 'files.delete'))
  on('POST', '/api/v1/files/shares/1/transfer', () => job(6, 'files.copy'))
  on('POST', '/api/v1/files/shares/1/restore', ({ body }) => ({
    paths: (body as { paths: string[] }).paths,
  }))
  on('POST', `/api/v1/files/shares/1/snapshots/${SNAPSHOT}/restore`, () => job(7, 'files.restore'))
  if (admin) {
    answer('GET', '/api/v1/shares', [
      share(1, 'photos'),
      share(3, 'media', { shared: false }),
      share(4, 'secret'),
    ])
    answer('GET', '/api/v1/accounts', [])
    answer('GET', '/api/v1/groups', [])
    on('POST', '/api/v1/shares', ({ body }) => share(9, (body as { name: string }).name))
    on('PATCH', '/api/v1/shares/1', () => share(1, 'photos'))
    on('PATCH', '/api/v1/shares/3', () => share(3, 'media'))
    on('POST', '/api/v1/shares/3/delete', () => job(8, 'sharing.delete'))
  }
}

async function show(admin = false) {
  const wrapper = mountApp(FileExplorer, {
    props: { userName: 'anna', accountId: 7, canManage: admin },
  })
  await settle()
  return wrapper
}

function rows(): HTMLTableRowElement[] {
  return [...document.body.querySelectorAll<HTMLTableRowElement>('tbody tr')]
}
function names(): string[] {
  return rows().map((r) => r.querySelector('td + td .truncate')!.textContent.trim())
}
function row(name: string): HTMLTableRowElement {
  const found = rows().find(
    (r) => r.querySelector('td + td .truncate')!.textContent.trim() === name,
  )
  if (!found) throw new Error(`no row ${name} among ${names().join(', ')}`)
  return found
}
async function fire(element: Element, kind: string, init: MouseEventInit = {}): Promise<void> {
  element.dispatchEvent(new MouseEvent(kind, { bubbles: true, cancelable: true, ...init }))
  await settle()
}
async function key(name: string, init: KeyboardEventInit = {}): Promise<void> {
  const entries = document.body.querySelector('[aria-label="Entries"]')!
  entries.dispatchEvent(new KeyboardEvent('keydown', { key: name, bubbles: true, ...init }))
  await settle()
}
/**
 * The context menu of what is chosen, or of the folder with nothing
 * chosen, opened as a right click does; its items.
 */
async function menuHere(): Promise<HTMLElement[]> {
  const chosen = rows().find((r) => r.getAttribute('aria-selected') === 'true')
  const target = chosen ?? document.body.querySelector('[aria-label="Entries"]')!
  await fire(target, 'contextmenu', { clientX: 20, clientY: 20 })
  return [...document.body.querySelectorAll<HTMLElement>('[role="menuitem"]')]
}
async function closeMenu(): Promise<void> {
  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
  await settle()
}
/** Whether the context menu here offers `label`, and whether it is greyed out. */
async function offered(label: string): Promise<{ shown: boolean; disabled: boolean }> {
  const found = (await menuHere()).find((i) => i.textContent?.trim().startsWith(label))
  const state = { shown: Boolean(found), disabled: found?.hasAttribute('data-disabled') ?? true }
  await closeMenu()
  return state
}
async function disabled(label: string): Promise<boolean> {
  const state = await offered(label)
  if (!state.shown) throw new Error(`the menu offers no ${label}`)
  return state.disabled
}
/** Does `label` from the context menu here. */
async function use(label: string): Promise<void> {
  const items = await menuHere()
  const found = items.find((i) => i.textContent?.trim().startsWith(label))
  if (!found) throw new Error(`no ${label} among ${items.map((i) => i.textContent).join(', ')}`)
  found.click()
  await settle()
}
/** The button with this text in the open dialog. */
async function confirm(text: string): Promise<void> {
  const dialog = document.body.querySelector('[role="alertdialog"], [role="dialog"]')!
  const found = [...dialog.querySelectorAll('button')].find((b) => b.textContent?.trim() === text)
  if (!found) throw new Error(`no ${text} in ${dialog.textContent}`)
  found.click()
  await settle()
}
async function menu(element: Element, item: string): Promise<void> {
  await fire(element, 'contextmenu', { clientX: 20, clientY: 20 })
  const items = [...document.body.querySelectorAll<HTMLElement>('[role="menuitem"]')]
  const found = items.find((i) => i.textContent?.trim().startsWith(item))
  if (!found) throw new Error(`no ${item} among ${items.map((i) => i.textContent).join(', ')}`)
  found.click()
  await settle()
}
function treeButton(name: string): HTMLButtonElement {
  const found = [...document.body.querySelectorAll<HTMLButtonElement>('aside button')].find(
    (b) => b.textContent?.trim() === name,
  )
  if (!found) throw new Error(`no ${name} in the tree`)
  return found
}
/** Another account's personal folder in the tree, which only says it is private. */
function privateButton(name: string): HTMLButtonElement {
  const found = [...document.body.querySelectorAll<HTMLButtonElement>('aside button')].find(
    (b) => b.title === `Private: only ${name} opens it`,
  )
  if (!found) throw new Error(`no private folder ${name} in the tree`)
  return found
}
function crumbs(): string[] {
  return [...document.body.querySelectorAll('ol[aria-label="Location"] button')].map(
    (b) => b.textContent?.trim() ?? '',
  )
}
async function goTo(name: string): Promise<void> {
  treeButton(name).click()
  await settle()
}
function dropEvent(
  data: { files?: File[]; entries?: unknown },
  init: MouseEventInit = {},
  kind = 'drop',
): MouseEvent & { dataTransfer: { dropEffect: string } } {
  const store: Record<string, string> = {}
  if (data.entries) store['application/x-zendiloos-entries'] = JSON.stringify(data.entries)
  const event = new MouseEvent(kind, { bubbles: true, cancelable: true, ...init })
  Object.defineProperty(event, 'dataTransfer', {
    value: {
      files: data.files ?? [],
      types: [...Object.keys(store), ...(data.files?.length ? ['Files'] : [])],
      dropEffect: 'none',
      getData: (t: string) => store[t] ?? '',
      setData: () => undefined,
    },
  })
  return event as MouseEvent & { dataTransfer: { dropEffect: string } }
}
function notified(text: string): boolean {
  return useNotifications().items.some((n) => n.title.includes(text))
}

let saved: string[] = []
beforeEach(() => {
  cleanup()
  localStorage.clear()
  saved = []
  vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
    this: HTMLAnchorElement,
  ) {
    saved.push(this.getAttribute('href') ?? '')
  })
  FakeUpload.sent = []
  vi.stubGlobal('XMLHttpRequest', FakeUpload)
})
afterEach(() => {
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

describe('the places', () => {
  it('opens the personal folder and shows favourites, volumes and the recycle bin', async () => {
    serve()
    answer('GET', '/api/v1/files/favourites', [
      { share_id: 1, path: 'Album', share_name: 'photos' },
    ])
    await show()
    expect(names()).toEqual(['Docs', 'notes.txt'])
    for (const place of [
      'Personal folder',
      'Album',
      'Volume 1 · tank',
      'photos',
      'media',
      'Recycle bin',
    ]) {
      expect(treeButton(place)).toBeTruthy()
    }
    await goTo('Album')
    expect(names()).toEqual(['c.png'])
    expect(document.body.querySelector('ol[aria-label="Location"]')!.textContent).toContain('Album')
  })

  it('shows the folders below a folder of the tree once opened', async () => {
    serve()
    await show()
    await press('Show the folders in photos')
    expect(treeButton('Album')).toBeTruthy()
    await press('Hide the folders in photos')
    expect(() => treeButton('Album')).toThrow()
  })

  it('says when nothing is open to the person, and when it cannot be read', async () => {
    answer('GET', '/api/v1/files/shares', [])
    answer('GET', '/api/v1/files/volumes', [])
    answer('GET', '/api/v1/files/favourites', [])
    await show()
    expect(page()).toContain('No folder is open to you yet.')

    cleanup()
    serve()
    on('GET', '/api/v1/files/shares/0/folder', () => problem(403, 'permission_denied'))
    await show()
    expect(document.body.querySelector('[role="alert"]')).not.toBeNull()
  })
})

describe('browsing', () => {
  it('goes into folders and back, up, forward; hides hidden files; sorts and searches', async () => {
    serve()
    await show()
    await goTo('photos')
    expect(names()).toEqual(['Album', 'a.jpg', 'b.txt', `bad-�.txt`, 'data.bin', 'link'])
    await press('Show hidden files')
    expect(names()).toContain('.hidden')
    await press('Hide hidden files')

    await fire(row('Album'), 'dblclick')
    expect(callsTo('GET', '/api/v1/files/shares/1/folder').at(-1)!.query.get('path')).toBe('Album')
    await press('Up one folder')
    expect(names()).toContain('b.txt')
    await press('Back')
    expect(names()).toEqual(['c.png'])
    await press('Forward')
    expect(names()).toContain('b.txt')
    await press('Up one folder')
    expect(page()).toContain('Folder on the volume')
    await key('Backspace')
    expect(names()).toEqual(['media', 'photos'])
    await key('ArrowLeft', { altKey: true })
    expect(names()).toContain('b.txt')

    await click('Size')
    expect(names()).toEqual(['Album', 'link', 'data.bin', 'b.txt', `bad-\uFFFD.txt`, 'a.jpg'])
    await click('Size')
    expect(names()[1]).toBe('a.jpg')
    await click('Type')
    expect(page()).toContain('TXT file')
    await type('input[type="search"]', 'a.j')
    expect(names()).toEqual(['a.jpg'])
  })

  it('shows names that are not text, never to act on', async () => {
    serve()
    await show()
    await goTo('photos')
    const bad = row(`bad-�.txt`)
    expect(bad.querySelector('input')).toBeNull()
    await fire(bad, 'click')
    expect(await disabled('Rename')).toBe(true)
  })

  it('opens previews and saves files and folders', async () => {
    serve()
    await show()
    await goTo('photos')
    await fire(row('a.jpg'), 'dblclick')
    expect(document.body.querySelector('[role="dialog"]')!.textContent).toContain('a.jpg')
    await press('Close')
    await fire(row('data.bin'), 'dblclick')
    expect(saved).toEqual(['/api/v1/files/shares/1/download?path=data.bin'])
    await fire(row('Album'), 'click')
    await use('Download')
    expect(saved.at(-1)).toBe('/api/v1/files/shares/1/archive?path=Album')
  })
})

describe('while a folder loads', () => {
  it('shows none of the folder before, so nothing there can be acted on', async () => {
    serve()
    await show()
    await goTo('photos')
    let arrive: (value: unknown) => void = () => undefined
    on('GET', '/api/v1/files/shares/1/folder', ({ query }) =>
      query.get('path') === 'Album'
        ? new Promise((resolve) => (arrive = resolve))
        : folder('', [entry('Album', 'directory')]),
    )
    await fire(row('Album'), 'dblclick')
    expect(crumbs()).toContain('Album')
    expect(names()).toEqual([])
    expect(document.body.querySelector('[data-testid="loading"]')).not.toBeNull()
    // Not yet known to be empty either.
    expect(page()).not.toContain('This folder is empty')

    arrive(folder('Album', [entry('c.png')]))
    await settle()
    expect(names()).toEqual(['c.png'])
    expect(document.body.querySelector('[data-testid="loading"]')).toBeNull()
  })
})

describe('searching', () => {
  /** Types `text` and waits until the NAS is asked. */
  async function search(text: string): Promise<void> {
    await type('input[type="search"]', text)
    await new Promise((resolve) => setTimeout(resolve, 350))
    await settle()
  }
  function found(path: string) {
    const name = path.split('/').pop()!
    return { path, ...entry(name, name.includes('.') ? 'file' : 'directory') }
  }

  it('looks below the folder on the NAS and opens what it found where it is', async () => {
    serve()
    on('GET', '/api/v1/files/shares/1/search', ({ query }) => ({
      path: query.get('path'),
      entries:
        query.get('text') === 'many'
          ? [found('Album/c.png')]
          : [found('Album/beach.jpg'), found('Album/2024/Beach'), found('a.jpg')],
      stopped: query.get('text') === 'many' ? 'results' : null,
    }))
    await show()
    await goTo('photos')

    await search('beach')
    const asked = callsTo('GET', '/api/v1/files/shares/1/search').at(-1)!.query
    expect([asked.get('path'), asked.get('text'), asked.get('hidden')]).toEqual(['', 'beach', null])
    expect(names()).toEqual(['Beach', 'a.jpg', 'beach.jpg'])
    expect(page()).toContain('In folder')
    expect(page()).toContain('3 entries named like “beach” below this folder')
    expect(row('beach.jpg').textContent).toContain('Album')

    await fire(row('beach.jpg'), 'click')
    await menu(row('beach.jpg'), 'Open its folder')
    expect(callsTo('GET', '/api/v1/files/shares/1/folder').at(-1)!.query.get('path')).toBe('Album')
    expect((document.body.querySelector('input[type="search"]') as HTMLInputElement).value).toBe('')

    await press('Show hidden files')
    await search('many')
    const again = callsTo('GET', '/api/v1/files/shares/1/search').at(-1)!.query
    expect([again.get('path'), again.get('hidden')]).toEqual(['Album', 'true'])
    expect(page()).toContain('The first 1 found')
    await click('Clear the search')
    expect(names()).toContain('c.png')
  })

  it('says when the search fails, and filters what is shown meanwhile', async () => {
    serve()
    on('GET', '/api/v1/files/shares/1/search', () => problem(422, 'invalid_operation'))
    await show()
    await goTo('photos')
    await search('a.j')
    expect(page()).toContain('The search failed')
    expect(names()).toEqual(['a.jpg'])
  })
})

describe('choosing and acting', () => {
  it('chooses with clicks, Ctrl, Shift and Ctrl+A; the context menu follows', async () => {
    serve()
    await show()
    await goTo('photos')
    expect(await disabled('Rename')).toBe(true)
    await fire(row('b.txt'), 'click')
    expect(await disabled('Rename')).toBe(false)
    await fire(row('a.jpg'), 'click', { ctrlKey: true })
    expect(await disabled('Rename')).toBe(true)
    expect(await disabled('Delete')).toBe(false)
    await fire(row('link'), 'click', { shiftKey: true })
    expect(rows().filter((r) => r.getAttribute('aria-selected') === 'true')).toHaveLength(4)
    await key('a', { ctrlKey: true })
    // Every entry but the one whose name is not text (and the hidden one).
    expect(rows().filter((r) => r.getAttribute('aria-selected') === 'true')).toHaveLength(5)
    await key('a', { ctrlKey: true })
    expect(rows().filter((r) => r.getAttribute('aria-selected') === 'true')).toHaveLength(0)
    await fire(row('Album'), 'click')
    await key('ArrowDown')
    expect(row('a.jpg').getAttribute('aria-selected')).toBe('true')
  })

  it('moves the focus with the arrow keys, so Enter opens the entry chosen', async () => {
    serve()
    const scrolled = vi.fn()
    Element.prototype.scrollIntoView = scrolled
    await show()
    await goTo('photos')
    const focusedKey = () =>
      document.activeElement?.closest<HTMLElement>('[data-key]')?.dataset.key ?? null
    const typed = async (name: string) => {
      document.activeElement!.dispatchEvent(
        new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true }),
      )
      await settle()
    }
    // A click gives the entry's button the focus.
    const first = row('Album').querySelector('button')!
    first.focus()
    await fire(first, 'click')
    await typed('ArrowDown')
    expect(focusedKey()).toBe('1:a.jpg')
    expect(row('a.jpg').getAttribute('aria-selected')).toBe('true')
    expect(scrolled).toHaveBeenCalledWith({ block: 'nearest' })
    await typed('ArrowUp')
    await typed('Enter')
    expect(names()).toEqual(['c.png'])
    // The entry with the focus is gone with its folder: the keys still work.
    await typed('ArrowDown')
    expect(focusedKey()).toBe('1:Album/c.png')
  })

  it('adds a favourite to those there are, also before they were read', async () => {
    serve()
    let answered = false
    on('GET', '/api/v1/files/favourites', () => {
      if (!answered) {
        answered = true
        return problem(503, 'unavailable')
      }
      return [{ share_id: 3, path: 'Films', share_name: 'media' }]
    })
    await show()
    await goTo('photos')
    await fire(row('Album'), 'click')
    await use('Add to favourites')
    expect(callsTo('PUT', '/api/v1/files/favourites').map((call) => call.body)).toEqual([
      {
        favourites: [
          { share_id: 3, path: 'Films' },
          { share_id: 1, path: 'Album' },
        ],
      },
    ])
  })

  it('changes no favourites while they cannot be read', async () => {
    serve()
    on('GET', '/api/v1/files/favourites', () => problem(503, 'unavailable'))
    await show()
    await goTo('photos')
    await fire(row('Album'), 'click')
    await use('Add to favourites')
    expect(callsTo('PUT', '/api/v1/files/favourites')).toHaveLength(0)
    expect(useNotifications().items.some((item) => item.kind === 'error')).toBe(true)
  })

  it('makes folders, renames and deletes, from the context menu and by keys', async () => {
    serve()
    await show()
    await goTo('photos')
    await use('New folder')
    await type('#file-name', 'New')
    await confirm('Create')
    expect(callsTo('POST', '/api/v1/files/shares/1/folders')[0]!.body).toEqual({ path: 'New' })

    await fire(row('b.txt'), 'click')
    await key('F2')
    expect(document.body.querySelector<HTMLInputElement>('#file-name')!.value).toBe('b.txt')
    await type('#file-name', 'c.txt')
    await confirm('Rename')
    expect(callsTo('POST', '/api/v1/files/shares/1/rename')[0]!.body).toEqual({
      path: 'b.txt',
      name: 'c.txt',
    })

    await fire(row('b.txt'), 'click')
    await key('Delete')
    expect(page()).toContain('Move to the recycle bin?')
    await confirm('Delete')
    expect(callsTo('POST', '/api/v1/files/shares/1/delete')[0]!.body).toEqual({ paths: ['b.txt'] })
    expect(notified('Deleting 1 item')).toBe(true)
  })

  it('copies through the context menu and pastes by keys into another folder', async () => {
    serve()
    await show()
    await goTo('photos')
    await menu(row('a.jpg'), 'Copy')
    expect(page()).toContain('1 item copied')
    await fire(row('Album'), 'dblclick')
    await key('v', { ctrlKey: true })
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')[0]!.body).toEqual({
      mode: 'copy',
      paths: ['a.jpg'],
      target_share: 1,
      target_path: 'Album',
    })
    await press('Forget the copied items')
    expect(page()).not.toContain('item copied')

    await fire(row('c.png'), 'click')
    await key('x', { ctrlKey: true })
    await goTo('photos')
    await use('Paste')
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')[1]!.body).toMatchObject({
      mode: 'move',
      paths: ['Album/c.png'],
      target_path: '',
    })
  })

  it('acts on a folder of the tree from its context menu', async () => {
    serve()
    await show()
    await press('Show the folders in photos')
    await menu(treeButton('Album'), 'New folder')
    await type('#file-name', 'Inner')
    await confirm('Create')
    expect(callsTo('POST', '/api/v1/files/shares/1/folders')[0]!.body).toEqual({
      path: 'Album/Inner',
    })
    await menu(treeButton('Album'), 'Add to favourites')
    expect(callsTo('PUT', '/api/v1/files/favourites')[0]!.body).toEqual({
      favourites: [{ share_id: 1, path: 'Album' }],
    })
  })

  it('moves what is dropped on a folder, copies with Ctrl, and uploads files dropped', async () => {
    serve()
    await show()
    await goTo('photos')
    // While dragged, the pointer and the folder say what a drop would do.
    await fire(row('b.txt'), 'dragstart')
    const over = dropEvent({ entries: { share: 1, paths: ['b.txt'] } }, {}, 'dragover')
    row('Album').dispatchEvent(over)
    await settle()
    expect(over.dataTransfer.dropEffect).toBe('move')
    expect(page()).toContain('Move here (Ctrl copies)')
    const copying = dropEvent(
      { entries: { share: 1, paths: ['b.txt'] } },
      { ctrlKey: true },
      'dragover',
    )
    row('Album').dispatchEvent(copying)
    await settle()
    expect(copying.dataTransfer.dropEffect).toBe('copy')
    expect(page()).toContain('Copy here (Shift moves)')
    row('Album').dispatchEvent(dropEvent({ files: [] }, {}, 'dragover'))
    await settle()
    expect(page()).toContain('Drop files here to upload them')

    row('Album').dispatchEvent(dropEvent({ entries: { share: 1, paths: ['b.txt'] } }))
    await settle()
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')[0]!.body).toMatchObject({
      mode: 'move',
      paths: ['b.txt'],
      target_path: 'Album',
    })
    row('Album').dispatchEvent(
      dropEvent({ entries: { share: 1, paths: ['b.txt'] } }, { ctrlKey: true }),
    )
    await settle()
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')[1]!.body).toMatchObject({
      mode: 'copy',
    })
    row('Album').dispatchEvent(dropEvent({ entries: { share: 1, paths: ['Album'] } }))
    await settle()
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')).toHaveLength(2)

    const entries = document.body.querySelector('[aria-label="Entries"]')!
    entries.dispatchEvent(dropEvent({ files: [new File(['x'], 'new.txt')] }))
    await settle()
    expect(FakeUpload.sent[0]!.url).toContain('/api/v1/files/shares/1/upload?path=&name=new.txt')
    FakeUpload.sent[0]!.answer(204)
    await settle()
    expect(page()).not.toContain('Uploading new.txt')
  })

  it('uploads what is picked, asking before replacing', async () => {
    serve()
    await show()
    await goTo('photos')
    await use('Upload')
    const input = document.body.querySelector<HTMLInputElement>('input[type="file"]')!
    Object.defineProperty(input, 'files', {
      value: [new File(['x'], 'b.txt'), new File(['y'], 'z.txt')],
      configurable: true,
    })
    input.dispatchEvent(new Event('change'))
    await settle()
    expect(page()).toContain('This folder already contains: b.txt.')
    await confirm('Replace')
    expect(FakeUpload.sent.map((u) => u.url)).toEqual([
      '/api/v1/files/shares/1/upload?path=&name=b.txt&replace=true',
      '/api/v1/files/shares/1/upload?path=&name=z.txt&replace=false',
    ])
    FakeUpload.sent[0]!.answer(500, '{"code":"internal"}')
    await settle()
    await press('Dismiss')
    await press('Cancel the upload')
    expect(document.body.querySelector('[aria-label="Dismiss"]')).toBeNull()
  })

  it('keeps what is read only from being changed', async () => {
    serve()
    await show()
    await goTo('media')
    await fire(row('film.mkv'), 'click')
    expect(await disabled('Delete')).toBe(true)
    expect(await disabled('Upload')).toBe(true)
    expect(await disabled('Copy')).toBe(false)
  })

  it('tells what an entry is, asking the NAS for its times and owner', async () => {
    serve()
    on('GET', '/api/v1/files/shares/1/facts', ({ query }) => ({
      path: query.get('path'),
      folder: false,
      bytes: 7,
      files: 0,
      folders: 0,
      hidden: 0,
      stopped: null,
      created: 1_690_000_000,
      modified: 1_700_000_100,
      owner: 'bob',
    }))
    await show()
    await goTo('photos')
    await fire(row('b.txt'), 'click')
    await use('Properties')
    const dialog = document.body.querySelector('[role="dialog"]')!.textContent
    expect(dialog).toContain('TXT file')
    expect(dialog).toContain('photos/b.txt')
    expect(dialog).toContain('7 B')
    expect(dialog).toContain('Created')
    expect(dialog).toContain('bob')
    expect(callsTo('GET', '/api/v1/files/shares/1/facts')[0]!.query.get('path')).toBe('b.txt')
  })
})

describe('recycle bins and previous versions', () => {
  it('gathers the person’s bins, restores from them and empties them', async () => {
    serve()
    on('GET', '/api/v1/files/shares/0/folder', ({ query }) =>
      query.get('path') === '.recycle/anna' ? problem(404, 'not_found') : folder('', []),
    )
    await show()
    await goTo('Recycle bin')
    expect(names()).toEqual(['old.txt'])
    expect(page()).toContain('Deleted from')
    await fire(row('old.txt'), 'click')
    await use('Restore')
    expect(callsTo('POST', '/api/v1/files/shares/1/restore')[0]!.body).toEqual({
      paths: ['.recycle/anna/old.txt'],
    })
    await use('Empty the recycle bin')
    await confirm('Empty the recycle bin')
    expect(callsTo('POST', '/api/v1/files/shares/1/delete')[0]!.body).toEqual({
      paths: ['.recycle/anna/old.txt'],
    })
  })

  it('opens folders in a bin, restores and deletes at any depth, and goes back up', async () => {
    serve()
    on('GET', '/api/v1/files/shares/0/folder', ({ query }) =>
      query.get('path') === '.recycle/anna' ? problem(404, 'not_found') : folder('', []),
    )
    on('GET', '/api/v1/files/shares/1/folder', ({ query }) => {
      const path = query.get('path')
      if (path === '.recycle/anna') return folder(path, [entry('Album', 'directory')])
      if (path === '.recycle/anna/Album') return folder(path, [entry('2024', 'directory')])
      if (path === '.recycle/anna/Album/2024') return folder(path, [entry('deep.jpg')])
      return folder(path ?? '', [])
    })
    await show()
    await goTo('Recycle bin')
    await fire(row('Album'), 'dblclick')
    expect(callsTo('GET', '/api/v1/files/shares/1/folder').at(-1)!.query.get('path')).toBe(
      '.recycle/anna/Album',
    )
    await fire(row('2024'), 'dblclick')
    expect(names()).toEqual(['deep.jpg'])
    expect(row('deep.jpg').textContent).toContain('photos/Album/2024')
    const crumbs = document.body.querySelector('[aria-label="Location"]')!.textContent
    expect(crumbs).toContain('Recycle bin')
    expect(crumbs).toContain('photos')
    expect(crumbs).toContain('2024')

    await fire(row('deep.jpg'), 'click')
    expect((await offered('Empty the recycle bin')).shown).toBe(true)
    expect(await disabled('Empty the recycle bin')).toBe(true)
    await use('Restore')
    expect(callsTo('POST', '/api/v1/files/shares/1/restore')[0]!.body).toEqual({
      paths: ['.recycle/anna/Album/2024/deep.jpg'],
    })
    await fire(row('deep.jpg'), 'click')
    await use('Delete')
    await confirm('Delete')
    expect(callsTo('POST', '/api/v1/files/shares/1/delete')[0]!.body).toEqual({
      paths: ['.recycle/anna/Album/2024/deep.jpg'],
    })

    await press('Up one folder')
    expect(names()).toEqual(['2024'])
    await press('Up one folder')
    await press('Up one folder')
    expect(names()).toEqual(['Album'])
    expect(document.body.querySelector('[aria-label="Location"]')!.textContent?.trim()).toBe(
      'Recycle bin',
    )
  })

  it('looks into a snapshot and copies back from it', async () => {
    serve()
    await show()
    await goTo('photos')
    await use('Previous versions')
    expect(page()).toContain('before')
    await confirm('Open')
    expect(page()).toContain('As it was on')
    expect(callsTo('GET', '/api/v1/files/shares/1/folder').at(-1)!.query.get('snapshot')).toBe(
      SNAPSHOT,
    )
    await fire(row('b.txt'), 'click')
    await use('Copy back')
    expect(
      callsTo('POST', `/api/v1/files/shares/1/snapshots/${SNAPSHOT}/restore`)[0]!.body,
    ).toEqual({
      paths: ['b.txt'],
    })
    await click('Back to now')
    expect(page()).not.toContain('As it was on')
  })

  it('refreshes when a job of the files is over', async () => {
    serve()
    await show()
    const before = callsTo('GET', '/api/v1/files/shares/0/folder').length
    useJobsStore().update(job(1, 'files.copy', { state: 'succeeded' }))
    await settle()
    expect(callsTo('GET', '/api/v1/files/shares/0/folder').length).toBeGreaterThan(before)
  })

  it('reads the folder shown and the volumes again by themselves', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      serve()
      await show()
      const folders = callsTo('GET', '/api/v1/files/shares/0/folder').length
      const volumes = callsTo('GET', '/api/v1/files/volumes').length
      await vi.advanceTimersByTimeAsync(FOLDER_POLL_MS)
      await settle()
      expect(callsTo('GET', '/api/v1/files/shares/0/folder').length).toBeGreaterThan(folders)
      await vi.advanceTimersByTimeAsync(VOLUMES_POLL_MS)
      await settle()
      expect(callsTo('GET', '/api/v1/files/volumes').length).toBeGreaterThan(volumes)
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('the personal folders of every account', () => {
  it('are listed for administrators, their own opening as the personal folder', async () => {
    serve(true)
    await show(true)
    await press('Show the folders in Personal folders')
    expect(treeButton('anna')).toBeTruthy()
    const bob = privateButton('bob')
    expect(bob.querySelector('.lucide-folder-lock')).not.toBeNull()
    expect(bob.closest('[role="treeitem"] > div')!.className).toContain('text-muted-foreground')

    await goTo('anna')
    expect(names()).toEqual(['Docs', 'notes.txt'])
    expect(crumbs()).toEqual(['Personal folder'])
  })

  it('say kindly that another account’s is private, without asking the NAS', async () => {
    serve(true)
    await show(true)
    await press('Show the folders in Personal folders')
    const before = callsTo('GET', '/api/v1/files/shares/0/folder').length
    privateButton('bob').click()
    await settle()

    const state = document.body.querySelector('[data-testid="private-folder"]')!
    expect(state.textContent).toContain('No access')
    expect(state.textContent).toContain('bob’s personal folder is private.')
    expect(document.body.querySelector('[role="alert"]')).toBeNull()
    expect(useNotifications().items).toEqual([])
    expect(callsTo('GET', '/api/v1/files/shares/0/folder').length).toBe(before)
    expect(crumbs()).toEqual(['Volume 1 · tank', 'Personal folders', 'bob'])

    await press('Up one folder')
    expect(crumbs()).toEqual(['Volume 1 · tank', 'Personal folders'])
  })

  it('are listed on the right too, to open and nothing else', async () => {
    serve(true)
    await show(true)
    await goTo('Personal folders')
    expect(names()).toEqual(['anna', 'bob'])
    expect(page()).toContain('Personal folder')
    expect(row('bob').className).toContain('text-muted-foreground')
    expect(row('bob').getAttribute('draggable')).toBe('false')

    await fire(row('bob'), 'click')
    const offered = (await menuHere()).map((item) => item.textContent?.trim())
    await closeMenu()
    expect(offered).toEqual(['OpenEnter'])
    await key('Delete')
    expect(callsTo('POST', '/api/v1/files/shares/0/delete')).toEqual([])
    await key('Enter')
    expect(document.body.querySelector('[data-testid="private-folder"]')).not.toBeNull()

    await press('Back')
    await fire(row('anna'), 'dblclick')
    expect(names()).toEqual(['Docs', 'notes.txt'])
  })

  it('are not shown to those who do not manage shares, so other names stay unknown', async () => {
    serve()
    await show()
    expect(() => treeButton('Personal folders')).toThrow()
    expect(page()).not.toContain('bob')
    expect(treeButton('Personal folder')).toBeTruthy()
  })
})

describe('folders on a volume', () => {
  it('lists them for administrators, those they cannot open marked', async () => {
    serve(true)
    await show(true)
    await goTo('Volume 1 · tank')
    expect(names()).toEqual(['media', 'photos', 'secret'])
    expect(page()).toContain('Shared folder')
    expect(page()).toContain('Folder on the volume')
    await fire(row('secret'), 'click')
    expect(await disabled('Open')).toBe(true)
    expect(treeButton('secret').disabled).toBe(true)
  })

  it('makes one, off the network and for its maker only', async () => {
    serve(true)
    await show(true)
    await goTo('Volume 1 · tank')
    await use('New folder')
    expect(page()).toContain('A folder directly on a volume')
    await type('#file-name', 'docker')
    await confirm('Create')
    expect(callsTo('POST', '/api/v1/shares')[0]!.body).toEqual({
      name: 'docker',
      description: null,
      pool: 'tank',
      shared: false,
      recycle_bin: true,
      access: [{ kind: 'account', id: 7, access: 'read_write' }],
    })
  })

  it('shares one on the network and stops sharing another', async () => {
    serve(true)
    await show(true)
    await goTo('Volume 1 · tank')
    await fire(row('media'), 'click')
    await use('Share on the network')
    expect(callsTo('PATCH', '/api/v1/shares/3')[0]!.body).toEqual({ shared: true })
    expect(notified('media is shared on the network now')).toBe(true)
    await menu(row('photos'), 'Stop sharing')
    expect(callsTo('PATCH', '/api/v1/shares/1')[0]!.body).toEqual({ shared: false })
  })

  it('sets its properties in tabs, and deletes it by its name', async () => {
    serve(true)
    await show(true)
    await goTo('Volume 1 · tank')
    await fire(row('photos'), 'click')
    await use('Properties')
    expect(page()).toContain('Properties of photos')
    await click('Permissions')
    expect(page()).toContain('Over SMB and in Files; NFS goes by computer instead.')
    await click('Sharing')
    const shared = [
      ...document.body.querySelectorAll<HTMLLabelElement>('[role="dialog"] label'),
    ].find((l) => l.textContent?.includes('Share on the network'))!
    shared.querySelector('input')!.click()
    await settle()
    await confirm('Save')
    expect(callsTo('PATCH', '/api/v1/shares/1')[0]!.body).toMatchObject({
      shared: false,
      recycle_bin: true,
    })

    await fire(row('media'), 'click')
    await use('Delete')
    expect(page()).toContain('Delete media?')
    await type('#folder-confirm', 'media')
    await confirm('Delete the folder and all files')
    expect(callsTo('POST', '/api/v1/shares/3/delete')[0]!.body).toEqual({ confirm: 'media' })
  })

  it('offers managing the snapshots of one to administrators', async () => {
    serve(true)
    answer('GET', '/api/v1/shares/1/snapshots', { snapshots: [], schedules: [] })
    await show(true)
    await goTo('photos')
    await use('Previous versions')
    await confirm('Manage snapshots')
    expect(page()).toContain('Snapshots of photos')
  })
})

describe('removable drives', () => {
  const STICK = '/api/v1/files/removable/1A2B-3C4D'

  function stick(state: 'mounted' | 'ejected' | 'failed' = 'mounted') {
    return {
      id: '1A2B-3C4D',
      label: 'STICK',
      filesystem: 'fat',
      device: 'sdf1',
      disk: 'sdf',
      model: 'TEST Stick',
      size_bytes: 32_000_000_000,
      state,
      read_only: false,
      path: state === 'mounted' ? '/run/zendiloos-removable/1A2B-3C4D' : null,
      used_bytes: state === 'mounted' ? 1_000_000 : null,
      available_bytes: state === 'mounted' ? 31_000_000_000 : null,
      problem: state === 'failed' ? 'the file system is damaged' : null,
    }
  }

  function serveDrives(state: 'mounted' | 'ejected' | 'failed' = 'mounted'): void {
    serve(true)
    answer('GET', '/api/v1/storage/removable', [stick(state)])
    on('GET', `${STICK}/folder`, ({ query }) =>
      (query.get('path') ?? '') === ''
        ? folder('', [entry('song.mp3', 'file', { size: 4 }), entry('Photos', 'directory')])
        : folder(query.get('path') ?? '', []),
    )
    on('POST', `${STICK}/transfer`, () => job(11, 'files.copy'))
    on('POST', `${STICK}/delete`, () => job(12, 'files.delete'))
    on('POST', '/api/v1/storage/removable/1A2B-3C4D/eject', () => null)
    on('POST', '/api/v1/storage/removable/1A2B-3C4D/mount', () => stick())
  }

  async function showWithDrives() {
    const wrapper = mountApp(FileExplorer, {
      props: { userName: 'anna', accountId: 7, canManage: true, canManageStorage: true },
    })
    await settle()
    return wrapper
  }

  function node(name: string): HTMLElement {
    const found = [...document.body.querySelectorAll<HTMLButtonElement>('aside button')].find((b) =>
      b.textContent?.trim().startsWith(name),
    )
    if (!found) throw new Error(`no ${name} in the tree`)
    return found.parentElement!
  }

  it('are shown only to those who manage storage', async () => {
    serve(true)
    await show(true)
    expect(page()).not.toContain('External drives')
    expect(callsTo('GET', '/api/v1/storage/removable')).toHaveLength(0)
  })

  it('are opened, and their files copied into a folder on a volume and back', async () => {
    serveDrives()
    await showWithDrives()
    expect(page()).toContain('External drives')
    await goTo('STICK')
    expect(names()).toEqual(['Photos', 'song.mp3'])
    expect(page()).not.toContain('Add to favourites')

    await fire(row('song.mp3'), 'click')
    await key('c', { ctrlKey: true })
    await goTo('photos')
    await key('v', { ctrlKey: true })
    expect(callsTo('POST', `${STICK}/transfer`)[0]!.body).toEqual({
      mode: 'copy',
      paths: ['song.mp3'],
      target_share: 1,
      target_path: '',
    })

    // Dragged onto the drive in the tree: it lights up, then gets a copy,
    // as another place does; with Shift it is moved.
    await fire(row('b.txt'), 'dragstart')
    const target = node('STICK')
    const over = dropEvent({ entries: { share: 1, paths: ['b.txt'] } }, {}, 'dragover')
    target.dispatchEvent(over)
    await settle()
    expect(target.dataset.over).toBe('true')
    expect(over.dataTransfer.dropEffect).toBe('copy')
    target.dispatchEvent(dropEvent({ entries: { share: 1, paths: ['b.txt'] } }))
    await settle()
    expect(target.dataset.over).toBeUndefined()
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')[0]!.body).toEqual({
      mode: 'copy',
      paths: ['b.txt'],
      target_drive: '1A2B-3C4D',
      target_path: '',
    })
    const moving = dropEvent(
      { entries: { share: 1, paths: ['b.txt'] } },
      { shiftKey: true },
      'dragover',
    )
    target.dispatchEvent(moving)
    expect(moving.dataTransfer.dropEffect).toBe('move')
    target.dispatchEvent(dropEvent({ entries: { share: 1, paths: ['b.txt'] } }, { shiftKey: true }))
    await settle()
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')[1]!.body).toMatchObject({
      mode: 'move',
      target_drive: '1A2B-3C4D',
    })
  })

  it('delete for good and upload onto the drive', async () => {
    serveDrives()
    await showWithDrives()
    await goTo('STICK')
    await fire(row('song.mp3'), 'click')
    await use('Delete')
    expect(page()).toContain('for good')
    await confirm('Delete')
    expect(callsTo('POST', `${STICK}/delete`)[0]!.body).toEqual({ paths: ['song.mp3'] })

    const entries = document.body.querySelector('[aria-label="Entries"]')!
    entries.dispatchEvent(dropEvent({ files: [new File(['x'], 'new.txt')] }))
    await settle()
    expect(FakeUpload.sent[0]!.url).toContain(`${STICK}/upload?path=&name=new.txt`)
  })

  it('are ejected from the tree, saying when files are still open', async () => {
    serveDrives()
    await showWithDrives()
    on('POST', '/api/v1/storage/removable/1A2B-3C4D/eject', () => problem(409, 'drive_in_use'))
    await menu(node('STICK'), 'Eject')
    expect(notified('still open')).toBe(true)
    // A backup that writes to it is named.
    on('POST', '/api/v1/storage/removable/1A2B-3C4D/eject', () =>
      problem(409, 'drive_in_use', 'the backup task photos'),
    )
    await menu(node('STICK'), 'Eject')
    expect(notified('(the backup task photos)')).toBe(true)
    // Powered off, it is gone from the list once asked again.
    on('POST', '/api/v1/storage/removable/1A2B-3C4D/eject', () => {
      answer('GET', '/api/v1/storage/removable', [])
      return null
    })
    await goTo('STICK')
    expect(names()).toContain('song.mp3')
    await use('Eject')
    expect(callsTo('POST', '/api/v1/storage/removable/1A2B-3C4D/eject').at(-1)!.body).toEqual({
      power_off: true,
    })
    expect(notified('can be pulled out now')).toBe(true)
    // The explorer leaves it, for the personal folder.
    expect(names()).not.toContain('song.mp3')
    expect(names()).toContain('notes.txt')
  })

  it('are mounted again once ejected, and say why one cannot be', async () => {
    serveDrives('ejected')
    await showWithDrives()
    expect(node('STICK').textContent).toContain('Ejected')
    await menu(node('STICK'), 'Mount')
    expect(callsTo('POST', '/api/v1/storage/removable/1A2B-3C4D/mount')).toHaveLength(1)
    expect(notified('is mounted')).toBe(true)
  })

  it('show why one could not be mounted', async () => {
    serveDrives('failed')
    await showWithDrives()
    expect(node('STICK').textContent).toContain('Cannot be mounted')
    expect(node('STICK').querySelector('[title]')!.getAttribute('title')).toBe(
      'the file system is damaged',
    )
  })
})

/** The buttons of the toolbar by their names, each enabled (`true`) or not. */
function toolbar(): Record<string, boolean> {
  const group = document.body.querySelector('[role="group"][aria-label="Actions"]')!
  return Object.fromEntries(
    [...group.querySelectorAll('button')].map((b) => [b.getAttribute('aria-label'), !b.disabled]),
  )
}
function toolbarButton(name: string): HTMLButtonElement {
  const group = document.body.querySelector('[role="group"][aria-label="Actions"]')!
  const found = group.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)
  if (!found) throw new Error(`no ${name} in the toolbar: ${Object.keys(toolbar()).join(', ')}`)
  return found
}
async function opened(label: string): Promise<HTMLElement[]> {
  const trigger = document.body.querySelector<HTMLElement>(`[aria-label="${label}"]`)!
  trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  await settle()
  return [...document.body.querySelectorAll<HTMLElement>('[role="menuitem"]')]
}
/** What "More" offers: each name, and whether it is greyed out. */
async function more(): Promise<[string, boolean][]> {
  const items = await opened('More')
  const offered = items.map((i): [string, boolean] => [
    i.querySelector('.flex-1')?.textContent?.trim() ?? '',
    i.hasAttribute('data-disabled'),
  ])
  await closeMenu()
  return offered
}
async function fromMore(label: string): Promise<void> {
  const found = (await opened('More')).find((i) => i.textContent?.trim().startsWith(label))
  if (!found) throw new Error(`More offers no ${label}`)
  found.click()
  await settle()
}

function tiles(): HTMLLIElement[] {
  return [...document.body.querySelectorAll<HTMLLIElement>('[data-view="grid"] > li')]
}
function tileNames(): string[] {
  return tiles().map((t) => t.querySelector('[data-name]')!.textContent.trim())
}
function tile(name: string): HTMLLIElement {
  const found = tiles().find((t) => t.querySelector('[data-name]')!.textContent.trim() === name)
  if (!found) throw new Error(`no tile ${name} among ${tileNames().join(', ')}`)
  return found
}
function chosenTiles(): string[] {
  return tiles()
    .filter((t) => t.dataset.selected === 'true')
    .map((t) => t.querySelector('[data-name]')!.textContent.trim())
}
/** Whether a node of the tree shows, its section unfolded. */
function shows(element: Element): boolean {
  return element.closest('[style*="display: none"]') === null
}
/** Storage that refuses every access, as in some private windows. */
function refuseStorage(): void {
  const refuse = () => {
    throw new DOMException('denied', 'SecurityError')
  }
  vi.spyOn(Storage.prototype, 'getItem').mockImplementation(refuse)
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(refuse)
}

describe('the toolbar', () => {
  it('offers what is used most as buttons, the rest behind More, as the selection allows', async () => {
    serve()
    await show()
    await goTo('photos')
    expect(toolbar()).toEqual({
      Upload: true,
      'New folder': true,
      Download: false,
      Delete: false,
      More: true,
    })
    expect(await more()).toEqual([
      ['Open', true],
      ['Cut', true],
      ['Copy', true],
      ['Paste', true],
      ['Rename', true],
      ['Add to favourites', false],
      ['Previous versions', false],
      ['Properties', false],
    ])

    await fire(row('Album'), 'click')
    expect(toolbar()).toMatchObject({ Download: true, Delete: true })
    toolbarButton('Download').click()
    expect(saved.at(-1)).toBe('/api/v1/files/shares/1/archive?path=Album')

    await fire(row('b.txt'), 'click')
    await fromMore('Rename')
    expect(document.body.querySelector<HTMLInputElement>('#file-name')!.value).toBe('b.txt')
    await press('Close')

    await fire(row('a.jpg'), 'click', { ctrlKey: true })
    expect(toolbar()).toMatchObject({ Download: false, Delete: true })
    expect(toolbarButton('Delete').className).toContain('text-destructive')
    toolbarButton('Delete').click()
    await settle()
    expect(page()).toContain('Move to the recycle bin?')
    await confirm('Delete')
    expect(callsTo('POST', '/api/v1/files/shares/1/delete')[0]!.body).toEqual({
      paths: ['a.jpg', 'b.txt'],
    })
  })

  it('makes folders and uploads into the folder shown', async () => {
    serve()
    await show()
    await goTo('photos')
    toolbarButton('New folder').click()
    await settle()
    await type('#file-name', 'New')
    await confirm('Create')
    expect(callsTo('POST', '/api/v1/files/shares/1/folders')[0]!.body).toEqual({ path: 'New' })

    toolbarButton('Upload').click()
    await settle()
    const input = document.body.querySelector<HTMLInputElement>('input[type="file"]')!
    Object.defineProperty(input, 'files', { value: [new File(['y'], 'z.txt')], configurable: true })
    input.dispatchEvent(new Event('change'))
    await settle()
    expect(FakeUpload.sent.map((u) => u.url)).toEqual([
      '/api/v1/files/shares/1/upload?path=&name=z.txt&replace=false',
    ])
  })

  it('greys out what a read-only folder does not allow, and names undoing', async () => {
    serve()
    answer('GET', '/api/v1/files/favourites', [{ share_id: 3, path: '', share_name: 'media' }])
    await show()
    await goTo('media')
    expect(toolbar()).toMatchObject({ Upload: false, 'New folder': false, Delete: false })
    await fire(row('film.mkv'), 'click')
    expect(toolbar()).toMatchObject({ Download: true, Delete: false })
    expect(await more()).toContainEqual(['Copy', false])
    await fire(document.body.querySelector('[aria-label="Entries"]')!, 'click')
    expect(await more()).toContainEqual(['Remove from favourites', false])
  })

  it('puts restoring and emptying first in the recycle bin', async () => {
    serve()
    on('GET', '/api/v1/files/shares/0/folder', ({ query }) =>
      query.get('path') === '.recycle/anna' ? problem(404, 'not_found') : folder('', []),
    )
    await show()
    await goTo('Recycle bin')
    expect(toolbar()).toEqual({ Restore: false, 'Empty the recycle bin': true, More: false })
    expect((await more()).map(([name]) => name)).toEqual([
      'Open',
      'Download',
      'Delete',
      'Properties',
    ])

    await fire(row('old.txt'), 'click')
    expect(toolbar()).toMatchObject({ Restore: true, More: true })
    toolbarButton('Restore').click()
    await settle()
    expect(callsTo('POST', '/api/v1/files/shares/1/restore')[0]!.body).toEqual({
      paths: ['.recycle/anna/old.txt'],
    })
    toolbarButton('Empty the recycle bin').click()
    await settle()
    await confirm('Empty the recycle bin')
    expect(callsTo('POST', '/api/v1/files/shares/1/delete')[0]!.body).toEqual({
      paths: ['.recycle/anna/old.txt'],
    })
  })

  it('offers nothing in another account’s private folder', async () => {
    serve(true)
    await show(true)
    await press('Show the folders in Personal folders')
    privateButton('bob').click()
    await settle()
    expect(toolbar()).toEqual({})
    expect(document.body.querySelector('[aria-label="Grid view"]')).not.toBeNull()
  })

  it('reads again what is shown and the places', async () => {
    serve()
    await show()
    const folders = callsTo('GET', '/api/v1/files/shares/0/folder').length
    const places = callsTo('GET', '/api/v1/files/volumes').length
    await press('Refresh')
    expect(callsTo('GET', '/api/v1/files/shares/0/folder').length).toBeGreaterThan(folders)
    expect(callsTo('GET', '/api/v1/files/volumes').length).toBeGreaterThan(places)
    expect(document.body.querySelector('[aria-label="Refresh"]')!.getAttribute('aria-busy')).toBe(
      'false',
    )
  })
})

describe('the top bar', () => {
  it('opens the places over the entries in a narrow window; going somewhere closes them', async () => {
    serve()
    await show()
    const aside = () => document.body.querySelector('aside')!
    expect(aside().className).not.toContain('absolute')
    document.body.querySelector<HTMLButtonElement>('button[aria-label="Places"]')!.click()
    await settle()
    expect(aside().className).toContain('absolute')
    await goTo('photos')
    expect(aside().className).not.toContain('absolute')
    expect(names()).toContain('b.txt')
  })

  it('clears the search with Escape', async () => {
    serve()
    await show()
    await goTo('photos')
    await type('input[type="search"]', 'a.j')
    expect(names()).toEqual(['a.jpg'])
    const input = document.body.querySelector<HTMLInputElement>('input[type="search"]')!
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    await settle()
    expect(input.value).toBe('')
    expect(names()).toContain('b.txt')
  })
})

describe('the grid', () => {
  it('shows tiles to choose, open, sort and drop on, and is remembered', async () => {
    serve()
    await show()
    await goTo('photos')
    await press('Grid view')
    expect(localStorage.getItem('zendiloos.files.view')).toBe('grid')
    expect(rows()).toHaveLength(0)
    expect(tileNames()).toEqual(['Album', 'a.jpg', 'b.txt', 'bad-�.txt', 'data.bin', 'link'])
    expect(tile('Album').querySelector('.lucide-folder')).not.toBeNull()
    expect(tile('a.jpg').querySelector('.lucide-file-image')).not.toBeNull()
    expect(tile('bad-�.txt').querySelector('input')).toBeNull()

    await fire(tile('b.txt'), 'click')
    expect(chosenTiles()).toEqual(['b.txt'])
    await fire(tile('a.jpg'), 'click', { ctrlKey: true })
    expect(chosenTiles()).toEqual(['a.jpg', 'b.txt'])
    expect(toolbar()).toMatchObject({ Download: false, Delete: true })
    await fire(tile('link'), 'click', { shiftKey: true })
    expect(chosenTiles()).toEqual(['a.jpg', 'b.txt', 'data.bin', 'link'])
    tile('Album').querySelector('input')!.click()
    await settle()
    expect(chosenTiles()).toContain('Album')
    await fire(tile('bad-�.txt'), 'click')
    expect(chosenTiles()).toHaveLength(5)
    await fire(document.body.querySelector('[data-view="grid"]')!, 'click')
    expect(chosenTiles()).toEqual([])

    await fire(tile('Album'), 'click')
    await key('ArrowRight')
    expect(chosenTiles()).toEqual(['a.jpg'])
    await key('ArrowLeft')
    expect(chosenTiles()).toEqual(['Album'])

    const sizes = await opened('Sort')
    sizes.find((i) => i.textContent?.trim() === 'Size')!.click()
    await settle()
    expect(tileNames()).toEqual(['Album', 'link', 'data.bin', 'b.txt', 'bad-�.txt', 'a.jpg'])

    await menu(tile('b.txt'), 'Rename')
    expect(document.body.querySelector<HTMLInputElement>('#file-name')!.value).toBe('b.txt')
    await press('Close')

    await fire(tile('b.txt'), 'dragstart')
    tile('Album').dispatchEvent(dropEvent({ entries: { share: 1, paths: ['b.txt'] } }))
    await settle()
    expect(callsTo('POST', '/api/v1/files/shares/1/transfer')[0]!.body).toMatchObject({
      mode: 'move',
      paths: ['b.txt'],
      target_path: 'Album',
    })

    await fire(tile('Album'), 'dblclick')
    expect(tileNames()).toEqual(['c.png'])
    const tap = new MouseEvent('pointerup', { bubbles: true })
    Object.defineProperty(tap, 'pointerType', { value: 'touch' })
    tile('c.png').querySelector('button')!.dispatchEvent(tap)
    await settle()
    expect(document.body.querySelector('[role="dialog"]')!.textContent).toContain('c.png')
    await press('Close')

    await press('List view')
    expect(localStorage.getItem('zendiloos.files.view')).toBe('list')
    expect(names()).toEqual(['c.png'])
  })

  it('shows personal folders and where found entries are', async () => {
    serve(true)
    await show(true)
    await press('Grid view')
    await goTo('Personal folders')
    expect(tileNames()).toEqual(['anna', 'bob'])
    expect(tile('bob').className).toContain('text-muted-foreground')
    expect(tile('bob').getAttribute('draggable')).toBe('false')
    expect(tile('anna').querySelector('.lucide-house')).not.toBeNull()
    await fire(tile('bob'), 'dblclick')
    expect(document.body.querySelector('[data-testid="private-folder"]')).not.toBeNull()
  })

  it('opens as last chosen, and as a list when storage refuses', async () => {
    localStorage.setItem('zendiloos.files.view', 'grid')
    serve()
    await show()
    expect(tileNames()).toEqual(['Docs', 'notes.txt'])

    cleanup()
    refuseStorage()
    serve()
    await show()
    expect(names()).toEqual(['Docs', 'notes.txt'])
    await press('Grid view')
    expect(tileNames()).toEqual(['Docs', 'notes.txt'])
  })
})

describe('the sections of the places', () => {
  it('fold away, a volume’s name still going to the volume, and stay folded', async () => {
    serve()
    answer('GET', '/api/v1/files/favourites', [
      { share_id: 1, path: 'Album', share_name: 'photos' },
    ])
    await show()
    expect(shows(treeButton('Personal folder'))).toBe(true)
    treeButton('My files').click()
    await settle()
    expect(treeButton('My files').getAttribute('aria-expanded')).toBe('false')
    expect(shows(treeButton('Personal folder'))).toBe(false)
    expect(shows(treeButton('Album'))).toBe(false)

    await press('Collapse Volume 1 · tank')
    expect(shows(treeButton('photos'))).toBe(false)
    await goTo('Volume 1 · tank')
    expect(names()).toEqual(['media', 'photos'])
    expect(treeButton('Volume 1 · tank').getAttribute('aria-current')).toBe('location')
    expect(JSON.parse(localStorage.getItem('zendiloos.files.collapsedSections')!)).toEqual([
      'mine',
      'volume:1',
    ])

    cleanup()
    serve()
    await show()
    expect(shows(treeButton('Personal folder'))).toBe(false)
    expect(shows(treeButton('photos'))).toBe(false)
    await press('Expand Volume 1 · tank')
    expect(shows(treeButton('photos'))).toBe(true)
  })

  it('are all open when storage refuses, and fold all the same', async () => {
    refuseStorage()
    serve()
    await show()
    expect(shows(treeButton('Personal folder'))).toBe(true)
    treeButton('My files').click()
    await settle()
    expect(shows(treeButton('Personal folder'))).toBe(false)
  })
})
