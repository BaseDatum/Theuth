import { expect, test } from 'vitest'
import { BOARD_KEY, type BoardStore, boardEntryRedirect, parseBoardSearch, recallBoard, rememberBoard, rememberOpenedTask, resolveView, takeOpenedTask } from './boardMemory'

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
