import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createMemoryHistory, createRouter } from 'vue-router'

import { ApiProblem } from '@/shared/api/client'
import { holdSessionSecrets, sessionHeaders, sessionSecrets } from '@/shared/api/session-secrets'
import type { StartedSession } from '@/shared/api/types'
import { i18n } from '@/shared/i18n'

import { completeSignIn, fetchSession, login } from '../api'
import { deviceName } from '../device'
import { useSessionStore } from '../store'
import LoginPage from './LoginPage.vue'

vi.mock('../api', () => ({ login: vi.fn(), completeSignIn: vi.fn(), fetchSession: vi.fn() }))

const session: StartedSession = {
  account: {
    id: 1,
    name: 'alice',
    full_name: null,
    role: 'admin',
    permissions: ['system.view'],
    password_change_required: false,
    password_locked: false,
    created_at: 1_700_000_000,
  },
  csrf_token: 'csrf-1',
  link_token: 'link-1',
  expires_at: 0,
}

const challenge = { token: 'token-1', expires_at: 1_700_000_300 }

/** Pages mounted, unmounted after each test: their listeners stay otherwise. */
const mounted: VueWrapper[] = []

/** The sign-in page as it shows, before anything is typed. */
async function showLoginPage(queryClient = new QueryClient()) {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/login', name: 'login', component: LoginPage },
      { path: '/', name: 'desktop', component: { template: '<div />' } },
    ],
  })
  await router.push('/login')
  const wrapper = mount(LoginPage, {
    global: { plugins: [router, i18n, [VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  })
  mounted.push(wrapper)
  await flushPromises()
  return { wrapper, router }
}

async function renderLoginPage() {
  const { wrapper, router } = await showLoginPage()
  await wrapper.find('#login-name').setValue('alice')
  await wrapper.find('#login-password').setValue('correct horse battery')
  await wrapper.find('form').trigger('submit')
  await flushPromises()
  return { wrapper, router }
}

beforeEach(() => {
  setActivePinia(createPinia())
  i18n.global.locale.value = 'en'
  vi.mocked(login).mockReset()
  vi.mocked(completeSignIn).mockReset()
  vi.mocked(fetchSession).mockReset()
  deviceName.value = null
  document.body.innerHTML = ''
  window.localStorage.clear()
  holdSessionSecrets(null)
})

afterEach(() => {
  for (const wrapper of mounted.splice(0)) wrapper.unmount()
})

describe('LoginPage', () => {
  it('says which NAS it belongs to, where the NAS tells its name', async () => {
    vi.mocked(login).mockRejectedValue(new ApiProblem(401, 'invalid_credentials'))
    const name = () => document.querySelector('[data-testid="device-name"]')

    await renderLoginPage()
    expect(name()).toBeNull()

    document.body.innerHTML = ''
    deviceName.value = 'attic'
    await renderLoginPage()
    expect(name()?.textContent?.trim()).toBe('attic')
  })

  it('signs in and opens the desktop', async () => {
    vi.mocked(login).mockResolvedValue({ kind: 'signed_in', session })

    const { router } = await renderLoginPage()

    expect(login).toHaveBeenCalledWith('alice', 'correct horse battery')
    expect(useSessionStore().info?.account.name).toBe('alice')
    expect(router.currentRoute.value.name).toBe('desktop')
  })

  it('explains a failed login and clears the password', async () => {
    vi.mocked(login).mockRejectedValue(new ApiProblem(401, 'invalid_credentials'))

    const { wrapper, router } = await renderLoginPage()

    expect(wrapper.find('[role="alert"]').text()).toBe('Wrong name or password.')
    expect((wrapper.find('#login-password').element as HTMLInputElement).value).toBe('')
    expect(router.currentRoute.value.name).toBe('login')
  })

  it('asks for the code from the app when the account has a second factor', async () => {
    vi.mocked(login).mockResolvedValue({ kind: 'second_factor', challenge })
    vi.mocked(completeSignIn).mockResolvedValue(session)

    const { wrapper, router } = await renderLoginPage()

    expect(router.currentRoute.value.name).toBe('login')
    expect(useSessionStore().info).toBeNull()
    const code = wrapper.find('#login-code')
    expect(code.attributes('autocomplete')).toBe('one-time-code')
    expect(code.attributes('inputmode')).toBe('numeric')
    expect(document.activeElement).toBe(code.element)
    await code.setValue('123456')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(completeSignIn).toHaveBeenCalledWith('token-1', '123456')
    expect(useSessionStore().info?.account.name).toBe('alice')
    expect(router.currentRoute.value.name).toBe('desktop')
  })

  it('takes a recovery code instead', async () => {
    vi.mocked(login).mockResolvedValue({ kind: 'second_factor', challenge })
    vi.mocked(completeSignIn).mockResolvedValue(session)
    const { wrapper } = await renderLoginPage()

    const toggle = wrapper
      .findAll('button[type="button"]')
      .find((b) => b.text() === 'Use a recovery code')
    await toggle!.trigger('click')

    expect(wrapper.find('label').text()).toBe('Recovery code')
    expect(wrapper.find('#login-code').attributes('autocomplete')).toBe('off')
    await wrapper.find('#login-code').setValue('abcde-fghjk')
    await wrapper.find('form').trigger('submit')
    await flushPromises()
    expect(completeSignIn).toHaveBeenCalledWith('token-1', 'abcde-fghjk')
  })

  it('explains a wrong code and lets it be typed again', async () => {
    vi.mocked(login).mockResolvedValue({ kind: 'second_factor', challenge })
    vi.mocked(completeSignIn).mockRejectedValue(new ApiProblem(422, 'invalid_code'))
    const { wrapper } = await renderLoginPage()

    await wrapper.find('#login-code').setValue('000000')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(wrapper.find('[role="alert"]').text()).toBe('The code is wrong.')
    expect((wrapper.find('#login-code').element as HTMLInputElement).value).toBe('')
  })

  it('goes back to the password once the sign-in has expired', async () => {
    vi.mocked(login).mockResolvedValue({ kind: 'second_factor', challenge })
    vi.mocked(completeSignIn).mockRejectedValue(new ApiProblem(401, 'sign_in_expired'))
    const { wrapper } = await renderLoginPage()

    await wrapper.find('#login-code').setValue('123456')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(wrapper.find('#login-password').exists()).toBe(true)
    expect(wrapper.find('[role="alert"]').text()).toBe(
      'The sign-in took too long, the code was wrong too often, or it was ended. Sign in again.',
    )
  })

  it('goes back to the start on request', async () => {
    vi.mocked(login).mockResolvedValue({ kind: 'second_factor', challenge })
    const { wrapper } = await renderLoginPage()

    const back = wrapper
      .findAll('button[type="button"]')
      .find((b) => b.text() === 'Back to sign-in')
    await back!.trigger('click')

    expect(wrapper.find('#login-password').exists()).toBe(true)
    expect(wrapper.find('#login-code').exists()).toBe(false)
  })
})

/**
 * Two tabs asked to sign in again (after an idle timeout, say). Signing in
 * in the second as well would end the first one's new session, as the
 * browser keeps one cookie, and the first would ask again: the second takes
 * it over instead.
 */
describe('LoginPage beside another tab', () => {
  const KEY = 'zendiloos.session'
  const signedIn = { account: session.account, expires_at: 0 }
  const storeTheirs = (csrf: string) =>
    window.localStorage.setItem(KEY, JSON.stringify({ csrf, link: `link-${csrf}` }))

  it("takes over the session the other tab signed in with, forgetting this tab's account", async () => {
    storeTheirs('csrf-2')
    vi.mocked(fetchSession).mockImplementation(() => {
      expect(sessionHeaders()).toEqual({ 'X-CSRF-Token': 'csrf-2' })
      return Promise.resolve(signedIn)
    })
    const queryClient = new QueryClient()
    queryClient.setQueryData(['shares'], ['from the account before'])

    const { router } = await showLoginPage(queryClient)

    expect(router.currentRoute.value.name).toBe('desktop')
    expect(login).not.toHaveBeenCalled()
    expect(useSessionStore().info?.account.name).toBe('alice')
    expect(sessionSecrets()).toEqual({ csrf: 'csrf-2', link: 'link-csrf-2' })
    expect(queryClient.getQueryData(['shares'])).toBeUndefined()
  })

  it('stays while what the other tab kept has ended too, and looks again when it signs in', async () => {
    storeTheirs('csrf-2')
    vi.mocked(fetchSession).mockResolvedValue(null)
    const { router } = await showLoginPage()

    expect(router.currentRoute.value.name).toBe('login')
    expect(sessionSecrets()).toBeNull()
    expect(sessionHeaders()).toEqual({})

    storeTheirs('csrf-3')
    vi.mocked(fetchSession).mockResolvedValue(signedIn)
    window.dispatchEvent(new StorageEvent('storage', { key: KEY }))
    await flushPromises()
    expect(router.currentRoute.value.name).toBe('desktop')
    expect(sessionHeaders()).toEqual({ 'X-CSRF-Token': 'csrf-3' })
  })

  it('keeps the form back while it takes over, so that no sign-in crosses it', async () => {
    storeTheirs('csrf-2')
    let answer: (info: typeof signedIn) => void = () => {}
    vi.mocked(fetchSession).mockReturnValue(new Promise((resolve) => (answer = resolve)))
    const { wrapper, router } = await showLoginPage()

    expect(wrapper.find('button[type="submit"]').attributes('disabled')).toBeDefined()
    await wrapper.find('#login-name').setValue('bob')
    await wrapper.find('#login-password').setValue('correct horse battery')
    await wrapper.find('form').trigger('submit')
    answer(signedIn)
    await flushPromises()

    expect(login).not.toHaveBeenCalled()
    expect(router.currentRoute.value.name).toBe('desktop')
    expect(sessionSecrets()).toEqual({ csrf: 'csrf-2', link: 'link-csrf-2' })
  })

  it('leaves a session started here while it asks the server with its own secrets', async () => {
    for (const theirs of [null, signedIn]) {
      setActivePinia(createPinia())
      holdSessionSecrets(null)
      storeTheirs('csrf-2')
      let answer: (info: typeof signedIn | null) => void = () => {}
      vi.mocked(fetchSession).mockReturnValue(new Promise((resolve) => (answer = resolve)))
      const store = useSessionStore()

      const takingOver = store.takeOver()
      const bob = { ...session, account: { ...session.account, name: 'bob' } }
      store.start(bob)
      answer(theirs)

      expect(await takingOver).toBe(false)
      expect(store.info?.account.name).toBe('bob')
      expect(sessionSecrets()).toEqual({ csrf: 'csrf-1', link: 'link-1' })
    }
  })

  it('looks again when the tab comes to the front', async () => {
    const { router } = await showLoginPage()
    expect(fetchSession).not.toHaveBeenCalled()

    storeTheirs('csrf-4')
    vi.mocked(fetchSession).mockResolvedValue(signedIn)
    document.dispatchEvent(new Event('visibilitychange'))
    await flushPromises()
    expect(router.currentRoute.value.name).toBe('desktop')
  })
})
