import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import { h, nextTick, ref } from 'vue'

import { i18n } from '@/shared/i18n'
import { TERMINAL_KEYS } from '@/shared/lib/terminal-keys'

import { TerminalKeys } from '.'

function row() {
  i18n.global.locale.value = 'en'
  const ctrl = ref(false)
  const pressed: string[] = []
  const wrapper = mount(
    {
      render: () =>
        h(TerminalKeys, {
          ctrl: ctrl.value,
          'onUpdate:ctrl': (value: boolean) => (ctrl.value = value),
          onKey: (key: string) => pressed.push(key),
        }),
    },
    { global: { plugins: [i18n] } },
  )
  const key = (name: string) =>
    wrapper
      .findAll('button')
      .find((button) => (button.attributes('aria-label') ?? button.text()) === name)!
  return { wrapper, ctrl, pressed, key }
}

describe('the row of keys under a terminal', () => {
  it('has Ctrl and every key a touch keyboard lacks, each by a name', () => {
    const { wrapper } = row()
    const names = wrapper.findAll('button').map((b) => b.attributes('aria-label') ?? b.text())
    expect(names).toEqual([
      'Ctrl',
      'Esc',
      'Tab',
      'Shift+Tab',
      'Left',
      'Down',
      'Up',
      'Right',
      'PgUp',
      'PgDn',
    ])
    expect(names).toHaveLength(TERMINAL_KEYS.length + 1)
    expect(wrapper.attributes('role')).toBe('toolbar')
  })

  it('says which key was pressed', async () => {
    const { pressed, key } = row()
    await key('Esc').trigger('click')
    await key('Shift+Tab').trigger('click')
    await key('Up').trigger('click')
    expect(pressed).toEqual(['escape', 'backTab', 'up'])
  })

  it('holds Ctrl until it is pressed again or taken off', async () => {
    const { ctrl, key } = row()
    expect(key('Ctrl').attributes('aria-pressed')).toBe('false')
    await key('Ctrl').trigger('click')
    expect(ctrl.value).toBe(true)
    expect(key('Ctrl').attributes('aria-pressed')).toBe('true')
    await key('Ctrl').trigger('click')
    expect(ctrl.value).toBe(false)
    // The terminal takes it off once a key was typed with it, and the row shows that.
    ctrl.value = true
    await nextTick()
    expect(key('Ctrl').attributes('aria-pressed')).toBe('true')
    ctrl.value = false
    await nextTick()
    expect(key('Ctrl').attributes('aria-pressed')).toBe('false')
  })

  it('leaves the focus where it is: a press does nothing of the pointer’s own', () => {
    const { wrapper, key } = row()
    for (const type of ['pointerdown', 'mousedown']) {
      const event = new Event(type, { bubbles: true, cancelable: true })
      key('Tab').element.dispatchEvent(event)
      expect(event.defaultPrevented).toBe(true)
    }
    expect(wrapper.exists()).toBe(true)
  })
})
