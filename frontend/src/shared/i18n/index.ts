import { createI18n } from 'vue-i18n'

import { ApiProblem } from '@/shared/api/client'

import de from './de'
import en, { type Messages } from './en'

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

/** Problem codes with their own message. */
const KNOWN_PROBLEMS = [
  'invalid_credentials',
  'wrong_password',
  'invalid_code',
  'sign_in_expired',
  'two_factor_on',
  'two_factor_off',
  'no_two_factor_setup',
  'forbidden',
  'account_disabled',
  'invalid_setup_code',
  'setup_completed',
  'setup_not_local',
  'csrf_rejected',
  'name_taken',
  'last_admin',
  'own_account',
  'password_change_required',
  'not_found',
  'plan_expired',
  'plan_changed',
  'confirmation_mismatch',
  'disk_count',
  'disk_unusable',
  'disk_too_small',
  'pool_not_managed',
  'refused',
  'not_scrubbing',
  'self_test_unsupported',
  'self_test_running',
  'not_testing',
  'not_locating',
  'disk_present',
  'delivery_failed',
  'change_pending',
  'device_in_use',
  'not_installed',
  'port_in_use',
  'address_blocked',
  'own_address',
  'address_allowed',
  'project_exists',
  'app_project',
  'not_own_project',
  'project_unconfirmed',
  'app_changed',
  'pool_in_use',
  'drive_in_use',
  'jobs_running',
  'disk_not_found',
  'duplicate_disk',
  'no_volume_number',
  'unsupported_layout',
  'device_not_found',
  'docker_installed',
  'not_checked',
  'nothing_to_update',
  'update_busy',
  'update_running',
  'password_locked',
  'compose_risks',
  'compose_changed',
  'share_denied',
  'source_exists',
  'official_source',
  'not_a_catalog',
  'catalog_unreachable',
  'app_installed',
  'app_id_too_long',
  'docker_not_ready',
  'permissions_not_confirmed',
  'invalid_app_value',
  'template_unfillable',
  'against_catalog_policy',
  'app_busy',
  'app_architecture',
  'up_to_date',
  'host_failed',
  'share_used_by_apps',
  'share_used_by_projects',
  'pool_not_the_configurations',
  'pool_not_imported',
  'not_the_shares_dataset',
  'snapshot_taken',
  'volume_not_found',
  'unknown_subject',
  'duplicate_rule',
  'permission_denied',
  'invalid_operation',
  'in_use',
  'acme_installed',
  'acme_not_installed',
  'web_server_failed',
  'would_lock_out',
  'other_host',
  'volume_taken',
  'firewall_failed',
  'volume_in_use',
  'volume_busy',
  'containers_held',
  'plan_paused',
  'network',
  'vms_architecture',
  'kvm_missing',
  'vms_not_installed',
  'vms_installed',
  'vms_not_set_up',
  'vm_creating',
  'vm_not_running',
  'vm_running',
  'image_in_use',
  'newer_snapshots',
  'location_in_use',
  'iso_denied',
  'backup_not_installed',
  'backup_installed',
  'ups_not_installed',
  'ups_installed',
  'ups_snmp_missing',
  'ups_password_needed',
  'ups_community_needed',
  'folder_taken',
  'task_running',
  'task_not_running',
  'restore_running',
  'share_missing',
  'drive_missing',
  'drive_read_only',
  'host_key_changed',
  'agent_failed',
  'account_in_use',
  'wrong_passphrase',
  'not_a_backup',
  'unsupported_backup',
  'backup_too_new',
  'not_planned',
  'cloud_sign_in_expired',
  'sandboxes_architecture',
  'sandboxes_not_installed',
  'sandboxes_installed',
  'sandboxes_not_set_up',
  'sandboxes_storage_elsewhere',
  'sandbox_base_building',
  'sandbox_base_in_use',
  'sandboxes_storage_in_use',
  'sandbox_running',
  'sandbox_not_running',
  'sandbox_busy',
  'sandbox_relay_absent',
  'sandbox_memory',
  'sandbox_no_base',
  'sandbox_account_unknown',
  'share_not_found',
  'share_used_by_sandboxes',
  'account_used_by_sandboxes',
  'key_used_by_sandboxes',
  'sandbox_key_unknown',
  'sandbox_no_agent',
  'sandbox_storage_missing',
  'sandbox_folder_busy',
  'sandbox_not_paused',
] as const

function isKnown(code: string): code is (typeof KNOWN_PROBLEMS)[number] {
  return (KNOWN_PROBLEMS as readonly string[]).includes(code)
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
  // The server explains rule violations itself (currently in English).
  if (error.code === 'invalid_input' && error.detail) return error.detail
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
