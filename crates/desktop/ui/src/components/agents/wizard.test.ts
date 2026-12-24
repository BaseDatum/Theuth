import { expect, test } from 'vitest'
import { ERR_ORG_CONTROL_CHARS, ERR_ORG_TOO_LONG, ORG_MAX_CHARS } from './org-groups'
import { type Draft, emptyDraft, firstInvalid, starterCharter, suggestName, toFile, validate, withCharter } from './wizard'

const draft = (x: Partial<Draft> = {}): Draft => ({ ...emptyDraft(), name: 'ops', title: 'Ops', body: 'You run prod.', ...x })
const roster = ['theuth', 'cto', 'sre']

test('identity: name is [a-z0-9-]{1,32}, not theuth, not taken; title required', () => {
  expect(validate('identity', draft(), roster)).toEqual({})
  expect(validate('identity', draft({ name: 'Ops' }), roster).name).toMatch(/lowercase/)
  expect(validate('identity', draft({ name: 'a'.repeat(33) }), roster).name).toBeDefined()
  expect(validate('identity', draft({ name: '' }), roster).name).toBeDefined()
  expect(validate('identity', draft({ name: 'theuth' }), roster).name).toMatch(/built-in/)
  expect(validate('identity', draft({ name: 'sre' }), roster).name).toMatch(/already/)
  expect(validate('identity', draft({ title: '  ' }), roster).title).toBeDefined()
})

test('role: manager must be theuth or on the roster, never itself', () => {
  expect(validate('role', draft({ reports_to: 'cto' }), roster)).toEqual({})
  expect(validate('role', draft({ reports_to: 'theuth' }), [])).toEqual({})
  expect(validate('role', draft({ reports_to: 'ghost' }), roster).reports_to).toBeDefined()
  expect(validate('role', draft({ name: 'cto', reports_to: 'cto' }), roster).reports_to).toMatch(/itself/)
})

test('budget: monthly needs an amount above zero and a 3-letter currency; none is always fine', () => {
  expect(validate('budget', draft(), roster)).toEqual({})
  expect(validate('budget', draft({ budget: { type: 'monthly', amount: 0, currency: 'USD' } }), roster).budget).toMatch(/above zero/)
  expect(validate('budget', draft({ budget: { type: 'monthly', amount: 5, currency: 'us' } }), roster).budget).toMatch(/currency/)
  expect(validate('budget', draft({ budget: { type: 'monthly', amount: 5, currency: 'EUR' } }), roster)).toEqual({})
})

test('charter cannot be empty; review aggregates every step; firstInvalid points at the earliest', () => {
  expect(validate('charter', draft({ body: ' \n' }), roster).body).toBeDefined()
  const bad = draft({ name: 'Bad Name', reports_to: 'ghost', body: '' })
  expect(Object.keys(validate('review', bad, roster)).sort()).toEqual(['body', 'name', 'reports_to'])
  expect(firstInvalid(bad, roster)).toBe('identity')
  expect(firstInvalid(draft({ body: '' }), roster)).toBe('charter')
  expect(firstInvalid(draft(), roster)).toBeNull()
})

test('hire copies the charter document into the body; an empty document fails the charter step', async () => {
  const seen: string[] = []
  const md = async (doc: string) => {
    seen.push(doc)
    return '# Ops\n\nYou run prod, carefully.\n\n'
  }
  const d = await withCharter(draft(), 'doc-1', md)
  expect(seen).toEqual(['doc-1'])
  expect(d.body).toBe('# Ops\n\nYou run prod, carefully.')
  expect(toFile(d, false).body).toBe(d.body)
  // Nothing resolved yet: the draft is untouched, nothing is fetched.
  expect(await withCharter(draft(), null, md)).toEqual(draft())
  expect(seen).toEqual(['doc-1'])
  // A document the user emptied does not hire.
  const empty = await withCharter(draft(), 'doc-2', async () => ' \n')
  expect(firstInvalid(empty, roster)).toBe('charter')
})

test('toFile trims, nulls empty optionals, and sets paused per the Hire button', () => {
  const f = toFile(draft({ title: ' Ops ', capabilities: '  ', model: '', effort: '' }), true)
  expect(f).toMatchObject({ name: 'ops', title: 'Ops', capabilities: null, model: null, effort: null, tools: null, paused: true, proposed_by: null })
  expect(toFile(draft(), false).paused).toBe(false)
})

test('suggestName slugs a title; starter charter names the role and the manager', () => {
  expect(suggestName('Chief of Staff!')).toBe('chief-of-staff')
  expect(suggestName('  ')).toBe('')
  expect(suggestName('x'.repeat(40))).toHaveLength(32)
  const c = starterCharter(draft({ title: 'SRE', reports_to: 'cto', capabilities: 'incidents' }))
  expect(c).toContain('# SRE')
  expect(c).toContain('reporting to cto')
  expect(c).toContain('## When to hand off to you\n\nincidents')
})

test('238: parallel streams defaults to 1, validates 1..=8 on runtime, and persists to AgentFile', () => {
  expect(emptyDraft().streams).toBe(1)
  expect(toFile(draft(), false).streams).toBe(1)
  for (const n of [1, 2, 4, 8]) {
    expect(validate('runtime', draft({ memory: 'log', streams: n }), roster)).toEqual({})
    expect(toFile(draft({ memory: 'log', streams: n }), false).streams).toBe(n)
  }
  expect(validate('runtime', draft({ memory: 'log', streams: 0 }), roster).streams).toMatch(/1 to 8/)
  expect(validate('runtime', draft({ memory: 'log', streams: 9 }), roster).streams).toMatch(/1 to 8/)
  expect(validate('runtime', draft({ memory: 'log', streams: 2.5 }), roster).streams).toMatch(/1 to 8/)
  expect(firstInvalid(draft({ memory: 'log', streams: 9 }), roster)).toBe('runtime')
})

test('255: org validates on role step and normalizes/omits cleanly in toFile', () => {
  expect('org' in emptyDraft()).toBe(false)
  expect(validate('role', draft({ org: '4aDay' }), roster)).toEqual({})
  expect(validate('role', draft({ org: 'x'.repeat(ORG_MAX_CHARS) }), roster)).toEqual({})
  expect(validate('role', draft({ org: 'x'.repeat(ORG_MAX_CHARS + 1) }), roster).org).toBe(ERR_ORG_TOO_LONG)
  expect(validate('role', draft({ org: 'a\nb' }), roster).org).toBe(ERR_ORG_CONTROL_CHARS)
  expect(firstInvalid(draft({ org: 'x'.repeat(ORG_MAX_CHARS + 1) }), roster)).toBe('role')
  expect(toFile(draft({ org: '  GSC  ' }), false).org).toBe('GSC')
  const blank = toFile(draft({ org: '   ' }), false)
  expect('org' in blank).toBe(false)
  expect(blank.org).toBeUndefined()
  const unset = toFile(draft(), false)
  expect('org' in unset).toBe(false)
})
