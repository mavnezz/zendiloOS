/**
 * The keys a terminal cannot do without and a phone's keyboard does not
 * have: what the row under a terminal offers on a touch screen.
 */
export const TERMINAL_KEYS = [
  'escape',
  'tab',
  'backTab',
  'left',
  'down',
  'up',
  'right',
  'pageUp',
  'pageDown',
] as const
export type TerminalKey = (typeof TERMINAL_KEYS)[number]

const CURSOR = { up: 'A', down: 'B', right: 'C', left: 'D' } as const

/**
 * What `key` sends to a terminal, as xterm's keyboard would: the arrows
 * differ while a program asked for application cursor keys (vim, less),
 * and with Ctrl held.
 */
export function keySequence(
  key: TerminalKey,
  held: { ctrl?: boolean; applicationCursor?: boolean } = {},
): string {
  switch (key) {
    case 'escape':
      return '\x1b'
    case 'tab':
      return '\t'
    case 'backTab':
      return '\x1b[Z'
    case 'pageUp':
      return held.ctrl ? '\x1b[5;5~' : '\x1b[5~'
    case 'pageDown':
      return held.ctrl ? '\x1b[6;5~' : '\x1b[6~'
    default: {
      const letter = CURSOR[key]
      if (held.ctrl) return `\x1b[1;5${letter}`
      return held.applicationCursor ? `\x1bO${letter}` : `\x1b[${letter}`
    }
  }
}

/**
 * One typed character as it is with Ctrl held: Ctrl+C is 0x03. Anything
 * else (several characters at once, a character Ctrl does nothing to)
 * stays as it was typed.
 */
export function withCtrl(typed: string): string {
  if (typed.length !== 1) return typed
  if (typed === ' ') return '\x00'
  if (typed === '?') return '\x7f'
  const code = typed.toUpperCase().charCodeAt(0)
  // @, A to Z, [, \, ], ^ and _ : the control characters 0x00 to 0x1f.
  return code >= 0x40 && code <= 0x5f ? String.fromCharCode(code & 0x1f) : typed
}
