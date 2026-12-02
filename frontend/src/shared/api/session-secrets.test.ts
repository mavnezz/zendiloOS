import { afterEach, describe, expect, it } from 'vitest'

import {
  forgetSessionSecrets,
  holdSessionSecrets,
  keepSessionSecrets,
  othersSessionSecrets,
  rereadSessionSecrets,
  sessionHeaders,
  sessionSecrets,
  socketProtocols,
  withLinkToken,
} from './session-secrets'

afterEach(() => {
  forgetSessionSecrets()
  window.localStorage.clear()
  rereadSessionSecrets()
})

describe("the session's secrets", () => {
  it('are kept for this origin, and found again by a tab opened later', () => {
    expect(sessionSecrets()).toBeNull()
    keepSessionSecrets({ csrf: 'csrf-1', link: 'link-1' })
    rereadSessionSecrets()
    expect(sessionSecrets()).toEqual({ csrf: 'csrf-1', link: 'link-1' })
    expect(sessionHeaders()).toEqual({ 'X-CSRF-Token': 'csrf-1' })
  })

  it('go when the session ends, but not those another tab signed in with since', () => {
    keepSessionSecrets({ csrf: 'csrf-1', link: 'link-1' })
    // Another tab signs in: the storage holds its session now.
    window.localStorage.setItem(
      'zendiloos.session',
      JSON.stringify({ csrf: 'csrf-2', link: 'link-2' }),
    )
    forgetSessionSecrets()
    expect(sessionSecrets()).toBeNull()
    rereadSessionSecrets()
    expect(sessionSecrets()).toEqual({ csrf: 'csrf-2', link: 'link-2' })
    forgetSessionSecrets()
    rereadSessionSecrets()
    expect(sessionSecrets()).toBeNull()
  })

  it("of another tab are told apart from this tab's, and tried without being stored", () => {
    expect(othersSessionSecrets()).toBeNull()
    keepSessionSecrets({ csrf: 'csrf-1', link: 'link-1' })
    expect(othersSessionSecrets()).toBeNull()
    window.localStorage.setItem(
      'zendiloos.session',
      JSON.stringify({ csrf: 'csrf-2', link: 'link-2' }),
    )
    const theirs = othersSessionSecrets()
    expect(theirs).toEqual({ csrf: 'csrf-2', link: 'link-2' })
    holdSessionSecrets(theirs)
    expect(sessionHeaders()).toEqual({ 'X-CSRF-Token': 'csrf-2' })
    expect(othersSessionSecrets()).toBeNull()
    holdSessionSecrets(null)
    expect(sessionSecrets()).toBeNull()
    expect(window.localStorage.getItem('zendiloos.session')).toContain('csrf-2')
  })

  it('are none when what is stored is not them', () => {
    for (const stored of ['{', '"csrf"', '{"csrf":"a"}', '{"csrf":"","link":""}']) {
      window.localStorage.setItem('zendiloos.session', stored)
      rereadSessionSecrets()
      expect(sessionSecrets()).toBeNull()
    }
    expect(sessionHeaders()).toEqual({})
  })

  it('go into what the browser loads by its address and the WebSocket protocols', () => {
    expect(withLinkToken('/api/v1/x?path=a')).toBe('/api/v1/x?path=a')
    expect(socketProtocols('binary')).toEqual(['binary'])
    keepSessionSecrets({ csrf: 'c-1', link: 'l+1/' })
    expect(withLinkToken('/api/v1/x?path=a')).toBe('/api/v1/x?path=a&link_token=l%2B1%2F')
    expect(withLinkToken('/api/v1/icon')).toBe('/api/v1/icon?link_token=l%2B1%2F')
    expect(socketProtocols('zendiloos')).toEqual(['zendiloos', 'zendiloos.csrf.c-1'])
  })
})
