import { defineStore } from 'pinia'
import { computed, ref } from 'vue'

import {
  forgetSessionSecrets,
  holdSessionSecrets,
  keepSessionSecrets,
  othersSessionSecrets,
  sessionSecrets,
} from '@/shared/api/session-secrets'
import type { SessionInfo, StartedSession } from '@/shared/api/types'

import { fetchSession, logout } from './api'

/** Who is signed in. The session's secrets are kept in `session-secrets`. */
export const useSessionStore = defineStore('session', () => {
  const info = ref<SessionInfo | null>(null)
  let loaded = false

  const signedIn = computed(() => info.value !== null)

  /**
   * Asks the server once whether the browser still has a session. Without
   * its secrets kept here (as for a session from before they were) there
   * is none to ask about: the sign-in follows.
   */
  async function ensureLoaded(): Promise<void> {
    if (loaded) return
    if (sessionSecrets()) {
      info.value = await fetchSession()
      if (!info.value) forgetSessionSecrets()
    }
    loaded = true
  }

  /** A session that just started, with its secrets. */
  function start(session: StartedSession): void {
    keepSessionSecrets({ csrf: session.csrf_token, link: session.link_token })
    info.value = { account: session.account, expires_at: session.expires_at }
    loaded = true
  }

  /**
   * Takes over the session another tab of this origin signed in with since
   * this tab's ended, if the server still knows it; whether it did. Signing
   * in here as well would end that one (the browser keeps one cookie), and
   * that tab would ask again, and so on. A session started in this tab
   * while the server is asked stays, with its secrets.
   */
  let takingOver: Promise<boolean> | null = null
  function takeOver(): Promise<boolean> {
    takingOver ??= tryTakingOver().finally(() => (takingOver = null))
    return takingOver
  }
  async function tryTakingOver(): Promise<boolean> {
    const theirs = othersSessionSecrets()
    if (!theirs || info.value) return false
    const mine = sessionSecrets()
    holdSessionSecrets(theirs)
    let found: SessionInfo | null = null
    try {
      found = await fetchSession()
    } catch {
      found = null
    }
    // This tab signed in (or out) meanwhile: what it holds now is its own.
    if (sessionSecrets() !== theirs) return false
    if (!found || info.value) {
      holdSessionSecrets(mine)
      return false
    }
    info.value = found
    loaded = true
    return true
  }

  /** What the server says of the session now. */
  function update(session: SessionInfo): void {
    info.value = session
  }

  function clear(): void {
    info.value = null
    forgetSessionSecrets()
  }

  async function signOut(): Promise<void> {
    try {
      await logout()
    } finally {
      clear()
    }
  }

  function can(permission: string): boolean {
    return info.value?.account.permissions.includes(permission) ?? false
  }

  return { info, signedIn, ensureLoaded, start, takeOver, update, clear, signOut, can }
})
