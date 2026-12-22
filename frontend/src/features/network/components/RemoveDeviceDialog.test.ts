import { afterEach, describe, expect, it } from 'vitest'

import type { NetworkDevice } from '@/shared/api/types'
import { cleanup, mountApp, on, page, settle } from '@/shared/testing/server'

import RemoveDeviceDialog from './RemoveDeviceDialog.vue'

afterEach(cleanup)

const device = (name: string) => ({ name }) as NetworkDevice
const plan = (name: string) => ({
  device: null,
  interfaces: [{ interface: name, becomes: { fate: 'switched_off' } }],
})

describe('removing a device', () => {
  it('shows what becomes of this one, not a late answer about the one before', async () => {
    const answers: ((value: unknown) => void)[] = []
    on('POST', '/api/v1/network/devices/plan', () => new Promise((done) => answers.push(done)))
    const wrapper = mountApp(RemoveDeviceDialog, { props: { device: device('br0') } })
    await wrapper.setProps({ open: true })
    await settle()
    await wrapper.setProps({ open: false })
    await wrapper.setProps({ device: device('br1'), open: true })
    await settle()
    expect(answers).toHaveLength(2)

    answers[1]!(plan('eth1'))
    await settle()
    answers[0]!(plan('eth0'))
    await settle()
    expect(page()).toContain('eth1')
    expect(page()).not.toContain('eth0')
  })
})
