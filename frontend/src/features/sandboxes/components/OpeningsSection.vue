<script setup lang="ts">
import { Plus, X } from 'lucide-vue-next'
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'

import { useSandboxActions } from '../api'
import { MAX_OPENINGS, openingValid } from '../lib/sandboxes'

/**
 * What is allowed to one sandbox in the local network: devices and
 * networks, the NAS itself on a port named. Each change is saved at once
 * and reaches the relay at once, or as soon as it answers again.
 */
const props = defineProps<{ sandbox: Sandbox }>()

const { t } = useI18n()
const actions = useSandboxActions()
const typed = ref('')
const pending = ref(false)
const error = ref<string | null>(null)
/** The relay could not be told of the last change yet. */
const waiting = ref(false)

const openings = computed(() => props.sandbox.openings)
/** Why what is typed cannot be allowed, said before it is sent. */
const problem = computed<'invalid' | 'duplicate' | 'full' | null>(() => {
  const text = typed.value.trim()
  if (!text) return null
  if (!openingValid(text)) return 'invalid'
  if (openings.value.includes(text)) return 'duplicate'
  if (openings.value.length >= MAX_OPENINGS) return 'full'
  return null
})
const canAdd = computed(() => typed.value.trim() !== '' && !problem.value && !pending.value)

async function save(next: string[]): Promise<boolean> {
  pending.value = true
  error.value = null
  try {
    waiting.value = !(await actions.setOpenings(props.sandbox.id, next)).in_force
    return true
  } catch (failure) {
    error.value = problemMessage(failure)
    return false
  } finally {
    pending.value = false
  }
}

async function add(): Promise<void> {
  if (!canAdd.value) return
  if (await save([...openings.value, typed.value.trim()])) typed.value = ''
}

async function remove(opening: string): Promise<void> {
  await save(openings.value.filter((other) => other !== opening))
}
</script>

<!-- A sandbox's way into the local network: what is allowed, added and taken away at once. -->
<template>
  <section
    class="grid gap-3"
    aria-labelledby="sandbox-openings-title"
    data-testid="sandbox-openings"
  >
    <header class="grid gap-0.5">
      <h3 id="sandbox-openings-title" class="text-base font-semibold">
        {{ t('sandboxes.openings.title') }}
      </h3>
      <p class="max-w-2xl text-xs text-muted-foreground">
        {{ t('sandboxes.openings.description') }}
      </p>
    </header>
    <Alert v-if="error" variant="destructive" data-testid="sandbox-openings-error">{{
      error
    }}</Alert>
    <ul v-if="openings.length" class="flex flex-wrap gap-2">
      <li
        v-for="opening in openings"
        :key="opening"
        class="flex items-center gap-1 rounded-md border bg-card py-0.5 pr-0.5 pl-2.5 font-mono text-xs"
        :data-opening="opening"
      >
        {{ opening }}
        <Button
          variant="ghost"
          size="icon"
          class="size-7"
          :aria-label="t('sandboxes.openings.remove', { opening })"
          :disabled="pending"
          @click="remove(opening)"
        >
          <X />
        </Button>
      </li>
    </ul>
    <p v-else class="text-sm text-muted-foreground">{{ t('sandboxes.openings.none') }}</p>
    <form class="flex max-w-md flex-wrap items-start gap-2" @submit.prevent="add">
      <div class="grid min-w-48 flex-1 gap-1.5">
        <Label for="sandbox-opening" class="sr-only">{{ t('sandboxes.openings.label') }}</Label>
        <Input
          id="sandbox-opening"
          v-model="typed"
          class="font-mono"
          autocomplete="off"
          spellcheck="false"
          placeholder="192.168.1.20:5432"
          :aria-invalid="Boolean(problem) || undefined"
        />
        <p v-if="problem" class="text-xs text-destructive" data-testid="sandbox-opening-problem">
          {{ t(`sandboxes.openings.${problem}`) }}
        </p>
      </div>
      <Button type="submit" :disabled="!canAdd">
        <Plus />
        {{ t('sandboxes.openings.add') }}
      </Button>
    </form>
    <Alert
      v-if="waiting"
      class="border-warning/40 bg-warning/5"
      data-testid="sandbox-openings-waiting"
      >{{ t('sandboxes.openings.notInForce') }}</Alert
    >
    <p v-else class="text-xs text-muted-foreground">{{ t('sandboxes.openings.live') }}</p>
  </section>
</template>
