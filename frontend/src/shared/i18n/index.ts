import { createI18n } from 'vue-i18n'

import { ApiProblem } from '@/shared/api/client'

import de from './de'
import en, { type Messages } from './en'
import { ruleInGerman } from './rules'

export type Locale = 'de' | 'en'

const STORAGE_KEY = 'zendiloos.locale'

/** English first: other languages only when chosen in the settings. */
function detectLocale(): Locale {
  try {
    const stored = localStorage.getItem(STORAGE_KEY)
    if (stored === 'de' || stored === 'en') return stored
  } catch {
    // Storage unavailable: use the default.
  }
  return 'en'
}

const locale = detectLocale()
document.documentElement.lang = locale

export const i18n = createI18n<[Messages], Locale, false>({
  legacy: false,
  locale,
  fallbackLocale: 'en',
  messages: { de, en },
})

/** Languages offered in the settings, each named in itself. */
export const LANGUAGES: { locale: Locale; name: string }[] = [
  { locale: 'en', name: 'English' },
  { locale: 'de', name: 'Deutsch' },
]

export function setLocale(next: Locale): void {
  i18n.global.locale.value = next
  document.documentElement.lang = next
  try {
    localStorage.setItem(STORAGE_KEY, next)
  } catch {
    // Storage unavailable: applies to this page only.
  }
}

/** Whether a problem's code has a message of its own; both languages have the same. */
function isKnown(code: string): code is Exclude<keyof typeof en.errors, 'unknown'> {
  return code !== 'unknown' && Object.hasOwn(en.errors, code)
}

/** A message for the user explaining why a request failed. */
export function problemMessage(error: unknown): string {
  const { t } = i18n.global
  if (!(error instanceof ApiProblem)) return t('errors.unknown', { code: 'client' })
  if (error.code === 'too_many_attempts') {
    return t('errors.too_many_attempts', {
      minutes: Math.ceil((error.retryAfterSeconds ?? 60) / 60),
    })
  }
  // The server explains rule violations itself, in English.
  if (error.code === 'invalid_input' && error.detail) {
    if (i18n.global.locale.value !== 'de') return error.detail
    return ruleInGerman(error.detail) ?? `${t('errors.invalid_input')} (${error.detail})`
  }
  // For these, the server's detail names the disk and what it found.
  const withDetail = [
    'refused',
    'disk_unusable',
    'disk_not_found',
    'duplicate_disk',
    'disk_count',
    'invalid_operation',
    'delivery_failed',
    'not_a_catalog',
    'catalog_unreachable',
    'invalid_app_value',
    'template_unfillable',
    // What in the app's template its catalog's policy forbids.
    'against_catalog_policy',
    'host_failed',
    'share_used_by_apps',
    'share_used_by_projects',
    // The pool's name.
    'pool_not_the_configurations',
    'pool_not_imported',
    'pool_in_use',
    // The backups and restores that work on the drive.
    'drive_in_use',
    'jobs_running',
    'in_use',
    'port_in_use',
    'web_server_failed',
    'firewall_failed',
    // What and where ifupdown sets up that a takeover does not carry over.
    'not_carried_over',
    // The running containers that use the volume.
    'volume_in_use',
    // The VMs on a bridge.
    'device_in_use',
    // The VMs with an image in a drive.
    'image_in_use',
    'location_in_use',
    // The containers a backup or restore keeps stopped.
    'containers_held',
    // The task that backs up into the folder already.
    'folder_taken',
    // ssh's words about the key it was offered.
    'host_key_changed',
    // libvirt's or apt's words.
    'agent_failed',
    // The tasks that back up into a cloud account.
    'account_in_use',
    // What of a configuration backup does not fit.
    'not_a_backup',
    // The snapshots a rollback would destroy.
    'newer_snapshots',
    // The architecture; the pool the sandboxes' storage is on; the
    // sandboxes that use a base image; the base images on the storage.
    'sandboxes_architecture',
    'sandboxes_storage_elsewhere',
    'sandbox_base_in_use',
    'sandboxes_storage_in_use',
    // What is being done with a sandbox; how much memory a start would
    // take and leave; the account it names; the sandboxes on a share or
    // working for an account.
    'sandbox_busy',
    'sandbox_memory',
    'sandbox_account_unknown',
    'share_used_by_sandboxes',
    'account_used_by_sandboxes',
    // The sandboxes that use a key; the pool of their storage; the sandbox
    // on the same folder.
    'key_used_by_sandboxes',
    'sandbox_storage_missing',
    'sandbox_folder_busy',
  ]
  if (isKnown(error.code)) {
    const message = t(`errors.${error.code}`)
    return withDetail.includes(error.code) && error.detail
      ? `${message} (${error.detail})`
      : message
  }
  return t('errors.unknown', { code: error.code })
}
