import { describe, expect, test } from 'vitest'
import { alwaysAskWhyText, environmentAlwaysAskName } from '@/lib/always-ask'
import { availableViews, validateViewPath } from '@/lib/view-catalog'
import {
  countPrimitives,
  derivedGuardForEnv,
  emptyEnvironment,
  formatAutoOffCountdown,
  formatEnvRequestAllowLabel,
  formatLoginRemaining,
  getEnvChipState,
  groupPrimitives,
  isValidEnvName,
  matchCheckForPrimitive,
  normalizeEnvForSave,
  parseEnvDraftResult,
  parseEnvLoginResult,
  parseEnvRequestArgs,
  parseEnvRequestResult,
  summarizePrimitiveCounts,
} from './helpers'
import type { ActiveEnvSummary, CheckItem, Primitive } from './types'

describe('formatAutoOffCountdown', () => {
  const base = 1_700_000_000_000

  test('formats expired / zero remaining as expiring', () => {
    expect(formatAutoOffCountdown(base, base)).toBe('expiring')
    expect(formatAutoOffCountdown(base - 5_000, base)).toBe('expiring')
  })

  test('formats under one minute in seconds', () => {
    expect(formatAutoOffCountdown(base + 1_000, base)).toBe('1s')
    expect(formatAutoOffCountdown(base + 42_500, base)).toBe('43s')
    expect(formatAutoOffCountdown(base + 59_000, base)).toBe('59s')
  })

  test('formats 1..5 minutes as m:ss', () => {
    expect(formatAutoOffCountdown(base + 60_000, base)).toBe('1:00')
    expect(formatAutoOffCountdown(base + 222_000, base)).toBe('3:42')
    expect(formatAutoOffCountdown(base + 299_000, base)).toBe('4:59')
  })

  test('formats 5..59 minutes in compact minutes', () => {
    expect(formatAutoOffCountdown(base + 5 * 60_000, base)).toBe('5m')
    expect(formatAutoOffCountdown(base + 58 * 60_000, base)).toBe('58m')
  })

  test('formats hours and minutes cleanly', () => {
    expect(formatAutoOffCountdown(base + 60 * 60_000, base)).toBe('1h')
    expect(formatAutoOffCountdown(base + 72 * 60_000, base)).toBe('1h 12m')
    expect(formatAutoOffCountdown(base + 120 * 60_000, base)).toBe('2h')
  })
})

describe('primitive grouping and counting', () => {
  const sample: Primitive[] = [
    { kind: 'host', rule: '*.amazonaws.com:443' },
    { kind: 'var', key: 'AWS_REGION', value: 'us-east-1' },
    { kind: 'secret', key: 'DD_API_KEY', ref: '{{secret:dd-prod}}' },
    { kind: 'host', rule: '!sts.gov-east-1.amazonaws.com' },
    { kind: 'mcp', server: 'kubernetes', env: { KUBECONFIG: '{{env_file:kubeconfig}}' } },
    { kind: 'file', filename: 'kubeconfig', content: 'apiVersion: v1', env: 'KUBECONFIG' },
    { kind: 'var', key: 'ACME_ENV', value: 'prod' },
    { kind: 'path', glob: '~/work/acme/**', access: 'readwrite' },
  ]

  test('groups primitives in canonical order while preserving original indices', () => {
    const groups = groupPrimitives(sample)
    expect(groups.map((g) => [g.kind, g.label, g.items.length])).toEqual([
      ['var', 'Variables', 2],
      ['secret', 'Secrets', 1],
      ['file', 'Files', 1],
      ['path', 'Paths', 1],
      ['host', 'Hosts', 2],
      ['mcp', 'MCP servers', 1],
    ])
    expect(groups[0]?.items.map((i) => i.index)).toEqual([1, 6])
    expect(groups[4]?.items.map((i) => i.index)).toEqual([0, 3])
  })

  test('omits empty groups and summarizes counts', () => {
    const partial: Primitive[] = [
      { kind: 'var', key: 'FOO', value: 'bar' },
      { kind: 'mcp', server: 'argocd' },
      { kind: 'mcp', server: 'kubernetes' },
    ]
    const groups = groupPrimitives(partial)
    expect(groups.map((g) => g.kind)).toEqual(['var', 'mcp'])

    const counts = countPrimitives(partial)
    expect(counts).toEqual({
      var: 1,
      secret: 0,
      file: 0,
      path: 0,
      host: 0,
      mcp: 2,
      login: 0,
      socket: 0,
      keychain: 0,
    })
    expect(summarizePrimitiveCounts(counts)).toBe('1 var · 2 MCP')
    expect(summarizePrimitiveCounts(countPrimitives([]))).toBe('no primitives')
  })

  test('matches check items to primitives', () => {
    const checks: CheckItem[] = [
      { kind: 'command', target: 'aws sts get-caller-identity --profile acme', ok: true, detail: 'exit 0' },
      { kind: 'deny_host', target: '169.254.169.254:80', ok: true, detail: 'denied' },
      { kind: 'command', target: 'kubectl get ns (KUBECONFIG)', ok: false, detail: 'token expired' },
    ]
    const filePrim: Primitive = { kind: 'file', filename: 'kubeconfig', content: '', env: 'KUBECONFIG' }
    expect(matchCheckForPrimitive(filePrim, checks)?.ok).toBe(false)
    expect(matchCheckForPrimitive({ kind: 'host', rule: '169.254.169.254:80' }, checks)?.ok).toBe(true)
    expect(matchCheckForPrimitive({ kind: 'var', key: 'UNMATCHED', value: '1' }, checks)).toBeNull()
  })
})

describe('isValidEnvName & parseEnvDraftResult', () => {
  test('enforces D11 environment name grammar', () => {
    expect(isValidEnvName('acme-prod')).toBe(true)
    expect(isValidEnvName('a')).toBe(true)
    expect(isValidEnvName('0-env-9')).toBe(true)
    expect(isValidEnvName('')).toBe(false)
    expect(isValidEnvName('-leading')).toBe(false)
    expect(isValidEnvName('Upper_Case')).toBe(false)
    expect(isValidEnvName('a'.repeat(49))).toBe(false)
    expect(isValidEnvName('a'.repeat(48))).toBe(true)
  })

  test('parses env_draft JSON receipt and falls back to args when pending', () => {
    const pending = parseEnvDraftResult({ names: ['prod-aws', 'stg-aws'], summary: 'From ~/.aws/config' }, undefined)
    expect(pending.names).toEqual(['prod-aws', 'stg-aws'])
    expect(pending.summary).toBe('From ~/.aws/config')
    expect(pending.drafts).toEqual([])

    const done = parseEnvDraftResult(
      { names: ['prod-aws'] },
      JSON.stringify({
        names: ['prod-aws'],
        drafts: [
          {
            name: 'prod-aws',
            title: 'Prod AWS',
            color: 'orange',
            status: 'draft',
            rules: 'ask_all',
            guard: 'sandboxed',
            auto_off: '30m',
            primitive_counts: { var: 1, secret: 2, file: 1, path: 1, host: 3, mcp: 1 },
            checks_passed: true,
            active_sessions: [],
          },
        ],
      }),
    )
    expect(done.names).toEqual(['prod-aws'])
    expect(done.drafts).toHaveLength(1)
    expect(done.drafts[0]?.rules).toBe('ask_all')
  })

  test('creates clean default draft environment with machine parent, open fence, sandboxed guard, and toolchain-caches preset', () => {
    const env = emptyEnvironment('dev-aws', 'Dev AWS')
    expect(env.status).toBe('draft')
    expect(env.parent).toBe('machine')
    expect(env.policy).toEqual({
      rules: 'normal',
      fence: 'open',
      guard: 'sandboxed',
      auto_off: null,
      inherit_to_subagents: false,
      presets: ['toolchain-caches'],
      allow_listen: [],
      upstream_proxy: null,
      allow_host_automation: false,
    })
  })

  test('M10: derivedGuardForEnv and normalizeEnvForSave never emit guard: off for non-Machine envs', () => {
    expect(derivedGuardForEnv('dev-aws')).toBe('sandboxed')
    expect(derivedGuardForEnv('machine-dev')).toBe('sandboxed')
    expect(derivedGuardForEnv('machine')).toBe('off')
    expect(derivedGuardForEnv(' Machine ')).toBe('off')

    // Even if an override attempts guard: 'off', non-Machine envs stay 'sandboxed'.
    const forced = emptyEnvironment('prod-aws', 'Prod AWS', { policy: { fence: 'open', guard: 'off' } })
    expect(forced.policy.guard).toBe('sandboxed')

    // Legacy loaded env with guard: 'off' is upgraded to 'sandboxed' before save.
    const legacy = { ...forced, policy: { ...forced.policy, guard: 'off' as const } }
    expect(normalizeEnvForSave(legacy).policy.guard).toBe('sandboxed')
    expect(normalizeEnvForSave({ ...legacy, name: 'machine' }).policy.guard).toBe('off')
  })

  test('parses env_request args/results and formats mock §4 one-press button labels', () => {
    expect(parseEnvRequestArgs({ names: ['acme-prod', 'acme-prod', ' acme-stg '], reason: 'Inspect ECS' })).toEqual({
      names: ['acme-prod', 'acme-stg'],
      reason: 'Inspect ECS',
    })
    expect(parseEnvRequestArgs({ environment: 'acme-prod' })).toEqual({
      names: ['acme-prod'],
      reason: '',
    })

    const fromText = parseEnvRequestResult(
      { names: ['acme-prod'], reason: 'Check pods' },
      'activated: [acme-prod]; denied: []',
    )
    expect(fromText).toEqual({
      names: ['acme-prod'],
      reason: 'Check pods',
      activated: ['acme-prod'],
      denied: [],
    })

    const fromJson = parseEnvRequestResult(
      { names: ['acme-prod', 'acme-stg'], reason: 'Deploy' },
      JSON.stringify({ activated: ['acme-prod'], denied: ['acme-stg'] }),
    )
    expect(fromJson.activated).toEqual(['acme-prod'])
    expect(fromJson.denied).toEqual(['acme-stg'])

    expect(
      formatEnvRequestAllowLabel(['acme-prod'], [{ name: 'acme-prod', title: 'Acme Prod', auto_off: '30m' }]),
    ).toBe('Turn on Acme Prod · 30m')
    expect(
      formatEnvRequestAllowLabel(['acme-prod'], [{ name: 'acme-prod', title: 'Acme Prod', auto_off: null }]),
    ).toBe('Turn on Acme Prod')
    expect(formatEnvRequestAllowLabel(['acme-prod'])).toBe('Turn on acme-prod')
    expect(
      formatEnvRequestAllowLabel(
        ['acme-prod', 'acme-stg'],
        [
          { name: 'acme-prod', title: 'Acme Prod', auto_off: '30m' },
          { name: 'acme-stg', title: 'Acme Staging', auto_off: '30m' },
        ],
      ),
    ).toBe('Turn on 2 environments · 30m')
  })
})

describe('env chip state & login helpers (232 §16.3, §17.3 A3)', () => {
  const now = 1_700_000_000_000
  const baseEnv: ActiveEnvSummary = {
    name: 'acme-prod',
    title: 'Acme Prod',
    color: 'orange',
    rules: 'normal',
    guard: 'sandboxed',
    expires_at_ms: null,
    needs_login: false,
    login_expires_at_ms: null,
  }

  test('switches chip to amber needs_login with Sign in when needs_login is true', () => {
    const state = getEnvChipState(
      { ...baseEnv, rules: 'ask_all', needs_login: true, expires_at_ms: now + 10 * 60_000 },
      now,
    )
    expect(state.variant).toBe('needs_login')
    expect(state.needsLogin).toBe(true)
    expect(state.showSignIn).toBe(true)
    expect(state.autoOffLabel).toBe('10m')
  })

  test('switches chip to amber needs_login when login_expires_at_ms is in the past', () => {
    const state = getEnvChipState(
      { ...baseEnv, needs_login: false, login_expires_at_ms: now - 1000 },
      now,
    )
    expect(state.variant).toBe('needs_login')
    expect(state.needsLogin).toBe(true)
    expect(state.showSignIn).toBe(true)
    expect(state.loginExpiresLabel).toBe('expired')
    expect(state.loginExpiringSoon).toBe(true)
  })

  test('shows remaining login time and marks expiring soon within 15 minutes', () => {
    const healthy = getEnvChipState(
      { ...baseEnv, rules: 'ask_all', login_expires_at_ms: now + 2 * 60 * 60_000 + 15 * 60_000 },
      now,
    )
    expect(healthy.variant).toBe('ask_all')
    expect(healthy.showSignIn).toBe(false)
    expect(healthy.loginExpiresLabel).toBe('2h 15m')
    expect(healthy.loginExpiringSoon).toBe(false)

    const soon = getEnvChipState(
      { ...baseEnv, login_expires_at_ms: now + 10 * 60_000 },
      now,
    )
    expect(soon.variant).toBe('default')
    expect(soon.showSignIn).toBe(false)
    expect(soon.loginExpiresLabel).toBe('10m')
    expect(soon.loginExpiringSoon).toBe(true)
  })

  test('formats login remaining durations cleanly', () => {
    expect(formatLoginRemaining(now, now)).toBe('expired')
    expect(formatLoginRemaining(now + 45_000, now)).toBe('45s')
    expect(formatLoginRemaining(now + 12 * 60_000, now)).toBe('12m')
    expect(formatLoginRemaining(now + 3 * 3_600_000, now)).toBe('3h')
    expect(formatLoginRemaining(now + 26 * 3_600_000, now)).toBe('1d 2h')
  })

  test('parses env_login receipt JSON and falls back to args', () => {
    const pending = parseEnvLoginResult(
      { env: 'acme-prod', login: 'corp-sso', reason: 'SSO token expired' },
      undefined,
    )
    expect(pending).toEqual({
      requested: false,
      card_id: '',
      env: 'acme-prod',
      login: 'corp-sso',
      reason: 'SSO token expired',
    })

    const done = parseEnvLoginResult(
      { env: 'acme-prod', login: 'corp-sso' },
      JSON.stringify({ requested: true, card_id: 'call-123', env: 'acme-prod', login: 'corp-sso' }),
    )
    expect(done.requested).toBe(true)
    expect(done.card_id).toBe('call-123')
  })
})

describe('view-catalog and always-ask integration', () => {
  test('validates /vault/environments, /vault/environments/<name>, legacy /settings/environments/<name>, and exposes Environments in availableViews', () => {
    expect(validateViewPath('/vault/environments')).toEqual({
      ok: true,
      normalized: '/vault/environments',
    })
    expect(validateViewPath('/vault/environments/platform-ops')).toEqual({
      ok: true,
      normalized: '/vault/environments/platform-ops',
    })
    expect(validateViewPath('/settings/environments/platform-ops')).toEqual({
      ok: true,
      normalized: '/settings/environments/platform-ops',
    })
    const entry = availableViews().find((v) => v.path === '/vault/environments')
    expect(entry?.detail_template).toBe('/vault/environments/<name>')
    expect(entry?.group).toBe('vault')
  })

  test('renders environment always-ask explanation and extracts name', () => {
    const why = { kind: 'environment' as const, name: 'prod-aws' }
    expect(environmentAlwaysAskName(why)).toBe('prod-aws')
    expect(environmentAlwaysAskName({ kind: 'config_write' })).toBeNull()
    expect(alwaysAskWhyText(why, 'shell')).toContain('prod-aws')
  })
})
