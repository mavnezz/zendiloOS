let tabbed = false

document.addEventListener('keydown', (event) => (tabbed = event.key === 'Tab'), true)
document.addEventListener('pointerdown', () => (tabbed = false), true)

/**
 * Whether the focus moves because someone pressed Tab. A dialog or a menu
 * that closes gives it back by itself, to a window that may lie behind the
 * one just opened from there.
 */
export function byTab(): boolean {
  return tabbed
}
