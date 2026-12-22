import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick, ref } from 'vue'

import { keepSessionSecrets } from '@/shared/api/session-secrets'
import { i18n } from '@/shared/i18n'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { button, click, mountApp, page, press, screen, settle } from '@/shared/test-support/mount'

import { FILL, KEYSYM } from '../lib/touch-keyboard'
import VmConsole from './VmConsole.vue'

const t = (key: string) => i18n.global.t(key)

/** noVNC's client, pretended: what it was given and asked. */
const clients: FakeRfb[] = []

class FakeRfb extends EventTarget {
  scaleViewport = false
  resizeSession = true
  viewOnly = false
  focusOnClick = true
  background = ''
  sendCtrlAltDel = vi.fn()
  sendKey = vi.fn()
  focus = vi.fn()
  disconnect = vi.fn(() => this.dispatchEvent(new CustomEvent('disconnect')))
  constructor(
    readonly target: HTMLElement,
    readonly channel: FakeSocket,
  ) {
    super()
    clients.push(this)
  }
}

vi.mock('@novnc/novnc', () => ({ default: FakeRfb }))

class FakeSocket extends EventTarget {
  static opened: FakeSocket[] = []
  constructor(
    readonly url: string,
    readonly protocols: string[],
  ) {
    super()
    FakeSocket.opened.push(this)
  }
  close(code = 1000, reason = ''): void {
    this.dispatchEvent(Object.assign(new Event('close'), { code, reason }))
  }
}

beforeEach(() => {
  clients.length = 0
  FakeSocket.opened = []
  vi.stubGlobal('WebSocket', FakeSocket)
})

afterEach(() => {
  vi.unstubAllGlobals()
  screen.touch = false
})

/** The console of a VM on a touch screen, connected. */
async function touched() {
  screen.touch = true
  await mountApp(VmConsole, { props: { vm: '0a1b2c3d4e5f' } })
  await settle()
  const client = clients[0]!
  client.dispatchEvent(new CustomEvent('connect'))
  await settle()
  const field = document.querySelector<HTMLTextAreaElement>('[data-testid="vm-keyboard-field"]')!
  /** What a keyboard does to the field: its text becomes `value`. */
  const fieldBecomes = async (value: string) => {
    field.value = value
    field.dispatchEvent(new Event('input'))
    await settle()
  }
  /** The key symbols sent since the last asking, pressed and released as `[keysym, down]`. */
  const sent = () => {
    const keys = client.sendKey.mock.calls.map(([keysym, code, down]) => {
      expect(code).toBeNull()
      return [keysym, down] as [number, boolean]
    })
    client.sendKey.mockClear()
    return keys
  }
  return { client, field, fieldBecomes, sent }
}

describe('a VM console', () => {
  it('connects noVNC to the console socket, scaled to the window', async () => {
    keepSessionSecrets({ csrf: 'csrf-1', link: 'link-1' })
    await mountApp(VmConsole, { props: { vm: '0a1b2c3d4e5f' } })
    await settle()
    expect(FakeSocket.opened).toHaveLength(1)
    expect(FakeSocket.opened[0]!.url).toMatch(/^ws:\/\/[^/]+\/api\/v1\/vms\/0a1b2c3d4e5f\/console$/)
    // The CSRF token as a protocol: a browser's WebSocket takes no headers.
    expect(FakeSocket.opened[0]!.protocols).toEqual(['binary', 'zendiloos.csrf.csrf-1'])
    const client = clients[0]!
    expect(client.channel).toBe(FakeSocket.opened[0])
    expect(client.scaleViewport && !client.resizeSession).toBe(true)
    expect(page()).toContain(t('vms.consoleWindow.connecting'))
    expect(button(t('vms.consoleWindow.ctrlAltDel')).disabled).toBe(true)

    client.dispatchEvent(new CustomEvent('connect'))
    await settle()
    await click(t('vms.consoleWindow.ctrlAltDel'))
    expect(client.sendCtrlAltDel).toHaveBeenCalledOnce()
  })

  it('opens nothing once it is closed, however late noVNC comes', async () => {
    const { wrapper } = await mountApp(VmConsole, { props: { vm: '0a1b2c3d4e5f' } })
    FakeSocket.opened = []
    clients.length = 0
    // Another VM, and the window closed before its connection is made.
    void wrapper.setProps({ vm: 'ffffffffffff' })
    await nextTick()
    wrapper.unmount()
    await settle()
    expect(FakeSocket.opened).toHaveLength(0)
    expect(clients).toHaveLength(0)
  })

  it('takes the keyboard only while its window is in front', async () => {
    const front = ref(false)
    await mountApp(VmConsole, {
      props: { vm: '0a1b2c3d4e5f' },
      global: {
        provide: {
          [WINDOW_SECTION as symbol]: { section: ref(undefined), navigate: () => undefined, front },
        },
      },
    })
    clients[0]!.dispatchEvent(new CustomEvent('connect'))
    expect(clients[0]!.focus).not.toHaveBeenCalled()
  })

  it('says why the console closed and connects again', async () => {
    await mountApp(VmConsole, { props: { vm: '0a1b2c3d4e5f' } })
    await settle()
    FakeSocket.opened[0]!.close(4000, 'the virtual machine is not running')
    clients[0]!.dispatchEvent(new CustomEvent('disconnect'))
    await settle()
    expect(page()).toContain('the virtual machine is not running')
    await click(t('vms.consoleWindow.reconnect'))
    await settle()
    expect(FakeSocket.opened).toHaveLength(2)
  })

  it('says only that it closed when the VM stopped', async () => {
    await mountApp(VmConsole, { props: { vm: '0a1b2c3d4e5f' } })
    await settle()
    FakeSocket.opened[0]!.close(1000, 'ended')
    clients[0]!.dispatchEvent(new CustomEvent('disconnect'))
    await settle()
    expect(page()).toContain(t('vms.consoleWindow.closed'))
  })

  it('has no keyboard of its own where a real one is', async () => {
    await mountApp(VmConsole, { props: { vm: '0a1b2c3d4e5f' } })
    await settle()
    clients[0]!.dispatchEvent(new CustomEvent('connect'))
    await settle()
    expect(document.querySelector('[data-testid="vm-keyboard"]')).toBeNull()
    expect(document.querySelector('[data-testid="vm-keyboard-field"]')).toBeNull()
    expect(document.querySelector('[data-testid="terminal-keys"]')).toBeNull()
  })

  it('brings a touch screen’s keyboard up and takes it away again', async () => {
    const { client, field } = await touched()
    const toggle = button(t('vms.consoleWindow.keyboard'))
    expect(toggle.getAttribute('aria-pressed')).toBe('false')
    await click(t('vms.consoleWindow.keyboard'))
    expect(document.activeElement).toBe(field)
    expect(toggle.getAttribute('aria-pressed')).toBe('true')
    expect(field.value).toBe(FILL)
    // A tap on the screen is the VM's mouse and must leave the keyboard up.
    expect(client.focusOnClick).toBe(false)
    const screenTap = new Event('pointerdown', { bubbles: true, cancelable: true })
    document.querySelector('[data-testid="vm-screen"]')!.dispatchEvent(screenTap)
    expect(screenTap.defaultPrevented).toBe(true)

    await click(t('vms.consoleWindow.keyboard'))
    expect(document.activeElement).not.toBe(field)
    expect(toggle.getAttribute('aria-pressed')).toBe('false')
    expect(client.focusOnClick).toBe(true)
    // Without the keyboard a tap is a tap again.
    const tap = new Event('pointerdown', { bubbles: true, cancelable: true })
    document.querySelector('[data-testid="vm-screen"]')!.dispatchEvent(tap)
    expect(tap.defaultPrevented).toBe(false)
  })

  it('sends what is typed key by key, Shift where a character needs it', async () => {
    const { field, fieldBecomes, sent } = await touched()
    await click(t('vms.consoleWindow.keyboard'))
    await fieldBecomes(`${FILL}l`)
    expect(sent()).toEqual([
      [0x6c, true],
      [0x6c, false],
    ])
    // The field is as before each time, so the next key is seen again.
    expect(field.value).toBe(FILL)
    await fieldBecomes(`${FILL}S!`)
    expect(sent().map(([keysym]) => keysym)).toEqual([
      KEYSYM.shift,
      0x53,
      0x53,
      KEYSYM.shift,
      KEYSYM.shift,
      0x21,
      0x21,
      KEYSYM.shift,
    ])
  })

  it('sends Backspace for what a keyboard took away, and Enter', async () => {
    const { field, fieldBecomes, sent } = await touched()
    await click(t('vms.consoleWindow.keyboard'))
    await fieldBecomes(FILL.slice(0, -2))
    expect(sent()).toEqual([
      [KEYSYM.backspace, true],
      [KEYSYM.backspace, false],
      [KEYSYM.backspace, true],
      [KEYSYM.backspace, false],
    ])
    expect(field.value).toBe(FILL)
    const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })
    field.dispatchEvent(enter)
    expect(enter.defaultPrevented).toBe(true)
    expect(sent()).toEqual([
      [KEYSYM.enter, true],
      [KEYSYM.enter, false],
    ])
  })

  it('waits for a word a keyboard is still putting together', async () => {
    const { field, fieldBecomes, sent } = await touched()
    await click(t('vms.consoleWindow.keyboard'))
    field.dispatchEvent(new Event('compositionstart'))
    await fieldBecomes(`${FILL}h`)
    await fieldBecomes(`${FILL}hi`)
    expect(sent()).toEqual([])
    field.dispatchEvent(new Event('compositionend'))
    await settle()
    expect(sent().map(([keysym]) => keysym)).toEqual([0x68, 0x68, 0x69, 0x69])
    expect(field.value).toBe(FILL)
  })

  it('has the keys a touch keyboard lacks, and Ctrl for the key after it', async () => {
    const { fieldBecomes, sent } = await touched()
    await click(t('terminalKeys.escape'))
    expect(sent()).toEqual([
      [KEYSYM.escape, true],
      [KEYSYM.escape, false],
    ])
    await press(t('terminalKeys.up'))
    expect(sent().map(([keysym]) => keysym)).toEqual([KEYSYM.up, KEYSYM.up])

    await click(t('terminalKeys.ctrl'))
    await click(t('vms.consoleWindow.keyboard'))
    await fieldBecomes(`${FILL}c`)
    expect(sent()).toEqual([
      [KEYSYM.control, true],
      [0x63, true],
      [0x63, false],
      [KEYSYM.control, false],
    ])
    // Held for that one key only.
    expect(button(t('terminalKeys.ctrl')).getAttribute('aria-pressed')).toBe('false')
    await fieldBecomes(`${FILL}c`)
    expect(sent()).toEqual([
      [0x63, true],
      [0x63, false],
    ])
    // And with a key of the row.
    await click(t('terminalKeys.ctrl'))
    await press(t('terminalKeys.left'))
    expect(sent().map(([keysym]) => keysym)).toEqual([
      KEYSYM.control,
      KEYSYM.left,
      KEYSYM.left,
      KEYSYM.control,
    ])
    expect(button(t('terminalKeys.ctrl')).getAttribute('aria-pressed')).toBe('false')
  })
})
