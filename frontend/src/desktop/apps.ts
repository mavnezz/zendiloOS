import {
  Activity,
  ArrowLeftRight,
  BatteryCharging,
  ArchiveRestore,
  Bell,
  Blocks,
  Box,
  Boxes,
  Cable,
  Container,
  Database,
  DatabaseBackup,
  Disc3,
  FileBadge,
  FolderOpen,
  Globe,
  HardDrive,
  HardDriveDownload,
  Info,
  KeyRound,
  Languages,
  Layers,
  LayoutDashboard,
  LayoutGrid,
  LibraryBig,
  ListChecks,
  MonitorCog,
  MonitorPlay,
  Network,
  Palette,
  RefreshCw,
  Puzzle,
  ScrollText,
  Server,
  Settings,
  Settings2,
  Shield,
  ShieldCheck,
  SquareTerminal,
  Store,
  Terminal,
  UserRound,
  Waypoints,
} from 'lucide-vue-next'
import { type AsyncComponentLoader, type Component, defineAsyncComponent } from 'vue'

import AppFailed from './AppFailed.vue'
import AppLoading from './AppLoading.vue'
import type { Size } from './windowManager'

export type AppId =
  | 'settings'
  | 'files'
  | 'apps'
  | 'docker'
  | 'vms'
  | 'vm-console'
  | 'sandboxes'
  | 'sandbox-terminal'
  | 'backup'

/** What the App Center installs beside its apps. */
export type PluginId = 'docker' | 'acme' | 'vms' | 'sandboxes' | 'backup' | 'tailscale'

/** A page inside an app: found by the launcher's search, opened directly. */
export interface AppSection {
  id: string
  /** Translation key of its name. */
  label: string
  icon: Component
  /**
   * Translation key of what else the page is found by: the settings on it
   * that its name does not say (SSH on Terminal, DNS on Network).
   */
  keywords?: string
  /** Translation key of the heading it is listed under. */
  group?: string
  /** Accounts without it do not see the page. */
  permission?: string
  /** Shown only once this plugin is installed. */
  requires?: PluginId
  /** Planned: listed, the page says what is coming. */
  soon?: boolean
}

export interface AppDefinition {
  id: AppId
  icon: Component
  /** Background of the app's tile. */
  tile: string
  /** Accounts without it do not see the app. The server checks anyway. */
  permission: string
  /** Shown only once this is on the NAS (installed from the App Store). */
  requires?: PluginId
  /** Opened by another app only, never listed: the console of a VM, a sandbox's terminal. */
  hidden?: boolean
  /** Size of a newly opened window. */
  size: Size
  minimum: Size
  /** Pages, for apps with a navigation. */
  sections?: AppSection[]
  /** Loaded when the app is first opened. */
  component: Component
}

export const SETTINGS_APP: AppId = 'settings'
/** The resource monitor's page in the control panel. */
export const MONITOR_SECTION = 'monitor'

/** The control panel's pages, grouped as its navigation shows them. */
const SETTINGS_PAGES: AppSection[] = [
  { id: 'device', label: 'controlPanel.device', icon: Info, group: 'controlPanel.groupGeneral' },
  {
    id: 'appearance',
    label: 'controlPanel.appearance',
    icon: Palette,
    group: 'controlPanel.groupGeneral',
  },
  {
    id: 'network',
    label: 'controlPanel.network',
    icon: Network,
    group: 'controlPanel.groupGeneral',
  },
  {
    id: 'locale',
    label: 'controlPanel.locale',
    icon: Languages,
    group: 'controlPanel.groupGeneral',
  },
  {
    id: 'update',
    label: 'controlPanel.update',
    icon: RefreshCw,
    group: 'controlPanel.groupGeneral',
    permission: 'system.manage',
  },
  {
    id: 'configuration-backup',
    label: 'controlPanel.configurationBackup',
    icon: DatabaseBackup,
    group: 'controlPanel.groupGeneral',
    permission: 'system.manage',
  },
  {
    id: 'ups',
    label: 'controlPanel.ups',
    icon: BatteryCharging,
    group: 'controlPanel.groupGeneral',
    permission: 'system.view',
  },
  {
    id: 'storage-pools',
    label: 'storage.pages.pools.title',
    icon: Layers,
    group: 'controlPanel.groupStorage',
    permission: 'storage.view',
  },
  {
    id: 'storage-disks',
    label: 'storage.pages.disks.title',
    icon: HardDrive,
    group: 'controlPanel.groupStorage',
    permission: 'storage.view',
  },
  {
    id: 'accounts',
    label: 'controlPanel.accounts',
    icon: UserRound,
    group: 'controlPanel.groupServices',
    permission: 'users.manage',
  },
  {
    id: 'file-services',
    label: 'controlPanel.fileServices',
    icon: Cable,
    group: 'controlPanel.groupServices',
    permission: 'system.view',
  },
  {
    id: 'web-interface',
    label: 'controlPanel.webInterface',
    icon: Globe,
    group: 'controlPanel.groupServices',
    permission: 'system.view',
  },
  {
    id: 'terminal',
    label: 'controlPanel.terminal',
    icon: SquareTerminal,
    group: 'controlPanel.groupServices',
    permission: 'system.manage',
  },
  // What the App Center installed, set up here: listed once it is there.
  {
    id: 'service-docker',
    label: 'apps.docker',
    icon: Container,
    group: 'controlPanel.groupPlugins',
    permission: 'containers.manage',
    requires: 'docker',
  },
  {
    id: 'service-acme',
    label: 'appStore.acme.name',
    icon: FileBadge,
    group: 'controlPanel.groupPlugins',
    permission: 'system.manage',
    requires: 'acme',
  },
  {
    id: 'service-vms',
    label: 'appStore.vms.name',
    icon: MonitorCog,
    group: 'controlPanel.groupPlugins',
    permission: 'vms.manage',
    requires: 'vms',
  },
  {
    id: 'service-sandboxes',
    label: 'appStore.sandboxes.name',
    icon: Terminal,
    group: 'controlPanel.groupPlugins',
    permission: 'sandboxes.manage',
    requires: 'sandboxes',
  },
  {
    id: 'service-tailscale',
    label: 'appStore.tailscale.name',
    icon: Waypoints,
    group: 'controlPanel.groupPlugins',
    permission: 'system.manage',
    requires: 'tailscale',
  },
  {
    id: MONITOR_SECTION,
    label: 'controlPanel.monitor',
    icon: Activity,
    group: 'controlPanel.groupMonitoring',
    permission: 'system.view',
  },
  {
    id: 'journal',
    label: 'logs.sections.journal',
    icon: ScrollText,
    group: 'controlPanel.groupMonitoring',
    permission: 'logs.view',
  },
  {
    id: 'audit',
    label: 'logs.sections.audit',
    icon: ShieldCheck,
    group: 'controlPanel.groupMonitoring',
    permission: 'logs.view',
  },
  {
    id: 'security',
    label: 'controlPanel.security',
    icon: Shield,
    group: 'controlPanel.groupSecurity',
    permission: 'system.manage',
  },
  {
    id: 'notifications',
    label: 'controlPanel.notifications',
    icon: Bell,
    group: 'controlPanel.groupSecurity',
    permission: 'system.manage',
  },
]

/** Each with what a search finds it by, kept with the translations. */
export const SETTINGS_SECTIONS: AppSection[] = SETTINGS_PAGES.map((section) => ({
  ...section,
  keywords: `controlPanel.keywords.${section.id}`,
}))

/** An app's page, loaded when its window opens: a sign while that takes, and when it fails. */
const page = (loader: AsyncComponentLoader<Component>) =>
  defineAsyncComponent({
    loader,
    loadingComponent: AppLoading,
    errorComponent: AppFailed,
    delay: 200,
  })

/** Every app of the desktop, in the order of its icons. Features provide the pages; this puts them in windows. */
export const APPS: AppDefinition[] = [
  {
    id: 'settings',
    icon: Settings,
    tile: 'bg-linear-to-br from-sky-400 to-blue-600',
    permission: 'account.self',
    // Room beside the navigation for the storage tables and the monitor's charts.
    size: { width: 1160, height: 760 },
    minimum: { width: 360, height: 320 },
    sections: SETTINGS_SECTIONS,
    component: page(() => import('./apps/SettingsApp.vue')),
  },
  {
    id: 'files',
    icon: FolderOpen,
    tile: 'bg-linear-to-br from-yellow-300 to-amber-500',
    permission: 'files.read',
    size: { width: 1100, height: 700 },
    minimum: { width: 360, height: 320 },
    component: page(() => import('./apps/FilesApp.vue')),
  },
  {
    id: 'apps',
    icon: Blocks,
    tile: 'bg-linear-to-br from-blue-400 to-blue-700',
    permission: 'containers.manage',
    size: { width: 1120, height: 740 },
    minimum: { width: 360, height: 320 },
    sections: [
      { id: 'store', label: 'appStore.sections.store', icon: Store },
      {
        id: 'plugins',
        label: 'appStore.plugins.title',
        icon: Puzzle,
        keywords: 'appStore.plugins.keywords',
      },
      { id: 'installed', label: 'appStore.sections.installed', icon: LayoutGrid },
      { id: 'sources', label: 'appStore.sections.sources', icon: LibraryBig },
    ],
    component: page(() => import('@/features/apps/components/AppsApp.vue')),
  },
  {
    id: 'docker',
    icon: Container,
    tile: 'bg-linear-to-br from-sky-400 to-blue-600',
    permission: 'containers.manage',
    requires: 'docker',
    size: { width: 1120, height: 760 },
    minimum: { width: 360, height: 320 },
    sections: [
      { id: 'overview', label: 'docker.sections.overview', icon: LayoutDashboard },
      { id: 'projects', label: 'docker.sections.projects', icon: Boxes },
      { id: 'containers', label: 'docker.sections.containers', icon: Box },
      { id: 'images', label: 'docker.sections.images', icon: Disc3 },
      { id: 'networks', label: 'docker.sections.networks', icon: Network },
      { id: 'activity', label: 'docker.sections.activity', icon: ScrollText },
      { id: 'management', label: 'docker.sections.management', icon: Settings2 },
    ],
    component: page(() => import('@/features/docker/components/DockerApp.vue')),
  },
  {
    id: 'vms',
    icon: MonitorCog,
    tile: 'bg-linear-to-br from-violet-400 to-indigo-600',
    permission: 'vms.manage',
    requires: 'vms',
    size: { width: 1120, height: 760 },
    minimum: { width: 360, height: 320 },
    sections: [
      { id: 'machines', label: 'vms.sections.machines', icon: Server },
      { id: 'images', label: 'vms.sections.images', icon: Disc3 },
      { id: 'storage', label: 'vms.sections.storage', icon: Database },
      { id: 'networks', label: 'vms.sections.networks', icon: Network },
      { id: 'log', label: 'vms.sections.log', icon: ScrollText },
    ],
    component: page(() => import('@/features/vms/components/VmsApp.vue')),
  },
  {
    id: 'sandboxes',
    icon: SquareTerminal,
    tile: 'bg-linear-to-br from-zinc-600 to-zinc-900',
    permission: 'sandboxes.manage',
    requires: 'sandboxes',
    size: { width: 1120, height: 760 },
    minimum: { width: 360, height: 320 },
    sections: [
      {
        id: 'sandboxes',
        label: 'sandboxes.sections.sandboxes',
        icon: SquareTerminal,
        keywords: 'sandboxes.keywords.sandboxes',
      },
      {
        id: 'network',
        label: 'sandboxes.sections.network',
        icon: ArrowLeftRight,
        keywords: 'sandboxes.keywords.network',
      },
      {
        id: 'keys',
        label: 'sandboxes.sections.keys',
        icon: KeyRound,
        keywords: 'sandboxes.keywords.keys',
      },
      {
        id: 'log',
        label: 'sandboxes.sections.log',
        icon: ScrollText,
        keywords: 'sandboxes.keywords.log',
      },
    ],
    component: page(() => import('@/features/sandboxes/components/SandboxesApp.vue')),
  },
  {
    id: 'backup',
    icon: HardDriveDownload,
    tile: 'bg-linear-to-br from-amber-400 to-orange-600',
    permission: 'backup.manage',
    requires: 'backup',
    size: { width: 1120, height: 760 },
    minimum: { width: 360, height: 320 },
    sections: [
      { id: 'overview', label: 'backup.sections.overview', icon: LayoutDashboard },
      { id: 'tasks', label: 'backup.sections.tasks', icon: ListChecks },
      { id: 'restore', label: 'backup.sections.restore', icon: ArchiveRestore },
      { id: 'log', label: 'backup.sections.log', icon: ScrollText },
      { id: 'settings', label: 'backup.sections.settings', icon: Settings2 },
    ],
    component: page(() => import('@/features/backup/components/BackupApp.vue')),
  },
  {
    // One console window at a time; its page is the VM's id.
    id: 'vm-console',
    icon: MonitorPlay,
    tile: 'bg-linear-to-br from-zinc-600 to-zinc-900',
    permission: 'vms.manage',
    requires: 'vms',
    hidden: true,
    size: { width: 1024, height: 720 },
    minimum: { width: 480, height: 360 },
    component: page(() => import('@/features/vms/components/VmConsoleWindow.vue')),
  },
  {
    // One terminal window, with a tab per window into a sandbox; its page is the sandbox's id.
    id: 'sandbox-terminal',
    icon: Terminal,
    tile: 'bg-linear-to-br from-zinc-700 to-zinc-950',
    permission: 'sandboxes.manage',
    requires: 'sandboxes',
    hidden: true,
    size: { width: 960, height: 640 },
    minimum: { width: 420, height: 300 },
    component: page(() => import('@/features/sandboxes/components/SandboxTerminalWindow.vue')),
  },
]

export function findApp(id: string): AppDefinition | undefined {
  return APPS.find((app) => app.id === id)
}
