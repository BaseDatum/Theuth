import '../components/settings/test-dom'
import { beforeEach, expect, test } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import { routinesFixture } from './routines-fixture'

const mesh = { self_id: 'eng-self', self_name: 'mac-1', peers: [{ id: 'eng-peer', name: 'build-A' }] }
const fixture = () => routinesFixture({ mesh_status: async () => mesh } as unknown as Api)

beforeEach(() => localStorage.setItem('routines-fixture', '1'))

test('h) the fixture lists an unpinned routine; pin_schedule pins it, an unknown engine is the engine\'s refusal', async () => {
  const api = fixture()
  const unpinned = (await api.list_schedules()).filter((s) => s.unpinned)
  expect(unpinned.map((s) => [s.name, s.engine])).toEqual([['weekly-report', null]])
  await expect(api.pin_schedule('weekly-report', 'eng-gone')).rejects.toThrow('engine: unknown engine `eng-gone` — pick one of: mac-1, build-A')
  await expect(api.pin_schedule('nope', null)).rejects.toThrow('no such schedule')
  const pinned = await api.pin_schedule('weekly-report', null)
  expect([pinned.unpinned, pinned.engine]).toEqual([false, 'eng-self'])
  expect((await api.list_schedules()).some((s) => s.unpinned)).toBe(false)
})
