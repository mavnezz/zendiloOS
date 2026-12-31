import { describe, expect, it } from 'vitest'

import { ApiProblem } from '@/shared/api/client'
import { backendSources } from '@/shared/testing/backend'

import { i18n, problemMessage } from './index'
import { RULES_DE } from './rules'

/** Codes the API sends that once reached people as "unknown". */
const CODES = [
  'wrong_passphrase',
  'not_a_backup',
  'unsupported_backup',
  'backup_too_new',
  'not_planned',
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
  'in_use',
  'acme_installed',
  'acme_not_installed',
  'web_server_failed',
  'invalid_code',
  'sign_in_expired',
  'two_factor_on',
  'two_factor_off',
  'no_two_factor_setup',
  'would_lock_out',
  'firewall_failed',
  'volume_in_use',
  'device_in_use',
  'volume_busy',
  'containers_held',
  'plan_paused',
  'vms_architecture',
  'kvm_missing',
  'vms_not_installed',
  'vms_installed',
  'vms_not_set_up',
  'vm_creating',
  'vm_not_running',
  'iso_denied',
  'backup_not_installed',
  'backup_installed',
  'ups_not_installed',
  'ups_installed',
  'ups_snmp_missing',
  'ups_password_needed',
  'ups_community_needed',
  'tailscale_not_installed',
  'tailscale_installed',
  'folder_taken',
  'task_running',
  'task_not_running',
  'restore_running',
  'share_missing',
  'drive_missing',
  'drive_read_only',
  'drive_not_mounted',
  'host_key_changed',
  'agent_failed',
  'newer_snapshots',
  'app_architecture',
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
  'name_taken',
  'confirmation_mismatch',
]

describe('problem messages', () => {
  it.each(['en', 'de'] as const)('explain every code the API sends, in %s', (locale) => {
    i18n.global.locale.value = locale
    for (const code of CODES) {
      // An unknown one reads "Something went wrong (<code>)."
      expect(problemMessage(new ApiProblem(409, code)), code).not.toContain(code)
    }
  })

  it('names what a sandbox is busy with, the memory it would take and the account it names', () => {
    i18n.global.locale.value = 'en'
    expect(problemMessage(new ApiProblem(409, 'sandbox_busy', 'starting'))).toContain('(starting)')
    expect(problemMessage(new ApiProblem(422, 'sandbox_account_unknown', 'bob'))).toContain('(bob)')
    expect(problemMessage(new ApiProblem(409, 'share_used_by_sandboxes', 'web, api'))).toContain(
      '(web, api)',
    )
    expect(problemMessage(new ApiProblem(409, 'account_used_by_sandboxes', 'web'))).toContain(
      '(web)',
    )
    expect(problemMessage(new ApiProblem(409, 'key_used_by_sandboxes', 'web, api'))).toContain(
      '(web, api)',
    )
  })

  it('names the disk a plan could not use', () => {
    i18n.global.locale.value = 'en'
    expect(problemMessage(new ApiProblem(422, 'duplicate_disk', 'sdb'))).toContain('(sdb)')
  })

  it('explain a broken rule in German, by the server’s own sentence', () => {
    const broken = (detail: string) => problemMessage(new ApiProblem(422, 'invalid_input', detail))
    i18n.global.locale.value = 'en'
    expect(broken('the name must not be empty')).toBe('the name must not be empty')
    i18n.global.locale.value = 'de'
    expect(broken('the name must not be empty')).toBe('Der Name darf nicht leer sein.')
    expect(broken('the name must be at most 32 characters long')).toBe(
      'Der Name darf höchstens 32 Zeichen lang sein.',
    )
    expect(broken('the name "root" is reserved for the system')).toBe(
      'Der Name „root“ ist für das System reserviert.',
    )
    // One without a translation still says in German that the entry is wrong.
    expect(broken('the moon is full')).toBe('Die Eingabe ist nicht gültig. (the moon is full)')
  })

  it('know the server’s sentences as its sources have them', () => {
    const sources = backendSources.join('\n').replaceAll('\\"', '"')
    const gone = RULES_DE.map(([sentence]) => sentence).filter((s) => !sources.includes(s))
    expect(gone).toEqual([])
    for (const [sentence, german] of RULES_DE) {
      const parts = sentence.match(/\{[^}]*\}/g)?.length ?? 0
      for (const [, n] of german.matchAll(/\{(\d)\}/g)) expect(Number(n)).toBeLessThanOrEqual(parts)
    }
  })
})
