// A sandbox's checkpoints as the app shows them: why each was taken, how
// a change is told, and when its folder may be copied back from one. The
// server checks the same rules; these only spare a round trip.

import type { Sandbox, SandboxChange, SandboxCheckpointWhy } from '@/shared/api/types'

/** How many checkpoints a sandbox keeps: 1 to 100, 10 unless its settings say otherwise. */
export const DEFAULT_KEEP = 10
export const MAX_KEEP = 100

export function keepValid(keep: number): boolean {
  return Number.isInteger(keep) && keep >= 1 && keep <= MAX_KEEP
}

/** The key (under `sandboxes.checkpoints.why.`) of why one was taken. */
export function whyKey(why: SandboxCheckpointWhy | null | undefined): string {
  return why ?? 'unknown'
}

/** Its folder is copied back only while it is stopped and nothing else is done with it. */
export function canUndo(sandbox: Sandbox): boolean {
  return sandbox.power === 'stopped' && !sandbox.busy && !blocked(sandbox)
}

/** A checkpoint is taken by hand running or stopped, while nothing else is done with it. */
export function canCheckpoint(sandbox: Sandbox): boolean {
  return Boolean(sandbox.folder) && !sandbox.busy && sandbox.power !== 'creating'
}

/**
 * Its disks, or the storage they are on, are not there (a configuration
 * restored onto a NAS installed afresh, a pool not imported): nothing can
 * be done with it but removing it, or bringing its storage back.
 */
export function blocked(sandbox: Sandbox): boolean {
  return sandbox.missing?.reason === 'disks' || sandbox.missing?.reason === 'storage'
}

/** A change as one line: `a.txt → b.txt` for one renamed, the folder itself as `.`. */
export function changePath(change: SandboxChange): string {
  const path = change.path || '.'
  const shown = change.folder && path !== '.' ? `${path}/` : path
  return change.to ? `${shown} → ${change.to}${change.folder ? '/' : ''}` : shown
}
