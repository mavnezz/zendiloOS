/** What the server sends, with plausible defaults, for tests. */
import type {
  Account,
  FileEntry,
  FileShare,
  Group,
  Homes,
  Job,
  Sandbox,
  SandboxCheckpoint,
  SandboxesOverview,
  SandboxPlugin,
  Share,
} from '@/shared/api/types'

export function account(id: number, name: string, extra: Partial<Account> = {}): Account {
  return {
    id,
    name,
    full_name: null,
    description: null,
    email: null,
    role: 'user',
    disabled: false,
    password_locked: false,
    password_change_required: false,
    password_changed_at: 1_700_000_000,
    two_factor: false,
    created_at: 1_700_000_000,
    updated_at: 1_700_000_000,
    ...extra,
  }
}

export function group(
  id: number,
  name: string,
  members: number[] = [],
  extra: Partial<Group> = {},
): Group {
  return {
    id,
    name,
    members,
    description: null,
    created_at: 1_700_000_000,
    updated_at: 1_700_000_000,
    ...extra,
  }
}

export function share(id: number, name: string, extra: Partial<Share> = {}): Share {
  return {
    id,
    name,
    description: null,
    pool: 'tank',
    volume: 1,
    path: `/volume1/${name}`,
    shared: true,
    recycle_bin: true,
    access: [],
    nfs: [],
    settings: { compression: 'lz4', quota_bytes: null, record_size_bytes: 131072 },
    used_bytes: 1024 ** 3,
    available_bytes: 100 * 1024 ** 3,
    created_at: 1_700_000_000,
    updated_at: 1_700_000_000,
    ...extra,
  }
}

export function homes(on = true, extra: Partial<Homes> = {}): Homes {
  return { location: on ? { pool: 'tank', volume: 1 } : null, homes: [], ...extra }
}

export function job(id: number, kind: string, extra: Partial<Job> = {}): Job {
  return {
    id,
    kind,
    state: 'running',
    target: null,
    actor: 'admin',
    step: null,
    progress: null,
    error_code: null,
    error_detail: null,
    created_at: 1_700_000_000,
    updated_at: 1_700_000_000,
    finished_at: null,
    output: [],
    ...extra,
  }
}

export function fileShare(id: number, name: string, extra: Partial<FileShare> = {}): FileShare {
  return {
    id,
    name,
    description: null,
    access: 'read_write',
    home: false,
    recycle_bin: true,
    ...extra,
  }
}

export function entry(
  name: string,
  kind: FileEntry['kind'] = 'file',
  extra: Partial<FileEntry> = {},
): FileEntry {
  return {
    name,
    kind,
    size: kind === 'file' ? 2048 : 0,
    modified: 1_700_000_000,
    unreadable: false,
    ...extra,
  }
}

export function sandbox(id: string, name: string, extra: Partial<Sandbox> = {}): Sandbox {
  return {
    id,
    name,
    agent: 'claude-code',
    account: 'alice',
    folder: { share_id: 3, path: `${name}/src`, read_only: false },
    share: 'projects',
    volume: 1,
    resources: { vcpus: 2, memory_mib: 4096, system_gib: 32, home_gib: 8 },
    autostart: false,
    power: 'stopped',
    busy: null,
    load: null,
    problem: null,
    keys: { anthropic: null, openai: null },
    run_at_start: null,
    agent_status: null,
    missing: null,
    checkpoints_keep: 10,
    openings: [],
    openings_in_force: true,
    base: 1,
    created_at: 1_790_000_000,
    started_at: null,
    stopped_at: 1_790_000_100,
    ...extra,
  }
}

export function sandboxCheckpoint(
  label: string,
  extra: Partial<SandboxCheckpoint> = {},
): SandboxCheckpoint {
  return { label, taken_at: 1_790_000_300, why: 'start', used_bytes: 4096, ...extra }
}

export function sandboxesOverview(
  sandboxes: Sandbox[],
  extra: Partial<SandboxesOverview> = {},
): SandboxesOverview {
  const running = sandboxes.filter((one) => one.power === 'running')
  const given = running.reduce((sum, one) => sum + one.resources.memory_mib * 1024 ** 2, 0)
  return {
    sandboxes,
    unrecorded: [],
    running: running.length,
    sandboxes_memory_bytes: given,
    given_bytes: given,
    host_memory_bytes: 32 * 1024 ** 3,
    reserve_bytes: 6 * 1024 ** 3,
    relay: true,
    ...extra,
  }
}

/** The Sandboxes plugin installed, its storage on tank and a base image ready. */
export function sandboxPlugin(extra: Partial<SandboxPlugin> = {}): SandboxPlugin {
  return {
    hardware: {
      architecture: 'amd64',
      architecture_supported: true,
      kvm: true,
      cpu_virtualization: 'vmx',
      vsock: true,
      cores: 8,
      memory_bytes: 32 * 1024 ** 3,
      memory_low: false,
    },
    installed: true,
    missing_packages: [],
    relay: true,
    relay_enabled: true,
    host_prepared: true,
    storage: { pool: 'tank', volume: 1 },
    unused_storage: [],
    pools: [{ pool: 'tank', volume: 1, health: 'online', used_bytes: 0, available_bytes: 1 << 30 }],
    bases: [],
    building: null,
    ready: true,
    ...extra,
  }
}
