<script setup lang="ts">
import { ChevronRight, List, Search } from 'lucide-vue-next'
import { computed, type HTMLAttributes, nextTick, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'

import { matchesWords } from '@/shared/lib/search'
import { cn } from '@/shared/lib/utils'
import { Input } from '@/shared/ui/input'

import type { NavGroup } from '.'
import { useFolding } from './folding'

const props = defineProps<{
  /** Navigation; without it the page fills the window. */
  groups?: NavGroup[]
  /**
   * A field above the navigation, with this as its prompt: what is typed
   * narrows the items to those it finds by name, group or keywords.
   */
  search?: string
  /**
   * The groups with a label fold, for a navigation of many pages; which are
   * open is kept in the browser under this name. In a narrow window's row
   * nothing folds.
   */
  foldable?: string
  /** No padding around the page: for tables and lists edge to edge. */
  flush?: boolean
  panelClass?: HTMLAttributes['class']
}>()
const section = defineModel<string>('section', { default: '' })
/**
 * An item was clicked, also the one shown as current: an app that shows a
 * page under an item (a plugin under Plugins) leads back by it.
 */
const emit = defineEmits<{ select: [id: string] }>()

const { t } = useI18n()

function choose(id: string): void {
  section.value = id
  emit('select', id)
}

const items = computed(() => (props.groups ?? []).flatMap((group) => group.items))

const query = ref('')
/** The navigation as the search leaves it; the page shown stays as it is. */
const shown = computed(() => {
  const groups = props.groups ?? []
  if (!query.value.trim()) return groups
  return groups
    .map((group) => ({
      ...group,
      items: group.items.filter((item) =>
        matchesWords(`${item.label} ${group.label ?? ''} ${item.keywords ?? ''}`, query.value),
      ),
    }))
    .filter((group) => group.items.length)
})

const folding = useFolding(
  props.foldable,
  () => props.groups?.find((group) => group.items.some((item) => item.id === section.value))?.id,
)
/** What a search found shows wherever it is. */
const isOpen = (group: NavGroup) =>
  !group.label || Boolean(query.value.trim()) || folding.isOpen(group.id)

function openFirst(): void {
  const first = shown.value[0]?.items[0]
  if (first) choose(first.id)
}

/**
 * From this many pages on, the row of a narrow window has them all in a
 * list as well: a phone shows three or four of a row at a time.
 */
const LIST_FROM = 6

const nav = ref<HTMLElement | null>(null)
/** The list's button: it stays at the row's start, over what scrolls. */
const list = ref<HTMLElement | null>(null)
/** The current page's item, brought into what the navigation shows of itself. */
function reveal(): void {
  const current = nav.value?.querySelector<HTMLElement>('[aria-current="page"]')
  if (!nav.value || !current) return
  const bar = nav.value.getBoundingClientRect()
  const item = current.getBoundingClientRect()
  // No width in a wide window, where the list is not shown.
  const covered = list.value?.getBoundingClientRect().width ?? 0
  if (item.left < bar.left + covered || item.right > bar.right)
    nav.value.scrollLeft += item.left - bar.left - (bar.width - item.width) / 2
  if (item.top < bar.top || item.bottom > bar.bottom)
    nav.value.scrollTop += item.top - bar.top - (bar.height - item.height) / 2
}
onMounted(reveal)
watch(section, () => nextTick(reveal))
</script>

<!--
  The inside of a window. Apps with pages get a navigation: a column on the
  left in wide windows, a scrollable row on top in narrow ones. One with many
  pages can have it searched, and its groups folded.
-->
<template>
  <div class="@container/app h-full">
    <div class="flex h-full flex-col @2xl/app:flex-row">
      <nav
        v-if="groups?.length"
        ref="nav"
        :aria-label="items.find((item) => item.id === section)?.label"
        class="flex shrink-0 gap-1 overflow-x-auto border-b bg-muted/40 p-2 @2xl/app:w-60 @2xl/app:flex-col @2xl/app:overflow-x-visible @2xl/app:overflow-y-auto @2xl/app:border-r @2xl/app:border-b-0"
      >
        <!-- The browser's own list over the button: a phone shows it as its picker. -->
        <div
          v-if="items.length >= LIST_FROM"
          ref="list"
          class="sticky -left-2 z-10 -my-2 -ml-2 flex shrink-0 bg-background @2xl/app:hidden"
        >
          <!-- The row's own colour again, so that what scrolls goes under it unseen. -->
          <label
            class="relative m-2 mr-1 grid size-8 place-items-center rounded-md border bg-background text-muted-foreground shadow-xs focus-within:ring-2 focus-within:ring-ring"
          >
            <List class="size-4" aria-hidden="true" />
            <select
              :value="section"
              :aria-label="t('common.allPages')"
              class="absolute inset-0 size-full opacity-0"
              data-testid="all-pages"
              @change="choose(($event.target as HTMLSelectElement).value)"
            >
              <template v-for="group in groups" :key="group.id">
                <optgroup v-if="group.label" :label="group.label">
                  <option v-for="item in group.items" :key="item.id" :value="item.id">
                    {{ item.label }}
                  </option>
                </optgroup>
                <template v-else>
                  <option v-for="item in group.items" :key="item.id" :value="item.id">
                    {{ item.label }}
                  </option>
                </template>
              </template>
            </select>
          </label>
          <span class="pointer-events-none absolute inset-0 -z-10 bg-muted/40" aria-hidden="true" />
        </div>
        <slot name="sidebar-top" />
        <div v-if="search" class="relative w-40 shrink-0 @2xl/app:mb-1 @2xl/app:w-auto">
          <Search
            class="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground"
          />
          <Input
            v-model="query"
            type="search"
            class="h-8 rounded-full border-transparent bg-foreground/[0.06] pl-8"
            :placeholder="search"
            :aria-label="search"
            @keydown.enter="openFirst"
            @keydown.escape="query = ''"
          />
        </div>
        <p
          v-if="search && !shown.length"
          class="shrink-0 self-center px-2.5 text-sm text-muted-foreground @2xl/app:self-auto @2xl/app:py-1"
        >
          {{ t('common.noMatch') }}
        </p>
        <div
          v-for="group in shown"
          :key="group.id"
          class="flex shrink-0 gap-1 @2xl/app:flex-col @2xl/app:gap-0.5"
          :class="foldable ? '@2xl/app:not-first:mt-1' : '@2xl/app:not-first:mt-2'"
        >
          <button
            v-if="group.label && foldable"
            type="button"
            class="hidden w-full items-center gap-1.5 rounded-md px-2 py-1 text-left text-sm font-medium outline-none hover:bg-foreground/5 focus-visible:ring-2 focus-visible:ring-ring @2xl/app:flex"
            :aria-expanded="isOpen(group)"
            :data-testid="`group-${group.id}`"
            @click="folding.toggle(group.id)"
          >
            <ChevronRight
              class="size-3.5 shrink-0 text-muted-foreground transition-transform"
              :class="isOpen(group) && 'rotate-90'"
            />
            <span class="min-w-0 flex-1">{{ group.label }}</span>
            <span
              v-if="!isOpen(group) && group.items.some((item) => item.alert)"
              class="size-1.5 shrink-0 rounded-full bg-destructive"
              aria-hidden="true"
            />
          </button>
          <div
            v-else-if="group.label"
            class="hidden px-2.5 pb-0.5 text-xs font-medium text-muted-foreground @2xl/app:block"
          >
            {{ group.label }}
          </div>
          <button
            v-for="item in group.items"
            :key="item.id"
            type="button"
            :aria-current="section === item.id ? 'page' : undefined"
            :class="
              cn(
                'flex shrink-0 items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-sm whitespace-nowrap outline-none hover:bg-foreground/5 focus-visible:ring-2 focus-visible:ring-ring @2xl/app:items-start @2xl/app:py-1 @2xl/app:whitespace-normal',
                foldable && group.label && '@2xl/app:ml-3',
                !isOpen(group) && '@2xl/app:hidden',
                section === item.id && 'bg-primary/10 font-medium text-primary hover:bg-primary/15',
              )
            "
            @click="choose(item.id)"
          >
            <component :is="item.icon" v-if="item.icon" class="mt-0.5 size-4 shrink-0" />
            <span class="min-w-0 flex-1">{{ item.label }}</span>
            <span
              v-if="item.alert"
              class="mt-1.5 size-1.5 shrink-0 rounded-full bg-destructive"
              aria-hidden="true"
            />
            <span
              v-if="item.count !== undefined"
              class="mt-px rounded-full bg-foreground/[0.07] px-1.5 text-xs leading-4 text-muted-foreground tabular-nums"
            >
              {{ item.count }}
            </span>
          </button>
        </div>
        <div class="hidden @2xl/app:mt-auto @2xl/app:block">
          <slot name="sidebar-bottom" />
        </div>
      </nav>
      <div class="flex min-h-0 min-w-0 flex-1 flex-col">
        <slot name="tabs" />
        <div
          :class="
            cn(
              '@container min-h-0 flex-1 overflow-auto',
              // The padding as a variable: a page footer reaches over it.
              !flush &&
                'p-(--frame-padding) [--frame-padding:--spacing(4)] @3xl:[--frame-padding:--spacing(6)]',
              panelClass,
            )
          "
        >
          <slot />
        </div>
      </div>
    </div>
  </div>
</template>
