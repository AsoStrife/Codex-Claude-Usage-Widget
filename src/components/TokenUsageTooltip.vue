<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import type { TokenUsage } from '../types/usage'
import { PROVIDER_LABEL } from '../types/usage'
import { invoke, listen } from '../lib/tauri'

const props = defineProps<{
  provider?: 'claude' | 'codex'
  label: string
  resetsAt: number
  durationMinutes: number
  updatedAt?: number | null
}>()

const id = useId()
const button = ref<HTMLButtonElement | null>(null)
const popover = ref<HTMLDivElement | null>(null)
const open = ref(false)
const loading = ref(false)
const usage = ref<TokenUsage | null>(null)
const error = ref<string | null>(null)
const position = ref({ left: '8px', top: '8px' })
const numbers = new Intl.NumberFormat()
const providerLabel = computed(() => PROVIDER_LABEL[props.provider ?? 'claude'])
const inputWithoutCache = computed(() => usage.value
  ? Math.max(0, usage.value.inputTokens - usage.value.cacheReadInputTokens)
  : 0)
const percentages = new Intl.NumberFormat(undefined, { style: 'percent', maximumFractionDigits: 1 })
const cacheHitRate = computed(() => usage.value && usage.value.inputTokens > 0
  ? percentages.format(usage.value.cacheReadInputTokens / usage.value.inputTokens)
  : null)

function modelLabel(model: string) {
  const match = /^claude-(opus|sonnet|haiku)-(\d{1,2})-(\d{1,2})(?:-\d{8})?$/.exec(model)
  if (!match) return model
  const family = match[1]!
  return `${family.charAt(0).toUpperCase()}${family.slice(1)} ${match[2]}.${match[3]}`
}
let request = 0
let unlistenShown: (() => void) | undefined
let disposed = false

function positionPopover() {
  if (!open.value || !button.value || !popover.value) return
  const anchor = button.value.getBoundingClientRect()
  const bounds = popover.value.getBoundingClientRect()
  const left = Math.max(8, Math.min(anchor.left - bounds.width - 8, window.innerWidth - bounds.width - 8))
  const above = anchor.top - bounds.height - 8
  const top = above >= 8 ? above : Math.max(8, Math.min(anchor.bottom + 8, window.innerHeight - bounds.height - 8))
  position.value = { left: `${left}px`, top: `${top}px` }
}

async function load() {
  const current = ++request
  usage.value = null
  error.value = null
  loading.value = true
  try {
    const command = props.provider === 'codex' ? 'get_codex_token_usage' : 'get_claude_token_usage'
    const result = await invoke<TokenUsage>(command, {
      resetsAt: props.resetsAt,
      durationMinutes: props.durationMinutes,
    })
    if (current === request) usage.value = result
  } catch (cause) {
    if (current === request) error.value = String(cause)
  } finally {
    if (current === request) {
      loading.value = false
      await nextTick()
      positionPopover()
    }
  }
}

function close() {
  if (open.value) popover.value?.hidePopover()
  open.value = false
  request++
}

async function toggle() {
  if (open.value) {
    close()
    return
  }
  popover.value?.showPopover()
  open.value = true
  const pending = load()
  await nextTick()
  positionPopover()
  await pending
}

function onToggle(event: Event) {
  open.value = (event as ToggleEvent).newState === 'open'
  if (!open.value) request++
}

function onKeydown(event: KeyboardEvent) {
  if (open.value && event.key === 'Escape') {
    // Close the tooltip before App's Escape handler can hide the whole widget.
    event.preventDefault()
    event.stopImmediatePropagation()
    close()
    button.value?.focus()
  }
}

watch(() => [props.provider, props.resetsAt, props.durationMinutes], close)
watch(() => props.updatedAt, () => { if (open.value) void load() })

onMounted(() => {
  document.addEventListener('keydown', onKeydown, true)
  window.addEventListener('resize', positionPopover)
  window.addEventListener('scroll', positionPopover, true)
  void listen('popup://shown', close).then((unlisten) => {
    if (disposed) unlisten()
    else unlistenShown = unlisten
  }).catch(() => {})
})

onBeforeUnmount(() => {
  disposed = true
  close()
  unlistenShown?.()
  document.removeEventListener('keydown', onKeydown, true)
  window.removeEventListener('resize', positionPopover)
  window.removeEventListener('scroll', positionPopover, true)
})
</script>

<template>
  <span class="inline-flex items-center">
    <button
      ref="button"
      type="button"
      :aria-label="`Show ${providerLabel} ${label} token usage`"
      :aria-expanded="open"
      :aria-controls="id"
      :aria-describedby="open ? id : undefined"
      class="inline-flex size-4 shrink-0 items-center justify-center rounded-full border border-ink-faint/60 text-[10px] font-medium leading-none text-ink-dim transition-colors focus-visible:ring-1 focus-visible:outline-none"
      :class="provider === 'codex' ? 'hover:border-codex hover:text-codex focus-visible:ring-codex' : 'hover:border-claude hover:text-claude focus-visible:ring-claude'"
      @click="toggle"
    >?</button>
    <div
      :id="id"
      ref="popover"
      popover="auto"
      role="tooltip"
      :aria-label="`${providerLabel} ${label} tokens`"
      :aria-busy="loading"
      :style="position"
      class="tokens-popover fixed max-h-[calc(100vh-16px)] w-64 max-w-[calc(100vw-16px)] overflow-y-auto rounded-xl border border-hairline p-3 text-left shadow-xl shadow-black/40"
      @toggle="onToggle"
    >
      <p class="mb-2 text-[11px] font-semibold text-ink">{{ label }} tokens</p>
      <p v-if="loading" class="text-[11px] text-ink-dim" role="status">Reading token usage…</p>
      <p v-else-if="error" class="text-[11px] text-ink-dim" role="status">{{ error }}</p>
      <template v-else-if="usage">
        <dl class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1.5 text-[12px]">
          <dt class="font-medium text-ink-dim">Input total</dt>
          <dd class="text-right font-semibold tabular-nums text-ink">{{ numbers.format(usage.inputTokens) }}</dd>
          <dt class="pl-2 text-[11px] text-ink-dim">Uncached</dt>
          <dd class="text-right text-[11px] tabular-nums text-ink-dim">{{ numbers.format(usage.uncachedInputTokens) }}</dd>
          <dt class="pl-2 text-[11px] text-ink-dim">Cache read <span v-if="cacheHitRate" class="text-[10px]">({{ cacheHitRate }})</span></dt>
          <dd class="text-right text-[11px] tabular-nums text-ink-dim">{{ numbers.format(usage.cacheReadInputTokens) }}</dd>
          <dt class="pl-2 text-[11px] text-ink-dim">Cache write</dt>
          <dd class="text-right text-[11px] tabular-nums text-ink-dim">{{ numbers.format(usage.cacheWriteInputTokens) }}</dd>
          <dt class="font-medium text-ink-dim" title="Input total minus cache read, including input written to cache">Input − cache read</dt>
          <dd class="text-right font-semibold tabular-nums text-ink">{{ numbers.format(inputWithoutCache) }}</dd>
        </dl>
        <div class="mt-3 border-t border-hairline pt-2">
          <p class="mb-2 text-[10px] font-medium tracking-wide text-ink-dim uppercase">Output by model</p>
          <dl class="grid grid-cols-[minmax(0,1fr)_auto] gap-x-3 gap-y-1.5 text-[11px]">
            <dt class="font-semibold text-ink">Output total</dt>
            <dd class="text-right font-semibold tabular-nums text-ink">{{ numbers.format(usage.outputTokens) }}</dd>
            <template v-for="model in usage.models" :key="model.model">
              <dt :title="model.model" class="break-words text-ink-dim">{{ modelLabel(model.model) }}</dt>
              <dd class="text-right font-medium tabular-nums text-ink">{{ numbers.format(model.outputTokens) }}</dd>
            </template>
          </dl>
        </div>
      </template>
    </div>
  </span>
</template>

<style scoped>
.tokens-popover {
  margin: 0;
  inset: auto;
  background: var(--color-panel-raised);
  color: var(--color-ink);
}
</style>
