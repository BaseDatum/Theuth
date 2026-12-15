import { expect, test } from 'vitest'
import type { EnvironmentSummary } from '@/components/environments/types'
import { RpcError } from '@/rpc/client'
import { draftEnvironments, environmentsRefusal, pickable, skipReason } from './environments-lock'

const row = (name: string, status: EnvironmentSummary['status'], archived = false) => ({ name, status, archived }) as EnvironmentSummary
const rows = [row('a', 'approved'), row('b', 'draft'), row('c', 'archived', true), row('d', 'approved', true)]

test('skipReason: not found, not approved, or fine; unknown while the list is not loaded', () => {
  expect(skipReason('a', rows)).toBeNull()
  expect(skipReason('x', rows)).toBe('not found')
  expect(skipReason('b', rows)).toBe('not approved')
  expect(skipReason('c', rows)).toBe('not approved')
  expect(skipReason('d', rows)).toBe('not approved')
  expect(skipReason('x', undefined)).toBeNull()
})

test('pickable keeps approved, unarchived environments that are not chosen', () => {
  expect(pickable(rows, []).map((r) => r.name)).toEqual(['a'])
  expect(pickable(rows, ['a'])).toEqual([])
  expect(pickable(undefined, [])).toEqual([])
})

test('environmentsRefusal reads the engine\'s refusals about environments and nothing else', () => {
  expect(environmentsRefusal(new RpcError(-32602, 'environments: environment `b` is not approved'))).toBe('environments: environment `b` is not approved')
  expect(environmentsRefusal(new RpcError(-32602, 'setting or widening agent environments requires an owner press in the Agents view'))).toContain('owner press')
  expect(environmentsRefusal(new RpcError(-32602, 'agent_put theuth: reports_to is not editable'))).toBeUndefined()
  expect(environmentsRefusal(new Error('isolated_memory: refused'))).toBeUndefined()
})

test('draftEnvironments keeps an absent key absent when the user ends with none', () => {
  expect(draftEnvironments(undefined, [])).toBeUndefined()
  expect(draftEnvironments(undefined, ['a'])).toEqual(['a'])
  expect(draftEnvironments(['a'], [])).toEqual([])
  expect(draftEnvironments([], [])).toEqual([])
})
