import { describe, expect, test } from 'vitest'
import {
  countPrimitives,
  emptyEnvironment,
  formatLoginRemaining,
  getEnvChipState,
  groupPrimitives,
  parseEnvLoginResult,
  summarizePrimitiveCounts,
} from './helpers'
import type { ActiveEnvSummary, Primitive } from './types'

describe('getEnvChipState (232 §16.3, §17.3 A3)', () => {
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

  test('returns amber needs_login variant with Sign in when needs_login is true', () => {
    const state = getEnvChipState(
      { ...baseEnv, rules: 'ask_all', needs_login: true, expires_at_ms: now + 10 * 60_000 },
      now,
    )
    expect(state).toEqual({
      variant: 'needs_login',
      paused: false,
      pendingOff: false,
      needsLogin: true,
      showSignIn: true,
      autoOffLabel: '10m',
      loginExpiresLabel: null,
      loginExpiringSoon: false,
    })
  })

  test('returns amber needs_login variant when login_expires_at_ms has passed', () => {
    const state = getEnvChipState(
      { ...baseEnv, needs_login: false, login_expires_at_ms: now - 5_000 },
      now,
    )
    expect(state.variant).toBe('needs_login')
    expect(state.needsLogin).toBe(true)
    expect(state.showSignIn).toBe(true)
    expect(state.loginExpiresLabel).toBe('expired')
    expect(state.loginExpiringSoon).toBe(true)
  })

  test('shows remaining login time and ask_all styling when signed in', () => {
    const state = getEnvChipState(
      {
        ...baseEnv,
        rules: 'ask_all',
        expires_at_ms: now + 30 * 60_000,
        login_expires_at_ms: now + 2 * 3_600_000 + 15 * 60_000,
      },
      now,
    )
    expect(state).toEqual({
      variant: 'ask_all',
      paused: false,
      pendingOff: false,
      needsLogin: false,
      showSignIn: false,
      autoOffLabel: '30m',
      loginExpiresLabel: '2h 15m',
      loginExpiringSoon: false,
    })
  })

  test('flags loginExpiringSoon within 15 minutes while still signed in', () => {
    const state = getEnvChipState(
      { ...baseEnv, login_expires_at_ms: now + 10 * 60_000 },
      now,
    )
    expect(state.variant).toBe('default')
    expect(state.needsLogin).toBe(false)
    expect(state.showSignIn).toBe(false)
    expect(state.loginExpiresLabel).toBe('10m')
    expect(state.loginExpiringSoon).toBe(true)
  })

  test('formats login remaining durations cleanly', () => {
    expect(formatLoginRemaining(now, now)).toBe('expired')
    expect(formatLoginRemaining(now + 45_000, now)).toBe('45s')
    expect(formatLoginRemaining(now + 12 * 60_000, now)).toBe('12m')
    expect(formatLoginRemaining(now + 3 * 3_600_000, now)).toBe('3h')
    expect(formatLoginRemaining(now + 26 * 3_600_000, now)).toBe('1d 2h')
  })

  test('parses env_login receipt JSON and falls back to args', () => {
    expect(
      parseEnvLoginResult({ env: 'acme-prod', login: 'corp-sso', reason: 'SSO expired' }, undefined),
    ).toEqual({
      requested: false,
      card_id: '',
      env: 'acme-prod',
      login: 'corp-sso',
      reason: 'SSO expired',
    })

    const done = parseEnvLoginResult(
      { env: 'acme-prod', login: 'corp-sso' },
      JSON.stringify({ requested: true, card_id: 'call-99', env: 'acme-prod', login: 'corp-sso' }),
    )
    expect(done.requested).toBe(true)
    expect(done.card_id).toBe('call-99')
  })

  test('counts and groups Wave-2 primitives including login, socket, keychain and default presets', () => {
    const prims: Primitive[] = [
      { kind: 'login', name: 'corp-sso', command: 'aws sso login --sso-session corp' },
      { kind: 'socket', path: '$SSH_AUTH_SOCK' },
      { kind: 'keychain' },
    ]
    const groups = groupPrimitives(prims)
    expect(groups.map((g) => [g.kind, g.label])).toEqual([
      ['login', 'Sign-ins'],
      ['socket', 'Sockets'],
      ['keychain', 'Keychain'],
    ])
    const counts = countPrimitives(prims)
    expect(summarizePrimitiveCounts(counts)).toBe('1 sign-in · 1 socket · 1 keychain')
    expect(emptyEnvironment('new-env', 'New Env').policy.presets).toEqual(['toolchain-caches'])
  })
})
