import { expect, test } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import {
  BOARD_KEY, type BoardSearch, type BoardStore, PRESETS, activePreset, applyBaseFilters, applyFilters, applyPreset, boardEntryRedirect, filterCount, hasOpenBlocker, parseBoardSearch, recallBoard,
  rememberBoard, rememberOpenedTask, resolveView, takeOpenedTask,
} from './boardMemory'

const store = (): BoardStore & { map: Map<string, string> } => {
  const map = new Map<string, string>()
  return { map, getItem: (k) => map.get(k) ?? null, setItem: (k, v) => void map.set(k, v) }
}

test('parseBoardSearch keeps the known keys and drops the rest', () => {
  expect(parseBoardSearch({ project: 'launch', agent: 'agent:ops', engine: 'mini', state: 'review', cancelled: true })).toEqual({
    project: 'launch', agent: 'agent:ops', engine: 'mini', state: 'review', cancelled: true,
  })
  expect(parseBoardSearch({ project: '' })).toEqual({ project: '' })
  expect(parseBoardSearch({ agent: '', engine: '' })).toEqual({})
  expect(parseBoardSearch({ state: 'nope' })).toEqual({})
  expect(parseBoardSearch({ cancelled: 'true' })).toEqual({})
  expect(parseBoardSearch({ cancelled: false })).toEqual({})
  expect(parseBoardSearch({ project: 1, agent: ['x'], engine: {}, state: 2, mock: '1' })).toEqual({})
  expect(parseBoardSearch({})).toEqual({})
})

test('182: `machine` (a home engine id) is kept like the other filters, dropped when empty or not text', () => {
  expect(parseBoardSearch({ machine: 'X', engine: 'mini' })).toEqual({ machine: 'X', engine: 'mini' })
  expect(parseBoardSearch({ machine: '' })).toEqual({})
  expect(parseBoardSearch({ machine: 3 })).toEqual({})
  const s = store()
  rememberBoard({ machine: 'X' }, s)
  expect(recallBoard(s)).toEqual({ machine: 'X' })
})

test('rememberBoard / recallBoard round-trip through storage, {} included', () => {
  const s = store()
  rememberBoard({ project: 'launch', state: 'review' }, s)
  expect(s.map.get(BOARD_KEY)).toBe('{"project":"launch","state":"review"}')
  expect(recallBoard(s)).toEqual({ project: 'launch', state: 'review' })
  rememberBoard({}, s)
  expect(s.map.get(BOARD_KEY)).toBe('{}')
  expect(recallBoard(s)).toEqual({})
})

test('recallBoard re-validates and survives junk', () => {
  const s = store()
  expect(recallBoard(s)).toEqual({})
  s.map.set(BOARD_KEY, '{not json')
  expect(recallBoard(s)).toEqual({})
  s.map.set(BOARD_KEY, '[1,2]')
  expect(recallBoard(s)).toEqual({})
  s.map.set(BOARD_KEY, 'null')
  expect(recallBoard(s)).toEqual({})
  s.map.set(BOARD_KEY, '{"project":"sre","state":"bogus","agent":"","cancelled":"yes"}')
  expect(recallBoard(s)).toEqual({ project: 'sre' })
  const broken: BoardStore = {
    getItem: () => {
      throw new Error('private mode')
    },
    setItem: () => {
      throw new Error('private mode')
    },
  }
  expect(recallBoard(broken)).toEqual({})
  expect(() => rememberBoard({ project: 'x' }, broken)).not.toThrow()
  expect(recallBoard(null)).toEqual({})
  expect(() => rememberBoard({}, null)).not.toThrow()
})

test('boardEntryRedirect restores only a bare entry with something remembered', () => {
  const remembered = { project: 'launch', state: 'review' as const }
  expect(boardEntryRedirect('enter', {}, remembered)).toEqual(remembered)
  expect(boardEntryRedirect('enter', {}, {})).toBeNull()
  expect(boardEntryRedirect('enter', { project: '' }, remembered)).toBeNull()
  expect(boardEntryRedirect('enter', { agent: 'agent:ops' }, remembered)).toBeNull()
  expect(boardEntryRedirect('stay', {}, remembered)).toBeNull()
  expect(boardEntryRedirect('stay', { project: 'sre' }, remembered)).toBeNull()
  expect(boardEntryRedirect('preload', {}, remembered)).toBeNull()
})

test('takeOpenedTask returns the last opened task once', () => {
  expect(takeOpenedTask()).toBeNull()
  rememberOpenedTask('a')
  rememberOpenedTask('b')
  expect(takeOpenedTask()).toBe('b')
  expect(takeOpenedTask()).toBeNull()
})

test('parseBoardSearch keeps view=list/board and drops any other value', () => {
  expect(parseBoardSearch({ view: 'list' })).toEqual({ view: 'list' })
  expect(parseBoardSearch({ view: 'board', project: 'launch' })).toEqual({ view: 'board', project: 'launch' })
  expect(parseBoardSearch({ view: 'grid' })).toEqual({})
  expect(parseBoardSearch({ view: '' })).toEqual({})
  expect(parseBoardSearch({ view: true })).toEqual({})
  expect(parseBoardSearch({ view: ['list'] })).toEqual({})
})

test('the view survives a reload: rememberBoard then recallBoard, per Space', () => {
  const s = store()
  rememberBoard({ project: 'launch', view: 'list' }, s)
  expect(recallBoard(s)).toEqual({ project: 'launch', view: 'list' })
  rememberBoard({ view: 'board' }, s, 'work')
  expect(recallBoard(s, 'work')).toEqual({ view: 'board' })
  // The other Space keeps its own choice.
  expect(recallBoard(s)).toEqual({ project: 'launch', view: 'list' })
  expect(recallBoard(s, 'other')).toEqual({})
  s.map.set(BOARD_KEY, '{"view":"kanban"}')
  expect(recallBoard(s)).toEqual({})
})

test('a bare entry restores a remembered view even with no other filter', () => {
  expect(boardEntryRedirect('enter', {}, { view: 'list' })).toEqual({ view: 'list' })
})

test('resolveView: an explicit URL or saved choice wins, otherwise a phone gets the list', () => {
  expect(resolveView({}, {}, true)).toBe('list')
  expect(resolveView({}, {}, false)).toBe('board')
  expect(resolveView({}, { view: 'board' }, true)).toBe('board')
  expect(resolveView({}, { view: 'list' }, false)).toBe('list')
  expect(resolveView({ view: 'list' }, {}, false)).toBe('list')
  expect(resolveView({ view: 'board' }, { view: 'list' }, true)).toBe('board')
  // Filters alone are not a view choice.
  expect(resolveView({ project: 'launch' }, { project: 'sre' }, true)).toBe('list')
})

// ---- 242: richer filters -------------------------------------------------------------------------------------------

test('hide keeps known states once each, in column order; empty or junk is dropped', () => {
  expect(parseBoardSearch({ hide: ['done', 'blocked', 'nope', 'done', 7] })).toEqual({ hide: ['blocked', 'done'] })
  expect(parseBoardSearch({ hide: ['cancelled', 'backlog'] })).toEqual({ hide: ['backlog', 'cancelled'] })
  expect(parseBoardSearch({ hide: [] })).toEqual({})
  expect(parseBoardSearch({ hide: ['nope'] })).toEqual({})
  expect(parseBoardSearch({ hide: 'done' })).toEqual({})
})

test('unblocked and needsYou are only ever `true`', () => {
  expect(parseBoardSearch({ unblocked: true, needsYou: true })).toEqual({ unblocked: true, needsYou: true })
  expect(parseBoardSearch({ unblocked: false, needsYou: 'true' })).toEqual({})
  expect(parseBoardSearch({ unblocked: 1 })).toEqual({})
})

test('q is trimmed; empty, blank or non-text is dropped (a numeric q from a hand-typed URL becomes text)', () => {
  expect(parseBoardSearch({ q: '  deploy ' })).toEqual({ q: 'deploy' })
  expect(parseBoardSearch({ q: '' })).toEqual({})
  expect(parseBoardSearch({ q: '   ' })).toEqual({})
  expect(parseBoardSearch({ q: { a: 1 } })).toEqual({})
  expect(parseBoardSearch({ q: 404 })).toEqual({ q: '404' })
})

test('prio keeps the real priorities once each, most urgent first; there is no "normal"', () => {
  expect(parseBoardSearch({ prio: ['low', 'urgent', 'normal', 'low'] })).toEqual({ prio: ['urgent', 'low'] })
  expect(parseBoardSearch({ prio: ['normal'] })).toEqual({})
  expect(parseBoardSearch({ prio: [] })).toEqual({})
  expect(parseBoardSearch({ prio: 'high' })).toEqual({})
})

test('filters survive a reload: they round-trip per Space and one Space never sees the other', () => {
  const s = store()
  const a: BoardSearch = { project: 'sre', hide: ['blocked', 'done'], unblocked: true, q: 'deploy', prio: ['urgent', 'high'], needsYou: true, view: 'list' }
  rememberBoard(a, s, 'space-a')
  rememberBoard({ hide: ['backlog'] }, s, 'space-b')
  rememberBoard({ unblocked: true }, s)
  expect(recallBoard(s, 'space-a')).toEqual(a)
  expect(recallBoard(s, 'space-b')).toEqual({ hide: ['backlog'] })
  expect(recallBoard(s)).toEqual({ unblocked: true })
  // a bare entry restores them, like `view`
  expect(boardEntryRedirect('enter', {}, recallBoard(s, 'space-a'))).toEqual(a)
})

test('recallBoard re-validates the new fields', () => {
  const s = store()
  s.map.set(BOARD_KEY, '{"hide":["done","bogus"],"prio":["normal"],"q":" ","unblocked":false}')
  expect(recallBoard(s)).toEqual({ hide: ['done'] })
})

const task = (t: Partial<Task>): Task =>
  receiveComponent('method.roster.output.Task', {
    id: 'x', title: 't', brief: '', done_when: null, attachments: [], owner: { type: 'user' }, state: 'todo', reviewer: null, blockers: [], blocks: [], parent: null, project: null,
    where: null, home: null, harness: null, external: [], thread: null, checkout: null, schedule: null, created_by: 'user',
    created_ms: 0, updated_ms: 0, no_progress_count: 0, next_wake_after_ms: null, priority: 'medium', resolved_blockers: [], ...t,
  })

const byId = (ts: readonly Task[]): ReadonlyMap<string, Task> => new Map(ts.map((t) => [t.id, t]))

const uuid = (n: number): string => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`
const DOING = uuid(1)

const TASKS = [
  task({ id: 'blocked-person', title: 'Ask Sky about pricing', state: 'blocked', blockers: ['person:sky'], priority: 'high' }),
  task({ id: 'blocked-task', title: 'Wait for deploy', state: 'blocked', blockers: [DOING], priority: 'urgent' }),
  task({ id: 'todo-open', title: 'Draft the landing page', state: 'todo', blockers: [DOING], priority: 'low' }),
  task({ id: 'todo-resolved', title: 'Copy deck', state: 'todo', blockers: [], resolved_blockers: ['t0'], priority: 'medium' }),
  task({ id: 'todo-free', title: 'Triage alerts', state: 'todo', priority: 'urgent' }),
  task({ id: DOING, title: 'Fix the flaky DEPLOY', state: 'doing', priority: 'high' }),
  task({ id: 'review-me', title: 'Review runbook', state: 'review', owner: { type: 'user' } }),
  task({ id: 'review-other', title: 'Review notes', state: 'review', owner: { type: 'agent', name: 'writer' }, reviewer: { type: 'agent', name: 'ops' } }),
  task({ id: 'done', title: 'Release 0.9', state: 'done', priority: 'low' }),
  task({ id: 'backlog', title: 'Someday', state: 'backlog', priority: 'low' }),
  task({ id: 'cancelled', title: 'Old spike', state: 'cancelled' }),
]
const ids = (s: BoardSearch) => applyFilters(TASKS, s, byId(TASKS)).map((t) => t.id)

test("applyFilters: 'Not blocked' drops the blocked state AND any task with an open blocker, keeps the rest", () => {
  const search = applyPreset({}, 'not-blocked')
  expect(search).toEqual({ hide: ['blocked'], unblocked: true })
  expect(ids(search)).toEqual(['todo-resolved', 'todo-free', DOING, 'review-me', 'review-other', 'done', 'backlog'])
  // the cancelled switch is separate: off, cancelled is out; on, it is back
  expect(ids({ ...search, cancelled: true })).toContain('cancelled')
})

test("applyFilters: 'unblocked' alone hides open blockers whatever the state, not the blocked state", () => {
  expect(ids({ unblocked: true })).toEqual(['todo-resolved', 'todo-free', DOING, 'review-me', 'review-other', 'done', 'backlog'])
  expect(ids({ hide: ['blocked'] })).toEqual(['todo-open', 'todo-resolved', 'todo-free', DOING, 'review-me', 'review-other', 'done', 'backlog'])
})

test("applyFilters: 'Active' shows only todo, doing and review", () => {
  expect(ids(applyPreset({}, 'active'))).toEqual(['todo-open', 'todo-resolved', 'todo-free', DOING, 'review-me', 'review-other'])
})

test("applyFilters: 'Needs you' is what the queue counts: blocked on a decision or person, reviews you own", () => {
  expect(ids(applyPreset({}, 'needs-you'))).toEqual(['blocked-person', 'review-me'])
})

test('applyFilters: hide combinations, cancelled via hide equals the switch off', () => {
  expect(ids({ hide: ['done', 'backlog', 'blocked'] })).toEqual(['todo-open', 'todo-resolved', 'todo-free', DOING, 'review-me', 'review-other'])
  expect(ids({ cancelled: true, hide: ['cancelled'] })).toEqual(ids({}))
  expect(ids({ cancelled: true })).toContain('cancelled')
})

test('applyFilters: q is a case-insensitive title substring', () => {
  expect(ids({ q: 'deploy' })).toEqual(['blocked-task', DOING])
  expect(ids({ q: '  REVIEW ' })).toEqual(['review-me', 'review-other'])
  expect(ids({ q: 'zzz' })).toEqual([])
})

test('applyFilters: prio keeps only the listed priorities', () => {
  expect(ids({ prio: ['urgent'] })).toEqual(['blocked-task', 'todo-free'])
  expect(ids({ prio: ['urgent', 'high'] })).toEqual(['blocked-person', 'blocked-task', 'todo-free', DOING])
})

test('applyFilters composes with state, agent, machine and cancelled — a hidden state plus that state yields nothing', () => {
  expect(ids({ state: 'todo', unblocked: true })).toEqual(['todo-resolved', 'todo-free'])
  expect(ids({ state: 'blocked', hide: ['blocked'] })).toEqual([])
  expect(ids({ state: 'done', hide: ['blocked'] })).toEqual(['done'])
  expect(ids({ agent: 'agent:writer' })).toEqual(['review-other'])
  expect(ids({ state: 'todo', q: 'triage', prio: ['urgent'], unblocked: true })).toEqual(['todo-free'])
  const homed = [task({ id: 'h', home: 'M' }), task({ id: 'n', home: 'N' })]
  expect(applyFilters(homed, { machine: 'M' }, byId(homed)).map((t) => t.id)).toEqual(['h'])
})

test('filterCount counts each active filter once; presets are those fields too', () => {
  expect(filterCount({})).toBe(0)
  expect(filterCount({ project: 'sre', state: 'todo', view: 'list' })).toBe(0)
  expect(filterCount({ hide: ['done', 'blocked'], unblocked: true, q: 'x', prio: ['low'], needsYou: true })).toBe(6)
})

test('presets: applyPreset replaces the filter fields only; activePreset needs an exact match; q is not part of a preset', () => {
  expect(PRESETS.map((p) => p.id)).toEqual(['active', 'not-blocked', 'needs-you'])
  expect(applyPreset({}, 'active')).toEqual({ hide: ['backlog', 'blocked', 'done', 'cancelled'] })
  const base: BoardSearch = { project: 'sre', view: 'list', q: 'x', prio: ['low'], hide: ['done'] }
  expect(applyPreset(base, 'not-blocked')).toEqual({ project: 'sre', view: 'list', q: 'x', hide: ['blocked'], unblocked: true })
  expect(activePreset({})).toBeNull()
  expect(activePreset({ hide: ['cancelled', 'done', 'backlog', 'blocked'] })).toBe('active')
  expect(activePreset({ hide: ['blocked'], unblocked: true, project: 'sre', q: 'x' })).toBe('not-blocked')
  expect(activePreset({ needsYou: true })).toBe('needs-you')
  expect(activePreset({ hide: ['blocked'] })).toBeNull()
  expect(activePreset({ hide: ['blocked'], unblocked: true, prio: ['high'] })).toBeNull()
})

// 882: the engine counts a blocker as open only while its task exists and is not done/cancelled; the raw list keeps closed and deleted ones.
test("a done blocker still listed in `blockers` is not open: shown under 'Not blocked', not under 'Blocked by open tasks'", () => {
  const all = [
    task({ id: uuid(10), state: 'done' }),
    task({ id: uuid(11), state: 'cancelled' }),
    task({ id: uuid(12), state: 'doing' }),
    task({ id: 'after-done', title: 'after done', state: 'todo', blockers: [uuid(10)] }),
    task({ id: 'after-cancelled', title: 'after cancelled', state: 'todo', blockers: [uuid(11)] }),
    task({ id: 'mixed', title: 'one closed one open', state: 'todo', blockers: [uuid(10), uuid(12)] }),
  ]
  const notBlocked = applyFilters(all, applyPreset({}, 'not-blocked'), byId(all)).map((t) => t.id)
  expect(notBlocked).toContain('after-done')
  expect(notBlocked).toContain('after-cancelled')
  expect(notBlocked).not.toContain('mixed')
  expect(applyFilters(all, { unblocked: true }, byId(all)).map((t) => t.id)).toEqual([uuid(10), uuid(12), 'after-done', 'after-cancelled'])
  expect(hasOpenBlocker(all[3]!, byId(all))).toBe(false)
  expect(hasOpenBlocker(all[5]!, byId(all))).toBe(true)
})

test('a blocker whose task is gone from the full list is deleted, so closed (as the engine); person/decision blockers stay open', () => {
  const all = [
    task({ id: 'ghost-after', state: 'todo', blockers: [uuid(13)] }),
    task({ id: 'person-after', state: 'todo', blockers: ['person:sky'] }),
    task({ id: 'decision-after', state: 'todo', blockers: ['decision:d1'] }),
  ]
  expect(applyFilters(all, applyPreset({}, 'not-blocked'), byId(all)).map((t) => t.id)).toEqual(['ghost-after'])
  expect(hasOpenBlocker(all[1]!, byId(all))).toBe(true)
  expect(hasOpenBlocker(all[2]!, byId(all))).toBe(true)
})

test('the blocker lookup is the full task map, not the filtered rows: a blocker hidden by the bar still blocks', () => {
  const blocker = task({ id: uuid(14), state: 'doing', project: 'other' })
  const mine = task({ id: 'mine', state: 'todo', blockers: [uuid(14)], project: 'sre' })
  expect(applyFilters([mine], { unblocked: true }, byId([blocker, mine]))).toEqual([])
})

// The engine's `closed_task` (ledger.rs): a blocker is closed only when it is a UUID (no ':') naming a task that is done/cancelled or gone.
// Anything else — free text from `blocked {on}`, the harness's `no continuation`, `person:`/`decision:` refs — is open.
const blockedOn = (...blockers: string[]) => task({ id: 'subject', state: 'review', blockers })

test.each([
  ['the harness text `no continuation`', 'no continuation'],
  ['free text from `blocked {on}`', 'waiting on vendor reply'],
  ['a person ref', 'person:x'],
  ['a decision ref', 'decision:y'],
  ['free text that holds a colon but no UUID', 'see ticket: 42'],
  ['a UUID with a colon suffix', `${uuid(20)}:note`],
])('hasOpenBlocker: %s is open', (_name, b) => {
  expect(hasOpenBlocker(blockedOn(b), byId([]))).toBe(true)
})

test.each(['todo', 'doing', 'review', 'blocked', 'backlog'] as const)('hasOpenBlocker: a UUID task in %s is open', (state) => {
  const dep = task({ id: uuid(21), state })
  expect(hasOpenBlocker(blockedOn(dep.id), byId([dep]))).toBe(true)
})

test.each(['done', 'cancelled'] as const)('hasOpenBlocker: a %s UUID task is closed', (state) => {
  const dep = task({ id: uuid(22), state })
  expect(hasOpenBlocker(blockedOn(dep.id), byId([dep]))).toBe(false)
})

test('hasOpenBlocker: a UUID missing from the map is a deleted task, closed', () => {
  expect(hasOpenBlocker(blockedOn(uuid(23)), byId([]))).toBe(false)
})

test('hasOpenBlocker: an uppercase UUID is still a UUID (Uuid::parse_str is case-insensitive)', () => {
  const dep = task({ id: 'ABCDEF01-0000-4000-8000-000000000024', state: 'done' })
  expect(hasOpenBlocker(blockedOn(dep.id), byId([dep]))).toBe(false)
  expect(hasOpenBlocker(blockedOn(dep.id), byId([]))).toBe(false)
})

test('hasOpenBlocker: one open blocker among closed ones keeps the task blocked', () => {
  const done = task({ id: uuid(25), state: 'done' })
  expect(hasOpenBlocker(blockedOn(done.id, 'no continuation'), byId([done]))).toBe(true)
})

test("applyFilters: 'Not blocked' hides a review row whose blocker is free text (kept across Blocked → Review)", () => {
  const all = [task({ id: 'r1', state: 'review', blockers: ['no continuation'] }), task({ id: 'r2', state: 'review', blockers: ['waiting on vendor reply'] }), task({ id: 'r3', state: 'review' })]
  expect(applyFilters(all, applyPreset({}, 'not-blocked'), byId(all)).map((t) => t.id)).toEqual(['r3'])
})

test('byId built from the filtered rows loses a hidden blocker: the failure mode the board must avoid (it passes the full map)', () => {
  const blocker = task({ id: uuid(26), state: 'doing', owner: { type: 'agent', name: 'writer' } })
  const mine = task({ id: 'mine', state: 'todo', blockers: [uuid(26)], owner: { type: 'user' } })
  const rows = [blocker, mine]
  const filtered = applyBaseFilters(rows, { agent: 'user' })
  expect(applyFilters(filtered, { agent: 'user', unblocked: true }, byId(rows))).toEqual([])
  expect(applyFilters(filtered, { agent: 'user', unblocked: true }, byId(filtered)).map((t) => t.id)).toEqual(['mine'])
})
