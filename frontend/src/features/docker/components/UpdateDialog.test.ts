import { afterEach, describe, expect, it } from 'vitest'

import type { DockerContainer } from '@/shared/api/types'
import { cleanup, mountApp, on, page, settle } from '@/shared/testing/server'

import UpdateDialog from './UpdateDialog.vue'

afterEach(cleanup)

const container = (id: string) => ({ id, name: id, image: `${id}:1` }) as DockerContainer

describe('asking before an update', () => {
  it('says how this container goes, not a late answer about the one before', async () => {
    const answers: Record<string, (value: unknown) => void> = {}
    for (const id of ['web', 'db']) {
      on(
        'GET',
        `/api/v1/docker/containers/${id}/update`,
        () => new Promise((done) => (answers[id] = done)),
      )
    }
    const wrapper = mountApp(UpdateDialog, { props: { container: container('web') } })
    await wrapper.setProps({ open: true })
    await settle()
    await wrapper.setProps({ open: false })
    await wrapper.setProps({ container: container('db'), open: true })
    await settle()

    answers.db!({ project: 'database', image: null })
    await settle()
    answers.web!({ project: 'website', image: null })
    await settle()
    expect(page()).toContain('database')
    expect(page()).not.toContain('website')
  })
})
