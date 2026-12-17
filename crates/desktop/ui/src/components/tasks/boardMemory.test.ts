import { expect, test, vi } from 'vitest'
import type { Task, TaskState } from '@/rpc/bindings/method.roster.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import { STATES, needsYou } from './helpers'
import {
  BOARD_KEY, type BoardSearch, type BoardStore, PRESETS, activePreset, applyBaseFilters, applyFilters, applyPreset, boardEntryRedirect, filterCount, hasOpenBlocker, parseBoardSearch, recallBoard,
  rememberBoard, rememberOpenedTask, resolveView, takeOpenedTask,
} from './boardMemory'

const store = (): BoardStore & { map: Map<string, string> } => {
  const map = new Map<string, string>()
  return { map, getItem: (k) => map.get(k) ?? null, setItem: (k, v) => void map.set(k, v) }
}

test('parseBoardSearch keeps the known keys and drops the rest', () => {
  expect(parseBoardSearch({ project: 'launch', owners: ['agent:ops'], engine: 'mini', states: ['review'], cancelled: true })).toEqual({
    project: 'launch', owners: ['agent:ops'], engine: 'mini', states: ['review'], cancelled: true,
  })
  expect(parseBoardSearch({ project: '' })).toEqual({ project: '' })
  expect(parseBoardSearch({ agent: '', engine: '' })).toEqual({})
  expect(parseBoardSearch({ state: 'nope' })).toEqual({})
  expect(parseBoardSearch({ cancelled: 'true' })).toEqual({})
  expect(parseBoardSearch({ cancelled: false })).toEqual({})
  expect(parseBoardSearch({ project: 1, agent: ['x'], engine: {}, state: 2, owners: 'x', projects: [1, ''] })).toEqual({})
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
  rememberBoard({ project: 'launch', states: ['review'] }, s)
  expect(s.map.get(BOARD_KEY)).toBe('{"project":"launch","states":["review"]}')
  expect(recallBoard(s)).toEqual({ project: 'launch', states: ['review'] })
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
  const remembered = { project: 'launch', states: ['review' as const] }
  expect(boardEntryRedirect('enter', {}, remembered)).toEqual(remembered)
  expect(boardEntryRedirect('enter', {}, {})).toBeNull()
  expect(boardEntryRedirect('enter', { project: '' }, remembered)).toBeNull()
  expect(boardEntryRedirect('enter', { owners: ['agent:ops'] }, remembered)).toBeNull()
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

test('parseBoardSearch keeps view=items/list/board and drops any other value', () => {
  expect(parseBoardSearch({ view: 'items' })).toEqual({ view: 'items' })
  expect(parseBoardSearch({ view: 'items', project: 'launch' })).toEqual({ view: 'items', project: 'launch' })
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
  // The items choice is remembered the same way, per Space.
  rememberBoard({ view: 'items' }, s, 'work')
  expect(s.map.get(`${BOARD_KEY}:work`)).toBe('{"view":"items"}')
  expect(recallBoard(s, 'work')).toEqual({ view: 'items' })
  expect(recallBoard(s)).toEqual({ project: 'launch', view: 'list' })
  s.map.set(BOARD_KEY, '{"view":"kanban"}')
  expect(recallBoard(s)).toEqual({})
})

test('a bare entry restores a remembered view even with no other filter', () => {
  expect(boardEntryRedirect('enter', {}, { view: 'list' })).toEqual({ view: 'list' })
  expect(boardEntryRedirect('enter', {}, { view: 'items' })).toEqual({ view: 'items' })
})

test('resolveView: an explicit URL or saved choice wins, otherwise the page opens on items (no device decides)', () => {
  expect(resolveView({}, {})).toBe('items')
  expect(resolveView({}, { view: 'items' })).toBe('items')
  expect(resolveView({ view: 'items' }, { view: 'list' })).toBe('items')
  expect(resolveView({ view: 'board' }, { view: 'items' })).toBe('board')
  expect(resolveView({}, { view: 'board' })).toBe('board')
  expect(resolveView({}, { view: 'list' })).toBe('list')
  expect(resolveView({ view: 'list' }, {})).toBe('list')
  expect(resolveView({ view: 'board' }, { view: 'list' })).toBe('board')
  // Filters alone are not a view choice.
  expect(resolveView({ project: 'launch' }, { project: 'sre' })).toBe('items')
})

// ---- 242: richer filters -------------------------------------------------------------------------------------------

test('states keeps known states once each, in column order; empty or junk is dropped', () => {
  expect(parseBoardSearch({ states: ['done', 'blocked', 'nope', 'done', 7] })).toEqual({ states: ['blocked', 'done'] })
  expect(parseBoardSearch({ states: ['cancelled', 'backlog'] })).toEqual({ states: ['backlog', 'cancelled'] })
  expect(parseBoardSearch({ states: [] })).toEqual({})
  expect(parseBoardSearch({ states: ['nope'] })).toEqual({})
  expect(parseBoardSearch({ states: 'done' })).toEqual({})
})

test('owners and projects keep non-empty text once each, in the order given; empty or junk is dropped', () => {
  expect(parseBoardSearch({ owners: ['user', 'agent:b', 'user', '', 3], projects: ['x', 'y', 'x'] })).toEqual({ owners: ['user', 'agent:b'], projects: ['x', 'y'] })
  expect(parseBoardSearch({ owners: [], projects: [''] })).toEqual({})
})

test('old `hide` reads as every state but those and is never written back', () => {
  const parsed = parseBoardSearch({ hide: ['done', 'cancelled'] })
  expect(parsed).toEqual({ states: ['backlog', 'todo', 'doing', 'review', 'blocked'] })
  expect('hide' in parsed).toBe(false)
  // every state hidden drops the filter rather than showing nothing
  expect(parseBoardSearch({ hide: [...STATES] })).toEqual({})
  // junk hide is ignored; hide plus states intersect; an empty intersection drops the filter
  expect(parseBoardSearch({ hide: ['nope'] })).toEqual({})
  expect(parseBoardSearch({ hide: ['done'], states: ['todo', 'done'] })).toEqual({ states: ['todo'] })
  expect(parseBoardSearch({ hide: ['done'], states: ['done'] })).toEqual({})
  // parsing is idempotent, so the router re-validating its own output changes nothing
  expect(parseBoardSearch(parsed as Record<string, unknown>)).toEqual(parsed)
})

test('old single `state` and `agent` become one-element lists, merged with the lists without duplicates', () => {
  expect(parseBoardSearch({ state: 'review', agent: 'agent:x' })).toEqual({ states: ['review'], owners: ['agent:x'] })
  expect(parseBoardSearch({ state: 'review', states: ['todo', 'review'], agent: 'agent:x', owners: ['user', 'agent:x'] })).toEqual({
    states: ['todo', 'review'], owners: ['user', 'agent:x'],
  })
  expect(parseBoardSearch({ state: 'nope', agent: '' })).toEqual({})
})

test('a saved board with `hide`, `state` or `agent` is converted by recallBoard, and written back in the new form', () => {
  const s = store()
  s.map.set(BOARD_KEY, '{"project":"sre","hide":["done","cancelled"],"view":"list"}')
  const recalled = recallBoard(s)
  expect(recalled).toEqual({ project: 'sre', states: ['backlog', 'todo', 'doing', 'review', 'blocked'], view: 'list' })
  rememberBoard(recalled, s)
  expect(s.map.get(BOARD_KEY)).not.toContain('hide')
  s.map.set(BOARD_KEY, '{"state":"review","agent":"agent:x"}')
  expect(recallBoard(s)).toEqual({ states: ['review'], owners: ['agent:x'] })
  s.map.set(BOARD_KEY, '{"hide":["backlog","todo","doing","review","blocked","done","cancelled"]}')
  expect(recallBoard(s)).toEqual({})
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
  const a: BoardSearch = { project: 'sre', states: ['todo', 'review'], owners: ['user'], projects: ['sre', 'ops'], unblocked: true, q: 'deploy', prio: ['urgent', 'high'], needsYou: true, view: 'list' }
  rememberBoard(a, s, 'space-a')
  rememberBoard({ states: ['backlog'] }, s, 'space-b')
  rememberBoard({ unblocked: true }, s)
  expect(recallBoard(s, 'space-a')).toEqual(a)
  expect(recallBoard(s, 'space-b')).toEqual({ states: ['backlog'] })
  expect(recallBoard(s)).toEqual({ unblocked: true })
  // a bare entry restores them, like `view`
  expect(boardEntryRedirect('enter', {}, recallBoard(s, 'space-a'))).toEqual(a)
})

test('recallBoard re-validates the new fields', () => {
  const s = store()
  s.map.set(BOARD_KEY, '{"states":["done","bogus"],"prio":["normal"],"q":" ","unblocked":false}')
  expect(recallBoard(s)).toEqual({ states: ['done'] })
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
  expect(search).toEqual({ states: ['backlog', 'todo', 'doing', 'review', 'done', 'cancelled'], unblocked: true })
  expect(ids(search)).toEqual(['todo-resolved', 'todo-free', DOING, 'review-me', 'review-other', 'done', 'backlog'])
  // the cancelled switch is separate: off, cancelled is out; on, it is back
  expect(ids({ ...search, cancelled: true })).toContain('cancelled')
})

test("applyFilters: 'unblocked' alone hides open blockers whatever the state, not the blocked state", () => {
  expect(ids({ unblocked: true })).toEqual(['todo-resolved', 'todo-free', DOING, 'review-me', 'review-other', 'done', 'backlog'])
  expect(ids({ states: ['backlog', 'todo', 'doing', 'review', 'done'] })).toEqual(['todo-open', 'todo-resolved', 'todo-free', DOING, 'review-me', 'review-other', 'done', 'backlog'])
})

test("applyFilters: 'Active' shows only todo, doing and review", () => {
  expect(ids(applyPreset({}, 'active'))).toEqual(['todo-open', 'todo-resolved', 'todo-free', DOING, 'review-me', 'review-other'])
})

test("applyFilters: 'Needs you' is what the queue counts: blocked on a decision or person, reviews you own", () => {
  expect(ids(applyPreset({}, 'needs-you'))).toEqual(['blocked-person', 'review-me'])
})

test('applyFilters: states are the ones to show; cancelled in states still needs the switch', () => {
  expect(ids({ states: ['todo', 'doing', 'review'] })).toEqual(['todo-open', 'todo-resolved', 'todo-free', DOING, 'review-me', 'review-other'])
  expect(ids({ states: ['review'] })).toEqual(['review-me', 'review-other'])
  expect(ids({ states: ['cancelled'] })).toEqual([])
  expect(ids({ cancelled: true, states: ['cancelled'] })).toEqual(['cancelled'])
  expect(ids({ cancelled: true, states: ['todo', 'doing', 'review'] })).not.toContain('cancelled')
  expect(ids({ cancelled: true })).toContain('cancelled')
})

test('applyFilters: owners and projects show only those; two owners show both; empty is everyone', () => {
  const rows = [
    task({ id: 'u', owner: { type: 'user' }, project: 'sre' }),
    task({ id: 'a', owner: { type: 'agent', name: 'backend-a' }, project: 'sre' }),
    task({ id: 'b', owner: { type: 'agent', name: 'qa' }, project: 'ops' }),
    task({ id: 'n', owner: { type: 'agent', name: 'qa' }, project: null }),
  ]
  const of = (s: BoardSearch) => applyFilters(rows, s, byId(rows)).map((t) => t.id)
  expect(of({ owners: ['agent:backend-a'] })).toEqual(['a'])
  expect(of({ owners: ['agent:backend-a', 'user'] })).toEqual(['u', 'a'])
  expect(of({ projects: ['ops'] })).toEqual(['b'])
  expect(of({ projects: ['ops', 'sre'], owners: ['agent:qa'] })).toEqual(['b'])
  expect(of({})).toEqual(['u', 'a', 'b', 'n'])
})

// The old preset semantics, kept here as the reference: `hide` states, then the same flags.
const oldHide = (hide: readonly string[], rest: { unblocked?: true; needsYou?: true } = {}) => (t: Task) =>
  !hide.includes(t.state) && !(rest.unblocked && hasOpenBlocker(t, byId(TASKS))) && (!rest.needsYou || needsYou(t))

test.each([
  ['active', oldHide(['backlog', 'blocked', 'done', 'cancelled'])],
  ['not-blocked', oldHide(['blocked'], { unblocked: true })],
  ['needs-you', oldHide([], { needsYou: true })],
] as const)('preset %s selects the same tasks as the old hide semantics', (id, old) => {
  for (const cancelled of [false, true]) {
    const expected = TASKS.filter((t) => (cancelled || t.state !== 'cancelled') && old(t)).map((t) => t.id)
    expect(ids({ ...applyPreset({}, id), ...(cancelled && { cancelled: true }) })).toEqual(expected)
  }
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

test('applyFilters composes with states, owners, machine and cancelled', () => {
  expect(ids({ states: ['todo'], unblocked: true })).toEqual(['todo-resolved', 'todo-free'])
  expect(ids({ owners: ['agent:writer'] })).toEqual(['review-other'])
  expect(ids({ states: ['todo'], q: 'triage', prio: ['urgent'], unblocked: true })).toEqual(['todo-free'])
  const homed = [task({ id: 'h', home: 'M' }), task({ id: 'n', home: 'N' })]
  expect(applyFilters(homed, { machine: 'M' }, byId(homed)).map((t) => t.id)).toEqual(['h'])
})

test('filterCount counts each active filter once; presets are those fields too', () => {
  expect(filterCount({})).toBe(0)
  expect(filterCount({ project: 'sre', machine: 'M', cancelled: true, view: 'list' })).toBe(0)
  expect(filterCount({ states: ['done', 'blocked'], owners: ['user', 'agent:x'], projects: ['a', 'b'], unblocked: true, q: 'x', prio: ['low'], needsYou: true })).toBe(7)
})

test('presets: applyPreset replaces the filter fields only; activePreset needs an exact match; q is not part of a preset', () => {
  expect(PRESETS.map((p) => p.id)).toEqual(['active', 'not-blocked', 'needs-you'])
  expect(applyPreset({}, 'active')).toEqual({ states: ['todo', 'doing', 'review'] })
  const base: BoardSearch = { project: 'sre', view: 'list', q: 'x', prio: ['low'], states: ['done'], owners: ['user'] }
  const notBlocked: TaskState[] = ['backlog', 'todo', 'doing', 'review', 'done', 'cancelled']
  expect(applyPreset(base, 'not-blocked')).toEqual({ project: 'sre', view: 'list', q: 'x', owners: ['user'], states: notBlocked, unblocked: true })
  expect(activePreset({})).toBeNull()
  expect(activePreset({ states: ['review', 'todo', 'doing'] })).toBe('active')
  expect(activePreset({ states: notBlocked, unblocked: true, project: 'sre', q: 'x' })).toBe('not-blocked')
  expect(activePreset({ needsYou: true })).toBe('needs-you')
  expect(activePreset({ states: notBlocked })).toBeNull()
  expect(activePreset({ states: ['todo', 'doing', 'review'], prio: ['high'] })).toBeNull()
  // an old saved "Active" / "Not blocked" board (hide lists) still lights its preset after parsing
  expect(activePreset(parseBoardSearch({ hide: ['backlog', 'blocked', 'done', 'cancelled'] }))).toBe('active')
  expect(activePreset(parseBoardSearch({ hide: ['blocked'], unblocked: true }))).toBe('not-blocked')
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
  const filtered = applyBaseFilters(rows, {}).filter((t) => t.owner.type === 'user')
  expect(applyFilters(filtered, { unblocked: true }, byId(rows))).toEqual([])
  expect(applyFilters(filtered, { unblocked: true }, byId(filtered)).map((t) => t.id)).toEqual(['mine'])
})

// ---- T-858: deep-link board filter params -----------------------------------------------------------------------------

test('parseBoardSearch parses repeated and comma-separated `state` values into `states`', () => {
  expect(parseBoardSearch({ state: ['doing', 'blocked'] })).toEqual({ states: ['doing', 'blocked'] })
  expect(parseBoardSearch({ state: 'doing,blocked' })).toEqual({ states: ['doing', 'blocked'] })
  expect(parseBoardSearch({ state: ['doing,review', 'blocked'] })).toEqual({ states: ['doing', 'review', 'blocked'] })
})

test('parseBoardSearch parses `owner` (single, repeated, comma-separated) and normalizes bare agent names', () => {
  expect(parseBoardSearch({ owner: 'frontend' })).toEqual({ owners: ['agent:frontend'] })
  expect(parseBoardSearch({ owner: 'agent:frontend' })).toEqual({ owners: ['agent:frontend'] })
  expect(parseBoardSearch({ owner: 'user' })).toEqual({ owners: ['user'] })
  expect(parseBoardSearch({ owner: 'you' })).toEqual({ owners: ['user'] })
  expect(parseBoardSearch({ owner: ['frontend', 'user'] })).toEqual({ owners: ['agent:frontend', 'user'] })
  expect(parseBoardSearch({ owner: 'frontend,qa' })).toEqual({ owners: ['agent:frontend', 'agent:qa'] })
})

test('parseBoardSearch parses `item` and applyFilters narrows tasks to that item', () => {
  expect(parseBoardSearch({ item: '01a27758-e599-70f1-a9d3-a2985edf273d' })).toEqual({
    item: '01a27758-e599-70f1-a9d3-a2985edf273d',
  })
  const rows = [
    task({ id: 'i1', item: 'item-a' }),
    task({ id: 'i2', item: 'item-b' }),
    task({ id: 'i3', item: null }),
  ]
  expect(applyFilters(rows, { item: 'item-a' }, byId(rows)).map((t) => t.id)).toEqual(['i1'])
  expect(filterCount({ item: 'item-a' })).toBe(1)
})

test('parseBoardSearch parses `blocked` (true -> blocked: true, false -> unblocked: true) and applyFilters matches blocked tasks', () => {
  expect(parseBoardSearch({ blocked: true })).toEqual({ blocked: true })
  expect(parseBoardSearch({ blocked: 'true' })).toEqual({ blocked: true })
  expect(parseBoardSearch({ blocked: false })).toEqual({ unblocked: true })
  expect(parseBoardSearch({ blocked: 'false' })).toEqual({ unblocked: true })
  expect(ids({ blocked: true })).toEqual(['blocked-person', 'blocked-task', 'todo-open'])
  expect(filterCount({ blocked: true })).toBe(1)
})

test('parseBoardSearch parses `include-done` and `include-cancelled` into states and cancelled', () => {
  expect(parseBoardSearch({ 'include-done': false })).toEqual({
    states: ['backlog', 'todo', 'doing', 'review', 'blocked'],
  })
  expect(parseBoardSearch({ 'include-done': true })).toEqual({})
  expect(parseBoardSearch({ state: ['doing', 'blocked'], 'include-done': true })).toEqual({
    states: ['doing', 'blocked', 'done'],
  })
  expect(parseBoardSearch({ state: ['doing', 'done'], 'include-done': false })).toEqual({
    states: ['doing'],
  })
  expect(parseBoardSearch({ 'include-cancelled': true })).toEqual({ cancelled: true })
  expect(parseBoardSearch({ state: ['doing'], 'include-cancelled': true })).toEqual({
    cancelled: true,
    states: ['doing', 'cancelled'],
  })
  expect(parseBoardSearch({ 'include-cancelled': false, cancelled: true })).toEqual({})
})

test('parseBoardSearch warns on unknown params and keeps them in the returned search without persisting them to storage', () => {
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
  try {
    const parsed = parseBoardSearch({ project: 'Theuth', mystery: 'abc', mock: '1' })
    expect(parsed).toEqual({ project: 'Theuth', mystery: 'abc', mock: '1' })
    expect(warn).toHaveBeenCalled()

    const s = store()
    rememberBoard(parsed, s)
    expect(JSON.parse(s.map.get(BOARD_KEY) ?? '{}')).toEqual({ project: 'Theuth' })
  } finally {
    warn.mockRestore()
  }
})
