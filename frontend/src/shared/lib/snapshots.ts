import type { SnapshotFrequency } from '@/shared/api/types'

/** How many snapshots a schedule keeps when it is switched on: a share's and a VM's alike. */
export const DEFAULT_KEEP: Record<SnapshotFrequency, number> = {
  hourly: 24,
  daily: 7,
  weekly: 4,
  monthly: 12,
}
