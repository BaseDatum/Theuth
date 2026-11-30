import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { HarnessGlyph, harnessKey, shortModel } from './harnessGlyph'

test('harness keys resolve case-insensitively by prefix, ignore an @node suffix, cover observed sources, and fall back to the terminal', () => {
  expect(harnessKey(null)).toBe('theuth')
  expect(harnessKey(undefined)).toBe('theuth')
  expect(harnessKey('')).toBe('theuth')
  expect(harnessKey('theuth@studio')).toBe('theuth')
  expect(harnessKey('omp')).toBe('omp')
  expect(harnessKey('omp@P50')).toBe('omp')
  expect(harnessKey('OMP')).toBe('omp')
  expect(harnessKey('omp_task')).toBe('omp')
  expect(harnessKey('claude')).toBe('claude')
  expect(harnessKey('claude-acp')).toBe('claude')
  expect(harnessKey('Claude-ACP@xeus')).toBe('claude')
  expect(harnessKey('opencode')).toBe('opencode')
  expect(harnessKey('opencode@studio')).toBe('opencode')
  expect(harnessKey('OpenCode@xeus')).toBe('opencode')
  expect(harnessKey('opencode-v2')).toBe('opencode')
  expect(harnessKey('opencode_ext')).toBe('opencode')
  expect(harnessKey('opencode_task')).toBe('opencode')
  expect(harnessKey('codex')).toBe('codex')
  expect(harnessKey('codex-acp')).toBe('codex')
  expect(harnessKey('antigravity')).toBe('antigravity')
  expect(harnessKey('antigravity-acp')).toBe('antigravity')
  expect(harnessKey('Antigravity@xeus')).toBe('antigravity')
  expect(harnessKey('agy')).toBe('antigravity')
  expect(harnessKey('agy-acp')).toBe('antigravity')
  expect(harnessKey('agy@studio')).toBe('antigravity')
  expect(harnessKey('gemini-cli')).toBe('gemini')
  expect(harnessKey('rfd')).toBe('terminal')
  expect(harnessKey('@P50')).toBe('theuth')
})

test('theuth uses ThetaGlyph (static by default, animated when animate=true) and never lucide Bot', () => {
  for (const agent of [null, undefined, '', 'theuth', 'theuth@studio']) {
    const rest = renderToStaticMarkup(createElement(HarnessGlyph, { agent, className: 'size-3.5' }))
    expect(rest).toMatch(/^<svg/)
    expect(rest).toContain('fill="currentColor"')
    expect(rest).toContain('theta-glyph-rest')
    expect(rest).not.toContain('theta-glyph-eclipse')
    expect(rest).not.toContain('lucide-bot')
    expect(rest).toContain('size-3.5')

    const live = renderToStaticMarkup(createElement(HarnessGlyph, { agent, animate: true, className: 'size-3.5' }))
    expect(live).toContain('theta-glyph-eclipse')
    expect(live).toContain('theta-glyph-eclipse-disc')
    expect(live).not.toContain('theta-glyph-rest')
  }
})

test('every external harness glyph is a single-colour line drawing (currentColor stroke, no fill) and stays static when animate=true', () => {
  for (const agent of ['omp', 'claude-acp', 'antigravity', 'agy', 'opencode', 'codex', 'mystery']) {
    const svg = renderToStaticMarkup(createElement(HarnessGlyph, { agent, animate: true, className: 'size-3.5' }))
    expect(svg).toMatch(/^<svg/)
    expect(svg).toContain('stroke="currentColor"')
    expect(svg).toContain('fill="none"')
    expect(svg).toContain('size-3.5')
    expect(svg).not.toContain('theta-glyph')
  }
})

test('opencode renders its squared-off O mark rather than the terminal fallback', () => {
  const fallback = renderToStaticMarkup(createElement(HarnessGlyph, { agent: 'mystery', className: 'size-3.5' }))
  expect(fallback).toContain('lucide-terminal')

  for (const agent of ['opencode', 'opencode@studio', 'OpenCode-v2']) {
    const svg = renderToStaticMarkup(createElement(HarnessGlyph, { agent, className: 'size-3.5' }))
    expect(svg).toMatch(/^<svg/)
    expect(svg).toContain('viewBox="0 0 24 24"')
    expect(svg).toContain('stroke="currentColor"')
    expect(svg).toContain('fill="none"')
    expect(svg).toContain('stroke-linejoin="miter"')
    expect(svg).toContain('<rect ')
    expect(svg).not.toContain('lucide-terminal')
    expect(svg).not.toBe(fallback)
  }
})

test('shortModel drops the provider path and date suffixes, dots split versions and abbreviates deepseek', () => {
  expect(shortModel('anthropic/claude-opus-5-5')).toBe('opus-5.5')
  expect(shortModel('anthropic/claude-sonnet-4-5-20250929')).toBe('sonnet-4.5')
  expect(shortModel('claude-3-5-sonnet-20241022')).toBe('3.5-sonnet')
  expect(shortModel('claude-haiku-4-5@20251001')).toBe('haiku-4.5')
  expect(shortModel('rwx/deepseek-ai/DeepSeek-V4.1-Flash')).toBe('ds-v4.1-flash')
  expect(shortModel('openai/gpt-5.1-codex')).toBe('gpt-5.1-codex')
  expect(shortModel('gpt-4o-2024-08-06')).toBe('gpt-4o')
  expect(shortModel('google/gemini-2.5-pro-latest')).toBe('gemini-2.5-pro')
  expect(shortModel('qwen/qwen3-coder-480b-a35b')).toBe('qwen3-coder-480b-a35b')
  expect(shortModel('')).toBe('')
  expect(shortModel(null)).toBe('')
})

// Full supported harness catalog (native + configured agents.yaml + public ACP registry), excluding opencode
// which is maintained on a separate branch.
const SUPPORTED_HARNESSES = [
  'theuth',
  'omp',
  'agy',
  'agoragentic-acp',
  'amp-acp',
  'antigravity-acp',
  'auggie',
  'autohand',
  'bob',
  'claude-acp',
  'cline',
  'codebuddy-code',
  'codex-acp',
  'cortex-code',
  'corust-agent',
  'crow-cli',
  'cursor',
  'deepagents',
  'devin',
  'dimcode',
  'dirac',
  'factory-droid',
  'fast-agent',
  'gemini',
  'github-copilot-cli',
  'glm-acp-agent',
  'goose',
  'grok-build',
  'harn',
  'junie',
  'kilo',
  'kimchi',
  'kimi',
  'kimi-code',
  'kiro',
  'minimax-code',
  'minion-code',
  'mistral-vibe',
  'muse-code',
  'nova',
  'pi-acp',
  'poolside',
  'qoder',
  'qwen-code',
  'sigit',
  'stakpak',
  'vtcode',
] as const

test('every supported harness resolves to a dedicated non-fallback glyph (including @node suffixes)', () => {
  for (const id of SUPPORTED_HARNESSES) {
    const resolved = harnessKey(id)
    expect(resolved, `harness ${id} must not fall back to terminal`).not.toBe('terminal')
    expect(harnessKey(`${id}@P50`), `harness ${id}@P50 must resolve identically`).toBe(resolved)

    const svg = renderToStaticMarkup(createElement(HarnessGlyph, { agent: id, animate: true, className: 'size-3.5' }))
    expect(svg, `harness ${id} must render an <svg>`).toMatch(/^<svg/)
    expect(svg, `harness ${id} must not render generic Terminal`).not.toContain('lucide-terminal')
    expect(svg, `harness ${id} must not render generic Bot`).not.toContain('lucide-bot')
    expect(svg, `harness ${id} must not render generic Cpu`).not.toContain('lucide-cpu')
    expect(svg).toContain('viewBox="0 0 24 24"')
    expect(svg).toContain('size-3.5')

    if (id !== 'theuth') {
      expect(svg).toContain('stroke="currentColor"')
      expect(svg).toContain('fill="none"')
      expect(svg).not.toContain('theta-glyph')
    }
  }
})

test('known harness aliases and @node forms resolve to their canonical marks without false positives', () => {
  const aliases: readonly [string, string][] = [
    ['agy', 'antigravity'],
    ['antigravity-acp', 'antigravity'],
    ['antigravity', 'antigravity'],
    ['agy@studio', 'antigravity'],
    ['claude-acp', 'claude'],
    ['claude-code', 'claude'],
    ['claude-agent-acp', 'claude'],
    ['codex', 'codex'],
    ['codex-acp', 'codex'],
    ['codex@P50', 'codex'],
    ['omp', 'omp'],
    ['omp@P50', 'omp'],
    ['oh-my-pi', 'omp'],
    ['gemini', 'gemini'],
    ['gemini-cli', 'gemini'],
    ['gemini-cli@xeus', 'gemini'],
    ['github-copilot-cli', 'github-copilot'],
    ['copilot', 'github-copilot'],
    ['amp', 'amp'],
    ['amp-acp', 'amp'],
    ['kimi', 'kimi'],
    ['kimi-code', 'kimi'],
    ['qwen', 'qwen'],
    ['qwen-code', 'qwen'],
    ['pi', 'pi'],
    ['pi-acp', 'pi'],
    ['pi@studio', 'pi'],
    ['factory-droid', 'factory'],
    ['droid', 'factory'],
    ['mistral-vibe', 'mistral'],
    ['vibe', 'mistral'],
    ['pigeon', 'terminal'],
    ['unknown-custom-harness', 'terminal'],
  ]
  for (const [input, expected] of aliases) {
    expect(harnessKey(input), `${input} → ${expected}`).toBe(expected)
  }
})
