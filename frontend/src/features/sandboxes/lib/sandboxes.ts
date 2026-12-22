// Sandboxes as the app sees them: what a state is shown as, what can be
// done in it, the form that makes or changes one and what it sends, the
// folder as the picker has it, and the terminal's windows. The server
// checks the same rules; these only spare a round trip.

import type {
  CreateSandboxRequest,
  EditSandboxRequest,
  Sandbox,
  SandboxAgent,
  SandboxFolder,
  SandboxKey,
  SandboxKeyKind,
  SandboxProvider,
  SandboxResources,
  SandboxesOverview,
} from '@/shared/api/types'
import { formatNumber } from '@/shared/lib/format'

import { DEFAULT_KEEP, blocked, keepValid } from './checkpoints'

export const AGENTS: SandboxAgent[] = ['claude-code', 'codex', 'opencode', 'shell']

/** The kinds of key the gateway adds, and the provider each is for. */
export const KEY_KINDS: SandboxKeyKind[] = ['anthropic_api_key', 'claude_token', 'openai_api_key']
export const PROVIDERS: SandboxProvider[] = ['anthropic', 'openai']

export function providerOf(kind: SandboxKeyKind): SandboxProvider {
  return kind === 'openai_api_key' ? 'openai' : 'anthropic'
}

/** The keys that can be chosen for `provider`, by name. */
export function keysFor(
  provider: SandboxProvider,
  keys: readonly SandboxKey[] | undefined,
): SandboxKey[] {
  return (keys ?? [])
    .filter((key) => providerOf(key.kind) === provider)
    .sort((a, b) => a.name.localeCompare(b.name))
}

/** A key's secret as the server takes it: 1 to 4096 visible characters, no spaces inside. */
export function secretValid(secret: string): boolean {
  const trimmed = secret.trim()
  return trimmed.length > 0 && trimmed.length <= 4096 && /^[\x21-\x7e]+$/.test(trimmed)
}

/** A key's name: 1 to 64 characters, no control characters. */
export function keyNameValid(name: string): boolean {
  const trimmed = name.trim()
  return trimmed.length > 0 && [...trimmed].length <= 64 && !/[\u0000-\u001f\u007f]/.test(trimmed)
}

/** The most openings one sandbox has. */
export const MAX_OPENINGS = 64

/** Networks no opening opens: "this network", loopback, link-local, multicast, reserved. */
const NEVER_OPEN: [number, number][] = [
  [0x00000000, 8],
  [0x7f000000, 8],
  [0xa9fe0000, 16],
  [0xe0000000, 4],
  [0xf0000000, 4],
]

function within(address: number, network: number, prefix: number): boolean {
  const mask = prefix === 0 ? 0 : (0xffffffff << (32 - prefix)) >>> 0
  return (address & mask) >>> 0 === (network & mask) >>> 0
}

/**
 * An opening as the server reads it: an IPv4 address or network (`/8` to
 * `/32`), with a port or without (`192.168.1.20`, `192.168.1.0/24`,
 * `10.20.30.79:5432`), never the loopback, link-local, multicast or
 * reserved addresses. The server checks again.
 */
export function openingValid(text: string): boolean {
  const match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})(?:\/(\d{1,2}))?(?::(\d{1,5}))?$/.exec(
    text.trim(),
  )
  if (!match) return false
  const octets = match.slice(1, 5).map(Number)
  if (octets.some((octet) => octet > 255)) return false
  const prefix = match[5] === undefined ? 32 : Number(match[5])
  if (prefix < 8 || prefix > 32) return false
  if (match[6] !== undefined) {
    const port = Number(match[6])
    if (port < 1 || port > 65535) return false
  }
  const address = octets.reduce((value, octet) => value * 256 + octet, 0)
  return !NEVER_OPEN.some(
    ([network, never]) => within(address, network, never) || within(network, address, prefix),
  )
}

/** The longest command run at start, in bytes. */
export const MAX_RUN_AT_START = 1024

/** A command run at start: one line of 1024 bytes at most (empty for none). */
export function runAtStartValid(command: string): boolean {
  const trimmed = command.trim()
  return (
    new TextEncoder().encode(trimmed).length <= MAX_RUN_AT_START &&
    !/[\u0000-\u001f\u007f-\u009f]/.test(trimmed)
  )
}

/** What a new sandbox is given unless told otherwise; the same as the server's. */
export const DEFAULT_RESOURCES: SandboxResources = {
  vcpus: 2,
  memory_mib: 4096,
  system_gib: 32,
  home_gib: 8,
}
export const MIN_MEMORY_MIB = 1024
export const MIN_SYSTEM_GIB = 8
export const MIN_HOME_GIB = 1
export const MAX_VCPUS = 64
export const MAX_DISK_GIB = 64 * 1024
/** Memory is chosen in GiB, in steps of this. */
export const MEMORY_STEP_GIB = 0.5
const MIB = 1024 * 1024

/** A sandbox's name is its guest's host name: 1 to 63 of a–z, 0–9 and `-`, not at either end. */
const NAME = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/

export function nameValid(name: string): boolean {
  return NAME.test(name.trim())
}

/** What a job may be doing with a sandbox, as the server names it. */
export const BUSY = [
  'creating',
  'starting',
  'booting',
  'stopping',
  'resuming',
  'resetting',
  'removing',
  'changing',
  'undoing',
  'defining',
]

/**
 * What a sandbox does, as its badge says it (a key under `sandboxes.`):
 * what a job does with it, else its power.
 */
export function stateKey(sandbox: Pick<Sandbox, 'power' | 'busy'>): string {
  if (!sandbox.busy) return `power.${sandbox.power}`
  return `busy.${BUSY.includes(sandbox.busy) ? sandbox.busy : 'working'}`
}

/** Whether it holds its memory: it runs, or is paused. */
export function isOn(sandbox: Pick<Sandbox, 'power'>): boolean {
  return sandbox.power === 'running' || sandbox.power === 'paused'
}

/** Whether something is under way: its badge turns. */
export function isBusy(sandbox: Sandbox): boolean {
  return Boolean(sandbox.busy) || sandbox.power === 'creating'
}

/**
 * How a state is shown: what is fine is quiet, colour only where a look
 * is worth it (its guest did not come up, it is held, libvirt does not
 * know it).
 */
export function stateVariant(
  sandbox: Sandbox,
): 'success' | 'secondary' | 'warning' | 'destructive' {
  if (sandbox.busy) return 'secondary'
  switch (sandbox.power) {
    case 'running':
      return sandbox.problem ? 'warning' : 'success'
    case 'missing':
      return 'destructive'
    case 'paused':
    case 'unknown':
      return 'warning'
    default:
      return 'secondary'
  }
}

/** What may be done with a sandbox now; `relay`: the relay is there, so it can start. */
export interface Allowed {
  start: boolean
  stop: boolean
  restart: boolean
  /** Going on, held because its storage took no more. */
  resume: boolean
  terminal: boolean
  /** Its name, agent, account and start with the NAS. */
  edit: boolean
  /** Its resources and folder: only while it is stopped. */
  editHardware: boolean
  reset: boolean
  remove: boolean
}

export function allowed(sandbox: Sandbox, relay = true): Allowed {
  // Its disks or their storage are not there: until they are, it can only be removed.
  if (blocked(sandbox)) {
    const idle = !sandbox.busy
    return {
      start: false,
      stop: false,
      restart: false,
      resume: false,
      terminal: false,
      edit: false,
      editHardware: false,
      reset: false,
      remove: idle,
    }
  }
  const idle = !sandbox.busy
  const running = sandbox.power === 'running'
  const paused = sandbox.power === 'paused'
  const stopped = sandbox.power === 'stopped'
  // Its start waits for the guest: a stop ends the wait.
  const booting = sandbox.busy === 'booting'
  return {
    start: stopped && idle && relay,
    stop: isOn(sandbox) && (idle || booting),
    restart: isOn(sandbox) && idle && relay,
    resume: paused && idle,
    terminal: running && idle,
    edit: idle && sandbox.power !== 'creating',
    editHardware: stopped && idle,
    reset: stopped && idle,
    remove: idle,
  }
}

/** What a sandbox's card asks for beyond its terminal, starting and stopping. */
export type CardAction =
  'open' | 'settings' | 'restart' | 'resume' | 'stop_now' | 'reset' | 'remove'

/** Worth asking again soon: something is under way, or it runs and its load changes. */
export function settling(sandbox: Sandbox): boolean {
  return isBusy(sandbox) || isOn(sandbox)
}

/** How often the list is asked for: every few seconds while one settles or runs. */
export function pollInterval(overview: SandboxesOverview | undefined): number {
  return (overview?.sandboxes ?? []).some(settling) ? 3000 : 30_000
}

/** `512 MiB`, `4 GiB`, `1.5 GiB`. */
export function formatMemory(mib: number): string {
  if (mib < 1024) return `${mib} MiB`
  const gib = mib / 1024
  return `${formatNumber(gib, 1)} GiB`
}

export function mibToGib(mib: number): number {
  return Math.round((mib / 1024) * 100) / 100
}

export function gibToMib(gib: number): number {
  return Math.round(gib * 1024)
}

/** What the sandboxes take of the machine, as the list's header says it. */
export interface Summary {
  running: number
  /** Given to every running domain, VMs' too. */
  given: number
  total: number
  /** What the NAS keeps for itself. */
  reserve: number
  /** What a start may still take: neither given nor kept. */
  free: number
}

export function summary(overview: SandboxesOverview): Summary {
  const free = Math.max(
    0,
    overview.host_memory_bytes - overview.given_bytes - overview.reserve_bytes,
  )
  return {
    running: overview.running,
    given: overview.given_bytes,
    total: overview.host_memory_bytes,
    reserve: overview.reserve_bytes,
    free,
  }
}

/** Whether starting `sandbox` would leave the NAS what it keeps. */
export function fitsInMemory(overview: SandboxesOverview, sandbox: Sandbox): boolean {
  return sandbox.resources.memory_mib * MIB <= summary(overview).free
}

/** The share and folder a sandbox works on, as the picker shows it: `share/folder/…`. */
export function folderValue(sandbox: Pick<Sandbox, 'folder' | 'share'>): string {
  if (!sandbox.folder) return ''
  return sandbox.share ? `${sandbox.share}/${sandbox.folder.path}` : sandbox.folder.path
}

/**
 * A folder picked or typed (`share/folder/…`) with its share's id: none
 * for a share's root, which a sandbox never works on, or a share there is not.
 */
export function folderPick(
  value: string,
  shares: { id: number; name: string }[] | undefined,
): { share_id: number; path: string } | null {
  const [share = '', ...rest] = value.trim().split('/')
  const path = rest.filter(Boolean).join('/')
  const found = shares?.find((candidate) => candidate.name === share)
  return found && path ? { share_id: found.id, path } : null
}

/** How the folder is used: by the agent with its account's rights, or not at all. */
export type FolderMode = 'read_write' | 'read_only' | 'none'
export const FOLDER_MODES: FolderMode[] = ['read_write', 'read_only', 'none']

export interface SandboxForm {
  name: string
  agent: SandboxAgent
  /** Whose files the folder's are; empty: the administrator making it. */
  account: string
  mode: FolderMode
  /** `share/folder/…`. */
  folder: string
  vcpus: number
  memoryGib: number
  systemGib: number
  homeGib: number
  autostart: boolean
  /** How many of its checkpoints it keeps. */
  checkpointsKeep: number
  /** The key the gateway adds per provider; null: none. */
  anthropicKey: number | null
  openaiKey: number | null
  /** Started in its own tmux session at every start; empty for none. */
  runAtStart: string
}

/** A new sandbox's form; its resources no more than the machine allows (`most`). */
export function newForm(most = limits(undefined, undefined)): SandboxForm {
  return {
    name: '',
    agent: 'claude-code',
    account: '',
    mode: 'read_write',
    folder: '',
    vcpus: Math.min(DEFAULT_RESOURCES.vcpus, most.vcpus),
    memoryGib: Math.min(mibToGib(DEFAULT_RESOURCES.memory_mib), most.memoryGib),
    systemGib: DEFAULT_RESOURCES.system_gib,
    homeGib: DEFAULT_RESOURCES.home_gib,
    autostart: false,
    checkpointsKeep: DEFAULT_KEEP,
    anthropicKey: null,
    openaiKey: null,
    runAtStart: '',
  }
}

/** A sandbox as the settings' form has it. */
export function fromSandbox(sandbox: Sandbox): SandboxForm {
  return {
    name: sandbox.name,
    agent: sandbox.agent,
    account: sandbox.account,
    mode: sandbox.folder ? (sandbox.folder.read_only ? 'read_only' : 'read_write') : 'none',
    folder: folderValue(sandbox),
    vcpus: sandbox.resources.vcpus,
    memoryGib: mibToGib(sandbox.resources.memory_mib),
    systemGib: sandbox.resources.system_gib,
    homeGib: sandbox.resources.home_gib,
    autostart: sandbox.autostart,
    checkpointsKeep: sandbox.checkpoints_keep,
    anthropicKey: sandbox.keys.anthropic?.id ?? null,
    openaiKey: sandbox.keys.openai?.id ?? null,
    runAtStart: sandbox.run_at_start ?? '',
  }
}

export type FormProblem =
  | 'name'
  | 'nameTaken'
  | 'folder'
  | 'vcpus'
  | 'memory'
  | 'system'
  | 'home'
  | 'account'
  | 'keep'
  | 'runAtStart'

/** What the machine allows a sandbox: its threads (64 at most) and all its memory. */
export function limits(cores: number | undefined, memoryBytes: number | undefined) {
  return {
    vcpus: Math.max(1, Math.min(MAX_VCPUS, cores ?? MAX_VCPUS)),
    memoryGib: memoryBytes ? Math.floor((memoryBytes / MIB / 1024) * 2) / 2 : Infinity,
  }
}

/** The problems of what the form of a new sandbox folds away. */
export const FOLDED_PROBLEMS: readonly FormProblem[] = [
  'vcpus',
  'memory',
  'system',
  'home',
  'runAtStart',
]

export interface Context {
  /** The other sandboxes' names. */
  taken: string[]
  shares: { id: number; name: string }[] | undefined
  cores?: number
  memoryBytes?: number
  /** Changing a sandbox: as it is, its folder and the least its disks may have. */
  before?: Sandbox
}

/** The resources the form asks for. */
export function resources(form: SandboxForm): SandboxResources {
  return {
    vcpus: form.vcpus,
    memory_mib: gibToMib(form.memoryGib),
    system_gib: form.systemGib,
    home_gib: form.homeGib,
  }
}

/**
 * The folder the form asks for. A sandbox's own folder stays as it is,
 * though its share went from the list (renamed, or not offered to this
 * account).
 */
export function folder(form: SandboxForm, context: Context): SandboxFolder | null | undefined {
  if (form.mode === 'none') return null
  const before = context.before
  const picked =
    before?.folder && form.folder.trim() === folderValue(before)
      ? { share_id: before.folder.share_id, path: before.folder.path }
      : folderPick(form.folder, context.shares)
  return picked ? { ...picked, read_only: form.mode === 'read_only' } : undefined
}

/** Whether the form leaves the share a sandbox's checkpoints are in: they stay there. */
export function leavesShare(form: SandboxForm, before: Sandbox | undefined): boolean {
  if (!before?.folder || !before.share) return false
  return form.mode === 'none' || form.folder.trim().split('/')[0] !== before.share
}

const whole = (value: number, least: number, most: number) =>
  Number.isInteger(value) && value >= least && value <= most

/** What breaks a rule; changing a sandbox (`before`), its disks only grow. */
export function problems(form: SandboxForm, context: Context): FormProblem[] {
  const found: FormProblem[] = []
  const name = form.name.trim()
  if (!nameValid(name)) found.push('name')
  else if (context.taken.includes(name)) found.push('nameTaken')
  if (folder(form, context) === undefined) found.push('folder')
  const most = limits(context.cores, context.memoryBytes)
  if (!whole(form.vcpus, 1, most.vcpus)) found.push('vcpus')
  const memory = gibToMib(form.memoryGib)
  if (
    !Number.isFinite(form.memoryGib) ||
    memory < MIN_MEMORY_MIB ||
    form.memoryGib > most.memoryGib
  )
    found.push('memory')
  const before = context.before?.resources
  if (!whole(form.systemGib, Math.max(MIN_SYSTEM_GIB, before?.system_gib ?? 0), MAX_DISK_GIB))
    found.push('system')
  if (!whole(form.homeGib, Math.max(MIN_HOME_GIB, before?.home_gib ?? 0), MAX_DISK_GIB))
    found.push('home')
  if (context.before && !form.account.trim()) found.push('account')
  if (!keepValid(form.checkpointsKeep)) found.push('keep')
  if (!runAtStartValid(form.runAtStart)) found.push('runAtStart')
  return found
}

/** The keys the form asks for. */
function keyChoice(form: SandboxForm) {
  return { anthropic: form.anthropicKey, openai: form.openaiKey }
}

/** What the server is asked for to make a sandbox. */
export function createRequest(form: SandboxForm, context: Context): CreateSandboxRequest {
  const account = form.account.trim()
  return {
    name: form.name.trim(),
    agent: form.agent,
    ...(account ? { account } : {}),
    folder: folder(form, context) ?? null,
    resources: resources(form),
    autostart: form.autostart,
    keys: keyChoice(form),
    run_at_start: form.runAtStart.trim() || null,
  }
}

/** What the server is asked for to change one. */
export function editRequest(form: SandboxForm, context: Context): EditSandboxRequest {
  return {
    name: form.name.trim(),
    agent: form.agent,
    account: form.account.trim(),
    folder: folder(form, context) ?? null,
    resources: resources(form),
    autostart: form.autostart,
    checkpoints_keep: form.checkpointsKeep,
    keys: keyChoice(form),
    run_at_start: form.runAtStart.trim() || null,
  }
}

/** Whether the form changes what only changes while the sandbox is stopped. */
export function hardwareChanged(form: SandboxForm, sandbox: Sandbox): boolean {
  const was = fromSandbox(sandbox)
  const sameFolder =
    form.mode === was.mode && (form.mode === 'none' || form.folder.trim() === was.folder)
  return (
    !sameFolder ||
    form.vcpus !== was.vcpus ||
    gibToMib(form.memoryGib) !== sandbox.resources.memory_mib ||
    form.systemGib !== was.systemGib ||
    form.homeGib !== was.homeGib
  )
}

/** The tmux sessions the guest gives a meaning: the agent, and its installer's output. */
export const AGENT_SESSION = 'agent'
export const INSTALL_SESSION = 'install'

/**
 * The terminal window's page for a sandbox, and for one of its tmux
 * sessions: `<id>` or `<id>:<session>`.
 */
export function terminalSection(id: string, session?: string): string {
  return session ? `${id}:${session}` : id
}

export function parseTerminalSection(section: string): { sandbox: string; session?: string } {
  const [sandbox = '', session] = section.split(':', 2)
  return session ? { sandbox, session } : { sandbox }
}

/** Whether a sandbox's agent can be started, watched and installed again. */
export function agentActions(sandbox: Sandbox): { start: boolean; watch: boolean; again: boolean } {
  const running = sandbox.power === 'running' && !sandbox.busy
  const state = sandbox.agent_status?.state
  const agent = sandbox.agent !== 'shell'
  return {
    start: running && agent,
    watch: running && agent && state !== undefined,
    again: running && agent && (state === 'failed' || state === 'installed'),
  }
}

/**
 * The first window's tmux session, and the next free one for a window
 * more: `w2`, `w3`, … (the terminal takes letters, digits, `-` and `_`).
 */
export function nextSession(taken: readonly string[]): string {
  if (!taken.includes('main')) return 'main'
  for (let n = 2; ; n++) if (!taken.includes(`w${n}`)) return `w${n}`
}
