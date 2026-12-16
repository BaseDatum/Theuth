import { describe, expect, test } from 'vitest'
import {
  buildWindowSegments,
  chipStyle,
  type ContextBlock,
  type ContextBlockKind,
  type ContextViewData,
  filterBlocks,
  formatBytes,
  formatEnteredAt,
  formatGlobalRawContext,
  formatShare,
  formatTokens,
  isCollapsible,
  KIND_STYLE,
  paginateText,
  parseRawPromptToBlocks,
  previewText,
  promptSectionChip,
} from './model'

function block(over: Partial<ContextBlock> & { id: string; kind: ContextBlockKind }): ContextBlock {
  return {
    label: over.id,
    tokens: 100,
    bytes: 270,
    window_share: 100 / 200_000,
    cache: 'cached',
    content: 'sample content',
    raw: 'sample content',
    ...over,
  }
}

describe('context-view model', () => {
  test('every ContextBlockKind maps to a CSS variable token and valid chipStyle', () => {
    const kinds: ContextBlockKind[] = [
      'system_section',
      'tools',
      'summary',
      'memory_view',
      'log_marker',
      'ledger',
      'knowledge',
      'user',
      'assistant',
      'tool_call',
      'tool_result',
      'attachment',
      'note',
    ]
    for (const k of kinds) {
      const style = KIND_STYLE[k]
      expect(style.token).toMatch(/^--[a-z0-9-]+$/)
      const css = chipStyle(style.token)
      expect(css.color).toBe(`var(${style.token})`)
      expect(css.backgroundColor).toContain(`var(${style.token})`)
      expect(css.borderColor).toContain(`var(${style.token})`)
    }
  })

  test('promptSectionChip classifies core, prompt.md, skills, plugins, runtime, memory, and guidance', () => {
    expect(promptSectionChip('core.header').label).toBe('Core')
    expect(promptSectionChip('core.standing').label).toBe('prompt.md')
    expect(promptSectionChip('skills.index').label).toBe('Skills')
    expect(promptSectionChip('plugin.surface').label).toBe('Plugin')
    expect(promptSectionChip('core.runtime').label).toBe('Runtime')
    expect(promptSectionChip('core.log').label).toBe('Memory')
    expect(promptSectionChip('core.guidance').label).toBe('Guidance')
  })

  test('buildWindowSegments aggregates tokens by family and preserves total', () => {
    const blocks: ContextBlock[] = [
      block({ id: 's1', kind: 'system_section', tokens: 20_000 }),
      block({ id: 's2', kind: 'system_section', tokens: 10_000 }),
      block({ id: 't1', kind: 'tools', tokens: 15_000 }),
      block({ id: 'l1', kind: 'log_marker', tokens: 2_000 }),
      block({ id: 'l2', kind: 'ledger', tokens: 1_500 }),
      block({ id: 'k1', kind: 'knowledge', tokens: 500 }),
      block({ id: 'u1', kind: 'user', tokens: 1_000 }),
      block({ id: 'tc1', kind: 'tool_call', tokens: 300 }),
      block({ id: 'tr1', kind: 'tool_result', tokens: 700 }),
      block({ id: 'a1', kind: 'attachment', tokens: 1_600 }),
    ]
    const segs = buildWindowSegments(blocks, 200_000)
    expect(segs.map((s) => [s.id, s.tokens])).toEqual([
      ['system', 30_000],
      ['tools', 15_000],
      ['memory', 3_500],
      ['knowledge', 500],
      ['messages', 1_000],
      ['tool_io', 1_000],
      ['media', 1_600],
    ])
    const sum = segs.reduce((acc, s) => acc + s.tokens, 0)
    expect(sum).toBe(52_600)
  })

  test('filterBlocks filters accurately by filter group', () => {
    const blocks: ContextBlock[] = [
      block({ id: 's1', kind: 'system_section' }),
      block({ id: 't1', kind: 'tools' }),
      block({ id: 'm1', kind: 'ledger' }),
      block({ id: 'k1', kind: 'knowledge' }),
      block({ id: 'u1', kind: 'user' }),
      block({ id: 'a1', kind: 'attachment' }),
    ]
    expect(filterBlocks(blocks, 'all')).toHaveLength(6)
    expect(filterBlocks(blocks, 'system').map((b) => b.id)).toEqual(['s1'])
    expect(filterBlocks(blocks, 'tools').map((b) => b.id)).toEqual(['t1'])
    expect(filterBlocks(blocks, 'memory').map((b) => b.id)).toEqual(['m1', 'k1'])
    expect(filterBlocks(blocks, 'conversation').map((b) => b.id)).toEqual(['u1'])
    expect(filterBlocks(blocks, 'attachments').map((b) => b.id)).toEqual(['a1'])
  })

  test('paginateText splits long text cleanly without losing characters', () => {
    const long = Array.from({ length: 120 }, (_, i) => `line ${i}: ${'x'.repeat(60)}`).join('\n')
    expect(isCollapsible(long)).toBe(true)
    expect(previewText(long).length).toBeLessThan(long.length)
    const pages = paginateText(long, 1500)
    expect(pages.length).toBeGreaterThan(3)
    expect(pages.join('')).toBe(long)
  })

  test('formatGlobalRawContext produces valid JSON with parsed JSON block payloads', () => {
    const view: ContextViewData = {
      session: 'sess-1',
      model: 'anthropic/claude-opus-5-5',
      memory_mode: 'log',
      transport: 'anthropic',
      window_tokens: 200_000,
      estimated_tokens: 500,
      total_bytes: 1350,
      cached_tokens: 400,
      fresh_tokens: 100,
      bytes_per_token: 2.7,
      last_input_tokens: 495,
      last_cache_read_tokens: 400,
      cache_warm: true,
      live: true,
      raw_system_prompt: 'You are theuth.',
      blocks: [
        block({ id: 'sys:core.header', kind: 'system_section', tokens: 400, raw: 'You are theuth.' }),
        block({
          id: 'tools:cat:files',
          kind: 'tools',
          tokens: 100,
          cache: 'fresh',
          raw: '[{"name":"read_file"}]',
          raw_is_json: true,
        }),
      ],
    }
    const parsed = JSON.parse(formatGlobalRawContext(view))
    expect(parsed.session).toBe('sess-1')
    expect(parsed.blocks).toHaveLength(2)
    expect(parsed.blocks[1].raw).toEqual([{ name: 'read_file' }])
  })

  test('parseRawPromptToBlocks splits legacy raw system prompt into heading cards', () => {
    const raw = [
      'You are theuth.',
      'Machine: test',
      '',
      '## Skills',
      '- git: version control',
      '',
      '## Guidance',
      'Verify every change.',
    ].join('\n')
    const blocks = parseRawPromptToBlocks(raw)
    expect(blocks.map((b) => b.section_id)).toEqual(['core.header', 'skills.index', 'core.guidance'])
    expect(blocks[0]!.content).toContain('You are theuth.')
    expect(blocks[1]!.label).toBe('Skills')
    expect(blocks[2]!.label).toBe('Guidance')
  })

  test('formatters handle edge cases cleanly', () => {
    expect(formatTokens(0)).toBe('0')
    expect(formatTokens(420)).toBe('420')
    expect(formatTokens(12_450)).toBe('12.4k')
    expect(formatBytes(512)).toBe('512 B')
    expect(formatBytes(12_288)).toBe('12.0 KB')
    expect(formatShare(0.0004)).toBe('<0.1%')
    expect(formatShare(0.042)).toBe('4.2%')
    expect(formatShare(0.46)).toBe('46%')
    const now = Date.parse('2026-12-16T02:00:00Z')
    expect(formatEnteredAt('2026-12-16T01:55:00Z', now)).toBe('5m ago')
    expect(formatEnteredAt('2026-12-16T00:00:00Z', now)).toBe('2h ago')
    expect(formatEnteredAt(null, now)).toBeNull()
  })
})
