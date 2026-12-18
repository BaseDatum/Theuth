import { QueryClient } from '@tanstack/react-query'
import { expect, test } from 'vitest'
import { applyApprovalsChanged, shieldFallback } from './approvals-level'

const own = { global: true, session: true }

test('183 §12.2: the shield falls back to this engine\'s switch only for a session known to run here', () => {
  expect(shieldFallback({ session: 's', here: true, remoteDraft: false, own })).toBe(own)
  expect(shieldFallback({ session: 's', here: false, remoteDraft: false, own })).toBeNull()
  // Not listed yet: wait for the owner's reading rather than show ours.
  expect(shieldFallback({ session: 's', here: undefined, remoteDraft: false, own })).toBeNull()
  expect(shieldFallback({ session: null, remoteDraft: false, own })).toBe(own)
  expect(shieldFallback({ session: null, remoteDraft: true, own })).toBeNull()
})

test('183 §12.2: ApprovalsChanged writes the owner\'s reading into that session\'s readers and refreshes the rest', async () => {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Number.POSITIVE_INFINITY } } })
  const before = { global: true, session: true }
  for (const key of [['approvals', 's'], ['approvals', 'child'], ['approvals', null]]) {
    qc.setQueryData(key, before)
  }
  const after = { global: true, session: false, pin: false }
  applyApprovalsChanged(qc, { session: 's', state: after })
  expect(qc.getQueryData(['approvals', 's'])).toEqual(after)
  expect(qc.getQueryState(['approvals', 's'])?.isInvalidated).toBe(false)
  // A descendant inherits the pin; the machine-level reading may differ too: both refetch from their owners.
  expect(qc.getQueryState(['approvals', 'child'])?.isInvalidated).toBe(true)
  expect(qc.getQueryState(['approvals', null])?.isInvalidated).toBe(true)

  // A machine switch (`session` null) changes every unpinned session's reading: all refetch.
  qc.setQueryData(['approvals', 's'], after)
  applyApprovalsChanged(qc, { session: null, state: { global: false, session: false } })
  expect(qc.getQueryState(['approvals', 's'])?.isInvalidated).toBe(true)
})
