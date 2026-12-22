import { onScopeDispose, type Ref, ref } from 'vue'

/** Whether `query` matches, kept up to date. */
export function useMediaQuery(query: string): Ref<boolean> {
  const list = window.matchMedia(query)
  const matches = ref(list.matches)
  const update = (event: MediaQueryListEvent) => (matches.value = event.matches)
  list.addEventListener('change', update)
  onScopeDispose(() => list.removeEventListener('change', update))
  return matches
}

/**
 * Phones and narrow windows: no movable windows, apps take the screen. A
 * phone held sideways is wide enough for the desktop but far too low for
 * windows on it, so a low screen counts as well.
 */
export const COMPACT_LAYOUT = '(max-width: 767px), (max-height: 499px)'

export function useCompactLayout(): Ref<boolean> {
  return useMediaQuery(COMPACT_LAYOUT)
}

export const TOUCH = '(pointer: coarse)'

/**
 * A touch screen is what is pointed with: a phone or a tablet, whose
 * keyboard has no Esc, Tab, Ctrl or arrows, and comes up only for a field.
 */
export function useTouchInput(): Ref<boolean> {
  return useMediaQuery(TOUCH)
}

/**
 * How much of the page shows, in pixels from its top: less than its height
 * while an on-screen keyboard covers its lower part without resizing it
 * (Safari on iOS). Null while all of it shows, and while the page is
 * zoomed, when the visible part is not what a layout should follow.
 */
export function useVisibleArea(): Ref<{ top: number; height: number } | null> {
  const area = ref<{ top: number; height: number } | null>(null)
  const viewport = window.visualViewport
  if (!viewport) return area
  const update = () => {
    const covered = window.innerHeight - viewport.height > 1
    const zoomed = Math.abs(viewport.scale - 1) > 0.01
    area.value =
      covered && !zoomed
        ? { top: Math.round(viewport.offsetTop), height: Math.round(viewport.height) }
        : null
  }
  update()
  viewport.addEventListener('resize', update)
  viewport.addEventListener('scroll', update)
  onScopeDispose(() => {
    viewport.removeEventListener('resize', update)
    viewport.removeEventListener('scroll', update)
  })
  return area
}
