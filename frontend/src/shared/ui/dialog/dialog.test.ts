import { afterEach, describe, expect, it, vi } from 'vitest'
import { type Component, h } from 'vue'

import { i18n } from '@/shared/i18n'
import { click, mountApp, page, press, screen, settle, type } from '@/shared/test-support/mount'

import { ModalDialog, StepDialog } from './index'

const t = (key: string) => i18n.global.t(key)

async function dialog(component: Component, props: Record<string, unknown> = {}) {
  const { wrapper } = await mountApp(component, {
    props: {
      open: true,
      title: 'A long form',
      closeLabel: 'Close',
      'onUpdate:open': (open: boolean) => void wrapper.setProps({ open }),
      ...props,
    },
    slots: { default: () => h('input', { id: 'field' }) },
  })
  const set = async (to: Record<string, unknown>) => {
    await wrapper.setProps(to)
    await settle()
  }
  return { shown: () => page().includes('A long form'), set }
}

async function escape(): Promise<void> {
  document
    .querySelector('[role="dialog"]')!
    .dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  await settle()
}

/** A click on what lies behind the dialog. */
async function beside(): Promise<void> {
  // reka listens for one a tick after the dialog opened.
  await settle()
  document.body.dispatchEvent(
    new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0 }),
  )
  document.body.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }))
  await settle()
}

/** What someone types bubbles up to the dialog. */
async function typed(): Promise<void> {
  await type('#field', 'an hour of work')
  document.querySelector('#field')!.dispatchEvent(new Event('input', { bubbles: true }))
  await settle()
}

afterEach(() => {
  vi.useRealTimers()
  screen.touch = false
})

describe.each([
  ['a dialog', ModalDialog],
  ['a dialog in steps', StepDialog],
] as const)('%s', (_, component) => {
  it('closes by Escape and by its button while nothing was typed', async () => {
    const one = await dialog(component, { keepsInput: true })
    await escape()
    expect(one.shown()).toBe(false)
    const two = await dialog(component)
    await typed()
    await press('Close')
    expect(two.shown()).toBe(false)
  })

  it('asks before it drops what was typed, and ignores a click beside it', async () => {
    const { shown } = await dialog(component, { keepsInput: true })
    await typed()
    await beside()
    expect(shown()).toBe(true)
    expect(page()).not.toContain(t('common.leave.title'))

    await escape()
    expect(page()).toContain(t('common.leave.title'))
    await click(t('common.leave.stay'))
    expect(shown()).toBe(true)

    await press('Close')
    await click(t('common.leave.discard'))
    expect(shown()).toBe(false)
  })

  it('asks as well when only its buttons changed something', async () => {
    const { shown } = await dialog(component, { keepsInput: true, changed: true })
    await beside()
    await escape()
    expect(shown()).toBe(true)
    expect(page()).toContain(t('common.leave.title'))
  })

  it('starts in its first field', async () => {
    await dialog(component)
    expect(document.activeElement?.id).toBe('field')
  })

  it('does not bring up the keyboard of a touch screen', async () => {
    screen.touch = true
    await dialog(component)
    expect(document.activeElement?.id).not.toBe('field')
  })

  it('has nothing left to ask once what ran has ended', async () => {
    const { set } = await dialog(component, { running: 'The upload stops.' })
    await escape()
    await set({ running: null })
    expect(page()).not.toContain(t('common.leave.title'))
    expect(page()).not.toContain(t('common.leave.runningTitle'))
  })

  it('asks before it stops what runs in it', async () => {
    const { shown } = await dialog(component, { running: 'The upload stops.' })
    await escape()
    expect(shown()).toBe(true)
    expect(page()).toContain('The upload stops.')
    await click(t('common.leave.stop'))
    expect(shown()).toBe(false)
  })

  it('is left by its own buttons only when it says so', async () => {
    const { shown } = await dialog(component, { locked: true })
    expect(document.querySelector('[aria-label="Close"]')).toBeNull()
    await escape()
    await beside()
    expect(shown()).toBe(true)
  })
})
