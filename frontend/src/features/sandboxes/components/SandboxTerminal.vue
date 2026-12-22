<script setup lang="ts">
import '@xterm/xterm/css/xterm.css'

import { FitAddon } from '@xterm/addon-fit'
import { Terminal } from '@xterm/xterm'
import { nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { socketProtocols } from '@/shared/api/session-secrets'
import { useTouchInput } from '@/shared/lib/media'
import { useWindowFront } from '@/shared/lib/window-section'
import { keySequence, type TerminalKey, withCtrl } from '@/shared/lib/terminal-keys'
import { TerminalKeys } from '@/shared/ui/terminal-keys'
import type { TerminalMessage } from '@/shared/api/types'

import { sandboxTerminalUrl } from '../api'

/**
 * One terminal window in a sandbox: its own WebSocket, attached to the
 * tmux session `session`, which goes on when the window closes.
 * `active`: shown, so it takes its size, and the keyboard while its window
 * is in front.
 */
const props = defineProps<{ sandbox: string; session: string; active: boolean }>()
/** `works`: the sandbox answered, not only the NAS's side of the connection. */
const emit = defineEmits<{
  state: [state: 'open' | 'ended' | 'failed', reason?: string]
  works: []
}>()

const { t } = useI18n()
const front = useWindowFront()
const box = ref<HTMLElement | null>(null)
let terminal: Terminal | null = null
let fit: FitAddon | null = null
let socket: WebSocket | null = null
let observer: ResizeObserver | null = null
const encoder = new TextEncoder()
/** A touch screen: its keyboard has no Esc, Tab, Ctrl or arrows, so a row of them goes below. */
const touch = useTouchInput()
/** Ctrl of that row, held for the one key that follows. */
const ctrl = ref(false)

function send(data: string): void {
  if (socket?.readyState === WebSocket.OPEN) socket.send(encoder.encode(data))
}

function press(key: TerminalKey): void {
  send(
    keySequence(key, {
      ctrl: ctrl.value,
      applicationCursor: terminal?.modes.applicationCursorKeysMode,
    }),
  )
  ctrl.value = false
}

/** A line of zendiloOS's own in the terminal, dimmed. */
function note(text: string): void {
  terminal?.write(`\r\n\x1b[2m${text}\x1b[0m\r\n`)
}

function resize(): void {
  if (!fit || !terminal || !props.active) return
  fit.fit()
}

onMounted(() => {
  terminal = new Terminal({
    cursorBlink: true,
    fontFamily: 'JetBrains Mono Variable, ui-monospace, monospace',
    fontSize: 13,
    theme: { background: '#18181b' },
  })
  fit = new FitAddon()
  terminal.loadAddon(fit)
  terminal.open(box.value!)
  resize()
  socket = new WebSocket(
    sandboxTerminalUrl(props.sandbox, terminal.cols, terminal.rows, props.session),
    socketProtocols('zendiloos'),
  )
  socket.binaryType = 'arraybuffer'
  socket.onopen = () => emit('state', 'open')
  let quiet = true
  socket.onmessage = (event: MessageEvent<ArrayBuffer | string>) => {
    if (typeof event.data !== 'string') {
      if (quiet) emit('works')
      quiet = false
      terminal?.write(new Uint8Array(event.data))
      return
    }
    const message = JSON.parse(event.data) as TerminalMessage
    if (message.type === 'ended') {
      note(t(`sandboxes.terminalWindow.ended.${message.reason}`))
      emit('state', 'ended', message.reason)
    } else {
      note(message.message)
      emit('state', 'failed', message.message)
    }
  }
  socket.onclose = () => emit('state', 'ended')
  terminal.onData((data) => {
    // One character is a key typed; more at once are pasted, or the
    // terminal's own answer to a program, and leave Ctrl held.
    const held = ctrl.value && data.length === 1
    if (held) ctrl.value = false
    send(held ? withCtrl(data) : data)
  })
  terminal.onResize(({ cols, rows }) => {
    if (socket?.readyState === WebSocket.OPEN)
      socket.send(JSON.stringify({ type: 'resize', columns: cols, rows }))
  })
  observer = new ResizeObserver(resize)
  observer.observe(box.value!)
  if (props.active && front.value) terminal.focus()
})

/** The keyboard came to a button of this window: it stays there. */
function onControl(): boolean {
  const frame = box.value?.closest('[role=dialog]')
  const focused = document.activeElement
  return !!frame && frame !== focused && frame.contains(focused)
}

watch([() => props.active, front], async ([active, inFront], [wasActive]) => {
  if (!active) return
  await nextTick()
  resize()
  if (inFront && !(wasActive && onControl())) terminal?.focus()
})

onBeforeUnmount(() => {
  observer?.disconnect()
  // Only the window closes: its tmux session goes on in the sandbox.
  socket?.close()
  terminal?.dispose()
})
</script>

<!-- One window into a sandbox: what is typed goes in, what its programs write comes out. -->
<template>
  <div class="flex h-full flex-col bg-zinc-900">
    <div ref="box" class="min-h-0 flex-1 overflow-hidden p-2" />
    <TerminalKeys v-if="touch" v-model:ctrl="ctrl" @key="press" />
  </div>
</template>
