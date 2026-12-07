<script setup lang="ts">
import { Bot, SquareTerminal } from 'lucide-vue-next'

import type { SandboxAgent } from '@/shared/api/types'

/** A coding agent's sign; a shell's is a terminal. */
defineProps<{ agent: SandboxAgent }>()
</script>

<template>
  <SquareTerminal v-if="agent === 'shell'" />
  <Bot v-else />
</template>
