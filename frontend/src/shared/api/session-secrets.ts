/**
 * The secrets of the session this browser signed in with. The cookie alone
 * authenticates nothing: browsers send it to every port of the host name,
 * so an app's web interface on another port of the NAS gets it too. Every
 * request also shows the CSRF token, and what the browser loads by its
 * address (a download, a preview, an icon) the link token. The server
 * gives both out only in the answer that starts the session.
 *
 * Kept in localStorage, which belongs to this page's origin alone (scheme,
 * host and port), so that a reload and the other tabs carry on; each tab
 * also keeps its own copy, so that a tab whose session ended is not handed
 * the session another tab signed in with since behind its back. Its sign-in
 * page takes that session over instead of signing in again, which would end
 * it: the browser keeps one cookie (see `useSessionStore().takeOver`).
 */
export interface SessionSecrets {
  csrf: string
  link: string
}

const KEY = 'zendiloos.session'

/** This tab's copy; `undefined` until read from the storage. */
let current: SessionSecrets | null | undefined

function storage(): Storage | undefined {
  try {
    return window.localStorage
  } catch {
    return undefined
  }
}

function stored(): SessionSecrets | null {
  try {
    const value = JSON.parse(storage()?.getItem(KEY) ?? 'null') as unknown
    if (typeof value !== 'object' || value === null) return null
    const { csrf, link } = value as Record<string, unknown>
    return typeof csrf === 'string' && typeof link === 'string' && csrf && link
      ? { csrf, link }
      : null
  } catch {
    return null
  }
}

/** Reads them from the storage again, as a tab opened now does. */
export function rereadSessionSecrets(): void {
  current = undefined
}

/** The secrets of this tab's session; `null` without one. */
export function sessionSecrets(): SessionSecrets | null {
  if (current === undefined) current = stored()
  return current
}

/**
 * What another tab of this origin keeps, if it is not this tab's session:
 * one signed in there since this tab's ended. `null` otherwise.
 */
export function othersSessionSecrets(): SessionSecrets | null {
  const kept = stored()
  return kept && kept.csrf !== sessionSecrets()?.csrf ? kept : null
}

/** This tab's copy alone, as it was or to try another tab's; the storage is left as it is. */
export function holdSessionSecrets(secrets: SessionSecrets | null): void {
  current = secrets
}

/** Keeps the secrets of a session that just started. */
export function keepSessionSecrets(secrets: SessionSecrets): void {
  current = secrets
  try {
    storage()?.setItem(KEY, JSON.stringify(secrets))
  } catch {
    // Private mode without storage: this tab carries on alone.
  }
}

/**
 * Forgets the secrets of this tab's session, which ended or was signed out
 * of, and the stored ones if they are the same: another tab may have
 * signed in since.
 */
export function forgetSessionSecrets(): void {
  const mine = sessionSecrets()
  current = null
  if (!mine || stored()?.csrf !== mine.csrf) return
  try {
    storage()?.removeItem(KEY)
  } catch {
    // Nothing kept that could be removed.
  }
}

/** `address` with the session's link token, for the browser to load by itself. */
export function withLinkToken(address: string): string {
  const token = sessionSecrets()?.link
  if (!token) return address
  return `${address}${address.includes('?') ? '&' : '?'}link_token=${encodeURIComponent(token)}`
}

/** What a WebSocket of the session names as its protocols: `protocol`, and the CSRF token. */
export function socketProtocols(protocol: string): string[] {
  const token = sessionSecrets()?.csrf
  return token ? [protocol, `zendiloos.csrf.${token}`] : [protocol]
}

/** The header that goes with every request of the session. */
export function sessionHeaders(): Record<string, string> {
  const token = sessionSecrets()?.csrf
  return token ? { 'X-CSRF-Token': token } : {}
}
