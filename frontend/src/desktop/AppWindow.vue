<script setup lang="ts">
import { ChevronLeft, Copy, Minus, Square, X } from 'lucide-vue-next'
import { computed, nextTick, onBeforeUnmount, provide, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { cn } from '@/shared/lib/utils'
import { WINDOW_SECTION } from '@/shared/lib/window-section'

import { type AppDefinition, findApp } from './apps'
import AppTile from './AppTile.vue'
import { byTab } from './lastInput'
import { type Geometry, shownGeometry, type WindowState } from './windowManager'
import { useWindows } from './windows'

const props = defineProps<{
  app: AppDefinition
  window: WindowState
  /** Position in the stacking order, from 0. */
  layer: number
  active: boolean
  /** Phones: full screen, no moving or resizing. */
  compact: boolean
}>()

const { t } = useI18n()
const windows = useWindows()

const visible = computed(() => !props.window.minimized && (!props.compact || props.active))
const frame = ref<HTMLElement | null>(null)

/** What had the keyboard when the window opened: it gets it back. */
const opener = document.activeElement
const inside = () => !!frame.value?.contains(document.activeElement)

// The keyboard follows the window in front, unless its app has it already.
watch(
  () => props.active && visible.value,
  async (front) => {
    if (!front) return
    await nextTick()
    if (!inside()) frame.value?.focus({ preventScroll: true })
  },
  { immediate: true },
)

/** Without another window to go to, the keyboard goes back to where it was. */
async function giveBack(): Promise<void> {
  const had = inside()
  await nextTick()
  if (had && !windows.active && opener instanceof HTMLElement && opener.isConnected)
    opener.focus({ preventScroll: true })
}
watch(visible, (shows) => !shows && void giveBack(), { flush: 'pre' })
onBeforeUnmount(() => void giveBack())

// The app's page belongs to the window, so it survives a reload.
provide(WINDOW_SECTION, {
  section: computed(() => props.window.section),
  navigate: (section: string) => windows.navigate(props.app.id, section),
  openApp: (id: string, section?: string) => {
    const other = findApp(id)
    if (other) windows.open(other, section)
  },
  visible,
  front: computed(() => props.active && visible.value),
})
const title = computed(() => t(`apps.${props.app.id}`))
const fills = computed(() => props.compact || props.window.maximized)
const geometry = computed(() => shownGeometry(props.window.geometry, windows.viewport))

const style = computed(() => {
  const z = { zIndex: 10 + props.layer }
  if (fills.value) return z
  const { x, y, width, height } = geometry.value
  return { ...z, left: `${x}px`, top: `${y}px`, width: `${width}px`, height: `${height}px` }
})

type Edge = 'x' | 'y' | 'xy'

let drag: {
  mode: 'move' | 'resize'
  edge: Edge
  pointerX: number
  pointerY: number
  origin: Geometry
} | null = null

function startDrag(event: PointerEvent, mode: 'move' | 'resize', edge: Edge = 'xy'): void {
  if (event.button !== 0 || fills.value) return
  ;(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId)
  drag = { mode, edge, pointerX: event.clientX, pointerY: event.clientY, origin: geometry.value }
}

function dragTo(event: PointerEvent): void {
  if (!drag) return
  const dx = event.clientX - drag.pointerX
  const dy = event.clientY - drag.pointerY
  if (drag.mode === 'move') {
    windows.move(props.app.id, { x: drag.origin.x + dx, y: drag.origin.y + dy })
  } else {
    const size = {
      width: drag.origin.width + (drag.edge === 'y' ? 0 : dx),
      height: drag.origin.height + (drag.edge === 'x' ? 0 : dy),
    }
    windows.resize(props.app.id, size, props.app.minimum)
  }
}

function endDrag(): void {
  drag = null
}

/** How far one press of an arrow key moves the window or its edge. */
const STEP = 24
const ARROWS: Record<string, [x: number, y: number]> = {
  ArrowLeft: [-STEP, 0],
  ArrowRight: [STEP, 0],
  ArrowUp: [0, -STEP],
  ArrowDown: [0, STEP],
}

/** On the title bar the arrow keys move the window, with Shift they size it. */
function onArrow(event: KeyboardEvent): void {
  const by = ARROWS[event.key]
  if (!by || fills.value) return
  event.preventDefault()
  const { x, y, width, height } = geometry.value
  if (event.shiftKey) {
    const size = { width: width + by[0], height: height + by[1] }
    windows.resize(props.app.id, size, props.app.minimum)
  } else windows.move(props.app.id, { x: x + by[0], y: y + by[1] })
}

const control =
  'flex size-7 items-center justify-center rounded-lg text-muted-foreground outline-none transition hover:bg-foreground/10 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring [&_svg]:size-3.5'
</script>

<template>
  <section
    v-show="visible"
    ref="frame"
    role="dialog"
    tabindex="-1"
    :aria-label="title"
    :class="
      cn(
        'absolute flex flex-col overflow-hidden text-foreground outline-none motion-safe:animate-window-in',
        compact ? 'inset-0 bg-background' : 'surface',
        !compact && (fills ? 'inset-0 rounded-none border-0' : 'rounded-window'),
        !compact && active && 'surface-lifted',
      )
    "
    :style="style"
    @pointerdown="windows.focus(app.id)"
    @focusin="!active && byTab() && windows.focus(app.id)"
  >
    <header
      :class="
        cn(
          'relative flex h-11 shrink-0 touch-none items-center gap-1 border-b bg-muted/60 px-2 outline-none select-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-inset',
          !fills && 'cursor-grab active:cursor-grabbing',
        )
      "
      :role="fills ? undefined : 'group'"
      :tabindex="fills ? undefined : 0"
      :aria-label="fills ? undefined : t('desktop.titleBar')"
      @keydown.self="onArrow"
      @pointerdown="startDrag($event, 'move')"
      @pointermove="dragTo"
      @pointerup="endDrag"
      @pointercancel="endDrag"
      @dblclick="!compact && windows.toggleMaximized(app.id)"
    >
      <button
        v-if="compact"
        type="button"
        :class="cn(control, 'relative z-10 size-9 [&_svg]:size-5')"
        :aria-label="t('desktop.back')"
        @pointerdown.stop
        @click="windows.minimize(app.id)"
      >
        <ChevronLeft />
      </button>
      <h2
        :class="
          cn(
            'pointer-events-none absolute inset-x-0 mx-auto flex w-fit max-w-[60%] items-center gap-1.5 text-sm font-medium',
            !active && 'text-muted-foreground',
          )
        "
      >
        <AppTile :app="app" size="title" />
        <span class="truncate">{{ title }}</span>
      </h2>
      <div class="relative z-10 ml-auto flex items-center gap-0.5" @pointerdown.stop>
        <template v-if="!compact">
          <button
            type="button"
            :class="control"
            :aria-label="t('desktop.minimize')"
            :title="t('desktop.minimize')"
            @click="windows.minimize(app.id)"
          >
            <Minus />
          </button>
          <button
            type="button"
            :class="control"
            :aria-label="window.maximized ? t('desktop.restore') : t('desktop.maximize')"
            :title="window.maximized ? t('desktop.restore') : t('desktop.maximize')"
            @click="windows.toggleMaximized(app.id)"
          >
            <Copy v-if="window.maximized" class="-scale-x-100" />
            <Square v-else />
          </button>
        </template>
        <button
          type="button"
          :class="
            cn(control, 'hover:bg-destructive hover:text-white', compact && 'size-9 [&_svg]:size-5')
          "
          :aria-label="t('desktop.close')"
          :title="t('desktop.close')"
          @click="windows.close(app.id)"
        >
          <X />
        </button>
      </div>
    </header>
    <div class="@container min-h-0 flex-1 overflow-hidden">
      <component :is="app.component" />
    </div>
    <template v-if="!fills">
      <div
        aria-hidden="true"
        class="absolute inset-y-0 right-0 w-1.5 cursor-ew-resize touch-none"
        @pointerdown.stop="startDrag($event, 'resize', 'x')"
        @pointermove="dragTo"
        @pointerup="endDrag"
        @pointercancel="endDrag"
      />
      <div
        aria-hidden="true"
        class="absolute inset-x-0 bottom-0 h-1.5 cursor-ns-resize touch-none"
        @pointerdown.stop="startDrag($event, 'resize', 'y')"
        @pointermove="dragTo"
        @pointerup="endDrag"
        @pointercancel="endDrag"
      />
      <div
        aria-hidden="true"
        class="absolute right-0 bottom-0 size-4 cursor-nwse-resize touch-none"
        @pointerdown.stop="startDrag($event, 'resize', 'xy')"
        @pointermove="dragTo"
        @pointerup="endDrag"
        @pointercancel="endDrag"
      />
    </template>
  </section>
</template>
