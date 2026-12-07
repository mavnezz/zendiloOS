<script setup lang="ts">
import { KeyRound, Pencil, Plus, ShieldCheck, Trash2 } from 'lucide-vue-next'
import { ref } from 'vue'
import { useI18n } from 'vue-i18n'

import type { SandboxKey } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { formatDateTime } from '@/shared/lib/format'
import { Alert } from '@/shared/ui/alert'
import { Badge } from '@/shared/ui/badge'
import { Button } from '@/shared/ui/button'
import { ConfirmDialog } from '@/shared/ui/confirm-dialog'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/shared/ui/table'

import { useSandboxActions, useSandboxKeys } from '../api'
import KeyDialog from './KeyDialog.vue'

/**
 * The keys the gateway adds: name, kind, which sandboxes use each and when
 * it was added. Their secrets are set and never shown; a key a sandbox
 * uses stays until no sandbox does.
 */
const { t } = useI18n()
const actions = useSandboxActions()
const { data: keys, error, isPending } = useSandboxKeys()

const adding = ref(false)
const editing = ref<SandboxKey | null>(null)
const removing = ref<SandboxKey | null>(null)
const failure = ref<string | null>(null)

async function remove(): Promise<void> {
  const key = removing.value
  if (!key) return
  failure.value = null
  try {
    await actions.removeKey(key.id)
  } catch (problem) {
    failure.value = problemMessage(problem)
  }
}
</script>

<!-- The gateway's keys: added, replaced and removed, never shown again. -->
<template>
  <div class="grid content-start gap-6">
    <header class="flex flex-wrap items-center gap-3">
      <div class="grid min-w-0 flex-1 gap-0.5">
        <h2 class="display text-xl">{{ t('sandboxes.sections.keys') }}</h2>
        <p class="max-w-2xl text-sm text-muted-foreground">{{ t('sandboxes.keys.description') }}</p>
      </div>
      <Button data-testid="sandbox-key-add" @click="adding = true">
        <Plus />
        {{ t('sandboxes.keys.add') }}
      </Button>
    </header>

    <Alert v-if="error" variant="destructive">{{ problemMessage(error) }}</Alert>
    <Alert v-if="failure" variant="destructive" data-testid="sandbox-keys-failure">{{
      failure
    }}</Alert>

    <div v-if="isPending" class="h-32 animate-pulse rounded-xl bg-muted" />
    <div
      v-else-if="!keys?.length"
      class="grid justify-items-center gap-3 rounded-xl border border-dashed p-10 text-center"
      data-testid="sandbox-keys-empty"
    >
      <KeyRound class="size-10 text-muted-foreground" />
      <p class="font-medium">{{ t('sandboxes.keys.empty') }}</p>
      <p class="max-w-md text-sm text-muted-foreground">{{ t('sandboxes.keys.emptyHint') }}</p>
    </div>
    <Table v-else :aria-label="t('sandboxes.sections.keys')" data-testid="sandbox-keys">
      <TableHeader>
        <TableRow>
          <TableHead>{{ t('sandboxes.keys.name') }}</TableHead>
          <TableHead>{{ t('sandboxes.keys.kind') }}</TableHead>
          <TableHead>{{ t('sandboxes.keys.secret') }}</TableHead>
          <TableHead class="hidden @3xl:table-cell">{{ t('sandboxes.keys.usedBy') }}</TableHead>
          <TableHead class="hidden @2xl:table-cell">{{ t('sandboxes.keys.added') }}</TableHead>
          <TableHead class="w-20" />
        </TableRow>
      </TableHeader>
      <TableBody>
        <TableRow v-for="key in keys" :key="key.id" :data-key="key.name">
          <TableCell class="font-medium">{{ key.name }}</TableCell>
          <TableCell class="text-muted-foreground">{{
            t(`sandboxes.keys.kinds.${key.kind}`)
          }}</TableCell>
          <TableCell>
            <Badge variant="success">{{ t('sandboxes.keys.set') }}</Badge>
          </TableCell>
          <TableCell class="hidden text-muted-foreground @3xl:table-cell">
            {{ key.used_by.length ? key.used_by.join(', ') : t('sandboxes.keys.unused') }}
          </TableCell>
          <TableCell class="hidden text-muted-foreground @2xl:table-cell">
            {{ formatDateTime(key.created_at * 1000) }}
          </TableCell>
          <TableCell class="text-right whitespace-nowrap">
            <Button
              variant="ghost"
              size="icon"
              :aria-label="t('sandboxes.keys.replace', { name: key.name })"
              @click="editing = key"
            >
              <Pencil />
            </Button>
            <Button
              variant="ghost"
              size="icon"
              class="text-destructive"
              :aria-label="t('sandboxes.keys.remove', { name: key.name })"
              :title="
                key.used_by.length
                  ? t('sandboxes.keys.inUse', { names: key.used_by.join(', ') })
                  : undefined
              "
              @click="removing = key"
            >
              <Trash2 />
            </Button>
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>

    <p class="flex max-w-2xl gap-2 text-xs text-muted-foreground">
      <ShieldCheck class="size-4 shrink-0" />
      {{ t('sandboxes.keys.howTheyGo') }}
    </p>

    <KeyDialog v-model:open="adding" />
    <KeyDialog
      :open="Boolean(editing)"
      :editing="editing"
      @update:open="(open: boolean) => !open && (editing = null)"
    />
    <ConfirmDialog
      :open="Boolean(removing)"
      :title="t('sandboxes.keys.removeTitle', { name: removing?.name ?? '' })"
      :description="
        removing?.used_by.length
          ? t('sandboxes.keys.inUse', { names: removing.used_by.join(', ') })
          : t('sandboxes.keys.removeDescription')
      "
      :confirm-label="t('sandboxes.keys.removeConfirm')"
      :cancel-label="t('desktop.cancel')"
      destructive
      @update:open="(open: boolean) => !open && (removing = null)"
      @confirm="remove"
    />
  </div>
</template>
