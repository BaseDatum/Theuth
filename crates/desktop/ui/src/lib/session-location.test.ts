import { expect, test } from 'vitest'
import { locationName, rowMachineName, sessionLocation } from './session-location'

const mesh = { self_id: 'me', self_name: '333', peers: [{ id: 'p50', name: 'P50' }, { id: 'box', name: 'Box' }] }
const here = { here: true, owner: 'me' }

test('a node child runs where its proxy row says, and keeps the record engine as home', () => {
  expect(sessionLocation({ ...here, remote_engine: 'p50' }, 'P50', mesh)).toEqual({ engine: 'p50', home: 'me', owned: false, node: true })
  // The same record replicated to a third engine: still runs on the node, the record is the caller's.
  expect(sessionLocation({ here: false, owner: 'box', remote_engine: 'p50' }, 'P50', mesh)).toEqual({ engine: 'p50', home: 'box', owned: true, node: true })
  // A harness hosted on a node (`omp@P50`) runs there too, though it is no node child.
  expect(sessionLocation({ ...here, remote_engine: 'p50' }, 'omp@P50', mesh)).toMatchObject({ engine: 'p50', node: false })
})

test('a chat homed on another engine runs at its owner; no home to mention', () => {
  expect(sessionLocation({ here: false, owner: 'p50' }, null, mesh)).toEqual({ engine: 'p50', home: null, owned: true, node: false })
})

test('an older engine without remote_engine: a bare agent naming a roster machine is the node', () => {
  expect(sessionLocation(here, 'P50', mesh)).toMatchObject({ engine: 'p50', home: 'me', node: true })
  expect(sessionLocation(undefined, 'P50', mesh)).toMatchObject({ engine: 'p50' })
})

test('a local session, a harness chat here, a lone engine and this engine\'s own id are all here', () => {
  expect(sessionLocation(here, null, mesh)).toEqual({ engine: null, home: null, owned: false, node: false })
  expect(sessionLocation(here, 'omp', mesh)).toMatchObject({ engine: null })
  expect(sessionLocation({ here: true, owner: '' }, null, undefined)).toMatchObject({ engine: null })
  expect(sessionLocation({ ...here, remote_engine: 'me' }, 'x', mesh)).toMatchObject({ engine: null, home: null })
  expect(sessionLocation({ here: false, owner: '' }, null, mesh)).toMatchObject({ engine: null })
  expect(sessionLocation(undefined, null, mesh)).toMatchObject({ engine: null, owned: false })
})

test('names: this engine\'s own for here, the roster\'s for a peer, a short id for a stranger', () => {
  expect(locationName({ engine: null }, mesh)).toBe('333')
  expect(locationName({ engine: 'p50' }, mesh)).toBe('P50')
  expect(locationName({ engine: 'me' }, mesh)).toBe('333')
  expect(locationName({ engine: 'abcdefghijkl' }, mesh)).toBe('abcdefgh')
})

test('the sidebar chip: only on a mesh of two or more machines, only for a machine the roster names', () => {
  expect(rowMachineName({ engine: null }, mesh)).toBe('333')
  expect(rowMachineName({ engine: 'p50' }, mesh)).toBe('P50')
  expect(rowMachineName({ engine: 'gone' }, mesh)).toBeUndefined()
  expect(rowMachineName({ engine: null }, { ...mesh, peers: [] })).toBeUndefined()
  expect(rowMachineName({ engine: null }, undefined)).toBeUndefined()
})
