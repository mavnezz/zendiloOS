import type { VueWrapper } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { click, mountApp, page, press, settle, submit, type } from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'
import type { Disk, Pool, PoolDevice, RaidArray } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'

import StoragePage from './StoragePage.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)

function disk(name: string, extra: Partial<Disk> = {}): Disk {
  return {
    name,
    model: `Disk ${name}`,
    serial: `S-${name}`,
    size_bytes: 4e12,
    media: 'rotational',
    transport: 'sata',
    usage: 'unused',
    id_link: `/dev/disk/by-id/ata-${name}`,
    partitions: [],
    read_only: false,
    removable: false,
    pool: null,
    array: null,
    wwn: null,
    ...extra,
  }
}

function device(name: string, extra: Partial<PoolDevice> = {}): PoolDevice {
  return {
    name,
    guid: `g-${name}`,
    disk: name,
    state: 'online',
    read_errors: 0,
    write_errors: 0,
    checksum_errors: 0,
    replacing: null,
    ...extra,
  }
}

function pool(name: string, extra: Partial<Pool> = {}): Pool {
  return {
    name,
    guid: `pool-${name}`,
    state: 'online',
    layout: 'mirror',
    layout_name: 'mirror',
    redundancy: 1,
    parity: null,
    size_bytes: 4e12,
    allocated_bytes: 1e12,
    used_bytes: 1e12,
    available_bytes: 3e12,
    data_errors: 0,
    mount_point: `/volume1`,
    volume: 1,
    devices: [device('sda'), device('sdb')],
    scan: null,
    ...extra,
  }
}

const array: RaidArray = {
  name: 'md0',
  level: 'raid1',
  health: 'rebuilding',
  size_bytes: 1e12,
  read_only: false,
  devices_total: 2,
  devices_working: 1,
  members: [
    { device: 'sdc1', index: 0, state: 'active' },
    { device: 'sdd1', index: 1, state: 'replacement' },
  ],
  sync: {
    operation: 'recovery',
    percent: 42.5,
    remaining_seconds: 600,
    speed_bytes_per_second: 1e8,
  },
}

type Page = 'pools' | 'disks'

async function open(page: Page, canManage = true): Promise<VueWrapper> {
  const { wrapper } = await mountApp(StoragePage, { props: { page, canManage } })
  return wrapper
}

beforeEach(() => {
  reset()
  on('GET', '/api/v1/storage/enclosure', {
    machine: { vendor: 'QEMU', product: 'Standard PC' },
    source: null,
    chassis: { style: 'plain', panel: null },
    groups: [],
    unplaced: [],
  })
  on('GET', '/api/v1/storage/enclosure/models', [])
  on('GET', '/api/v1/storage/locate', [])
  on('GET', '/api/v1/storage/inventory', [])
  on('GET', '/api/v1/storage/disks', [
    disk('sda', { usage: 'pool_member', pool: 'tank' }),
    disk('sdb', { usage: 'pool_member', pool: 'tank', media: 'solid_state', transport: 'nvme' }),
    disk('sdc'),
    disk('sdd', {
      usage: 'foreign',
      partitions: [
        { name: 'sdd1', size_bytes: 4e12, filesystem: 'ext4', label: 'old', mount_points: [] },
      ],
    }),
    disk('sde', { usage: 'system', id_link: null }),
  ])
  on('GET', '/api/v1/storage/pools', [
    pool('tank', {
      scan: {
        kind: 'scrub',
        state: 'running',
        percent: 40,
        paused: false,
        bytes_per_second: 2e8,
        seconds_left: 3600,
        errors: 0,
        started_at: 1_790_000_000,
        finished_at: null,
      },
      data_errors: 2,
    }),
    pool('cold', {
      layout: 'raidz',
      layout_name: 'raidz1',
      volume: 2,
      state: 'degraded',
      devices: [
        device('sdf', { state: 'faulted', read_errors: 3 }),
        device('sdg', { replacing: 'new' }),
      ],
      scan: {
        kind: 'resilver',
        state: 'finished',
        percent: 100,
        paused: false,
        errors: 1,
        started_at: 1_790_000_000,
        finished_at: 1_790_003_600,
      },
    }),
    pool('foreign', {
      volume: null,
      scan: {
        kind: 'scrub',
        state: 'canceled',
        percent: 10,
        paused: false,
        errors: 0,
        started_at: 1,
        finished_at: 2,
      },
    }),
  ])
  on('GET', '/api/v1/storage/arrays', [array])
  on('GET', '/api/v1/storage/self-test-plans', {
    plans: [{ kind: 'short', frequency: 'weekly', hour: 3, disks: [] }],
  })
  on('GET', '/api/v1/storage/overview', {
    pools: 2,
    disks: 5,
    used_bytes: 1e12,
    available_bytes: 3e12,
    verdict: 'warning',
    concerns: [
      { code: 'pool_degraded', params: { pool: 'cold', state: 'degraded' }, severity: 'warning' },
    ],
  })
})

describe('the storage pages', () => {
  it('shows pools with their scans, errors and devices', async () => {
    await open('pools')
    expect(page()).toContain('tank')
    expect(page()).toContain('cold')
    expect(page()).toContain(t('storage.vdevState.degraded'))
    expect(page()).toContain('md0')
    expect(page()).toContain('sdd1')
    expect(page()).toContain(t('storage.stopScrub'))
  })

  it('scrubs and stops scrubbing, and says when that fails', async () => {
    on('POST', '/api/v1/storage/pools/tank/scrub/stop', null)
    on('POST', '/api/v1/storage/pools/cold/scrub', problem(409, 'refused', 'busy'))
    await open('pools')
    await click(new RegExp(t('storage.stopScrub')))
    expect(called('POST', '/api/v1/storage/pools/tank/scrub/stop')).toHaveLength(1)
    await click(new RegExp(t('storage.scrubNow')))
    expect(called('POST', '/api/v1/storage/pools/cold/scrub')).toHaveLength(1)
    expect(page()).toContain('busy')
  })

  it('plans and creates a pool', async () => {
    on('POST', '/api/v1/storage/pools/plan', {
      name: 'fast',
      layout: 'mirror',
      redundancy: 1,
      parity: null,
      capacity_bytes: 4e12,
      mount_point: '/volume3',
      volume: 3,
      token: 'plan-1',
      expires_at: 2_000_000_000,
      disks: [
        {
          name: 'sdc',
          id_link: '/dev/disk/by-id/ata-sdc',
          size_bytes: 4e12,
          model: 'Disk sdc',
          serial: 'S-sdc',
          erases: [],
        },
        {
          name: 'sdd',
          id_link: '/dev/disk/by-id/ata-sdd',
          size_bytes: 4e12,
          model: 'Disk sdd',
          serial: 'S-sdd',
          erases: ['sdd1 (ext4, old)'],
        },
      ],
      warnings: [{ code: 'erases_data' }, { code: 'mixed_sizes', unused_bytes: 1e9 }],
    })
    on('POST', '/api/v1/storage/pools', {
      id: 1,
      kind: 'storage.create_pool',
      state: 'running',
      step: 'preparing_disks',
      progress: 0.5,
      created_at: 0,
      updated_at: 0,
    })
    await open('pools')
    await click(new RegExp(t('storage.create.button')))
    for (const box of document.querySelectorAll<HTMLInputElement>(
      '[role="dialog"] input[type="checkbox"]',
    )) {
      box.click()
      await settle()
    }
    await click(t('storage.create.next'))
    await type('#pool-name', 'fast')
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/plan')[0]?.body).toEqual({
      name: 'fast',
      layout: 'mirror',
      disks: ['sdc', 'sdd'],
    })
    expect(page()).toContain('sdd1 (ext4, old)')
    await type('#pool-confirm', 'fast')
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools')[0]?.body).toEqual({
      token: 'plan-1',
      confirm: 'fast',
    })
    // While the pool is made, the section says so instead of staying empty.
    await settle()
    expect(page()).toContain(`${t('storage.steps.preparing_disks')} (50`)
    expect(page()).toContain(`${t('jobs.kinds.storage_create_pool')}`)
  })

  it('shows a refused plan and stays at the name', async () => {
    on('POST', '/api/v1/storage/pools/plan', problem(422, 'disk_unusable', 'sdc is too small'))
    await open('pools')
    await click(new RegExp(t('storage.create.button')))
    document.querySelector<HTMLInputElement>('[role="dialog"] input[type="checkbox"]')!.click()
    await settle()
    await click(t('storage.create.next'))
    await type('#pool-name', 'fast')
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/plan')[0]?.body).toMatchObject({
      layout: 'single',
      disks: ['sdc'],
    })
    expect(page()).toContain('sdc is too small')
    expect(document.querySelector('#pool-name')).not.toBeNull()
  })

  it('destroys a pool once its name is typed', async () => {
    on('POST', '/api/v1/storage/pools/tank/destroy', problem(409, 'pool_in_use', 'share photos'))
    await open('pools')
    document
      .querySelectorAll<HTMLButtonElement>(
        `button[aria-label="${t('storage.destroy.button')}"]`,
      )[0]!
      .click()
    await settle()
    await type('#destroy-confirm', 'tank')
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/tank/destroy')[0]?.body).toEqual({
      confirm: 'tank',
    })
    expect(page()).toContain('share photos')
  })

  it('replaces a disk of a pool', async () => {
    on('POST', '/api/v1/storage/pools/tank/replace/plan', {
      pool: 'tank',
      device: 'g-sda',
      device_name: 'sda',
      token: 'replace-1',
      expires_at: 2_000_000_000,
      disk: {
        name: 'sdc',
        id_link: '/dev/disk/by-id/ata-sdc',
        size_bytes: 4e12,
        model: 'Disk sdc',
        serial: 'S-sdc',
        erases: [],
      },
      warnings: [],
    })
    on('POST', '/api/v1/storage/pools/tank/replace', {
      id: 2,
      kind: 'storage.replace_disk',
      state: 'running',
      created_at: 0,
      updated_at: 0,
    })
    await open('pools')
    await press(t('storage.replaceDisk.button'))
    document.querySelector<HTMLInputElement>('[role="dialog"] input[type="radio"]')!.click()
    await settle()
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/tank/replace/plan')[0]?.body).toEqual({
      device: 'g-sda',
      disk: 'sdc',
    })
    document.querySelector<HTMLInputElement>('[role="dialog"] input[type="checkbox"]')!.click()
    await settle()
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/tank/replace')[0]?.body).toEqual({
      token: 'replace-1',
    })
  })

  it('lists disks, opens one and plans self-tests', async () => {
    on('GET', '/api/v1/storage/disks/sdc/smart', problem(404, 'not_found'))
    const wrapper = await open('disks')
    expect(page()).toContain('Disk sdc')
    expect(page()).toContain(t('storage.selfTestPlans.frequency.weekly'))
    await click(new RegExp(t('storage.selfTestPlans.button')))
    expect(wrapper.findComponent({ name: 'SelfTestPlansDialog' }).props('open')).toBe(true)

    const rows = [...document.querySelectorAll<HTMLElement>('tr')].filter((row) =>
      row.textContent?.includes('Disk sdc'),
    )
    rows[0]!.click()
    await settle()
    expect(wrapper.findComponent({ name: 'DiskDetail' }).exists()).toBe(true)
    await wrapper.setProps({ page: 'pools' })
    await settle()
    expect(wrapper.findComponent({ name: 'DiskDetail' }).exists()).toBe(false)
  })

  it('lists the concerns above the pools and the disks, but not in a disk', async () => {
    on('GET', '/api/v1/storage/disks/sdc/smart', problem(404, 'not_found'))
    const concern =
      'Pool cold is degraded: it works, but with less protection against a disk failing.'
    const wrapper = await open('pools')
    expect(page()).toContain(t('storage.verdict.warning'))
    expect(page()).toContain(concern)
    await wrapper.setProps({ page: 'disks' })
    await settle()
    expect(page()).toContain(concern)

    const rows = [...document.querySelectorAll<HTMLElement>('tr')].filter((row) =>
      row.textContent?.includes('Disk sdc'),
    )
    rows[0]!.click()
    await settle()
    expect(wrapper.findComponent({ name: 'DiskDetail' }).exists()).toBe(true)
    expect(page()).not.toContain(concern)
  })

  it('refreshes everything on request', async () => {
    await open('disks')
    const before = called('GET', '/api/v1/storage/overview').length
    await click(new RegExp(t('storage.refresh')))
    expect(called('GET', '/api/v1/storage/overview').length).toBeGreaterThan(before)
  })

  it('shows nothing to change to those who may only look', async () => {
    await open('pools', false)
    expect(page()).not.toContain(t('storage.scrubNow'))
    expect(document.querySelector(`button[aria-label="${t('storage.destroy.button')}"]`)).toBeNull()
  })
})

describe('disks no longer in the NAS', () => {
  const gone = {
    serial: 'WD-9',
    size_bytes: 4e12,
    first_seen: 1_790_000_000,
    last_seen: 1_800_000_000,
    model: 'WD Red',
    disk: null,
  }

  it('are only forgotten once that is confirmed', async () => {
    on('GET', '/api/v1/storage/inventory', [gone])
    on('DELETE', '/api/v1/storage/inventory/WD-9', null)
    await open('disks')
    await press(t('storage.inventory.forget', { serial: 'WD-9' }))
    expect(called('DELETE', '/api/v1/storage/inventory/WD-9')).toHaveLength(0)
    await click(t('desktop.cancel'))
    expect(called('DELETE', '/api/v1/storage/inventory/WD-9')).toHaveLength(0)
    await press(t('storage.inventory.forget', { serial: 'WD-9' }))
    await click(t('storage.inventory.forgetConfirm'))
    expect(called('DELETE', '/api/v1/storage/inventory/WD-9')).toHaveLength(1)
  })
})

describe('without any pool', () => {
  it('says so to an administrator too, next to the button that makes one', async () => {
    on('GET', '/api/v1/storage/pools', [])
    on('GET', '/api/v1/storage/pools/absent', {
      known: [],
      missing: [],
      foreign: [],
      free_volume: 1,
      not_the_configurations: [],
    })
    await open('pools')
    expect(page()).toContain(t('storage.noPools'))
  })
})

describe('pools to import', () => {
  const found = (name: string, id: string, other_host = false) => ({
    name,
    id,
    state: 'ONLINE',
    other_host,
    can_import: true,
    status: other_host ? 'The pool was last accessed by another system.' : null,
    action: null,
    devices: [{ name: 'ata-QEMU_HARDDISK_QM00007-part1', state: 'ONLINE' }],
    name_taken: false,
  })
  const job = { id: 7, kind: 'storage.import_pool', state: 'running', created_at: 0, updated_at: 0 }

  beforeEach(() => {
    on('GET', '/api/v1/storage/pools/absent', {
      known: [
        {
          pool: { name: 'media', volume: 3, mount_point: '/volume3', shares: ['photos', 'films'] },
          found: found('media', '15378431232141542312'),
        },
        {
          pool: { name: 'old', volume: 4, mount_point: '/volume4', shares: [] },
          found: found('old', '42', true),
        },
      ],
      missing: [{ name: 'cold', volume: 5, mount_point: '/volume5', shares: [] }],
      foreign: [found('stray', '99')],
      free_volume: 6,
    })
    on('POST', '/api/v1/storage/pools/import', job)
  })

  it('lists the pools the configuration names and imports one as its volume', async () => {
    await open('pools')
    expect(page()).toContain(t('storage.imports.title'))
    expect(page()).toContain(t('storage.imports.shares', { names: 'photos, films' }))
    expect(page()).toContain(t('storage.imports.missing', { name: 'cold', volume: 5 }))
    expect(page()).toContain(t('storage.imports.otherHost'))
    document.querySelector<HTMLButtonElement>('li button')!.click()
    await settle()
    expect(page()).toContain(t('storage.imports.dialog.title', { name: 'media' }))
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/import')[0]?.body).toEqual({
      name: 'media',
      id: '15378431232141542312',
      volume: null,
      force: false,
      confirm: null,
    })
  })

  it('imports a pool another machine used last only once its name is typed', async () => {
    await open('pools')
    document.querySelectorAll<HTMLButtonElement>('li button')[1]!.click()
    await settle()
    expect(page()).toContain(t('storage.imports.dialog.otherHost'))
    const force = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
      (button) => button.textContent?.includes(t('storage.imports.dialog.force')),
    )!
    expect(force.disabled).toBe(true)
    await type('#import-confirm', 'old')
    expect(force.disabled).toBe(false)
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/import')[0]?.body).toEqual({
      name: 'old',
      id: '42',
      volume: null,
      force: true,
      confirm: 'old',
    })
  })

  it('adopts a pool the configuration does not name as a free volume, and says why it cannot', async () => {
    on('POST', '/api/v1/storage/pools/import', problem(409, 'volume_taken'))
    await open('pools')
    await click(new RegExp(t('storage.imports.adopt')))
    expect(page()).toContain(t('storage.imports.dialog.adoptTitle', { name: 'stray' }))
    expect(document.querySelector<HTMLInputElement>('#import-volume')!.value).toBe('6')
    await type('#import-volume', '2')
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/import')[0]?.body).toMatchObject({
      name: 'stray',
      volume: 2,
      force: false,
    })
    expect(page()).toContain(t('errors.volume_taken'))
  })

  it('adopts a pool called as the configuration’s only under a name of its own', async () => {
    on('GET', '/api/v1/storage/pools/absent', {
      known: [],
      missing: [{ name: 'media', volume: 3, mount_point: '/volume3', shares: [] }],
      foreign: [{ ...found('media', '66'), name_taken: true }],
      free_volume: 6,
    })
    await open('pools')
    await click(new RegExp(t('storage.imports.adopt')))
    expect(page()).toContain(t('storage.imports.dialog.nameTaken', { name: 'media' }))
    const adopt = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
      (button) => button.textContent?.includes(t('storage.imports.dialog.adoptSubmit')),
    )!
    expect(adopt.disabled).toBe(true)
    await type('#import-rename', 'media')
    expect(adopt.disabled).toBe(true)
    await type('#import-rename', 'media2')
    expect(adopt.disabled).toBe(false)
    await submit('[role="dialog"] form')
    expect(called('POST', '/api/v1/storage/pools/import')[0]?.body).toEqual({
      name: 'media',
      id: '66',
      volume: 6,
      force: false,
      confirm: null,
      rename: 'media2',
    })
  })

  it('takes a pool of the configuration’s name, but another, as its own once confirmed', async () => {
    on('GET', '/api/v1/storage/pools/absent', {
      known: [],
      missing: [],
      foreign: [],
      free_volume: 2,
      not_the_configurations: [
        {
          pool: { name: 'tank', volume: 1, mount_point: '/volume1', shares: ['photos'] },
          guid: '9846106214133009000',
        },
      ],
    })
    on('POST', '/api/v1/storage/pools/claim', null)
    await open('pools')
    expect(page()).toContain(t('storage.imports.othersTitle'))
    await click(new RegExp(t('storage.imports.claim')))
    expect(page()).toContain(t('storage.imports.claimTitle', { name: 'tank' }))
    const confirm = [
      ...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button'),
    ].find((button) => button.textContent?.trim() === t('storage.imports.claim'))!
    confirm.click()
    await settle()
    expect(called('POST', '/api/v1/storage/pools/claim')[0]?.body).toEqual({
      name: 'tank',
      confirm: 'tank',
    })
  })

  it('forgets a pool on no disk here, with its shares, once confirmed', async () => {
    on('GET', '/api/v1/storage/pools/absent', {
      known: [],
      missing: [
        {
          name: 'cold',
          volume: 3,
          mount_point: '/volume3',
          shares: ['old', 'scans'],
          docker: false,
        },
      ],
      foreign: [],
      free_volume: 2,
      not_the_configurations: [],
    })
    on('POST', '/api/v1/storage/pools/forget', null)
    await open('pools')
    expect(page()).toContain(t('storage.imports.missingShares', { names: 'old, scans' }))
    await click(new RegExp(t('storage.imports.forget')))
    expect(page()).toContain(t('storage.imports.forgetTitle', { name: 'cold' }))
    const confirm = [
      ...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button'),
    ].find((button) => button.textContent?.trim() === t('storage.imports.forget'))!
    confirm.click()
    await settle()
    expect(called('POST', '/api/v1/storage/pools/forget')[0]?.body).toEqual({
      name: 'cold',
      confirm: 'cold',
      docker: false,
    })
  })

  it('says that Docker’s data goes with the pool it was on, and asks for that', async () => {
    on('GET', '/api/v1/storage/pools/absent', {
      known: [],
      missing: [{ name: 'cold', volume: 3, mount_point: '/volume3', shares: [], docker: true }],
      foreign: [],
      free_volume: 2,
      not_the_configurations: [],
    })
    on('POST', '/api/v1/storage/pools/forget', null)
    await open('pools')
    await click(new RegExp(t('storage.imports.forget')))
    expect(page()).toContain(t('storage.imports.forgetDescriptionDocker', { name: 'cold' }))
    const confirm = [
      ...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button'),
    ].find((button) => button.textContent?.trim() === t('storage.imports.forget'))!
    confirm.click()
    await settle()
    expect(called('POST', '/api/v1/storage/pools/forget')[0]?.body).toEqual({
      name: 'cold',
      confirm: 'cold',
      docker: true,
    })
  })

  it('waits for a pool being forgotten, and says why a pool cannot be imported', async () => {
    on('GET', '/api/v1/storage/pools/absent', {
      known: [
        {
          pool: { name: 'media', volume: 3, mount_point: '/volume3', shares: [] },
          found: {
            ...found('media', '7'),
            state: 'UNAVAIL',
            can_import: false,
            action: 'The pool cannot be imported due to damaged devices or data.',
          },
        },
      ],
      missing: [
        { name: 'cold', volume: 4, mount_point: '/volume4', shares: [] },
        { name: 'dark', volume: 5, mount_point: '/volume5', shares: [] },
      ],
      foreign: [{ ...found('stray', '99'), state: 'UNAVAIL' }],
      free_volume: 6,
      not_the_configurations: [],
    })
    let forgotten!: () => void
    on(
      'POST',
      '/api/v1/storage/pools/forget',
      () => new Promise((done) => (forgotten = () => done(null))),
    )
    await open('pools')
    expect(page()).toContain('The pool cannot be imported due to damaged devices or data.')
    expect(page()).toContain(t('storage.vdevState.unavailable'))
    expect(page()).not.toContain('UNAVAIL')

    const forget = () => [
      ...document.querySelectorAll<HTMLButtonElement>('[data-testid="missing-pool"] button'),
    ]
    forget()[0]!.click()
    await settle()
    ;[...document.querySelectorAll<HTMLButtonElement>('[role="alertdialog"] button')]
      .find((button) => button.textContent?.trim() === t('storage.imports.forget'))!
      .click()
    await settle()
    expect(forget().map((button) => button.disabled)).toEqual([true, true])
    forgotten()
    await settle()
    expect(forget().map((button) => button.disabled)).toEqual([false, false])
  })

  it('says when the pools to import cannot be looked for, and asks again', async () => {
    on('GET', '/api/v1/storage/pools/absent', problem(502, 'agent_failed', 'zpool timed out'))
    await open('pools')
    expect(page()).toContain('zpool timed out')
    on('GET', '/api/v1/storage/pools/absent', {
      known: [],
      missing: [],
      foreign: [found('stray', '99')],
      free_volume: 6,
      not_the_configurations: [],
    })
    await click(t('common.tryAgain'))
    expect(page()).not.toContain('zpool timed out')
    expect(page()).toContain('stray')
  })

  it('is not shown to those who may not manage storage', async () => {
    await open('pools', false)
    expect(page()).not.toContain(t('storage.imports.title'))
    expect(called('GET', '/api/v1/storage/pools/absent')).toHaveLength(0)
  })
})
