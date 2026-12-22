import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'

import { keepSessionSecrets } from '@/shared/api/session-secrets'
import { i18n } from '@/shared/i18n'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { sandbox, sandboxesOverview } from '@/shared/testing/fixtures'
import { button, click, mountApp, page, press, screen, settle } from '@/shared/test-support/mount'
import { on, reset } from '@/shared/test-support/server'

import { sandboxTerminalUrl } from '../api'
import SandboxTerminalWindow from './SandboxTerminalWindow.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const { terminals } = vi.hoisted(() => ({
  terminals: [] as {
    written: unknown[]
    data?: (data: string) => void
    resized?: (size: { cols: number; rows: number }) => void
    disposed: boolean
    focused: number
    modes: { applicationCursorKeysMode: boolean }
  }[],
}))

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    cols = 80
    rows = 24
    written: unknown[] = []
    disposed = false
    focused = 0
    modes = { applicationCursorKeysMode: false }
    data?: (data: string) => void
    resized?: (size: { cols: number; rows: number }) => void
    constructor() {
      terminals.push(this)
    }
    loadAddon(): void {}
    open(): void {}
    focus(): void {
      this.focused += 1
    }
    dispose(): void {
      this.disposed = true
    }
    write(data: unknown): void {
      this.written.push(data)
    }
    onData(handler: (data: string) => void): void {
      this.data = handler
    }
    onResize(handler: (size: { cols: number; rows: number }) => void): void {
      this.resized = handler
    }
  },
}))
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    fit(): void {}
  },
}))

/** A WebSocket that records what is sent; the test plays the server. */
class FakeSocket {
  static readonly OPEN = 1
  static made: FakeSocket[] = []
  readyState = 1
  binaryType = 'blob'
  sent: unknown[] = []
  closed = false
  onopen: (() => void) | null = null
  onmessage: ((event: { data: unknown }) => void) | null = null
  onclose: (() => void) | null = null
  constructor(
    readonly url: string,
    readonly protocols: string[] = [],
  ) {
    FakeSocket.made.push(this)
  }
  send(data: unknown): void {
    this.sent.push(data)
  }
  close(): void {
    this.closed = true
  }
}

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)

const WEB = sandbox('sb-web', 'web', { power: 'running' })
const API = sandbox('sb-api', 'api', { power: 'running' })
const OFF = sandbox('sb-off', 'off')
const section = ref<string | undefined>(undefined)

async function mountWindow(at: string | undefined = 'sb-web') {
  section.value = at
  return mountApp(SandboxTerminalWindow, {
    global: {
      provide: {
        [WINDOW_SECTION as symbol]: {
          section,
          navigate: (next: string) => (section.value = next),
        },
      },
    },
  })
}

function tabs(): string[] {
  return [...document.querySelectorAll('[role="tab"]')].map((tab) => tab.textContent?.trim() ?? '')
}

function sessionOf(socket: FakeSocket): string | null {
  return new URL(socket.url).searchParams.get('session')
}

beforeEach(() => {
  reset()
  terminals.length = 0
  FakeSocket.made = []
  vi.stubGlobal('WebSocket', FakeSocket)
  on('GET', '/api/v1/sandboxes', sandboxesOverview([WEB, API, OFF]))
})

afterEach(() => {
  vi.unstubAllGlobals()
  screen.touch = false
})

/** What the terminal sent since the last asking, as text. */
function typedTo(socket: FakeSocket): string[] {
  const decoder = new TextDecoder()
  const sent = socket.sent.map((data) =>
    typeof data === 'string' ? data : decoder.decode(data as Uint8Array),
  )
  socket.sent.length = 0
  return sent
}

describe('the sandbox terminal window', () => {
  it('opens a window on the sandbox it is asked for, in its tmux session main', async () => {
    keepSessionSecrets({ csrf: 'csrf-1', link: 'link-1' })
    await mountWindow()
    expect(document.querySelector('[data-testid="sandbox-terminal-name"]')?.textContent).toContain(
      'web',
    )
    expect(tabs()).toEqual(['main'])
    expect(FakeSocket.made).toHaveLength(1)
    const socket = FakeSocket.made[0]!
    expect(socket.url).toMatch(
      /^ws:\/\/[^/]+\/api\/v1\/sandboxes\/sb-web\/terminal\?columns=80&rows=24&session=main$/,
    )
    // The CSRF token as a protocol: a browser's WebSocket takes no headers.
    expect(socket.protocols).toEqual(['zendiloos', 'zendiloos.csrf.csrf-1'])
    expect(socket.binaryType).toBe('arraybuffer')
  })

  it('opens the agent’s session when asked for it, and shows its tab again after', async () => {
    await mountWindow('sb-web:agent')
    expect(tabs()).toEqual(['agent'])
    expect(sessionOf(FakeSocket.made[0]!)).toBe('agent')
    expect(section.value).toBe('sb-web')
    section.value = 'sb-web:install'
    await settle()
    expect(tabs()).toEqual(['agent', 'install'])
    section.value = 'sb-web:agent'
    await settle()
    expect(tabs()).toEqual(['agent', 'install'])
    expect(FakeSocket.made).toHaveLength(2)
  })

  it('passes what is typed, what is written and the size both ways', async () => {
    await mountWindow()
    const socket = FakeSocket.made[0]!
    const terminal = terminals[0]!
    socket.onopen?.()
    socket.onmessage?.({ data: new TextEncoder().encode('$ ').buffer })
    expect(terminal.written).toHaveLength(1)
    terminal.data?.('ls\r')
    expect(new TextDecoder().decode(socket.sent[0] as Uint8Array)).toBe('ls\r')
    terminal.resized?.({ cols: 120, rows: 40 })
    expect(JSON.parse(socket.sent[1] as string)).toEqual({
      type: 'resize',
      columns: 120,
      rows: 40,
    })
    socket.onmessage?.({ data: JSON.stringify({ type: 'ended', reason: 'idle' }) })
    expect(String(terminal.written.at(-1))).toContain(t('sandboxes.terminalWindow.ended.idle'))
  })

  it('opens more windows on the same sandbox, each its own socket and session', async () => {
    await mountWindow()
    await click(new RegExp(t('sandboxes.terminalWindow.add')))
    await click(new RegExp(t('sandboxes.terminalWindow.add')))
    expect(tabs()).toEqual(['main', 'w2', 'w3'])
    expect(FakeSocket.made.map(sessionOf)).toEqual(['main', 'w2', 'w3'])
    expect(document.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toContain(
      'w3',
    )

    // Closing one closes its window only; the next one opens in the free session.
    await press(t('sandboxes.terminalWindow.close', { session: 'w2' }))
    expect(FakeSocket.made[1]!.closed).toBe(true)
    expect(FakeSocket.made[0]!.closed).toBe(false)
    expect(tabs()).toEqual(['main', 'w3'])
    await click(new RegExp(t('sandboxes.terminalWindow.add')))
    expect(sessionOf(FakeSocket.made.at(-1)!)).toBe('w2')
  })

  it('keeps a tab per sandbox and names whose each is', async () => {
    await mountWindow()
    section.value = 'sb-api'
    await settle()
    expect(tabs()).toEqual(['web · main', 'api · main'])
    expect(document.querySelector('[data-testid="sandbox-terminal-name"]')?.textContent).toContain(
      'api',
    )
    // Asked for again, a sandbox's tab is shown, no new one opened.
    section.value = 'sb-web'
    await settle()
    expect(tabs()).toHaveLength(2)
    expect(FakeSocket.made).toHaveLength(2)
    expect(document.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toContain(
      'web',
    )
    // Choosing a tab makes its sandbox the window's page.
    await click('api · main')
    expect(section.value).toBe('sb-api')
  })

  it('says when a sandbox does not run, or is gone, and opens no socket', async () => {
    await mountWindow('sb-off')
    expect(FakeSocket.made).toHaveLength(0)
    expect(page()).toContain(t('sandboxes.terminalWindow.notRunning', { name: 'off' }))
    expect(button(new RegExp(t('sandboxes.terminalWindow.add'))).disabled).toBe(true)
    section.value = 'sb-gone'
    await settle()
    expect(page()).toContain(t('sandboxes.terminalWindow.gone'))
  })

  it('connects again to the same session after it ended', async () => {
    await mountWindow()
    const first = FakeSocket.made[0]!
    first.onmessage?.({ data: JSON.stringify({ type: 'error', message: 'guest not ready' }) })
    first.onclose?.()
    await settle()
    expect(String(terminals[0]!.written.at(-1))).toContain('guest not ready')
    await click(new RegExp(t('sandboxes.terminalWindow.again')))
    expect(FakeSocket.made).toHaveLength(2)
    expect(first.closed).toBe(true)
    expect(sessionOf(FakeSocket.made[1]!)).toBe('main')
  })

  it('waits for a sandbox that is still starting, then connects', async () => {
    const starting = sandbox('sb-web', 'web', { power: 'running', busy: 'booting' })
    on('GET', '/api/v1/sandboxes', sandboxesOverview([starting]))
    const { queryClient } = await mountWindow()
    expect(FakeSocket.made).toHaveLength(0)
    expect(page()).toContain(t('sandboxes.terminalWindow.booting', { name: 'web' }))

    on('GET', '/api/v1/sandboxes', sandboxesOverview([WEB]))
    await queryClient.invalidateQueries()
    await settle()
    expect(FakeSocket.made).toHaveLength(1)
  })

  it('tries again by itself when the first try is refused, but not for ever', async () => {
    await mountWindow()
    for (let tries = 1; tries <= 6; tries++) {
      vi.useFakeTimers()
      FakeSocket.made
        .at(-1)!
        .onmessage?.({ data: JSON.stringify({ type: 'error', message: 'not ready' }) })
      vi.advanceTimersByTime(3000)
      vi.useRealTimers()
      await settle()
    }
    expect(FakeSocket.made).toHaveLength(4)
    await click(new RegExp(t('sandboxes.terminalWindow.again')))
    expect(FakeSocket.made).toHaveLength(5)
  })

  it('tries again anew once the sandbox had answered', async () => {
    await mountWindow()
    for (let restart = 1; restart <= 5; restart++) {
      vi.useFakeTimers()
      const socket = FakeSocket.made.at(-1)!
      socket.onmessage?.({ data: new Uint8Array([36]).buffer })
      socket.onmessage?.({ data: JSON.stringify({ type: 'error', message: 'not ready' }) })
      vi.advanceTimersByTime(3000)
      vi.useRealTimers()
      await settle()
    }
    expect(FakeSocket.made).toHaveLength(6)
  })

  it('takes the keyboard only while its window is in front', async () => {
    const front = ref(false)
    section.value = 'sb-web'
    await mountApp(SandboxTerminalWindow, {
      global: {
        provide: { [WINDOW_SECTION as symbol]: { section, navigate: () => undefined, front } },
      },
    })
    expect(terminals[0]!.focused).toBe(0)
    front.value = true
    await settle()
    expect(terminals[0]!.focused).toBe(1)
  })

  it('asks to open one from the app once the last window is closed', async () => {
    await mountWindow()
    await press(t('sandboxes.terminalWindow.close', { session: 'main' }))
    expect(tabs()).toEqual([])
    expect(section.value).toBe('')
    expect(page()).toContain(t('sandboxes.terminalWindow.choose'))
    // Asked for again, it opens anew.
    section.value = 'sb-web'
    await settle()
    expect(tabs()).toEqual(['main'])
  })
})

describe('where a sandbox’s terminal is reached', () => {
  it('is the page’s own origin, wss behind HTTPS', () => {
    expect(
      sandboxTerminalUrl('sb-1', 100, 30, 'w2', { protocol: 'https:', host: 'nas:8443' }),
    ).toBe('wss://nas:8443/api/v1/sandboxes/sb-1/terminal?columns=100&rows=30&session=w2')
    expect(sandboxTerminalUrl('a b', 80, 24, 'main', { protocol: 'http:', host: 'nas' })).toBe(
      'ws://nas/api/v1/sandboxes/a%20b/terminal?columns=80&rows=24&session=main',
    )
  })

  it('has no row of keys where a keyboard has them', async () => {
    await mountWindow()
    expect(document.querySelector('[data-testid="terminal-keys"]')).toBeNull()
  })

  it('gives a touch screen the keys its keyboard lacks', async () => {
    screen.touch = true
    await mountWindow()
    const socket = FakeSocket.made[0]!
    const terminal = terminals[0]!
    typedTo(socket)
    await click(t('terminalKeys.escape'))
    await click(t('terminalKeys.tab'))
    await press(t('terminalKeys.backTab'))
    await press(t('terminalKeys.up'))
    expect(typedTo(socket)).toEqual(['\x1b', '\t', '\x1b[Z', '\x1b[A'])
    // A program that asked for application cursor keys gets them.
    terminal.modes.applicationCursorKeysMode = true
    await press(t('terminalKeys.up'))
    expect(typedTo(socket)).toEqual(['\x1bOA'])
  })

  it('holds Ctrl of that row for the one key typed after it', async () => {
    screen.touch = true
    await mountWindow()
    const socket = FakeSocket.made[0]!
    const terminal = terminals[0]!
    typedTo(socket)
    const ctrl = () => button(t('terminalKeys.ctrl')).getAttribute('aria-pressed')
    await click(t('terminalKeys.ctrl'))
    expect(ctrl()).toBe('true')
    // What the terminal answers a program, or what is pasted, is no key.
    terminal.data!('\x1b[?1;2c')
    await settle()
    expect(ctrl()).toBe('true')
    terminal.data!('c')
    await settle()
    expect(typedTo(socket)).toEqual(['\x1b[?1;2c', '\x03'])
    expect(ctrl()).toBe('false')
    terminal.data!('c')
    expect(typedTo(socket)).toEqual(['c'])
    // With a key of the row as well.
    await click(t('terminalKeys.ctrl'))
    await press(t('terminalKeys.right'))
    expect(typedTo(socket)).toEqual(['\x1b[1;5C'])
    expect(ctrl()).toBe('false')
  })
})
