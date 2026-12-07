import { describe, expect, it } from 'vitest'

import type { Sandbox, SandboxesOverview } from '@/shared/api/types'

import {
  allowed,
  createRequest,
  editRequest,
  fitsInMemory,
  folderPick,
  folderValue,
  formatMemory,
  fromSandbox,
  gibToMib,
  hardwareChanged,
  isBusy,
  limits,
  mibToGib,
  nameValid,
  newForm,
  nextSession,
  pollInterval,
  problems,
  stateKey,
  stateVariant,
  summary,
} from './sandboxes'

const GIB = 1024 ** 3
const SHARES = [
  { id: 3, name: 'projects' },
  { id: 4, name: 'media' },
]

function sandbox(extra: Partial<Sandbox> = {}): Sandbox {
  return {
    id: 'sb-1',
    name: 'web',
    agent: 'claude-code',
    account: 'alice',
    folder: { share_id: 3, path: 'web/app', read_only: false },
    share: 'projects',
    volume: 1,
    resources: { vcpus: 2, memory_mib: 4096, system_gib: 32, home_gib: 8 },
    autostart: false,
    power: 'stopped',
    busy: null,
    load: null,
    problem: null,
    missing: null,
    checkpoints_keep: 10,
    base: 2,
    created_at: 1_790_000_000,
    started_at: null,
    stopped_at: 1_790_000_100,
    ...extra,
  }
}

function overview(extra: Partial<SandboxesOverview> = {}): SandboxesOverview {
  return {
    sandboxes: [sandbox()],
    running: 1,
    sandboxes_memory_bytes: 4 * GIB,
    given_bytes: 8 * GIB,
    host_memory_bytes: 32 * GIB,
    reserve_bytes: 6 * GIB,
    relay: true,
    ...extra,
  }
}

describe('a sandbox’s name', () => {
  it('is a host name: 1 to 63 of a–z, 0–9 and -, not at either end', () => {
    for (const name of ['web', 'a', 'my-project-2', 'x'.repeat(63), '  web  '])
      expect(nameValid(name), name).toBe(true)
    for (const name of ['', 'Web', '-web', 'web-', 'my_project', 'x'.repeat(64), 'wéb', 'a b'])
      expect(nameValid(name), name).toBe(false)
  })
})

describe('a sandbox’s state', () => {
  it('says what a job does with it, else its power', () => {
    expect(stateKey(sandbox())).toBe('power.stopped')
    expect(stateKey(sandbox({ busy: 'starting' }))).toBe('busy.starting')
    expect(stateKey(sandbox({ busy: 'defragmenting' }))).toBe('busy.working')
    expect(isBusy(sandbox({ power: 'creating' }))).toBe(true)
    expect(isBusy(sandbox({ busy: 'resetting' }))).toBe(true)
    expect(isBusy(sandbox())).toBe(false)
  })

  it('is quiet when fine, coloured where a look is worth it', () => {
    expect(stateVariant(sandbox({ power: 'running' }))).toBe('success')
    expect(stateVariant(sandbox({ power: 'running', problem: 'not ready' }))).toBe('warning')
    expect(stateVariant(sandbox({ power: 'running', busy: 'stopping' }))).toBe('secondary')
    expect(stateVariant(sandbox())).toBe('secondary')
    expect(stateVariant(sandbox({ power: 'creating' }))).toBe('secondary')
    expect(stateVariant(sandbox({ power: 'missing' }))).toBe('destructive')
    expect(stateVariant(sandbox({ power: 'unknown' }))).toBe('warning')
  })

  it('allows starting only when stopped, idle and the relay is there', () => {
    expect(allowed(sandbox())).toMatchObject({
      start: true,
      stop: false,
      restart: false,
      terminal: false,
      edit: true,
      editHardware: true,
      reset: true,
      remove: true,
    })
    expect(allowed(sandbox(), false).start).toBe(false)
    expect(allowed(sandbox({ busy: 'starting' }))).toMatchObject({
      start: false,
      edit: false,
      reset: false,
      remove: false,
    })
    expect(allowed(sandbox({ power: 'creating' })).edit).toBe(false)
  })

  it('allows the terminal, stopping and restarting while running, but no change of its hardware', () => {
    const running = sandbox({ power: 'running' })
    expect(allowed(running)).toMatchObject({
      start: false,
      stop: true,
      restart: true,
      terminal: true,
      edit: true,
      editHardware: false,
      reset: false,
      remove: true,
    })
    expect(allowed(running, false).restart).toBe(false)
    expect(allowed(sandbox({ power: 'running', busy: 'stopping' })).terminal).toBe(false)
  })

  it('stops one whose start waits for its guest, and nothing else', () => {
    const booting = sandbox({ power: 'running', busy: 'booting' })
    expect(stateKey(booting)).toBe('busy.booting')
    expect(allowed(booting)).toMatchObject({
      start: false,
      stop: true,
      restart: false,
      terminal: false,
      edit: false,
      reset: false,
      remove: false,
    })
    expect(allowed(sandbox({ power: 'running', busy: 'starting' })).stop).toBe(false)
  })

  it('is asked for often while one is busy or runs', () => {
    expect(pollInterval(undefined)).toBe(30_000)
    expect(pollInterval(overview())).toBe(30_000)
    expect(pollInterval(overview({ sandboxes: [sandbox({ busy: 'creating' })] }))).toBe(3000)
    expect(pollInterval(overview({ sandboxes: [sandbox({ power: 'running' })] }))).toBe(3000)
  })
})

describe('memory', () => {
  it('is said in MiB below a GiB, else in GiB', () => {
    expect(formatMemory(512)).toBe('512 MiB')
    expect(formatMemory(4096)).toBe('4 GiB')
    expect(formatMemory(1536)).toBe('1.5 GiB')
    expect(mibToGib(1536)).toBe(1.5)
    expect(gibToMib(2.5)).toBe(2560)
  })

  it('sums up what is given, what the NAS keeps and what is left', () => {
    expect(summary(overview())).toEqual({
      running: 1,
      given: 8 * GIB,
      total: 32 * GIB,
      reserve: 6 * GIB,
      free: 18 * GIB,
    })
    expect(summary(overview({ given_bytes: 30 * GIB })).free).toBe(0)
    expect(fitsInMemory(overview(), sandbox())).toBe(true)
    expect(fitsInMemory(overview({ given_bytes: 24 * GIB }), sandbox())).toBe(false)
  })

  it('limits a sandbox to the machine’s threads (64 at most) and its memory', () => {
    expect(limits(8, 16 * GIB)).toEqual({ vcpus: 8, memoryGib: 16 })
    expect(limits(128, 7.7 * GIB)).toEqual({ vcpus: 64, memoryGib: 7.5 })
    expect(limits(undefined, undefined)).toEqual({ vcpus: 64, memoryGib: Infinity })
  })
})

describe('the folder', () => {
  it('is shown as share/folder and read back with its share’s id', () => {
    expect(folderValue(sandbox())).toBe('projects/web/app')
    expect(folderValue(sandbox({ folder: null }))).toBe('')
    expect(folderValue(sandbox({ share: null }))).toBe('web/app')
    expect(folderPick('projects/web/app', SHARES)).toEqual({ share_id: 3, path: 'web/app' })
    expect(folderPick(' media/films/ ', SHARES)).toEqual({ share_id: 4, path: 'films' })
  })

  it('is never a share’s root, nor in a share there is not', () => {
    expect(folderPick('projects', SHARES)).toBeNull()
    expect(folderPick('projects/', SHARES)).toBeNull()
    expect(folderPick('elsewhere/web', SHARES)).toBeNull()
    expect(folderPick('projects/web', undefined)).toBeNull()
  })
})

describe('the form', () => {
  const context = { taken: ['api'], shares: SHARES, cores: 8, memoryBytes: 16 * GIB }

  it('starts with the server’s defaults and asks for a name and a folder', () => {
    const form = newForm()
    expect(form).toMatchObject({
      agent: 'claude-code',
      mode: 'read_write',
      vcpus: 2,
      memoryGib: 4,
      systemGib: 32,
      homeGib: 8,
      autostart: false,
    })
    expect(problems(form, context)).toEqual(['name', 'folder'])
    expect(problems({ ...form, name: 'api', mode: 'none' }, context)).toEqual(['nameTaken'])
  })

  it('holds the resources to their ranges', () => {
    const form = { ...newForm(), name: 'web', mode: 'none' as const }
    expect(problems({ ...form, vcpus: 0 }, context)).toEqual(['vcpus'])
    expect(problems({ ...form, vcpus: 9 }, context)).toEqual(['vcpus'])
    expect(problems({ ...form, vcpus: 1.5 }, context)).toEqual(['vcpus'])
    expect(problems({ ...form, memoryGib: 0.5 }, context)).toEqual(['memory'])
    expect(problems({ ...form, memoryGib: 17 }, context)).toEqual(['memory'])
    expect(problems({ ...form, memoryGib: NaN }, context)).toEqual(['memory'])
    expect(problems({ ...form, systemGib: 7 }, context)).toEqual(['system'])
    expect(problems({ ...form, homeGib: 0 }, context)).toEqual(['home'])
    expect(problems({ ...form, memoryGib: 1, systemGib: 8, homeGib: 1 }, context)).toEqual([])
  })

  it('makes a sandbox for the administrator unless an account is named', () => {
    const form = {
      ...newForm(),
      name: ' web ',
      folder: 'projects/web/app',
      mode: 'read_only' as const,
    }
    expect(createRequest(form, context)).toEqual({
      name: 'web',
      agent: 'claude-code',
      folder: { share_id: 3, path: 'web/app', read_only: true },
      resources: { vcpus: 2, memory_mib: 4096, system_gib: 32, home_gib: 8 },
      autostart: false,
    })
    expect(createRequest({ ...form, account: 'bob', mode: 'none' }, context)).toMatchObject({
      account: 'bob',
      folder: null,
    })
  })

  it('changes a sandbox whose disks only grow and that names its account', () => {
    const before = sandbox()
    const changing = { ...context, taken: [], before }
    const form = fromSandbox(before)
    expect(form).toMatchObject({ account: 'alice', mode: 'read_write', folder: 'projects/web/app' })
    expect(problems(form, changing)).toEqual([])
    expect(problems({ ...form, systemGib: 16, homeGib: 4, account: '' }, changing)).toEqual([
      'system',
      'home',
      'account',
    ])
    expect(editRequest({ ...form, agent: 'codex', autostart: true }, changing)).toEqual({
      name: 'web',
      agent: 'codex',
      account: 'alice',
      folder: { share_id: 3, path: 'web/app', read_only: false },
      resources: { vcpus: 2, memory_mib: 4096, system_gib: 32, home_gib: 8 },
      autostart: true,
      checkpoints_keep: 10,
    })
    expect(problems({ ...form, checkpointsKeep: 0 }, changing)).toContain('keep')
    expect(fromSandbox(sandbox({ folder: null })).mode).toBe('none')
    expect(fromSandbox(sandbox({ folder: { share_id: 3, path: 'a', read_only: true } })).mode).toBe(
      'read_only',
    )
  })

  it('keeps a sandbox’s own folder though its share is not listed', () => {
    const before = sandbox({ share: null })
    const changing = { ...context, shares: [], before }
    expect(editRequest(fromSandbox(before), changing).folder).toEqual({
      share_id: 3,
      path: 'web/app',
      read_only: false,
    })
  })

  it('tells a change of the folder or resources from one of its name', () => {
    const before = sandbox({ power: 'running' })
    const form = fromSandbox(before)
    expect(hardwareChanged({ ...form, name: 'other', agent: 'shell' }, before)).toBe(false)
    expect(hardwareChanged({ ...form, mode: 'read_only' }, before)).toBe(true)
    expect(hardwareChanged({ ...form, folder: 'projects/web' }, before)).toBe(true)
    expect(hardwareChanged({ ...form, memoryGib: 6 }, before)).toBe(true)
    expect(hardwareChanged({ ...form, homeGib: 9 }, before)).toBe(true)
    const none = sandbox({ folder: null })
    expect(hardwareChanged({ ...fromSandbox(none), folder: 'x' }, none)).toBe(false)
  })
})

describe('the terminal’s windows', () => {
  it('are main, then w2, w3, … whichever is free', () => {
    expect(nextSession([])).toBe('main')
    expect(nextSession(['main'])).toBe('w2')
    expect(nextSession(['main', 'w2', 'w3'])).toBe('w4')
    expect(nextSession(['w2'])).toBe('main')
    expect(nextSession(['main', 'w3'])).toBe('w2')
  })
})
