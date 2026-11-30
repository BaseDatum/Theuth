import { expect, test } from 'vitest'
import { isHarnessSession, type NativeOnlyAction, notAvailableReason, sessionCap, sessionCaps } from './sessionCaps'

const ALL_ACTIONS: readonly NativeOnlyAction[] = [
  'undo',
  'redo',
  'regenerate',
  'editTurn',
  'compact',
  'clear',
  'fork',
  'contextItems',
  'removeContext',
  'advisor',
  'sessionMemory',
  'budget',
  'toolset',
  'pinTitle',
  'talk',
  'harvest',
  'privateRetention',
  'cellPromote',
  'share',
]

test('isHarnessSession distinguishes native null/blank from external harness names', () => {
  expect(isHarnessSession(null)).toBe(false)
  expect(isHarnessSession(undefined)).toBe(false)
  expect(isHarnessSession('')).toBe(false)
  expect(isHarnessSession('   ')).toBe(false)
  expect(isHarnessSession('omp')).toBe(true)
  expect(isHarnessSession('claude-acp')).toBe(true)
  expect(isHarnessSession(' antigravity ')).toBe(true)
})

test('native sessions allow every native-only action with no refusal reason', () => {
  for (const agent of [null, undefined, '', '  ']) {
    const caps = sessionCaps(agent)
    expect(caps.native).toBe(true)
    expect(caps.harness).toBeNull()
    expect(caps.reason).toBeNull()
    for (const action of ALL_ACTIONS) {
      expect(sessionCap(agent, action)).toEqual({ allowed: true, reason: null })
      expect(caps.can(action)).toBe(true)
      expect(caps.why(action)).toBeNull()
    }
  }
})

test('external harness sessions disallow every native-only action with the standard tooltip', () => {
  for (const [raw, trimmed] of [['omp', 'omp'], ['claude-acp', 'claude-acp'], [' antigravity ', 'antigravity']] as const) {
    const reason = `not available for ${trimmed} sessions`
    expect(notAvailableReason(raw)).toBe(reason)
    const caps = sessionCaps(raw)
    expect(caps.native).toBe(false)
    expect(caps.harness).toBe(trimmed)
    expect(caps.reason).toBe(reason)
    for (const action of ALL_ACTIONS) {
      expect(sessionCap(raw, action)).toEqual({ allowed: false, reason })
      expect(caps.can(action)).toBe(false)
      expect(caps.why(action)).toBe(reason)
    }
  }
})
