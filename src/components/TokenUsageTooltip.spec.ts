import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import TokenUsageTooltip from './TokenUsageTooltip.vue'
import ProviderCard from './ProviderCard.vue'
import { invoke } from '../lib/tauri'
import { emptyQuota, type TokenUsage } from '../types/usage'

vi.mock('../lib/tauri', () => ({ invoke: vi.fn(), listen: vi.fn(async () => vi.fn()) }))

const wrappers: VueWrapper[] = []
const sampleUsage: TokenUsage = {
  inputTokens: 44179789,
  outputTokens: 212982,
  uncachedInputTokens: 340,
  cacheReadInputTokens: 43592781,
  cacheWriteInputTokens: 586668,
  models: [
    { model: 'claude-opus-5-5', outputTokens: 157027 },
    { model: 'claude-haiku-5-5', outputTokens: 55955 },
  ],
}
const showDescriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'showPopover')
const hideDescriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'hidePopover')

function emitToggle(element: HTMLElement, newState: string) {
  const event = new Event('toggle')
  Object.assign(event, { newState })
  element.dispatchEvent(event)
}

beforeAll(() => {
  // happy-dom does not implement the browser's top-layer popover lifecycle.
  Object.defineProperty(HTMLElement.prototype, 'showPopover', {
    configurable: true, value(this: HTMLElement) { emitToggle(this, 'open') },
  })
  Object.defineProperty(HTMLElement.prototype, 'hidePopover', {
    configurable: true, value(this: HTMLElement) { emitToggle(this, 'closed') },
  })
})

afterAll(() => {
  if (showDescriptor) Object.defineProperty(HTMLElement.prototype, 'showPopover', showDescriptor)
  else Reflect.deleteProperty(HTMLElement.prototype, 'showPopover')
  if (hideDescriptor) Object.defineProperty(HTMLElement.prototype, 'hidePopover', hideDescriptor)
  else Reflect.deleteProperty(HTMLElement.prototype, 'hidePopover')
})

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(invoke).mockResolvedValue(sampleUsage)
})

afterEach(() => { for (const wrapper of wrappers.splice(0)) wrapper.unmount() })

function render() {
  const wrapper = mount(TokenUsageTooltip, {
    props: { label: '5h', resetsAt: 1795717200, durationMinutes: 300, updatedAt: 1795702947 },
    attachTo: document.body,
  })
  wrappers.push(wrapper)
  return wrapper
}

describe('Claude token tooltip', () => {
  it('reads the selected window and displays cache categories and output by model', async () => {
    const wrapper = render()
    expect(invoke).not.toHaveBeenCalled()
    await wrapper.get('button').trigger('click')
    await flushPromises()
    expect(invoke).toHaveBeenCalledWith('get_claude_token_usage', { resetsAt: 1795717200, durationMinutes: 300 })
    expect(wrapper.get('button').attributes('aria-expanded')).toBe('true')
    expect(wrapper.get('dl').findAll('dt').map((field) => field.text().split(' (')[0])).toEqual([
      'Input total', 'Uncached', 'Cache read', 'Cache write', 'Input − cache read',
    ])
    expect(wrapper.get('dl').findAll('dd').map((field) => field.text())).toEqual([
      44179789, 340, 43592781, 586668, 587008,
    ].map((value) => new Intl.NumberFormat().format(value)))
    expect(wrapper.text()).toContain('Opus 5.5')
    expect(wrapper.text()).toContain('Haiku 5.5')
  })

  it('shows a pending state and a useful unavailable message instead of zero on failure', async () => {
    let reject!: (cause: unknown) => void
    vi.mocked(invoke).mockImplementation(() => new Promise((_, fail) => { reject = fail }))
    const wrapper = render()
    await wrapper.get('button').trigger('click')
    expect(wrapper.text()).toContain('Reading token usage')
    reject('No local Claude Code history found.')
    await flushPromises()
    expect(wrapper.text()).toContain('No local Claude Code history found.')
    expect(wrapper.find('dl').exists()).toBe(false)
  })

  it('closes with a second click or Escape and prevents Escape from reaching the widget', async () => {
    const wrapper = render()
    await wrapper.get('button').trigger('click')
    await wrapper.get('button').trigger('click')
    expect(wrapper.get('button').attributes('aria-expanded')).toBe('false')
    await wrapper.get('button').trigger('click')
    const bubble = vi.fn()
    window.addEventListener('keydown', bubble)
    try {
      const event = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })
      wrapper.get('button').element.dispatchEvent(event)
      await flushPromises()
      expect(wrapper.get('button').attributes('aria-expanded')).toBe('false')
      expect(bubble).not.toHaveBeenCalled()
    } finally { window.removeEventListener('keydown', bubble) }
  })

  it('closes on native outside dismissal and refreshes counts on the next open', async () => {
    const wrapper = render()
    await wrapper.get('button').trigger('click')
    await flushPromises()
    emitToggle(wrapper.get('[popover]').element as HTMLElement, 'closed')
    await flushPromises()
    expect(wrapper.get('button').attributes('aria-expanded')).toBe('false')
    await wrapper.get('button').trigger('click')
    await flushPromises()
    expect(invoke).toHaveBeenCalledTimes(2)
  })

  it('ignores a late response after the quota window changes', async () => {
    let resolve!: (value: TokenUsage) => void
    vi.mocked(invoke).mockImplementation(() => new Promise((done) => { resolve = done as typeof resolve }))
    const wrapper = render()
    await wrapper.get('button').trigger('click')
    await wrapper.setProps({ resetsAt: 1795735200 })
    expect(wrapper.get('button').attributes('aria-expanded')).toBe('false')
    resolve({ ...sampleUsage, inputTokens: 100, outputTokens: 10 })
    await flushPromises()
    expect(wrapper.find('dl').exists()).toBe(false)
  })

  it('offers the icons for Claude and Codex windows with known, unexpired boundaries', async () => {
    const window = { usedPercentage: 29, remainingPercentage: 71, resetsAt: 1795717200, durationMinutes: 300 }
    const quota = { ...emptyQuota('claude'), status: 'ready' as const, fiveHour: window,
      weekly: { ...window, resetsAt: 1795910400, durationMinutes: 10080 } }
    const card = mount(ProviderCard, { props: { quota, now: 1795702947 } })
    wrappers.push(card)
    expect(card.findAllComponents(TokenUsageTooltip)).toHaveLength(2)
    await card.setProps({ quota: { ...quota, provider: 'codex' } })
    expect(card.findAllComponents(TokenUsageTooltip)).toHaveLength(2)
    await card.setProps({ quota: { ...quota, weekly: null, fiveHour: { ...window, resetsAt: null } } })
    expect(card.findAllComponents(TokenUsageTooltip)).toHaveLength(0)
  })
})
