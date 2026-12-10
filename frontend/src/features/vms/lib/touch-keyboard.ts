/**
 * A VM's console typed into from a touch screen. Its keyboard only comes up
 * for a text field and says what was typed, not which keys were pressed, so
 * a field out of sight takes the typing and each character goes to the VM
 * as the key symbol RFB knows it by.
 */
import type { TerminalKey } from '@/shared/lib/terminal-keys'

/** X11's key symbols for the keys that are no characters. */
export const KEYSYM = {
  backspace: 0xff08,
  tab: 0xff09,
  enter: 0xff0d,
  escape: 0xff1b,
  left: 0xff51,
  up: 0xff52,
  right: 0xff53,
  down: 0xff54,
  pageUp: 0xff55,
  pageDown: 0xff56,
  shift: 0xffe1,
  control: 0xffe3,
} as const

/**
 * What the field holds between two keys: a keyboard reports Backspace only
 * when there is something to take away.
 */
export const FILL = '_'.repeat(16)

/** What happened to the field since it held `FILL`: characters taken from its end, then text added. */
export function typedInto(value: string): { erased: number; text: string } {
  let same = 0
  while (same < FILL.length && same < value.length && value[same] === FILL[same]) same += 1
  return { erased: FILL.length - same, text: value.slice(same) }
}

/** The key symbol of a character: Latin-1 as it is, anything else by its Unicode number. */
export function keysymOf(character: string): number {
  if (character === '\n' || character === '\r') return KEYSYM.enter
  if (character === '\t') return KEYSYM.tab
  const code = character.codePointAt(0) ?? 0
  const latin = (code >= 0x20 && code <= 0x7e) || (code >= 0xa0 && code <= 0xff)
  return latin ? code : 0x01000000 | code
}

/**
 * Whether a character is typed with Shift on the keyboard a VM has unless
 * it was given another (US): QEMU finds the key for a symbol and presses
 * it as it is, so without Shift `!` would arrive as `1`.
 */
export function needsShift(character: string): boolean {
  return /^[A-Z~!@#$%^&*()_+{}|:"<>?]$/.test(character)
}

/** One key going down or up: what `RFB.sendKey` takes. */
export type KeyEvent = [keysym: number, down: boolean]

function pressed(keysym: number, modifiers: number[]): KeyEvent[] {
  return [
    ...modifiers.map((modifier): KeyEvent => [modifier, true]),
    [keysym, true],
    [keysym, false],
    ...modifiers.reverse().map((modifier): KeyEvent => [modifier, false]),
  ]
}

/** The keys for one typed character, Ctrl around it while that is held. */
export function characterKeys(character: string, ctrl = false): KeyEvent[] {
  const modifiers: number[] = []
  if (ctrl) modifiers.push(KEYSYM.control)
  if (needsShift(character)) modifiers.push(KEYSYM.shift)
  return pressed(keysymOf(character), modifiers)
}

/** The keys for one of the row under the console, or for Backspace or Enter of the keyboard. */
export function rowKeys(key: TerminalKey | 'backspace' | 'enter', ctrl = false): KeyEvent[] {
  const modifiers: number[] = ctrl ? [KEYSYM.control] : []
  if (key === 'backTab') return pressed(KEYSYM.tab, [...modifiers, KEYSYM.shift])
  return pressed(KEYSYM[key], modifiers)
}
