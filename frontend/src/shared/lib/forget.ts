import type { QueryClient } from '@tanstack/vue-query'

import { forgetSessionSecrets } from '@/shared/api/session-secrets'
import { useNotifications } from '@/shared/lib/notifications'
import { usePreferences } from '@/shared/preferences/store'

/**
 * Forgets what this browser holds of an account that signed out or whose
 * session ended, so that the next account signing in here sees nothing of
 * it: the session's secrets, cached answers (shares, favourites, …), its
 * preferences and its notifications. The desktop forgets its windows
 * itself.
 */
export function forgetAccount(queryClient: QueryClient): void {
  forgetSessionSecrets()
  forgetAccountState(queryClient)
}

/**
 * The same but the session's secrets: before a tab takes over the session
 * another tab signed in with, which may be another account's.
 */
export function forgetAccountState(queryClient: QueryClient): void {
  queryClient.clear()
  usePreferences().reset()
  useNotifications().clear()
}
