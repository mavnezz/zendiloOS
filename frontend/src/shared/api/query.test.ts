import { beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, h, ref } from 'vue'

import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { mountApp, page, settle } from '@/shared/test-support/mount'

import { useQuery } from './query'

const asked = vi.fn(() => Promise.resolve(`answer ${asked.mock.calls.length}`))

const Reader = defineComponent({
  props: { on: { type: Boolean, default: true } },
  setup(props) {
    const { data } = useQuery({ queryKey: ['x'], queryFn: asked, enabled: () => props.on })
    return () => h('p', data.value ?? 'nothing')
  },
})

const inWindow = (visible = ref(true)) => ({
  global: {
    provide: {
      [WINDOW_SECTION as symbol]: { section: ref(undefined), navigate: () => undefined, visible },
    },
  },
})

beforeEach(() => asked.mockClear())

describe('what an app asks for', () => {
  it('waits while its window is minimized, keeps what is there and is read again after', async () => {
    const visible = ref(true)
    const { queryClient } = await mountApp(Reader, inWindow(visible))
    expect(page()).toBe('answer 1')
    visible.value = false
    await settle()
    await queryClient.invalidateQueries()
    await settle()
    expect(asked).toHaveBeenCalledTimes(1)
    expect(page()).toBe('answer 1')
    visible.value = true
    await settle()
    expect(page()).toBe('answer 2')
  })

  it('is asked for only when it is wanted, in a window or not', async () => {
    await mountApp(Reader, { props: { on: false }, ...inWindow() })
    expect(asked).not.toHaveBeenCalled()
    await mountApp(Reader)
    expect(asked).toHaveBeenCalledTimes(1)
  })
})
