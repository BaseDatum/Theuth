import { expect, test } from 'vitest'
import { isMachineName, machineNames, placement, realModel, runsOn } from './remote-model'

const mesh = { self_id: 'me', self_name: 'eng-lead', peers: [{ id: 'p50', name: 'P50' }, { id: 'box', name: 'Box' }] }

test('machine names are the roster\'s peers and this engine; matching ignores case and padding', () => {
  expect(machineNames(mesh)).toEqual(['eng-lead', 'P50', 'Box'])
  expect(machineNames(undefined)).toEqual([])
  expect(isMachineName(' p50 ', machineNames(mesh))).toBe(true)
  expect(isMachineName('anthropic/claude-opus-5-5', machineNames(mesh))).toBe(false)
})

test('realModel: blank and machine names are no model', () => {
  const names = machineNames(mesh)
  expect(realModel('anthropic/claude-opus-5-5', names)).toBe('anthropic/claude-opus-5-5')
  expect(realModel('P50', names)).toBeUndefined()
  expect(realModel('', names)).toBeUndefined()
  expect(realModel(null, names)).toBeUndefined()
})

test('placement: a bare node name is a node child (by the row\'s remote_engine, or the roster for an old engine); a harness, a local chat and an owner-elsewhere chat are not', () => {
  const here = { here: true, owner: 'me' }
  expect(placement({ ...here, remote_engine: 'p50' }, 'P50', mesh)).toMatchObject({ node: true, machine: 'P50', engine: 'p50' })
  expect(placement(here, 'P50', mesh)).toMatchObject({ node: true, machine: 'P50', engine: 'p50' })
  expect(placement({ ...here, remote_engine: 'zz' }, 'lab', mesh)).toMatchObject({ node: true, machine: 'lab', engine: 'zz' })
  expect(placement({ ...here, remote_engine: 'p50' }, 'omp@P50', mesh)).toMatchObject({ node: false, machine: null })
  expect(placement(here, 'omp', mesh)).toMatchObject({ node: false, machine: null })
  expect(placement(here, null, mesh)).toMatchObject({ node: false, machine: null, engine: null })
  expect(placement({ here: false, owner: 'p50' }, null, mesh)).toMatchObject({ node: false, machine: 'P50', engine: 'p50' })
  expect(placement(undefined, null, undefined)).toMatchObject({ node: false, machine: null, names: [] })
})

test('runsOn: the header badge\'s machine — a node child\'s node, a remote-owned chat\'s owner, nothing for a local or harness chat', () => {
  const here = { here: true, owner: 'me' }
  expect(runsOn({ ...here, remote_engine: 'p50' }, 'P50', mesh)).toEqual({ engine: 'p50', owned: false })
  expect(runsOn({ here: false, owner: 'p50' }, null, mesh)).toEqual({ engine: 'p50', owned: true })
  expect(runsOn(here, null, mesh)).toBeUndefined()
  expect(runsOn(here, 'omp', mesh)).toBeUndefined()
  expect(runsOn(undefined, 'P50', mesh)).toMatchObject({ engine: 'p50' })
})
