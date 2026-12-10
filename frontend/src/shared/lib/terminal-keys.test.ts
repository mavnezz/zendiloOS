import { describe, expect, it } from 'vitest'

import { keySequence, TERMINAL_KEYS, withCtrl } from './terminal-keys'

describe('the keys of the row under a terminal', () => {
  it('send what a keyboard’s keys send', () => {
    expect(keySequence('escape')).toBe('\x1b')
    expect(keySequence('tab')).toBe('\t')
    expect(keySequence('backTab')).toBe('\x1b[Z')
    expect(keySequence('up')).toBe('\x1b[A')
    expect(keySequence('down')).toBe('\x1b[B')
    expect(keySequence('right')).toBe('\x1b[C')
    expect(keySequence('left')).toBe('\x1b[D')
    expect(keySequence('pageUp')).toBe('\x1b[5~')
    expect(keySequence('pageDown')).toBe('\x1b[6~')
  })

  it('send the arrows as a program asked for them', () => {
    expect(keySequence('up', { applicationCursor: true })).toBe('\x1bOA')
    expect(keySequence('left', { applicationCursor: true })).toBe('\x1bOD')
    // Keys that are no arrows do not change with it.
    expect(keySequence('pageUp', { applicationCursor: true })).toBe('\x1b[5~')
  })

  it('send the keys with Ctrl held as xterm does', () => {
    expect(keySequence('right', { ctrl: true })).toBe('\x1b[1;5C')
    expect(keySequence('left', { ctrl: true, applicationCursor: true })).toBe('\x1b[1;5D')
    expect(keySequence('pageUp', { ctrl: true })).toBe('\x1b[5;5~')
    expect(keySequence('pageDown', { ctrl: true })).toBe('\x1b[6;5~')
    expect(keySequence('escape', { ctrl: true })).toBe('\x1b')
  })

  it('all send something', () => {
    for (const key of TERMINAL_KEYS) expect(keySequence(key)).not.toBe('')
  })
})

describe('a character typed with Ctrl held', () => {
  it('is its control character', () => {
    expect(withCtrl('c')).toBe('\x03')
    expect(withCtrl('C')).toBe('\x03')
    expect(withCtrl('b')).toBe('\x02')
    expect(withCtrl('z')).toBe('\x1a')
    expect(withCtrl('[')).toBe('\x1b')
    expect(withCtrl('\\')).toBe('\x1c')
    expect(withCtrl('@')).toBe('\x00')
    expect(withCtrl(' ')).toBe('\x00')
    expect(withCtrl('?')).toBe('\x7f')
  })

  it('stays what it was where Ctrl does nothing', () => {
    expect(withCtrl('1')).toBe('1')
    expect(withCtrl('ä')).toBe('ä')
    // Pasted text and a terminal's own answers are no key.
    expect(withCtrl('ls')).toBe('ls')
    expect(withCtrl('')).toBe('')
  })
})
