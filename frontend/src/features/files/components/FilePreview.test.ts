import { afterEach, describe, expect, it } from 'vitest'

import { cleanup, mountApp, on, page, problem, settle } from '@/shared/testing/server'

import FilePreview from './FilePreview.vue'

afterEach(cleanup)

describe('the preview of a text file', () => {
  it('is not covered by a late failure of the file before', async () => {
    let fail: (value: unknown) => void = () => undefined
    on('GET', '/api/v1/files/shares/1/download', (call) =>
      call.query.get('path') === 'old.txt'
        ? new Promise((done) => (fail = done))
        : new Response('what it says'),
    )
    const wrapper = mountApp(FilePreview, { props: { share: 1, path: 'old.txt', open: true } })
    await settle()
    await wrapper.setProps({ path: 'new.txt' })
    await settle()
    expect(page()).toContain('what it says')

    fail(problem(500, 'internal'))
    await settle()
    expect(page()).toContain('what it says')
    expect(document.querySelector('[role="alert"]')).toBeNull()
  })
})
