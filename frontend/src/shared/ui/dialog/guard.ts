import { computed, type Ref, ref, watch } from 'vue'

/** How a dialog may be left without its own buttons; at any time by default. */
export interface GuardProps {
  /**
   * For long forms: once something was typed, a click beside the dialog does
   * nothing, and Escape and the close button ask first.
   */
  keepsInput?: boolean
  /** What closing would end, such as an upload; asked about in the same way. */
  running?: string | null
  /** Only its own buttons close it, for what is shown just once. */
  locked?: boolean
}

export function useGuard(props: GuardProps, open: Ref<boolean>) {
  const typed = ref(false)
  const asking = ref(false)
  const held = computed(() => !!props.running || (!!props.keepsInput && typed.value))

  watch(open, () => {
    typed.value = false
    asking.value = false
  })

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
