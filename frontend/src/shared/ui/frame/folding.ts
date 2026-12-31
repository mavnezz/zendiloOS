import { ref, type Ref, watch } from 'vue'

const PREFIX = 'zendiloos.navigation.'

function read(name: string): string[] {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(PREFIX + name) ?? '[]')
    return Array.isArray(stored) ? stored.filter((id) => typeof id === 'string') : []
  } catch {
    return [] // No storage, or nothing sensible in it.
  }
}

/**
 * Which groups of a navigation are open: the one of the page shown, and
 * those opened, until they are closed. Kept in this browser under `name`;
 * without a name every group is open and none folds.
 */
export function useFolding(name: string | undefined, current: () => string | undefined) {
  const open: Ref<Set<string>> = ref(new Set(name ? read(name) : []))

  function keep(next: Set<string>): void {
    open.value = next
    try {
      localStorage.setItem(PREFIX + name, JSON.stringify([...next]))
    } catch {
      // Not kept: only a convenience.
    }
  }
  // A page opened from elsewhere (the launcher, a link) shows where it is.
  watch(
    current,
    (id) => {
      if (name && id !== undefined && !open.value.has(id)) keep(new Set([...open.value, id]))
    },
    { immediate: true },
  )

  return {
    isOpen: (id: string) => !name || open.value.has(id),
    toggle: (id: string) => {
      const next = new Set(open.value)
      if (!next.delete(id)) next.add(id)
      keep(next)
    },
  }
}
