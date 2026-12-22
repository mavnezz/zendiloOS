<script setup lang="ts">
import { useQuery, useQueryClient } from '@tanstack/vue-query'
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'

import { forgetAccount } from '@/shared/lib/forget'
import { useSandboxPlugin } from '@/features/apps/sandboxes'
import { useSessionStore } from '@/features/auth/store'
import { api, unwrap } from '@/shared/api/client'
import { live } from '@/shared/api/live'
import { useJobsStore } from '@/shared/jobs/store'
import { useCompactLayout, useVisibleArea } from '@/shared/lib/media'
import { useServerNotices } from '@/shared/notices/store'
import { usePreferences } from '@/shared/preferences/store'
import { BrandMark } from '@/shared/ui/brand'

import AppLauncher from './AppLauncher.vue'
import { APPS, type AppDefinition, findApp, SETTINGS_APP } from './apps'
import AppWindow from './AppWindow.vue'
import DesktopIcons from './DesktopIcons.vue'
import NotificationCenter from './NotificationCenter.vue'
import PowerOverlay from './PowerOverlay.vue'
import DesktopDock from './DesktopDock.vue'
import StarPrompt from './StarPrompt.vue'
import ToastStack from './ToastStack.vue'
import UserMenu from './UserMenu.vue'
import WidgetPanel from './WidgetPanel.vue'
import { reachesRight } from './windowManager'
import { useWindows } from './windows'

const WIDGETS_KEY = 'zendiloos.widgets.open'
/** The widgets' column and the gap to a window beside it, in pixels. */
const WIDGETS_STRIP = 300

const { t } = useI18n()
const router = useRouter()
const queryClient = useQueryClient()
const session = useSessionStore()
const windows = useWindows()
const jobs = useJobsStore()
const notices = useServerNotices()
const preferences = usePreferences()
const compact = useCompactLayout()
/** What an on-screen keyboard leaves of a phone's screen, where it covers the page. */
const visible = useVisibleArea()
const compactArea = computed(() =>
  visible.value
    ? { top: `${visible.value.top}px`, bottom: 'auto', height: `${visible.value.height}px` }
    : undefined,
)
// What is typed into has to stay in what is left of the screen.
watch(visible, async (area) => {
  if (!area || !compact.value) return
  await nextTick()
  document.activeElement?.scrollIntoView?.({ block: 'nearest' })
})

/** Whether Docker is installed: the App Store's question, shared with it. */
const docker = useQuery({
  queryKey: ['apps', 'docker'],
  queryFn: () => unwrap(api.GET('/api/v1/apps/docker')),
  enabled: computed(() => session.can('containers.manage')),
})

/** Whether virtual machines can run: the plugin installed and its storage set up. */
const vms = useQuery({
  queryKey: ['vms', 'plugin'],
  queryFn: () => unwrap(api.GET('/api/v1/vms/plugin')),
  enabled: computed(() => session.can('vms.manage')),
})
/** Whether sandboxes can be kept: the plugin installed and its storage set up. */
const sandboxes = useSandboxPlugin(() => session.can('sandboxes.manage'))
/** Whether backup tasks can run: rsync installed. */
const backup = useQuery({
  queryKey: ['backup', 'plugin'],
  queryFn: () => unwrap(api.GET('/api/v1/backup/plugin')),
  enabled: computed(() => session.can('backup.manage')),
})
/** Whether what an app needs is on the NAS. */
function present(app: AppDefinition): boolean {
  if (app.requires === 'docker') return Boolean(docker.data.value?.installed)
  if (app.requires === 'vms') return Boolean(vms.data.value?.installed && vms.data.value.storage)
  if (app.requires === 'sandboxes')
    return Boolean(sandboxes.data.value?.installed && sandboxes.data.value.storage)
  if (app.requires === 'backup') return Boolean(backup.data.value?.installed)
  return true
}
/** Only apps this account may use and the NAS has; the server enforces the same. */
function usable(app: AppDefinition): boolean {
  return session.can(app.permission) && present(app)
}
/** What the desktop lists: a VM's console and a sandbox's terminal open from their apps only. */
const apps = computed(() => APPS.filter((app) => usable(app) && !app.hidden))

const openWindows = computed(() =>
  windows.state.windows.flatMap((window) => {
    const app = findApp(window.appId)
    return app && usable(app) ? [{ window, app }] : []
  }),
)

/** Stacking positions 0, 1, 2, … instead of ever-growing z values. */
const layers = computed(
  () =>
    new Map(
      [...windows.state.windows].sort((a, b) => a.z - b.z).map((window, i) => [window.appId, i]),
    ),
)

const launcherOpen = ref(false)
/** Whether the widgets show: a convenience of this browser, not a setting. */
const widgetsOpen = ref(readWidgetsOpen())
function readWidgetsOpen(): boolean {
  try {
    return localStorage.getItem(WIDGETS_KEY) !== 'false'
  } catch {
    return true
  }
}
function toggleWidgets(): void {
  widgetsOpen.value = !widgetsOpen.value
  try {
    localStorage.setItem(WIDGETS_KEY, String(widgetsOpen.value))
  } catch {
    // Only a convenience.
  }
}

/**
 * The widgets lie on the desktop, along its right edge. A window that reaches
 * into their column would cut them in half, so they make way for it and come
 * back once it is moved, minimized or closed.
 */
const widgetsCovered = computed(() =>
  reachesRight(
    openWindows.value.map(({ window }) => window),
    windows.viewport,
    WIDGETS_STRIP,
  ),
)

// Windows live in the desktop's area: everything beside the bar, the whole
// screen on a phone.
const area = ref<HTMLElement | null>(null)
let observer: ResizeObserver | null = null
// The two layouts have an area each: when the screen changes from one to
// the other (a phone turned, a window made narrow), the one measured is
// gone, and windows fitted into its nothing would be nowhere to be seen.
watch(area, (element, before) => {
  if (before) observer?.unobserve(before)
  if (element) observer?.observe(element)
})

/**
 * A change of the web server waiting for confirmation: straight to it. After
 * a new HTTPS port the browser signs in at the new address, whose page held
 * no session, and the time to confirm runs while it does.
 */
async function openWaitingWebServerChange(): Promise<void> {
  if (!session.can('system.manage')) return
  try {
    const setup = await queryClient.fetchQuery({
      queryKey: ['system', 'web-server'],
      queryFn: () => unwrap(api.GET('/api/v1/system/web-server')),
    })
    const settings = findApp(SETTINGS_APP)
    if (setup.pending && settings) windows.open(settings, 'web-interface')
  } catch {
    // The page tells it when opened.
  }
}

onMounted(() => {
  windows.restore(session.info?.account.name ?? '')
  void openWaitingWebServerChange()
  observer = new ResizeObserver(([entry]) => {
    if (entry) {
      windows.resized({
        width: Math.floor(entry.contentRect.width),
        height: Math.floor(entry.contentRect.height),
      })
    }
  })
  if (area.value) observer.observe(area.value)
  live.connect()
  void jobs.start()
  // Notifications are about pools, disks and shares (`storage.view`).
  if (session.can('storage.view')) void notices.start()
  void preferences.load()
})

onBeforeUnmount(() => {
  observer?.disconnect()
  jobs.stop()
  notices.stop()
  live.disconnect()
})

function open(app: AppDefinition, section?: string): void {
  windows.open(app, section)
}

async function signOut(): Promise<void> {
  try {
    await session.signOut()
  } finally {
    windows.forget()
    forgetAccount(queryClient)
    await router.push({ name: 'login' })
  }
}
</script>

<template>
  <!-- Phones: a home screen of widgets and icons; apps open full screen. -->
  <div
    v-if="compact"
    ref="area"
    class="wallpaper fixed inset-0"
    :style="compactArea"
    data-testid="home-screen"
  >
    <!--
      The home screen scrolls in a box of its own: a window lies over it, not
      in it, and so neither opens where it was scrolled to nor moves when a
      finger scrolls on inside an app.
    -->
    <div class="h-full overflow-y-auto overscroll-contain">
      <header class="flex items-center justify-between p-4">
        <BrandMark class="size-8" />
        <div class="glass glass-thin flex items-center rounded-panel">
          <NotificationCenter side="bottom" />
          <UserMenu
            side="bottom"
            @open-settings="open(findApp(SETTINGS_APP)!)"
            @sign-out="signOut"
          />
        </div>
      </header>
      <div class="px-4">
        <WidgetPanel wide />
      </div>
      <main :aria-label="t('desktop.apps')">
        <DesktopIcons
          :apps="apps"
          class="grid grid-cols-[repeat(auto-fill,minmax(6rem,1fr))] justify-items-center gap-2 p-4"
          @open="open"
        />
      </main>
    </div>
    <AppWindow
      v-for="{ window, app } in openWindows"
      :key="app.id"
      :app="app"
      :window="window"
      :layer="layers.get(app.id) ?? 0"
      :active="windows.active === app.id"
      compact
    />
  </div>

  <!-- Everything floats clear of the screen's edges, resting on the wallpaper. -->
  <div v-else class="wallpaper fixed inset-0 flex gap-3 p-3">
    <DesktopDock
      :apps="apps"
      :running="openWindows"
      :launcher-open="launcherOpen"
      :widgets-open="widgetsOpen"
      @launcher="launcherOpen = !launcherOpen"
      @widgets="toggleWidgets"
      @sign-out="signOut"
    />
    <div class="relative min-w-0 flex-1">
      <main ref="area" :aria-label="t('desktop.desktop')" class="relative h-full">
        <DesktopIcons :apps="apps" @open="open" />
        <AppWindow
          v-for="{ window, app } in openWindows"
          :key="app.id"
          :app="app"
          :window="window"
          :layer="layers.get(app.id) ?? 0"
          :active="windows.active === app.id"
          :compact="false"
        />
      </main>
      <WidgetPanel
        v-if="widgetsOpen"
        v-show="!widgetsCovered"
        class="absolute top-0 right-0 max-h-full"
      />
      <AppLauncher v-if="launcherOpen" :apps="apps" @close="launcherOpen = false" @open="open" />
    </div>
  </div>
  <ToastStack>
    <StarPrompt />
  </ToastStack>
  <PowerOverlay />
</template>
