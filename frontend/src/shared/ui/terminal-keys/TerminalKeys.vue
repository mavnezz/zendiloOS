<script setup lang="ts">
import { ArrowBigUp, ArrowDown, ArrowLeft, ArrowRight, ArrowUp } from 'lucide-vue-next'
import type { Component } from 'vue'
import { useI18n } from 'vue-i18n'

import { TERMINAL_KEYS, type TerminalKey } from '@/shared/lib/terminal-keys'
import { cn } from '@/shared/lib/utils'

/**
 * Ctrl is held for the one key that follows, as on a phone's keyboard a
 * modifier is: the terminal takes it off again.
 */
const ctrl = defineModel<boolean>('ctrl', { default: false })
const emit = defineEmits<{ key: [key: TerminalKey] }>()

const { t } = useI18n()

const ICONS: Partial<Record<TerminalKey, Component>> = {
  left: ArrowLeft,
  down: ArrowDown,
  up: ArrowUp,
  right: ArrowRight,
}
const key =
  'flex h-9 min-w-11 shrink-0 items-center justify-center rounded-md bg-zinc-800 gap-0.5 px-2.5 text-xs font-medium text-zinc-200 outline-none select-none focus-visible:ring-2 focus-visible:ring-ring active:bg-zinc-600 [&_svg]:size-4'
</script>

<!--
  The keys a touch keyboard lacks, under a terminal or a console. A press
  must not take the keyboard away from what is typed into, so the pointer
  going down does nothing of its own: no focus moves.
-->
<template>
  <div
    role="toolbar"
    :aria-label="t('terminalKeys.label')"
    class="flex shrink-0 gap-1 overflow-x-auto border-t border-white/10 bg-zinc-900 p-1.5"
    data-testid="terminal-keys"
    @pointerdown.prevent
    @mousedown.prevent
  >
    <button
      type="button"
      :aria-pressed="ctrl"
      :class="cn(key, ctrl && 'bg-primary text-primary-foreground active:bg-primary')"
      @click="ctrl = !ctrl"
    >
      {{ t('terminalKeys.ctrl') }}
    </button>
    <button
      v-for="name in TERMINAL_KEYS"
      :key="name"
      type="button"
      :class="key"
      :aria-label="ICONS[name] || name === 'backTab' ? t(`terminalKeys.${name}`) : undefined"
      @click="emit('key', name)"
    >
      <component :is="ICONS[name]" v-if="ICONS[name]" aria-hidden="true" />
      <template v-else-if="name === 'backTab'">
        <ArrowBigUp aria-hidden="true" />{{ t('terminalKeys.tab') }}
      </template>
      <template v-else>{{ t(`terminalKeys.${name}`) }}</template>
    </button>
  </div>
</template>
