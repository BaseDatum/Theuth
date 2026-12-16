import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, describe, expect, test } from 'vitest'
import { ContextViewBody } from './ContextViewBody'
import type { ContextViewData } from './model'
import { PromptViewBody } from './PromptViewBody'

const LONG_RUNTIME = Array.from({ length: 140 }, (_, i) => `def tool_${i}(arg: str) -> str: ...`).join('\n')

const FIXTURE: ContextViewData = {
  session: 'sess-demo',
  model: 'anthropic/claude-opus-5-5',
  memory_mode: 'log',
  transport: 'anthropic',
  window_tokens: 200_000,
  estimated_tokens: 41_480,
  total_bytes: 107_676,
  cached_tokens: 39_120,
  fresh_tokens: 2_360,
  bytes_per_token: 2.7,
  last_input_tokens: 41_200,
  last_cache_read_tokens: 39_120,
  cache_warm: true,
  live: true,
  raw_system_prompt:
    'You are theuth.\n\nKeep edits minimal.\n\n## Runtime\n' + LONG_RUNTIME,
  blocks: [
    {
      id: 'sys:core.header',
      kind: 'system_section',
      label: 'Persona & environment',
      subtitle: 'core.header',
      section_id: 'core.header',
      tokens: 180,
      bytes: 486,
      window_share: 180 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:00:00Z',
      content: 'You are theuth.\nMachine: workstation (macOS, aarch64)',
      raw: 'You are theuth.\nMachine: workstation (macOS, aarch64)',
      raw_is_json: false,
    },
    {
      id: 'sys:core.standing',
      kind: 'system_section',
      label: 'Standing instructions (prompt.md)',
      subtitle: 'core.standing',
      section_id: 'core.standing',
      tokens: 120,
      bytes: 324,
      window_share: 120 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:00:00Z',
      content: 'Keep edits minimal.',
      raw: 'Keep edits minimal.',
      raw_is_json: false,
    },
    {
      id: 'sys:core.runtime',
      kind: 'system_section',
      label: 'Runtime tools index',
      subtitle: 'core.runtime',
      section_id: 'core.runtime',
      tokens: 24_000,
      bytes: 64_800,
      window_share: 24_000 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:00:00Z',
      content: LONG_RUNTIME,
      raw: LONG_RUNTIME,
      raw_is_json: false,
    },
    {
      id: 'tools:mcp:kubernetes',
      kind: 'tools',
      label: 'Tools · MCP · kubernetes',
      subtitle: '2 tools · mcp:kubernetes',
      group: 'mcp:kubernetes',
      tokens: 4_800,
      bytes: 12_960,
      window_share: 4_800 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      content: '• k8s_pods(namespace) — List pods\n• k8s_logs(pod) — Stream pod logs',
      raw: '[{"name":"k8s_pods"},{"name":"k8s_logs"}]',
      raw_is_json: true,
    },
    {
      id: 'log:1-8:0',
      kind: 'log_marker',
      label: 'Log range · seq 1–8',
      subtitle: '3 turns',
      seq: 1,
      tokens: 420,
      bytes: 1_134,
      window_share: 420 / 200_000,
      cache: 'cached',
      cache_note: 'marker breakpoint',
      entered_at: '2026-12-16T01:12:00Z',
      content: '<log seq="1-8" turns="3">inspected cluster health</log>',
      raw: '<log seq="1-8" turns="3">inspected cluster health</log>',
      raw_is_json: false,
    },
    {
      id: 'ledger:1',
      kind: 'ledger',
      label: 'Ledger snapshot',
      subtitle: 'frozen for generation',
      tokens: 600,
      bytes: 1_620,
      window_share: 600 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:15:00Z',
      content: '<ledger>\nConstraints:\n- Theme tokens only\n</ledger>',
      raw: '<ledger>\nConstraints:\n- Theme tokens only\n</ledger>',
      raw_is_json: false,
    },
    {
      id: 'msg:10:0',
      kind: 'user',
      label: 'User',
      subtitle: 'seq 10',
      seq: 10,
      tokens: 200,
      bytes: 540,
      window_share: 200 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:20:00Z',
      mark: 'pin',
      mark_reason: 'binding owner direction',
      content: 'Build the context view with cards and a Raw switch.',
      raw: 'Build the context view with cards and a Raw switch.',
      raw_is_json: false,
    },
    {
      id: 'msg:10:1',
      kind: 'knowledge',
      label: 'Knowledge hints',
      subtitle: 'seq 10',
      seq: 10,
      tokens: 300,
      bytes: 810,
      window_share: 300 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:20:00Z',
      content: '<knowledge>\n- ui/theme: mineral palette tokens\n</knowledge>',
      raw: '<knowledge>\n- ui/theme: mineral palette tokens\n</knowledge>',
      raw_is_json: false,
    },
    {
      id: 'msg:11:tc:0',
      kind: 'tool_call',
      label: 'Tool call · k8s_pods',
      subtitle: 'call_1 · seq 11',
      seq: 11,
      tokens: 150,
      bytes: 405,
      window_share: 150 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:20:05Z',
      content: '{\n  "namespace": "prod"\n}',
      raw: '{"call_id":"call_1","name":"k8s_pods","arguments":{"namespace":"prod"}}',
      raw_is_json: true,
    },
    {
      id: 'msg:12:tr:0',
      kind: 'tool_result',
      label: 'Tool result · k8s_pods',
      subtitle: 'call_1 · seq 12',
      seq: 12,
      tokens: 8_350,
      bytes: 22_545,
      window_share: 8_350 / 200_000,
      cache: 'cached',
      cache_note: '5m tail breakpoint',
      entered_at: '2026-12-16T01:20:07Z',
      mark: 'trim',
      mark_reason: 'already summarized',
      mark_applied: false,
      content: 'pod/api-1 Running\npod/api-2 Running',
      raw: 'pod/api-1 Running\npod/api-2 Running',
      raw_is_json: false,
    },
    {
      id: 'msg:12:tr:0:img:0',
      kind: 'attachment',
      label: 'Image · dashboard.png',
      subtitle: 'image/png · ~1600 flat tok · seq 12',
      seq: 12,
      tokens: 1_600,
      bytes: 0,
      flat_tokens: 1_600,
      window_share: 1_600 / 200_000,
      cache: 'fresh',
      cache_note: 'new since last call',
      entered_at: '2026-12-16T01:20:07Z',
      content: 'dashboard.png\nMIME: image/png\nToken charge: 1600 flat tokens',
      raw: '{"type":"binary","name":"dashboard.png","content_type":"image/png","flat_tokens":1600}',
      raw_is_json: true,
    },
    {
      id: 'msg:13:asst',
      kind: 'assistant',
      label: 'Assistant',
      subtitle: 'seq 13',
      seq: 13,
      tokens: 680,
      bytes: 1_836,
      window_share: 680 / 200_000,
      cache: 'fresh',
      cache_note: 'new since last call',
      entered_at: '2026-12-16T01:20:14Z',
      content: 'Both production pods are healthy.',
      raw: 'Both production pods are healthy.',
      raw_is_json: false,
    },
    {
      id: 'trailer:session_context',
      kind: 'note',
      label: 'Session context',
      subtitle: 'per-turn trailer',
      tokens: 80,
      bytes: 216,
      window_share: 80 / 200_000,
      cache: 'fresh',
      cache_note: 'uncached trailer',
      content: 'project: theuth',
      raw: '<session_context>\nproject: theuth\n</session_context>',
      raw_is_json: false,
    },
  ],
}

let container: HTMLDivElement | null = null
let root: Root | null = null

function mount(node: React.ReactElement): HTMLDivElement {
  container = document.createElement('div')
  document.body.appendChild(container)
  root = createRoot(container)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  act(() => {
    root!.render(createElement(QueryClientProvider, { client: qc }, node))
  })
  return container
}

afterEach(() => {
  if (root) {
    act(() => root!.unmount())
    root = null
  }
  if (container) {
    container.remove()
    container = null
  }
})

describe('ContextViewBody', () => {
  test('renders window bar and all blocks in request order with badges', () => {
    const el = mount(createElement(ContextViewBody, { session: 'sess-demo', dataOverride: FIXTURE }))

    expect(el.querySelector('[data-context-window-bar]')).not.toBeNull()
    const cards = Array.from(el.querySelectorAll('[data-context-card]'))
    expect(cards).toHaveLength(FIXTURE.blocks.length)
    expect(cards.map((c) => c.getAttribute('data-block-id'))).toEqual(FIXTURE.blocks.map((b) => b.id))

    // Pin and Trim badges render on marked cards.
    expect(el.querySelector('[data-block-id="msg:10:0"] [data-mark-badge="pin"]')).not.toBeNull()
    expect(el.querySelector('[data-block-id="msg:12:tr:0"] [data-mark-badge="trim"]')).not.toBeNull()

    // Cached and Fresh badges render accurately.
    expect(el.querySelector('[data-block-id="sys:core.header"] [data-cache-badge="cached"]')).not.toBeNull()
    expect(el.querySelector('[data-block-id="msg:13:asst"] [data-cache-badge="fresh"]')).not.toBeNull()
  })

  test('per-card Raw switch toggles only that card between formatted and raw JSON/text', () => {
    const el = mount(createElement(ContextViewBody, { session: 'sess-demo', dataOverride: FIXTURE }))

    const toolsCard = el.querySelector('[data-block-id="tools:mcp:kubernetes"]')!
    const userCard = el.querySelector('[data-block-id="msg:10:0"]')!
    expect(toolsCard.getAttribute('data-block-raw')).toBe('false')
    expect(toolsCard.querySelector('[data-card-body="formatted"]')).not.toBeNull()

    const cardSwitch = toolsCard.querySelector('[data-card-raw-switch]') as HTMLButtonElement
    act(() => {
      cardSwitch.click()
    })

    expect(toolsCard.getAttribute('data-block-raw')).toBe('true')
    expect(toolsCard.querySelector('[data-card-body="raw"]')?.textContent).toContain('"k8s_pods"')
    // Sibling card remains formatted.
    expect(userCard.getAttribute('data-block-raw')).toBe('false')
  })

  test('global Raw switch toggles entire view to exact JSON and back to cards', () => {
    const el = mount(createElement(ContextViewBody, { session: 'sess-demo', dataOverride: FIXTURE }))

    expect(el.querySelector('[data-context-card-list]')).not.toBeNull()
    expect(el.querySelector('[data-global-raw-output]')).toBeNull()

    const globalSwitch = el.querySelector('[data-global-raw-switch]') as HTMLButtonElement
    act(() => {
      globalSwitch.click()
    })

    expect(el.querySelector('[data-context-card-list]')).toBeNull()
    const rawPre = el.querySelector('[data-global-raw-output]')
    expect(rawPre).not.toBeNull()
    const parsed = JSON.parse(rawPre!.textContent || '{}')
    expect(parsed.estimated_tokens).toBe(41_480)
    expect(parsed.blocks).toHaveLength(FIXTURE.blocks.length)

    // Toggle back to cards.
    act(() => {
      globalSwitch.click()
    })
    expect(el.querySelector('[data-context-card-list]')).not.toBeNull()
  })

  test('long block starts collapsed and paginates when expanded', () => {
    const el = mount(createElement(ContextViewBody, { session: 'sess-demo', dataOverride: FIXTURE }))
    const rtCard = el.querySelector('[data-block-id="sys:core.runtime"]')!

    // Starts collapsed with expand button and no pager yet.
    expect(rtCard.querySelector('[data-card-pager]')).toBeNull()
    const expandBtn = rtCard.querySelector('[data-card-expand-btn]') as HTMLButtonElement
    expect(expandBtn.textContent).toContain('Show full content')

    act(() => {
      expandBtn.click()
    })

    const pager = rtCard.querySelector('[data-card-pager]')
    expect(pager).not.toBeNull()
    expect(pager!.textContent).toContain('Page 1 /')

    const nextBtn = pager!.querySelector('button[aria-label="Next page"]') as HTMLButtonElement
    act(() => {
      nextBtn.click()
    })
    expect(pager!.textContent).toContain('Page 2 /')
  })

  test('filter chips restrict visible block cards by group', () => {
    const el = mount(createElement(ContextViewBody, { session: 'sess-demo', dataOverride: FIXTURE }))

    const memoryChip = el.querySelector('[data-filter-chip="memory"]') as HTMLButtonElement
    act(() => {
      memoryChip.click()
    })
    const ids = Array.from(el.querySelectorAll('[data-context-card]')).map((c) =>
      c.getAttribute('data-block-id'),
    )
    expect(ids).toEqual(['log:1-8:0', 'ledger:1', 'msg:10:1'])
  })
})

describe('PromptViewBody', () => {
  test('renders one card per system prompt section and toggles global Raw switch', () => {
    const el = mount(createElement(PromptViewBody, { session: 'sess-demo', dataOverride: FIXTURE }))

    const cards = Array.from(el.querySelectorAll('[data-context-card]'))
    expect(cards.map((c) => c.getAttribute('data-block-id'))).toEqual([
      'sys:core.header',
      'sys:core.standing',
      'sys:core.runtime',
    ])

    // Section-specific chips are displayed.
    const chips = cards.map((c) => c.querySelector('[data-kind-chip]')?.textContent)
    expect(chips).toEqual(['Core', 'prompt.md', 'Runtime'])

    // Global Raw switch displays exact raw_system_prompt.
    const globalSwitch = el.querySelector('[data-global-raw-switch]') as HTMLButtonElement
    act(() => {
      globalSwitch.click()
    })
    const rawPre = el.querySelector('[data-global-raw-output]')
    expect(rawPre).not.toBeNull()
    expect(rawPre!.textContent).toBe(FIXTURE.raw_system_prompt)
  })
})
