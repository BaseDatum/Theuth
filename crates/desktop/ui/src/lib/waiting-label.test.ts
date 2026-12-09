import { expect, test } from 'vitest'
import type { WaitingItem } from '@/rpc/bindings/method.agent.output'
import { relativeDue, waitingItemLabel, waitingLabel } from './waiting-label'

const NOW = 1_800_000_000_000
const item = (kind: WaitingItem['kind'], over: Partial<WaitingItem> = {}): WaitingItem => ({ kind, id: `${kind}-id`, label: '', ...over })

test('relativeDue: seconds, minutes (rounded up), hours with minutes, days; not in the future reads due now', () => {
  expect(relativeDue(NOW + 45_000, NOW)).toBe('in 45 s')
  expect(relativeDue(NOW + 480_000, NOW)).toBe('in 8 min')
  expect(relativeDue(NOW + 481_000, NOW)).toBe('in 9 min')
  expect(relativeDue(NOW + 5_400_000, NOW)).toBe('in 1 h 30 min')
  expect(relativeDue(NOW + 7_200_000, NOW)).toBe('in 2 h')
  expect(relativeDue(NOW + 3 * 86_400_000, NOW)).toBe('in 3 d')
  expect(relativeDue(NOW, NOW)).toBe('due now')
  expect(relativeDue(NOW - 60_000, NOW)).toBe('due now')
})

test('one item per kind: reminder in 8 min, reminder due now, job by label or id, terminal, child, reply', () => {
  expect(waitingLabel([item('reminder', { due_ms: NOW + 480_000, label: 'check the build' })], NOW)).toBe('waiting: reminder in 8 min')
  expect(waitingLabel([item('reminder', { due_ms: NOW - 1 })], NOW)).toBe('waiting: reminder due now')
  expect(waitingLabel([item('reminder')], NOW)).toBe('waiting: reminder')
  expect(waitingLabel([item('job', { id: 'j123' })], NOW)).toBe('waiting: job j123 running')
  expect(waitingLabel([item('job', { id: 'j123', label: 'cargo test' })], NOW)).toBe('waiting: job cargo test running')
  expect(waitingLabel([item('terminal')], NOW)).toBe('waiting: terminal open')
  expect(waitingLabel([item('terminal', { label: 'psql' })], NOW)).toBe('waiting: terminal psql open')
  expect(waitingLabel([item('child', { label: 'scout' })], NOW)).toBe('waiting: child scout')
  expect(waitingLabel([item('reply')], NOW)).toBe('waiting: reply')
  expect(waitingLabel([item('reply', { label: 'scout' })], NOW)).toBe('waiting: reply from scout')
  expect(waitingItemLabel(item('schedule', { label: 'nightly', due_ms: NOW + 7_200_000 }), NOW)).toBe('schedule nightly in 2 h')
})

test('two items are joined, a third and beyond count as +N more; nothing named reads bare waiting', () => {
  const two = [item('reminder', { due_ms: NOW + 480_000 }), item('job', { id: 'j1' })]
  expect(waitingLabel(two, NOW)).toBe('waiting: reminder in 8 min, job j1 running')
  expect(waitingLabel([...two, item('terminal'), item('reply')], NOW)).toBe('waiting: reminder in 8 min, job j1 running +2 more')
  expect(waitingLabel([], NOW)).toBe('waiting')
  expect(waitingLabel(undefined, NOW)).toBe('waiting')
})
