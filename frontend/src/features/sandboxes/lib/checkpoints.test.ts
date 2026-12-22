import { describe, expect, it } from 'vitest'

import { sandbox } from '@/shared/testing/fixtures'

import { blocked, canCheckpoint, canUndo, changePath, keepValid, whyKey } from './checkpoints'
import { allowed } from './sandboxes'

describe('checkpoints', () => {
  it('keeps one to a hundred', () => {
    expect([1, 10, 100].every(keepValid)).toBe(true)
    expect([0, 101, 2.5, Number.NaN].some(keepValid)).toBe(false)
  })

  it('says why one was taken, and something where it is not said', () => {
    expect(whyKey('start')).toBe('start')
    expect(whyKey(null)).toBe('unknown')
  })

  it('undoes only a stopped sandbox nothing else is done with', () => {
    expect(canUndo(sandbox('a', 'a'))).toBe(true)
    expect(canUndo(sandbox('a', 'a', { power: 'running' }))).toBe(false)
    expect(canUndo(sandbox('a', 'a', { busy: 'undoing' }))).toBe(false)
    expect(canCheckpoint(sandbox('a', 'a', { power: 'running' }))).toBe(true)
    expect(canCheckpoint(sandbox('a', 'a', { folder: null }))).toBe(false)
    expect(canCheckpoint(sandbox('a', 'a', { busy: 'starting' }))).toBe(false)
  })

  it('tells a change in one line', () => {
    expect(changePath({ kind: 'added', path: 'src', to: null, folder: true })).toBe('src/')
    expect(changePath({ kind: 'renamed', path: 'a.txt', to: 'b.txt', folder: false })).toBe(
      'a.txt → b.txt',
    )
    expect(changePath({ kind: 'removed', path: '', to: null, folder: true })).toBe('.')
  })

  it('lets a sandbox whose disks are gone only be removed', () => {
    const gone = sandbox('a', 'a', { power: 'missing', missing: { reason: 'disks', detail: 'x' } })
    expect(blocked(gone)).toBe(true)
    expect(allowed(gone)).toEqual({
      start: false,
      stop: false,
      restart: false,
      resume: false,
      terminal: false,
      edit: false,
      editHardware: false,
      reset: false,
      remove: true,
    })
    expect(canUndo(gone)).toBe(false)
    const refused = sandbox('a', 'a', { missing: { reason: 'failed', detail: 'libvirt' } })
    expect(blocked(refused)).toBe(false)
    expect(allowed(refused).start).toBe(true)
  })
})
