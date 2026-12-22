import { mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiProblem } from '@/shared/api/client'
import { i18n } from '@/shared/i18n'

import { LoadState } from './index'

const gone = new ApiProblem(502, 'agent_failed', 'no answer')

function shown(props: Record<string, unknown>) {
  return mount(LoadState, {
    props: { loaded: true, emptyText: 'Nothing yet.', ...props },
    slots: { default: '<p>the list</p>' },
    global: { plugins: [i18n] },
  })
}

beforeEach(() => (i18n.global.locale.value = 'en'))

describe('the state of a list', () => {
  it('is loading until it is known, and empty only once it is', () => {
    const loading = shown({ loaded: false, empty: true })
    expect(loading.find('[data-testid="loading"]').exists()).toBe(true)
    expect(loading.text()).not.toContain('Nothing yet.')
    expect(shown({ empty: true }).text()).toBe('Nothing yet.')
    expect(shown({}).text()).toBe('the list')
  })

  it('says why it cannot be read, not that it is empty, and asks again', async () => {
    const retry = vi.fn()
    const failed = shown({ loaded: false, empty: true, error: gone, retry })
    expect(failed.text()).toContain('no answer')
    expect(failed.text()).not.toContain('Nothing yet.')
    expect(failed.find('[data-testid="loading"]').exists()).toBe(false)
    await failed.get('button').trigger('click')
    expect(retry).toHaveBeenCalledOnce()
  })

  it('keeps what was read before below the error', () => {
    const stale = shown({ error: gone })
    expect(stale.text()).toContain('no answer')
    expect(stale.text()).toContain('the list')
  })

  it('tells nothing there from nothing found', () => {
    expect(shown({ noMatch: true }).text()).toBe(i18n.global.t('common.noMatch'))
    expect(shown({ empty: true, noMatch: true }).text()).toBe('Nothing yet.')
  })
})
