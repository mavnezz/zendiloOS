<script setup lang="ts">
import { Expand, Keyboard, LoaderCircle, RefreshCw, TextCursorInput } from 'lucide-vue-next'
import { onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type RFB from '@novnc/novnc'
import { socketProtocols } from '@/shared/api/session-secrets'
import { useTouchInput } from '@/shared/lib/media'
import type { TerminalKey } from '@/shared/lib/terminal-keys'
import { useWindowFront } from '@/shared/lib/window-section'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { TerminalKeys } from '@/shared/ui/terminal-keys'

import { consoleUrl } from '../api'
import { characterKeys, FILL, type KeyEvent, rowKeys, typedInto } from '../lib/touch-keyboard'

/** A running VM's screen, keyboard and mouse, through noVNC. */
const props = defineProps<{ vm: string }>()

const { t } = useI18n()
const front = useWindowFront()
const frame = ref<HTMLElement | null>(null)
const screen = ref<HTMLElement | null>(null)
const state = ref<'connecting' | 'connected' | 'closed'>('connecting')
/** Why it closed, as the server said in the close frame. */
const reason = ref<string | null>(null)
let rfb: RFB | null = null
/** Counts connections begun and ended: noVNC may have loaded too late for one. */
let turn = 0

/**
 * noVNC speaks RFB over a WebSocket made here: the server says why it
 * closes in the close frame, which noVNC does not pass on.
 */
async function connect(): Promise<void> {
  disconnect()
  state.value = 'connecting'
  reason.value = null
  const target = screen.value
  if (!target) return
  const mine = turn
  const { default: Client } = await import('@novnc/novnc')
  if (mine !== turn) return
  // The CSRF token goes as a protocol: a browser's WebSocket takes no headers.
  const socket = new WebSocket(consoleUrl(props.vm), socketProtocols('binary'))
  socket.addEventListener('close', (event) => {
    // 1000: the console ended (the VM stopped); 4000 and up: zendiloOS's reasons.
    if (event.code >= 4000 && event.reason) reason.value = event.reason
  })
  const client = new Client(target, socket, { shared: true })
  client.scaleViewport = true
  client.resizeSession = false
  client.background = 'transparent'
  client.addEventListener('connect', () => {
    state.value = 'connected'
    if (front.value) client.focus()
  })
  client.addEventListener('disconnect', () => {
    state.value = 'closed'
    if (rfb === client) rfb = null
  })
  rfb = client
}

function disconnect(): void {
  turn += 1
  const client = rfb
  rfb = null
  try {
    client?.disconnect()
  } catch {
    // Closed already.
  }
}

function ctrlAltDel(): void {
  rfb?.sendCtrlAltDel()
  if (!typing.value) rfb?.focus()
}

/**
 * A touch screen's keyboard comes up for a text field only, and the screen
 * of a VM is a picture: a field out of sight takes what is typed and hands
 * it on, key by key. A row of the keys such a keyboard lacks goes below.
 */
const touch = useTouchInput()
const field = ref<HTMLTextAreaElement | null>(null)
/** The keyboard is up: the field has the focus. */
const typing = ref(false)
/** Ctrl of the row of keys, held for the one key that follows. */
const ctrl = ref(false)
/** A word is still being put together (predictive keyboards): it comes when it is done. */
let composing = false

function sendKeys(keys: KeyEvent[]): void {
  for (const [keysym, down] of keys) rfb?.sendKey(keysym, null, down)
}

function refill(): void {
  if (!field.value) return
  field.value.value = FILL
  field.value.setSelectionRange(FILL.length, FILL.length)
}

function typed(): void {
  if (composing || !field.value) return
  const { erased, text } = typedInto(field.value.value)
  refill()
  for (let i = 0; i < erased; i++) sendKeys(rowKeys('backspace'))
  for (const character of text) {
    sendKeys(characterKeys(character, ctrl.value))
    ctrl.value = false
  }
}

function composed(): void {
  composing = false
  typed()
}

function press(key: TerminalKey): void {
  sendKeys(rowKeys(key, ctrl.value))
  ctrl.value = false
}

function toggleKeyboard(): void {
  if (typing.value) field.value?.blur()
  else field.value?.focus({ preventScroll: true })
}

function keyboardUp(): void {
  typing.value = true
  refill()
  // A tap on the screen is the VM's mouse; it must not take the keyboard away.
  if (rfb) rfb.focusOnClick = false
}

/**
 * While the keyboard is up, a finger going down anywhere on the console
 * does nothing of its own, so the focus stays with the field: the keyboard
 * goes away by its button, or by leaving the console.
 */
function keepKeyboard(event: Event): void {
  if (typing.value && event.target !== field.value) event.preventDefault()
}

function keyboardDown(): void {
  typing.value = false
  if (rfb) rfb.focusOnClick = true
}

async function fullScreen(): Promise<void> {
  try {
    await frame.value?.requestFullscreen()
  } catch {
    // The browser refused; nothing to do.
  }
  if (!typing.value) rfb?.focus()
}

onMounted(connect)
watch(() => props.vm, connect)
onBeforeUnmount(disconnect)
</script>

<template>
  <div
    ref="frame"
    class="flex h-full min-h-0 flex-col bg-zinc-950"
    @pointerdown="keepKeyboard"
    @mousedown="keepKeyboard"
  >
    <div class="flex flex-wrap items-center gap-2 border-b border-white/10 bg-zinc-900 px-3 py-2">
      <span class="mr-auto flex items-center gap-2 text-sm text-zinc-300">
        <LoaderCircle v-if="state === 'connecting'" class="size-4 animate-spin" />
        <template v-if="state === 'connecting'">{{ t('vms.consoleWindow.connecting') }}</template>
      </span>
      <Button
        v-if="touch"
        size="sm"
        :variant="typing ? 'default' : 'secondary'"
        :aria-pressed="typing"
        :disabled="state !== 'connected'"
        data-testid="vm-keyboard"
        @pointerdown.prevent
        @mousedown.prevent
        @click="toggleKeyboard"
      >
        <TextCursorInput />
        {{ t('vms.consoleWindow.keyboard') }}
      </Button>
      <Button size="sm" variant="secondary" :disabled="state !== 'connected'" @click="ctrlAltDel">
        <Keyboard />
        {{ t('vms.consoleWindow.ctrlAltDel') }}
      </Button>
      <Button size="sm" variant="secondary" :disabled="state !== 'connected'" @click="fullScreen">
        <Expand />
        {{ t('vms.consoleWindow.fullscreen') }}
      </Button>
    </div>
    <div class="relative min-h-0 flex-1">
      <div ref="screen" class="absolute inset-0" data-testid="vm-screen" />
      <!-- Out of sight, not hidden: a hidden field cannot have the focus. -->
      <textarea
        v-if="touch"
        ref="field"
        class="pointer-events-none absolute top-0 left-0 size-px resize-none border-0 bg-transparent p-0 text-transparent caret-transparent opacity-0 outline-none"
        :aria-label="t('vms.consoleWindow.keyboard')"
        autocapitalize="off"
        autocomplete="off"
        autocorrect="off"
        spellcheck="false"
        tabindex="-1"
        data-testid="vm-keyboard-field"
        @focus="keyboardUp"
        @blur="keyboardDown"
        @input="typed"
        @compositionstart="composing = true"
        @compositionend="composed"
        @keydown.enter.prevent="sendKeys(rowKeys('enter', ctrl))"
      />
      <div
        v-if="state === 'closed'"
        class="absolute inset-0 grid place-content-center justify-items-center gap-3 p-6 text-center"
      >
        <Alert class="max-w-sm">{{ reason ?? t('vms.consoleWindow.closed') }}</Alert>
        <Button size="sm" @click="connect">
          <RefreshCw />
          {{ t('vms.consoleWindow.reconnect') }}
        </Button>
      </div>
    </div>
    <TerminalKeys v-if="touch && state === 'connected'" v-model:ctrl="ctrl" @key="press" />
  </div>
</template>
