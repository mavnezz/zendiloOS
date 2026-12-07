<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { SandboxKey, SandboxKeyKind } from '@/shared/api/types'
import { problemMessage } from '@/shared/i18n'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { ModalDialog } from '@/shared/ui/dialog'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'
import { NativeSelect } from '@/shared/ui/native-select'

import { useSandboxActions } from '../api'
import { KEY_KINDS, keyNameValid, secretValid } from '../lib/sandboxes'

/**
 * Adding a key, or (with `editing`) renaming it and replacing its secret. The
 * secret is typed in and sent once; it is never shown again, here or
 * anywhere.
 */
const props = defineProps<{ editing?: SandboxKey | null }>()
const open = defineModel<boolean>('open', { default: false })

const { t } = useI18n()
const actions = useSandboxActions()
const name = ref('')
const kind = ref<SandboxKeyKind>('anthropic_api_key')
const secret = ref('')
const error = ref<string | null>(null)
const pending = ref(false)

const replacing = computed(() => Boolean(props.editing))
watch(
  open,
  () => {
    name.value = props.editing?.name ?? ''
    kind.value = props.editing?.kind ?? 'anthropic_api_key'
    secret.value = ''
    error.value = null
  },
  { immediate: true },
)

/** A new key needs its secret; a key kept may keep its own. */
const secretOk = computed(() =>
  replacing.value && secret.value.trim() === '' ? true : secretValid(secret.value),
)
const changed = computed(
  () => !replacing.value || name.value.trim() !== props.editing?.name || secret.value.trim() !== '',
)
const canSave = computed(
  () => keyNameValid(name.value) && secretOk.value && changed.value && !pending.value,
)

async function save(): Promise<void> {
  if (!canSave.value) return
  pending.value = true
  error.value = null
  try {
    if (props.editing) {
      const typed = secret.value.trim()
      await actions.changeKey(props.editing.id, {
        name: name.value.trim(),
        ...(typed ? { secret: typed } : {}),
      })
    } else {
      await actions.addKey({
        name: name.value.trim(),
        kind: kind.value,
        secret: secret.value.trim(),
      })
    }
    secret.value = ''
    open.value = false
  } catch (failure) {
    error.value = problemMessage(failure)
  } finally {
    pending.value = false
  }
}
</script>

<!-- A key added, or renamed and replaced: its secret goes in once and never comes out. -->
<template>
  <ModalDialog
    v-model:open="open"
    :title="
      replacing
        ? t('sandboxes.keys.replaceTitle', { name: editing?.name ?? '' })
        : t('sandboxes.keys.addTitle')
    "
    :description="t('sandboxes.keys.dialogDescription')"
    :close-label="t('desktop.close')"
  >
    <form id="sandbox-key" class="grid gap-4" @submit.prevent="save">
      <Alert v-if="error" variant="destructive" data-testid="sandbox-key-error">{{ error }}</Alert>
      <div class="grid gap-2">
        <Label for="sandbox-key-name">{{ t('sandboxes.keys.name') }}</Label>
        <Input
          id="sandbox-key-name"
          v-model="name"
          maxlength="64"
          autocomplete="off"
          :placeholder="t('sandboxes.keys.namePlaceholder')"
          :aria-invalid="name !== '' && !keyNameValid(name)"
        />
      </div>
      <div class="grid gap-2">
        <Label for="sandbox-key-kind">{{ t('sandboxes.keys.kind') }}</Label>
        <NativeSelect id="sandbox-key-kind" v-model="kind" :disabled="replacing">
          <option v-for="option in KEY_KINDS" :key="option" :value="option">
            {{ t(`sandboxes.keys.kinds.${option}`) }}
          </option>
        </NativeSelect>
        <p class="text-xs text-muted-foreground">{{ t(`sandboxes.keys.kindHints.${kind}`) }}</p>
      </div>
      <div class="grid gap-2">
        <Label for="sandbox-key-secret">{{
          replacing ? t('sandboxes.keys.newSecret') : t('sandboxes.keys.secret')
        }}</Label>
        <Input
          id="sandbox-key-secret"
          v-model="secret"
          type="password"
          class="font-mono"
          autocomplete="off"
          spellcheck="false"
          :placeholder="replacing ? t('sandboxes.keys.keepSecret') : undefined"
          :aria-invalid="secret !== '' && !secretValid(secret)"
        />
        <p v-if="secret !== '' && !secretValid(secret)" class="text-xs text-destructive">
          {{ t('sandboxes.keys.invalidSecret') }}
        </p>
        <p v-else class="text-xs text-muted-foreground">{{ t('sandboxes.keys.secretHint') }}</p>
      </div>
    </form>
    <template #footer>
      <Button type="button" variant="secondary" @click="open = false">
        {{ t('desktop.cancel') }}
      </Button>
      <Button type="submit" form="sandbox-key" :disabled="!canSave">
        {{ replacing ? t('sandboxes.keys.save') : t('sandboxes.keys.add') }}
      </Button>
    </template>
  </ModalDialog>
</template>
