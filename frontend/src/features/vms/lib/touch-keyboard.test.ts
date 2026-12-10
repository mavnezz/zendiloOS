import { describe, expect, it } from 'vitest'

import {
  characterKeys,
  FILL,
  KEYSYM,
  keysymOf,
  needsShift,
  rowKeys,
  typedInto,
} from './touch-keyboard'

describe('what was typed into the field', () => {
  it('is what came after its filling', () => {
    expect(typedInto(FILL)).toEqual({ erased: 0, text: '' })
    expect(typedInto(`${FILL}a`)).toEqual({ erased: 0, text: 'a' })
    expect(typedInto(`${FILL}ls -l`)).toEqual({ erased: 0, text: 'ls -l' })
  })

  it('is as many Backspaces as the filling lost', () => {
    expect(typedInto(FILL.slice(0, -1))).toEqual({ erased: 1, text: '' })
    expect(typedInto(FILL.slice(0, -3))).toEqual({ erased: 3, text: '' })
    expect(typedInto('')).toEqual({ erased: FILL.length, text: '' })
  })

  it('is both when a keyboard replaced the end', () => {
    expect(typedInto(`${FILL.slice(0, -2)}xy`)).toEqual({ erased: 2, text: 'xy' })
  })
})

describe('the key symbol of a character', () => {
  it('is the character in Latin-1', () => {
    expect(keysymOf('a')).toBe(0x61)
    expect(keysymOf('A')).toBe(0x41)
    expect(keysymOf(' ')).toBe(0x20)
    expect(keysymOf('~')).toBe(0x7e)
    expect(keysymOf('ä')).toBe(0xe4)
  })

  it('is the Unicode number beyond it', () => {
    expect(keysymOf('€')).toBe(0x010020ac)
    expect(keysymOf('😀')).toBe(0x0101f600)
  })

  it('is Enter and Tab for theirs', () => {
    expect(keysymOf('\n')).toBe(KEYSYM.enter)
    expect(keysymOf('\r')).toBe(KEYSYM.enter)
    expect(keysymOf('\t')).toBe(KEYSYM.tab)
  })
})

describe('the keys sent for what was typed', () => {
  it('are the key down and up', () => {
    expect(characterKeys('a')).toEqual([
      [0x61, true],
      [0x61, false],
    ])
  })

  it('have Shift around what a US keyboard types with it', () => {
    expect(needsShift('A') && needsShift('!') && needsShift('_') && needsShift('|')).toBe(true)
    expect(needsShift('a') || needsShift('1') || needsShift('-') || needsShift('ä')).toBe(false)
    expect(characterKeys('!')).toEqual([
      [KEYSYM.shift, true],
      [0x21, true],
      [0x21, false],
      [KEYSYM.shift, false],
    ])
  })

  it('have Ctrl around them while it is held', () => {
    expect(characterKeys('c', true)).toEqual([
      [KEYSYM.control, true],
      [0x63, true],
      [0x63, false],
      [KEYSYM.control, false],
    ])
    // Released in the order opposite to the pressing.
    expect(characterKeys('C', true).map(([keysym]) => keysym)).toEqual([
      KEYSYM.control,
      KEYSYM.shift,
      0x43,
      0x43,
      KEYSYM.shift,
      KEYSYM.control,
    ])
  })

  it('are the named key for one of the row, Shift and Tab for going back', () => {
    expect(rowKeys('escape')).toEqual([
      [KEYSYM.escape, true],
      [KEYSYM.escape, false],
    ])
    expect(rowKeys('up').map(([keysym]) => keysym)).toEqual([KEYSYM.up, KEYSYM.up])
    expect(rowKeys('pageDown', true).map(([keysym]) => keysym)).toEqual([
      KEYSYM.control,
      KEYSYM.pageDown,
      KEYSYM.pageDown,
      KEYSYM.control,
    ])
    expect(rowKeys('backTab').map(([keysym]) => keysym)).toEqual([
      KEYSYM.shift,
      KEYSYM.tab,
      KEYSYM.tab,
      KEYSYM.shift,
    ])
    expect(rowKeys('backspace')[0]).toEqual([KEYSYM.backspace, true])
    expect(rowKeys('enter')[0]).toEqual([KEYSYM.enter, true])
  })
})
