import { mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it } from 'vitest'
import { h, ref } from 'vue'

import { i18n } from '@/shared/i18n'

import { AppFrame } from '.'

const KEY = 'zendiloos.navigation.test'

function frame(current = 'one') {
  i18n.global.locale.value = 'en'
  const section = ref(current)
  const wrapper = mount(
    {
      render: () =>
        h(
          AppFrame,
          {
            foldable: 'test',
            search: 'Search',
            groups: [
              { id: 'first', label: 'First', items: [{ id: 'one', label: 'One' }] },
              { id: 'more', label: 'More', items: [{ id: 'two', label: 'Two', alert: true }] },
            ],
            section: section.value,
            'onUpdate:section': (value: string) => (section.value = value),
          },
          { default: () => 'content' },
        ),
    },
    { global: { plugins: [i18n] } },
  )
  const heading = (id: string) => wrapper.find(`[data-testid="group-${id}"]`)
  return {
    wrapper,
    section,
    heading,
    open: (id: string) => heading(id).attributes('aria-expanded') === 'true',
  }
}

beforeEach(() => localStorage.clear())

describe('the groups of a foldable navigation', () => {
  it('open and close, the one of the page shown open at first', async () => {
    const { wrapper, heading, open } = frame()
    expect(open('first')).toBe(true)
    expect(open('more')).toBe(false)
    // Closed, a group still says that one of its pages needs attention.
    expect(heading('more').find('.bg-destructive').exists()).toBe(true)
    await heading('more').trigger('click')
    expect(open('more')).toBe(true)
    expect(heading('more').find('.bg-destructive').exists()).toBe(false)
    await heading('first').trigger('click')
    expect(open('first')).toBe(false)
    wrapper.unmount()
  })

  it('stay as they were left, in this browser', async () => {
    const first = frame()
    await first.heading('more').trigger('click')
    first.wrapper.unmount()
    const second = frame()
    expect(second.open('more')).toBe(true)
    second.wrapper.unmount()
  })

  it('open for a page reached from elsewhere, and for what a search finds', async () => {
    const { wrapper, section, open } = frame()
    await wrapper.find('nav input').setValue('two')
    expect(open('more')).toBe(true)
    await wrapper.find('nav input').setValue('')
    expect(open('more')).toBe(false)
    section.value = 'two'
    await wrapper.vm.$nextTick()
    await wrapper.vm.$nextTick()
    expect(open('more')).toBe(true)
    wrapper.unmount()
  })

  it('take nothing senseless from the storage', () => {
    for (const stored of ['no json', '{"a":1}', '[1,null]']) {
      localStorage.setItem(KEY, stored)
      const { wrapper, open } = frame()
      expect(open('first')).toBe(true)
      expect(open('more')).toBe(false)
      wrapper.unmount()
    }
  })
})
