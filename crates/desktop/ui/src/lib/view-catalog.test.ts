import { expect, test } from 'vitest'
import { availableViews, validateViewPath } from './view-catalog'

test('the Artifacts view opens the Library with its Artifacts chip; old /artifacts paths and artifact details stay valid', () => {
  const views = availableViews()
  const artifacts = views.find((v) => v.title === 'Artifacts')
  expect(artifacts?.path).toBe('/library?type=artifact')
  expect(artifacts?.detail_template).toBe('/artifacts/<callId>')
  expect(views.some((v) => v.path === '/artifacts')).toBe(false)
  expect(validateViewPath('/library?type=artifact')).toEqual({ ok: true, normalized: '/library?type=artifact' })
  expect(validateViewPath('/artifacts').ok).toBe(true)
  expect(validateViewPath('/artifacts/call-1').ok).toBe(true)
})

test('T-814: Activity and Costs stay valid deep-link views grouped under agents', () => {
  const views = availableViews()
  expect(views.find((v) => v.path === '/activity')).toMatchObject({ title: 'Activity', group: 'agents' })
  expect(views.find((v) => v.path === '/costs')).toMatchObject({ title: 'Costs', group: 'agents' })
  expect(validateViewPath('/activity')).toEqual({ ok: true, normalized: '/activity' })
  expect(validateViewPath('/costs')).toEqual({ ok: true, normalized: '/costs' })
  expect(validateViewPath('/costs?range=7d')).toEqual({ ok: true, normalized: '/costs?range=7d' })
})
