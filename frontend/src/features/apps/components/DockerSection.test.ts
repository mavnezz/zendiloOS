import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'

import type { components } from '@/shared/api/schema'
import { i18n } from '@/shared/i18n'
import { WINDOW_SECTION } from '@/shared/lib/window-section'
import { click, mountApp, page, submit } from '@/shared/test-support/mount'
import { called, on, problem, reset } from '@/shared/test-support/server'

import DockerSection from './DockerSection.vue'

vi.mock('@/shared/api/client', async (original) =>
  (await import('@/shared/test-support/server')).routed(await original()),
)

const t = (key: string, values: Record<string, unknown> = {}) => i18n.global.t(key, values)
const docker: components['schemas']['DockerSetup'] = {
  installed: true,
  running: true,
  version: '27.5',
  volume: null,
  volumes: [
    { pool: 'tank', number: 1 },
    { pool: 'cold', number: 2 },
  ],
}
const openApp = vi.fn()

const open = (settings: boolean) =>
  mountApp(DockerSection, {
    props: { settings },
    global: {
      provide: {
        [WINDOW_SECTION as symbol]: { section: ref(undefined), navigate: () => {}, openApp },
      },
    },
  })

beforeEach(() => {
  reset()
  openApp.mockClear()
  on('GET', '/api/v1/apps/docker', docker)
})

describe('the Docker plugin', () => {
  it('leads to its page in the control panel once installed', async () => {
    await open(false)
    expect(page()).toContain(t('appStore.docker.about'))
    expect(page()).not.toContain(t('appStore.docker.choosePlace'))
    await click(t('appStore.plugins.configure'))
    expect(openApp).toHaveBeenCalledWith('settings', 'service-docker')
  })

  it('puts its data on a pool there', async () => {
    on('POST', '/api/v1/apps/docker', problem(409, 'refused', 'Docker is missing'))
    await open(true)
    expect(page()).not.toContain(t('appStore.docker.about'))
    await click(t('appStore.docker.choosePlace'))
    await submit('#docker-place')
    expect(called('POST', '/api/v1/apps/docker')[0]?.body).toEqual({ pool: 'tank' })
    expect(page()).toContain(t('errors.refused'))
  })

  it('leads from its settings to the Docker app once its data has a place', async () => {
    on('GET', '/api/v1/apps/docker', { ...docker, volume: { pool: 'tank', number: 1 } })
    await open(true)
    await click(t('appStore.docker.toApp'))
    expect(openApp).toHaveBeenCalledWith('docker')
  })
})
