import { computed, type Ref, ref, watch } from 'vue'

import { TOUCH } from '@/shared/lib/media'

/** How a dialog may be left without its own buttons; at any time by default. */
export interface GuardProps {
  /**
   * For long forms: once something was typed, a click beside the dialog does
   * nothing, and Escape and the close button ask first.
   */
  keepsInput?: boolean
  /** With `keepsInput`: changed by buttons, which tell the dialog nothing. */
  changed?: boolean
  /** What closing would end, such as an upload; asked about in the same way. */
  running?: string | null
  /** Only its own buttons close it, for what is shown just once. */
  locked?: boolean
}

export function useGuard(props: GuardProps, open: Ref<boolean>) {
  const typed = ref(false)
  const asking = ref(false)
  const held = computed(
    () => !!props.running || (!!props.keepsInput && (typed.value || !!props.changed)),
  )

  watch(open, () => {
    typed.value = false
    asking.value = false
  })

  // What was asked about came to its end by itself: nothing left to ask.
  watch(
    () => props.running,
    (running) => {
      if (!running) asking.value = false
    },
  )

  /** A click, or the focus, beside the dialog. */
  function beside(event: Event): void {
    if (props.locked || held.value) event.preventDefault()
  }

  /** Escape. */
  function escape(event: Event): void {
    if (!props.locked && !held.value) return
    event.preventDefault()
    asking.value = !props.locked
  }

  /** The close button. */
  function close(): void {
    if (held.value) asking.value = true
    else open.value = false
  }

  return { typed, asking, beside, escape, close }
}

const FIELD =
  'input:not([type=hidden], [type=checkbox], [type=radio], [type=file], :disabled), textarea:not(:disabled)'

/**
 * A dialog that opens starts in its first field rather than on its close
 * button. Not on a touch screen, where that brings the keyboard up.
 */
export function startInField(event: Event): void {
  const touch = typeof window.matchMedia === 'function' && window.matchMedia(TOUCH).matches
  if (touch || !(event.currentTarget instanceof HTMLElement)) return
  const field = event.currentTarget.querySelector<HTMLElement>(FIELD)
  if (!field) return
  event.preventDefault()
  field.focus()
}
