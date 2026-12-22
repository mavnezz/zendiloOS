<script setup lang="ts">
import { Check, ChevronDown, FolderOpen, Info, KeyRound } from 'lucide-vue-next'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import type { Sandbox } from '@/shared/api/types'
import { cn } from '@/shared/lib/utils'
import { Alert } from '@/shared/ui/alert'
import { Button } from '@/shared/ui/button'
import { FolderPicker } from '@/shared/ui/folder-picker'
import { Input } from '@/shared/ui/input'
import { Label } from '@/shared/ui/label'
import { NativeSelect } from '@/shared/ui/native-select'
import { Switch } from '@/shared/ui/switch'

import { useAccountNames, useSandboxKeys } from '../api'
import {
  AGENTS,
  FOLDED_PROBLEMS,
  FOLDER_MODES,
  MAX_RUN_AT_START,
  MEMORY_STEP_GIB,
  MIN_HOME_GIB,
  MIN_SYSTEM_GIB,
  PROVIDERS,
  keysFor,
  leavesShare,
  type FormProblem,
  type SandboxForm,
} from '../lib/sandboxes'
import AgentIcon from './AgentIcon.vue'

/**
 * A sandbox's settings as a form, to make one or change it. `found`: what
 * breaks a rule; `most`: what the machine allows; `before`: the sandbox
 * changed, whose disks only grow; `fixed`: it runs, so its resources and
 * folder stay; `folded`: the resources behind "More settings".
 */
const props = defineProps<{
  found: FormProblem[]
  most: { vcpus: number; memoryGib: number }
  before?: Sandbox
  fixed?: boolean
  folded?: boolean
  prefix: string
}>()
const form = defineModel<SandboxForm>('form', { required: true })

const CARD =
  'relative rounded-lg border transition-colors has-[:focus-visible]:ring-[3px] has-[:focus-visible]:ring-ring/50'
const CHOSEN = 'border-primary bg-primary/5 dark:bg-primary/10'

const { t } = useI18n()
const { data: accounts, isError: noAccounts } = useAccountNames()
const { data: keys } = useSandboxKeys()

/** The form's key of `provider`, as the select holds it: '' for none. */
function keyOf(provider: 'anthropic' | 'openai'): string {
  const id = provider === 'anthropic' ? form.value.anthropicKey : form.value.openaiKey
  return id === null ? '' : String(id)
}

function chooseKey(provider: 'anthropic' | 'openai', value: string): void {
  const id = value === '' ? null : Number(value)
  if (provider === 'anthropic') form.value.anthropicKey = id
  else form.value.openaiKey = id
}
const browsing = ref(false)
const unfolded = ref(false)
const showResources = computed(() => !props.folded || unfolded.value)
// A problem in there has to be seen.
watch(
  () => props.found.some((problem) => FOLDED_PROBLEMS.includes(problem)),
  (hidden) => hidden && (unfolded.value = true),
  { immediate: true },
)

const has = (problem: FormProblem) => props.found.includes(problem)
const id = (name: string) => `${props.prefix}-${name}`

/** The accounts to choose from, with the one it works for though it was not listed. */
const accountChoices = computed(() => {
  const names = accounts.value ?? []
  const current = form.value.account.trim()
  return current && !names.includes(current) ? [current, ...names] : names
})

/** Numbers typed into a field: what can be read of them. */
function number(value: string | number): number {
  return typeof value === 'number' ? value : Number(value.trim() === '' ? NaN : value)
}

const memoryMax = computed(() =>
  Number.isFinite(props.most.memoryGib) ? props.most.memoryGib : undefined,
)
const leastSystem = computed(() =>
  Math.max(MIN_SYSTEM_GIB, props.before?.resources.system_gib ?? 0),
)
const leastHome = computed(() => Math.max(MIN_HOME_GIB, props.before?.resources.home_gib ?? 0))
</script>

<!-- A sandbox's name, agent, keys, folder, account, resources, command run at start and start with the NAS. -->
<template>
  <div class="grid gap-6">
    <Alert v-if="fixed" :data-testid="id('running')">
      <Info />
      {{ t('sandboxes.form.running') }}
    </Alert>
    <div class="grid max-w-md gap-2">
      <Label :for="id('name')">{{ t('sandboxes.form.name') }}</Label>
      <Input
        :id="id('name')"
        v-model="form.name"
        maxlength="63"
        autocomplete="off"
        spellcheck="false"
        :placeholder="t('sandboxes.form.namePlaceholder')"
        :aria-invalid="form.name !== '' && (has('name') || has('nameTaken'))"
      />
      <p v-if="form.name !== '' && has('name')" class="text-xs text-destructive">
        {{ t('sandboxes.form.invalid.name') }}
      </p>
      <p v-else-if="has('nameTaken')" class="text-xs text-destructive">
        {{ t('sandboxes.form.invalid.nameTaken') }}
      </p>
      <p v-else class="text-xs text-muted-foreground">{{ t('sandboxes.form.nameHint') }}</p>
    </div>

    <fieldset class="grid gap-2">
      <legend class="mb-2 text-sm font-medium">{{ t('sandboxes.form.agent') }}</legend>
      <div role="radiogroup" class="grid gap-2 sm:grid-cols-2 @3xl:grid-cols-4">
        <label
          v-for="agent in AGENTS"
          :key="agent"
          :data-agent="agent"
          :class="
            cn(
              CARD,
              'grid cursor-pointer gap-1 p-3 text-sm',
              form.agent === agent ? CHOSEN : 'hover:bg-accent/60',
            )
          "
        >
          <input
            v-model="form.agent"
            type="radio"
            :name="id('agent')"
            class="sr-only"
            :value="agent"
          />
          <span
            v-if="form.agent === agent"
            class="absolute -top-px -left-px grid size-4 place-items-center rounded-tl-lg rounded-br-md bg-primary text-primary-foreground"
            aria-hidden="true"
          >
            <Check class="size-3" :stroke-width="3" />
          </span>
          <span class="flex items-center gap-2 font-semibold">
            <AgentIcon :agent="agent" class="size-4 text-muted-foreground" />
            {{ t(`sandboxes.agents.${agent}`) }}
          </span>
          <span class="text-xs text-muted-foreground">{{
            t(`sandboxes.form.agentHints.${agent}`)
          }}</span>
        </label>
      </div>
    </fieldset>

    <fieldset class="grid gap-3" :data-testid="id('keys')">
      <legend class="mb-1 flex items-center gap-2 text-sm font-medium">
        <KeyRound class="size-4 text-muted-foreground" />
        {{ t('sandboxes.form.keys') }}
      </legend>
      <div class="grid gap-4 sm:grid-cols-2">
        <div v-for="provider in PROVIDERS" :key="provider" class="grid content-start gap-2">
          <Label :for="id(`key-${provider}`)">{{ t(`sandboxes.providers.${provider}`) }}</Label>
          <NativeSelect
            :id="id(`key-${provider}`)"
            :model-value="keyOf(provider)"
            @update:model-value="(value) => chooseKey(provider, String(value ?? ''))"
          >
            <option value="">{{ t('sandboxes.form.noKey') }}</option>
            <option v-for="key in keysFor(provider, keys)" :key="key.id" :value="String(key.id)">
              {{ key.name }} · {{ t(`sandboxes.keys.kinds.${key.kind}`) }}
            </option>
          </NativeSelect>
        </div>
      </div>
      <p class="text-xs text-muted-foreground">{{ t('sandboxes.form.keysHint') }}</p>
    </fieldset>

    <fieldset class="grid gap-2" :disabled="fixed">
      <legend class="mb-1 text-sm font-medium">{{ t('sandboxes.form.folder') }}</legend>
      <div role="radiogroup" class="flex flex-wrap gap-x-4 gap-y-1 text-sm">
        <label
          v-for="mode in FOLDER_MODES"
          :key="mode"
          class="flex items-center gap-2"
          :class="fixed && 'opacity-60'"
        >
          <input
            v-model="form.mode"
            type="radio"
            :name="id('mode')"
            :value="mode"
            class="accent-primary"
          />
          {{ t(`sandboxes.form.modes.${mode}`) }}
        </label>
      </div>
      <template v-if="form.mode !== 'none'">
        <div class="flex min-w-0 gap-2">
          <Input
            :id="id('folder')"
            v-model="form.folder"
            class="min-w-0 flex-1 font-mono"
            autocomplete="off"
            spellcheck="false"
            :placeholder="t('sandboxes.form.folderPlaceholder')"
            :aria-label="t('sandboxes.form.folder')"
            :aria-invalid="form.folder.trim() !== '' && has('folder')"
            :disabled="fixed"
          />
          <Button
            type="button"
            variant="outline"
            class="shrink-0"
            :disabled="fixed"
            @click="browsing = true"
          >
            <FolderOpen />
            {{ t('sandboxes.form.browse') }}
          </Button>
        </div>
        <p
          :class="
            form.folder.trim() !== '' && has('folder')
              ? 'text-xs text-destructive'
              : 'text-xs text-muted-foreground'
          "
        >
          {{
            form.folder.trim() !== '' && has('folder')
              ? t('sandboxes.form.invalid.folder')
              : t(`sandboxes.form.modeHints.${form.mode}`)
          }}
        </p>
        <p class="text-xs text-muted-foreground">{{ t('sandboxes.form.folderSpeed') }}</p>
      </template>
      <p v-else class="text-xs text-muted-foreground">{{ t('sandboxes.form.modeHints.none') }}</p>
      <p v-if="leavesShare(form, before)" class="text-xs" data-testid="sandbox-folder-moved">
        {{ t('sandboxes.form.folderMoved') }}
      </p>
    </fieldset>

    <div class="grid max-w-md gap-2">
      <Label :for="id('account')">{{ t('sandboxes.form.account') }}</Label>
      <Input
        v-if="noAccounts"
        :id="id('account')"
        v-model="form.account"
        class="font-mono"
        autocomplete="off"
        spellcheck="false"
        :placeholder="before ? undefined : t('sandboxes.form.accountMine')"
        :aria-invalid="has('account')"
      />
      <NativeSelect v-else :id="id('account')" v-model="form.account">
        <option v-if="!before" value="">{{ t('sandboxes.form.accountMine') }}</option>
        <option v-for="name in accountChoices" :key="name" :value="name">{{ name }}</option>
      </NativeSelect>
      <p v-if="has('account')" class="text-xs text-destructive">
        {{ t('sandboxes.form.invalid.account') }}
      </p>
      <p v-else class="text-xs text-muted-foreground">{{ t('sandboxes.form.accountHint') }}</p>
    </div>

    <button
      v-if="folded"
      type="button"
      class="flex items-center gap-1.5 justify-self-start text-sm font-medium text-muted-foreground outline-none hover:text-foreground focus-visible:text-foreground"
      :aria-expanded="unfolded"
      :aria-controls="id('resources')"
      @click="unfolded = !unfolded"
    >
      <ChevronDown :class="cn('size-4 transition-transform', unfolded && 'rotate-180')" />
      {{ t('sandboxes.form.more') }}
    </button>
    <section v-show="showResources" :id="id('resources')" class="grid gap-4">
      <div class="grid gap-4 sm:grid-cols-2">
        <div class="grid content-start gap-2">
          <Label :for="id('vcpus')">{{ t('sandboxes.form.vcpus') }}</Label>
          <Input
            :id="id('vcpus')"
            :model-value="form.vcpus"
            type="number"
            min="1"
            :max="most.vcpus"
            :disabled="fixed"
            :aria-invalid="has('vcpus')"
            @update:model-value="(value) => (form.vcpus = number(value))"
          />
          <p v-if="has('vcpus')" class="text-xs text-destructive">
            {{ t('sandboxes.form.invalid.vcpus', { max: most.vcpus }) }}
          </p>
        </div>
        <div class="grid content-start gap-2">
          <Label :for="id('memory')">{{ t('sandboxes.form.memory') }}</Label>
          <Input
            :id="id('memory')"
            :model-value="form.memoryGib"
            type="number"
            min="1"
            :max="memoryMax"
            :step="MEMORY_STEP_GIB"
            :disabled="fixed"
            :aria-invalid="has('memory')"
            @update:model-value="(value) => (form.memoryGib = number(value))"
          />
          <p v-if="has('memory')" class="text-xs text-destructive">
            {{ t('sandboxes.form.invalid.memory') }}
          </p>
        </div>
        <div class="grid content-start gap-2">
          <Label :for="id('system')">{{ t('sandboxes.form.system') }}</Label>
          <Input
            :id="id('system')"
            :model-value="form.systemGib"
            type="number"
            :min="leastSystem"
            :disabled="fixed"
            :aria-invalid="has('system')"
            @update:model-value="(value) => (form.systemGib = number(value))"
          />
          <p :class="has('system') ? 'text-xs text-destructive' : 'text-xs text-muted-foreground'">
            {{
              has('system')
                ? t('sandboxes.form.invalid.disk', { min: leastSystem })
                : t('sandboxes.form.systemHint')
            }}
          </p>
        </div>
        <div class="grid content-start gap-2">
          <Label :for="id('home')">{{ t('sandboxes.form.home') }}</Label>
          <Input
            :id="id('home')"
            :model-value="form.homeGib"
            type="number"
            :min="leastHome"
            :disabled="fixed"
            :aria-invalid="has('home')"
            @update:model-value="(value) => (form.homeGib = number(value))"
          />
          <p :class="has('home') ? 'text-xs text-destructive' : 'text-xs text-muted-foreground'">
            {{
              has('home')
                ? t('sandboxes.form.invalid.disk', { min: leastHome })
                : t('sandboxes.form.homeHint')
            }}
          </p>
        </div>
      </div>
      <p class="text-xs text-muted-foreground">{{ t('sandboxes.form.disksHint') }}</p>
      <div class="flex items-center gap-3">
        <Switch :id="id('autostart')" v-model="form.autostart" />
        <Label :for="id('autostart')" class="font-normal">{{
          t('sandboxes.form.autostart')
        }}</Label>
      </div>
      <div class="grid gap-2">
        <Label :for="id('run-at-start')">{{ t('sandboxes.form.runAtStart') }}</Label>
        <Input
          :id="id('run-at-start')"
          v-model="form.runAtStart"
          class="font-mono"
          autocomplete="off"
          spellcheck="false"
          :maxlength="MAX_RUN_AT_START"
          :placeholder="t('sandboxes.form.runAtStartPlaceholder')"
          :aria-invalid="has('runAtStart')"
        />
        <p
          :class="has('runAtStart') ? 'text-xs text-destructive' : 'text-xs text-muted-foreground'"
        >
          {{
            has('runAtStart')
              ? t('sandboxes.form.invalid.runAtStart')
              : t('sandboxes.form.runAtStartHint')
          }}
        </p>
      </div>
    </section>

    <FolderPicker
      v-model:open="browsing"
      :value="form.folder"
      :writable="form.mode === 'read_write'"
      @pick="form.folder = $event"
    />
  </div>
</template>
