import { describe, expect, test } from 'vitest'
import { isDeliverable } from '@/components/chat/ToolRunCard'
import {
  FENCE_META,
  FENCE_ORDER,
  allowedChildFences,
  allowedChildRules,
  computeEnvParentDiff,
  computeMachineParentDiff,
  extractAllowPatternPrefix,
  getEnvChipState,
  groupInventoryItems,
  inventoryItemsToPrimitives,
  isReservedEnvName,
  parentDisplayName,
  parseExplainDetails,
  primitiveKey,
  resolveFence,
} from './helpers'
import type { ActiveEnvSummary, InventoryItem, Primitive } from './types'

describe('fence copy & narrowing helpers (232 §20.1, §20.2)', () => {
  test('provides canonical order, default open resolution, and one-line explanations', () => {
    expect(FENCE_ORDER).toEqual(['open', 'standard', 'strict'])
    expect(resolveFence(undefined)).toBe('open')
    expect(resolveFence(null)).toBe('open')
    expect(resolveFence('standard')).toBe('standard')
    expect(resolveFence('strict')).toBe('strict')

    expect(FENCE_META.open.dialLabel).toBe('Network: normal')
    expect(FENCE_META.open.shortLabel).toBe('network: normal')
    expect(FENCE_META.open.description.toLowerCase()).toContain('hidden')

    expect(FENCE_META.standard.dialLabel).toBe('Network: public only (no LAN)')
    expect(FENCE_META.standard.shortLabel).toBe('network: public only (no LAN)')
    expect(FENCE_META.standard.description.toLowerCase()).toContain('public internet')
    expect(FENCE_META.standard.description.toLowerCase()).toContain('metadata')

    expect(FENCE_META.strict.dialLabel).toBe('Network: listed hosts only')
    expect(FENCE_META.strict.shortLabel).toBe('network: listed hosts only')
    expect(FENCE_META.strict.description.toLowerCase()).toContain('allow-list')
  })

  test('restricts child fences and rules to >= parent', () => {
    expect(allowedChildFences('open')).toEqual(['open', 'standard', 'strict'])
    expect(allowedChildFences('standard')).toEqual(['standard', 'strict'])
    expect(allowedChildFences('strict')).toEqual(['strict'])

    expect(allowedChildRules('normal')).toEqual(['normal', 'ask_writes', 'ask_all', 'read_only'])
    expect(allowedChildRules('ask_writes')).toEqual(['ask_writes', 'ask_all', 'read_only'])
    expect(allowedChildRules('ask_all')).toEqual(['ask_all', 'read_only'])
    expect(allowedChildRules('read_only')).toEqual(['read_only'])
  })

  test('identifies reserved machine name and display labels', () => {
    expect(isReservedEnvName('machine')).toBe(true)
    expect(isReservedEnvName(' Machine ')).toBe(true)
    expect(isReservedEnvName('machine-dev')).toBe(false)
    expect(parentDisplayName(undefined)).toBe('Machine')
    expect(parentDisplayName('machine')).toBe('Machine')
    expect(parentDisplayName('corp-base')).toBe('corp-base')
  })
})

describe('inherited vs removed diff helpers (232 §20.1)', () => {
  test('computes inherited, added, and removed primitives against an environment parent', () => {
    const parent: Primitive[] = [
      { kind: 'var', key: 'AWS_REGION', value: 'us-east-1' },
      { kind: 'path', glob: '~/.aws/**', access: 'read' },
      { kind: 'host', rule: '*.amazonaws.com:443' },
      { kind: 'mcp', server: 'kubernetes' },
    ]
    const child: Primitive[] = [
      { kind: 'var', key: 'AWS_REGION', value: 'us-east-1' },
      { kind: 'path', glob: '~/.aws', access: 'read' },
      { kind: 'host', rule: '!sts.gov-east-1.amazonaws.com' },
    ]

    const diff = computeEnvParentDiff(child, parent)
    expect(diff.inheritedKeys.has(primitiveKey(child[0]!))).toBe(true)
    expect(diff.inheritedKeys.has(primitiveKey(child[1]!))).toBe(true)
    expect(diff.addedKeys.has(primitiveKey(child[2]!))).toBe(true)
    expect(diff.removed).toEqual([
      { kind: 'host', rule: '*.amazonaws.com:443' },
      { kind: 'mcp', server: 'kubernetes' },
    ])
  })

  test('computes kept vs removed items against Machine inventory and converts kept items to primitives', () => {
    const inventory: InventoryItem[] = [
      { kind: 'aws_profile', name: 'prod', detail: 'SSO profile', paths: ['~/.aws/config'] },
      { kind: 'ssh_key', name: 'id_ed25519', detail: 'personal key', paths: ['~/.ssh/id_ed25519'] },
      { kind: 'mcp_server', name: 'kubernetes', detail: 'k8s cluster', paths: [] },
      { kind: 'git_host', name: 'github.com', detail: 'gh cli', paths: [] },
    ]

    const groups = groupInventoryItems(inventory)
    expect(groups.map((g) => g.kind)).toEqual(['aws_profile', 'ssh_key', 'git_host', 'mcp_server'])

    const keptPrimitives = inventoryItemsToPrimitives([inventory[0]!, inventory[2]!])
    expect(keptPrimitives).toEqual([
      { kind: 'path', glob: '~/.aws/config', access: 'read' },
      { kind: 'mcp', server: 'kubernetes' },
    ])

    const diff = computeMachineParentDiff(keptPrimitives, inventory)
    expect(diff.inheritedPrimitiveIndices).toEqual(new Set([0, 1]))
    expect(diff.keptItems.map((i) => i.name)).toEqual(['prod', 'kubernetes'])
    expect(diff.removedItems.map((i) => i.name)).toEqual(['id_ed25519', 'github.com'])
  })
})

describe('allow-pattern prefix extraction (232 §17.4 L6, §23.2)', () => {
  test('extracts exact argv prefixes for shell and start commands', () => {
    expect(extractAllowPatternPrefix('shell', { command: 'kubectl get pods -n prod' })).toBe('kubectl get')
    expect(extractAllowPatternPrefix('shell', { command: 'aws sts get-caller-identity --profile prod' })).toBe(
      'aws sts get-caller-identity',
    )
    expect(extractAllowPatternPrefix('shell', { command: 'aws s3 ls s3://my-bucket' })).toBe('aws s3 ls')
    expect(extractAllowPatternPrefix('shell', { command: 'git status --short' })).toBe('git status')
    expect(extractAllowPatternPrefix('start', { command: 'terraform plan -out=plan.bin' })).toBe('terraform plan')
    expect(extractAllowPatternPrefix('shell', { command: 'ls -la /tmp' })).toBe('ls')
    expect(extractAllowPatternPrefix('shell', { command: 'cat ~/.aws/config' })).toBe('cat')
    expect(extractAllowPatternPrefix('shell', { command: 'FOO=1 BAR=2 kubectl describe pod foo' })).toBe(
      'kubectl describe',
    )
    expect(extractAllowPatternPrefix('shell', { command: 'kubectl get pods | grep api' })).toBe('kubectl get')
  })

  test('returns null for non-shell/start tools or empty/unparseable commands', () => {
    expect(extractAllowPatternPrefix('write_file', { path: '/tmp/a', content: 'x' })).toBeNull()
    expect(extractAllowPatternPrefix('shell', { command: '' })).toBeNull()
    expect(extractAllowPatternPrefix('shell', { command: '   ' })).toBeNull()
    expect(extractAllowPatternPrefix('shell', { command: '$(whoami)' })).toBeNull()
    expect(extractAllowPatternPrefix('shell', {})).toBeNull()
  })
})

describe('paused & pending_off chip states (232 §17.4 L5, §21.3)', () => {
  const now = 1_700_000_000_000
  const baseEnv: ActiveEnvSummary = {
    name: 'acme-prod',
    title: 'Acme Prod',
    color: 'orange',
    rules: 'ask_all',
    fence: 'standard',
    guard: 'sandboxed',
    expires_at_ms: null,
  }

  test('paused overrides needs_login and ask_all', () => {
    const state = getEnvChipState({ ...baseEnv, paused: true, needs_login: true }, now)
    expect(state.variant).toBe('paused')
    expect(state.paused).toBe(true)
    expect(state.showSignIn).toBe(false)
  })

  test('carries pendingOff flag', () => {
    const state = getEnvChipState(baseEnv, now, { pendingOff: true })
    expect(state.variant).toBe('ask_all')
    expect(state.pendingOff).toBe(true)
    expect(state.paused).toBe(false)
  })
})

describe('effective access relay & port-wide parsing (232 §23.3)', () => {
  test('parses loopback relay port as via localhost:N (exact host)', () => {
    const details = parseExplainDetails({
      decision: 'allow',
      rule: 'api.github.com:443',
      reason: 'allowed via loopback relay 127.0.0.1:49210 (exact host)',
    })
    expect(details.relayPort).toBe(49210)
    expect(details.relayLabel).toBe('via localhost:49210 (exact host)')
    expect(details.isPortWide).toBe(false)
  })

  test('detects port-wide warning', () => {
    const details = parseExplainDetails({
      decision: 'allow',
      rule: '*.amazonaws.com:443',
      reason: 'wildcard rule uses port-wide allow on macOS Seatbelt',
    })
    expect(details.relayLabel).toBeNull()
    expect(details.isPortWide).toBe(true)
  })

  test('does not misclassify plain loopback allow without relay mention', () => {
    const details = parseExplainDetails({
      decision: 'allow',
      rule: 'localhost:5432',
      reason: 'direct loopback allow for localhost:5432',
    })
    expect(details.relayLabel).toBeNull()
    expect(details.isPortWide).toBe(false)
  })
})

describe('ToolRunCard deliverable tools', () => {
  test('treats env_login and env_draft as deliverable tools', () => {
    expect(isDeliverable({ kind: 'tool', id: '1', callId: 'c1', name: 'env_login', args: {}, pending: false, child: false })).toBe(true)
    expect(isDeliverable({ kind: 'tool', id: '2', callId: 'c2', name: 'env_draft', args: {}, pending: false, child: false })).toBe(true)
    expect(isDeliverable({ kind: 'tool', id: '3', callId: 'c3', name: 'shell', args: {}, pending: false, child: false })).toBe(false)
  })
})
