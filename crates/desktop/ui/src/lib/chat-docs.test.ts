import { expect, test } from 'vitest'
import type { Entry, ToolResult } from '@/store/sessions'
import { DOC_DASH_KINDS } from './chat-docs-types'
import { collectSessionDocs } from './chat-docs'

type ToolEntry = Extract<Entry, { kind: 'tool' }>
type UserEntry = Extract<Entry, { kind: 'user' }>

const ok = (output: string): ToolResult => ({ output, isError: false, files: [] })
const err = (output: string): ToolResult => ({ output, isError: true, files: [] })

const tool = (
  id: string,
  name: string,
  args: unknown,
  opts: { result?: ToolResult; callId?: string; child?: boolean; pending?: boolean; at?: number } = {},
): ToolEntry => ({
  id,
  kind: 'tool',
  callId: opts.callId ?? `call_${id}`,
  name,
  args,
  pending: opts.pending ?? false,
  child: opts.child ?? false,
  ...(opts.result !== undefined ? { result: opts.result } : {}),
  ...(opts.at !== undefined ? { at: opts.at } : {}),
})

const user = (id: string, text: string, at?: number): UserEntry => ({
  id,
  kind: 'user',
  text,
  ...(at !== undefined ? { at } : {}),
})

test('empty transcript returns every dash kind as an empty array', () => {
  const docs = collectSessionDocs([])
  expect(Object.keys(docs).sort()).toEqual([...DOC_DASH_KINDS].sort())
  for (const kind of DOC_DASH_KINDS) {
    expect(docs[kind]).toEqual([])
  }
})

test('note tools: doc_create, edit tools, doc_read, and show_note', () => {
  const entries: Entry[] = [
    tool('e1', 'doc_create', { title: 'Spec Draft' }, { result: ok('created note n1 (theuth://notes/n1)'), at: 100 }),
    tool('e2', 'doc_insert', { doc: 'n2', markdown: 'hi' }, { result: ok('inserted'), at: 200 }),
    tool('e3', 'doc_replace', { doc: 'n3', blocks: ['b1'], markdown: 'x' }, { result: ok('replaced'), at: 300 }),
    tool('e4', 'doc_delete', { doc: 'n4', blocks: ['b1'] }, { result: ok('removed'), at: 400 }),
    tool('e5', 'doc_move', { doc: 'n5', block: 'b1' }, { result: ok('moved'), at: 500 }),
    tool('e6', 'doc_read', { doc: 'n6' }, { result: ok('# Title'), at: 600 }),
    tool(
      'e7',
      'show_note',
      { doc: 'n7' },
      { result: ok('note view opened · Release Checklist · tile note:n7\ntheuth://notes/n7'), at: 700 },
    ),
  ]

  const docs = collectSessionDocs(entries)
  expect(docs.note).toEqual([
    { kind: 'note', id: 'n7', title: 'Release Checklist', action: 'opened', entryId: 'e7', at: 700 },
    { kind: 'note', id: 'n6', title: 'n6', action: 'opened', entryId: 'e6', at: 600 },
    { kind: 'note', id: 'n5', title: 'n5', action: 'edited', entryId: 'e5', at: 500 },
    { kind: 'note', id: 'n4', title: 'n4', action: 'edited', entryId: 'e4', at: 400 },
    { kind: 'note', id: 'n3', title: 'n3', action: 'edited', entryId: 'e3', at: 300 },
    { kind: 'note', id: 'n2', title: 'n2', action: 'edited', entryId: 'e2', at: 200 },
    { kind: 'note', id: 'n1', title: 'Spec Draft', action: 'created', entryId: 'e1', at: 100 },
  ])
  expect(docs.board).toEqual([])
})

test('board vs note disambiguation via doc_create kind and meta.notes', () => {
  const entries: Entry[] = [
    tool('e1', 'doc_create', { kind: 'board', title: 'Sprint Board' }, { result: ok('created board b1 (theuth://notes/b1)'), at: 100 }),
    tool('e2', 'doc_insert', { doc: 'b1', markdown: '## Doing' }, { result: ok('ok'), at: 200 }),
    tool('e3', 'doc_read', { doc: 'b2' }, { result: ok('...'), at: 300 }),
    tool('e4', 'doc_replace', { doc: 'n1', blocks: ['a'], markdown: 'x' }, { result: ok('ok'), at: 400 }),
  ]

  // Without meta.notes: b1 stays in board because doc_create made it a board; b2 defaults to note.
  const withoutMeta = collectSessionDocs(entries)
  expect(withoutMeta.board).toEqual([
    { kind: 'board', id: 'b1', title: 'Sprint Board', action: 'created', entryId: 'e2', at: 200 },
  ])
  expect(withoutMeta.note.map((d) => d.id)).toEqual(['n1', 'b2'])

  // With meta.notes: b2 resolves to board with its title, n1 stays note with its title.
  const withMeta = collectSessionDocs(entries, {
    notes: [
      { id: 'b2', kind: 'board', title: 'Roadmap Board' },
      { id: 'n1', kind: 'note', title: 'Meeting Notes' },
    ],
  })
  expect(withMeta.board).toEqual([
    { kind: 'board', id: 'b2', title: 'Roadmap Board', action: 'opened', entryId: 'e3', at: 300 },
    { kind: 'board', id: 'b1', title: 'Sprint Board', action: 'created', entryId: 'e2', at: 200 },
  ])
  expect(withMeta.note).toEqual([
    { kind: 'note', id: 'n1', title: 'Meeting Notes', action: 'edited', entryId: 'e4', at: 400 },
  ])
})

test('doc tools ignore knowledge/source/meeting prefixes and map notebook:<id> to notebook opened', () => {
  const entries: Entry[] = [
    tool('e1', 'doc_read', { doc: 'knowledge:arch/decisions' }, { result: ok('...'), at: 100 }),
    tool('e2', 'doc_replace', { doc: 'source:src_1', blocks: ['a'], markdown: 'x' }, { result: ok('...'), at: 200 }),
    tool('e3', 'show_note', { doc: 'meeting:mtg_1' }, { result: ok('...'), at: 300 }),
    tool('e4', 'doc_read', { doc: 'notebook:nb_42' }, { result: ok('Notebook description'), at: 400 }),
  ]

  const docs = collectSessionDocs(entries, {
    notebooks: [{ id: 'nb_42', title: 'Research Hub' }],
  })
  expect(docs.note).toEqual([])
  expect(docs.board).toEqual([])
  expect(docs.notebook).toEqual([
    { kind: 'notebook', id: 'nb_42', title: 'Research Hub', action: 'opened', entryId: 'e4', at: 400 },
  ])
})

test('whiteboard tools: create (text and JSON), edit tools, show_whiteboard, wb_read, and meta.whiteboards merge', () => {
  const entries: Entry[] = [
    tool(
      'e1',
      'wb_create',
      { title: 'Checkout "ideas"' },
      {
        result: ok(
          'created whiteboard "Checkout \\"ideas\\"" wb1 — show it to the user with show_whiteboard("wb1")\ntheuth://whiteboards/wb1\n0 cards',
        ),
        at: 100,
      },
    ),
    tool('e2', 'wb_create', {}, { result: ok(JSON.stringify({ whiteboard: 'wb2', title: 'System Map' })), at: 200 }),
    tool('e3', 'wb_place', { whiteboard: 'wb3', kind: 'sticky' }, { result: ok('placed'), at: 300 }),
    tool('e4', 'wb_update', { whiteboard: 'wb4' }, { result: ok('updated'), at: 400 }),
    tool('e5', 'wb_link', { whiteboard: 'wb5' }, { result: ok('linked'), at: 500 }),
    tool('e6', 'wb_frame', { whiteboard: 'wb6' }, { result: ok('framed'), at: 600 }),
    tool('e7', 'wb_dim', { whiteboard: 'wb7' }, { result: ok('dimmed'), at: 700 }),
    tool('e8', 'wb_remove', { whiteboard: 'wb8' }, { result: ok('removed'), at: 800 }),
    tool('e9', 'wb_resolve', { whiteboard: 'wb9' }, { result: ok('resolved'), at: 900 }),
    tool(
      'e10',
      'show_whiteboard',
      { whiteboard: 'wb10' },
      { result: ok('opened whiteboard "Design Crit"\ntheuth://whiteboards/wb10\n4 cards'), at: 1000 },
    ),
    tool('e11', 'wb_read', { whiteboard: 'wb11' }, { result: ok('outline'), at: 1100 }),
    // Missing args.whiteboard on edit tool is ignored gracefully
    tool('e12', 'wb_place', { kind: 'sticky' }, { result: ok('placed'), at: 1200 }),
  ]

  const docs = collectSessionDocs(entries, {
    whiteboards: [
      { doc: 'wb1', title: 'Renamed Checkout' },
      { doc: 'wb_bound', title: 'Bound Canvas' },
    ],
  })

  expect(docs.whiteboard.map((w) => [w.id, w.title, w.action, w.entryId])).toEqual([
    ['wb11', 'wb11', 'opened', 'e11'],
    ['wb10', 'Design Crit', 'opened', 'e10'],
    ['wb9', 'wb9', 'edited', 'e9'],
    ['wb8', 'wb8', 'edited', 'e8'],
    ['wb7', 'wb7', 'edited', 'e7'],
    ['wb6', 'wb6', 'edited', 'e6'],
    ['wb5', 'wb5', 'edited', 'e5'],
    ['wb4', 'wb4', 'edited', 'e4'],
    ['wb3', 'wb3', 'edited', 'e3'],
    ['wb2', 'System Map', 'created', 'e2'],
    ['wb1', 'Renamed Checkout', 'created', 'e1'],
    ['wb_bound', 'Bound Canvas', 'opened', undefined],
  ])
})

test('deck tools: create, all edit tools, all open tools, and deck_id path normalization', () => {
  const entries: Entry[] = [
    tool('e1', 'deck_create', { title: 'Workspace Pulse' }, { result: ok('Created Deck "Workspace Pulse" (dk1) — 3 sections'), at: 100 }),
    tool('e2', 'deck_section_add', { deck_id: 'dk2' }, { result: ok('added'), at: 200 }),
    tool('e3', 'deck_section_patch', { deck_id: 'dk3' }, { result: ok('patched'), at: 300 }),
    tool('e4', 'deck_section_move', { deck_id: 'dk4' }, { result: ok('moved'), at: 400 }),
    tool('e5', 'deck_section_archive', { deck_id: 'dk5' }, { result: ok('archived'), at: 500 }),
    tool('e6', 'deck_section_delete', { deck_id: 'dk6' }, { result: ok('deleted'), at: 600 }),
    tool('e7', 'deck_script_propose', { deck_id: 'dk7' }, { result: ok('proposed'), at: 700 }),
    tool('e8', 'deck_archived_purge', { deck_id: 'dk8' }, { result: ok('purged'), at: 800 }),
    tool('e9', 'deck_read', { deck_id: '/decks/dk9' }, { result: ok('...'), at: 900 }),
    tool('e10', 'deck_render', { deck_id: 'theuth://decks/dk10' }, { result: ok('...'), at: 1000 }),
    tool('e11', 'deck_focus', { deck_id: 'dk11' }, { result: ok('...'), at: 1100 }),
    tool('e12', 'deck_runtime', { deck_id: 'dk12' }, { result: ok('...'), at: 1200 }),
    tool('e13', 'deck_interact', { deck_id: 'dk13' }, { result: ok('...'), at: 1300 }),
    tool('e14', 'deck_script_check', { deck_id: 'dk14' }, { result: ok('...'), at: 1400 }),
    tool('e15', 'deck_script_read', { deck_id: 'dk15' }, { result: ok('...'), at: 1500 }),
    tool('e16', 'deck_script_run', { deck_id: 'dk16' }, { result: ok('...'), at: 1600 }),
    tool(
      'e17',
      'show_deck',
      { deck_id: 'dk17' },
      { result: ok('view opened · Telemetry · /decks/dk17 · tile leaf1'), at: 1700 },
    ),
  ]

  const docs = collectSessionDocs(entries)
  expect(docs.deck.map((d) => [d.id, d.title, d.action])).toEqual([
    ['dk17', 'Telemetry', 'opened'],
    ['dk16', 'dk16', 'opened'],
    ['dk15', 'dk15', 'opened'],
    ['dk14', 'dk14', 'opened'],
    ['dk13', 'dk13', 'opened'],
    ['dk12', 'dk12', 'opened'],
    ['dk11', 'dk11', 'opened'],
    ['dk10', 'dk10', 'opened'],
    ['dk9', 'dk9', 'opened'],
    ['dk8', 'dk8', 'edited'],
    ['dk7', 'dk7', 'edited'],
    ['dk6', 'dk6', 'edited'],
    ['dk5', 'dk5', 'edited'],
    ['dk4', 'dk4', 'edited'],
    ['dk3', 'dk3', 'edited'],
    ['dk2', 'dk2', 'edited'],
    ['dk1', 'Workspace Pulse', 'created'],
  ])
})

test('notebook tools: create, add/remove, doc_create with args.notebook, get, show_view, and boundNotebook', () => {
  const entries: Entry[] = [
    tool('e1', 'notebook_create', { title: 'Q4 Research' }, { result: ok('created notebook nb1 (theuth://notebooks/nb1)\n'), at: 100 }),
    tool('e2', 'notebook_add', { notebook: 'nb2', item: 'n1' }, { result: ok('added'), at: 200 }),
    tool('e3', 'notebook_remove', { notebook: 'nb3', item: 'n1' }, { result: ok('removed'), at: 300 }),
    tool(
      'e4',
      'doc_create',
      { title: 'Summary Note', notebook: 'nb4' },
      { result: ok('created note n_in_nb (theuth://notes/n_in_nb)'), at: 400 },
    ),
    tool('e5', 'notebook_get', { id: 'nb5' }, { result: ok('...'), at: 500 }),
    tool(
      'e6',
      'show_view',
      { path: '/notebooks/nb6?tab=sources' },
      { result: ok('view opened · Reading List · /notebooks/nb6?tab=sources · tile leaf2'), at: 600 },
    ),
    // Non-notebook show_view paths and /notebooks index are ignored
    tool('e7', 'show_view', { path: '/notebooks' }, { result: ok('view opened · Notebooks · /notebooks · tile leaf3'), at: 700 }),
    tool('e8', 'show_view', { path: '/settings' }, { result: ok('view opened · Settings · /settings · tile leaf4'), at: 800 }),
  ]

  const docs = collectSessionDocs(entries, {
    notebooks: [{ doc: { id: 'nb_bound', title: 'Bound Notebook' } }],
    boundNotebook: 'nb_bound',
  })

  expect(docs.note).toEqual([
    { kind: 'note', id: 'n_in_nb', title: 'Summary Note', action: 'created', entryId: 'e4', at: 400 },
  ])
  expect(docs.notebook).toEqual([
    { kind: 'notebook', id: 'nb6', title: 'Reading List', action: 'opened', entryId: 'e6', at: 600 },
    { kind: 'notebook', id: 'nb5', title: 'nb5', action: 'opened', entryId: 'e5', at: 500 },
    { kind: 'notebook', id: 'nb4', title: 'nb4', action: 'edited', entryId: 'e4', at: 400 },
    { kind: 'notebook', id: 'nb3', title: 'nb3', action: 'edited', entryId: 'e3', at: 300 },
    { kind: 'notebook', id: 'nb2', title: 'nb2', action: 'edited', entryId: 'e2', at: 200 },
    { kind: 'notebook', id: 'nb1', title: 'Q4 Research', action: 'created', entryId: 'e1', at: 100 },
    { kind: 'notebook', id: 'nb_bound', title: 'Bound Notebook', action: 'opened' },
  ])
})

test('python-runtime child tool calls (callId "<parent>.<n>", child: true) are collected like direct calls', () => {
  const entries: Entry[] = [
    tool('p0', 'python', { code: 'await doc_create(...)' }, { callId: 'py1', result: ok('done'), at: 100 }),
    tool('p1', 'doc_create', { title: 'From Python' }, { callId: 'py1.0', child: true, result: ok('created note n_py (theuth://notes/n_py)'), at: 110 }),
    tool('p2', 'wb_place', { whiteboard: 'wb_py' }, { callId: 'py1.1', child: true, result: ok('placed'), at: 120 }),
    tool('p3', 'deck_read', { deck_id: 'dk_py' }, { callId: 'py1.2', child: true, result: ok('...'), at: 130 }),
    tool('p4', 'notebook_add', { notebook: 'nb_py' }, { callId: 'py1.3', child: true, result: ok('added'), at: 140 }),
  ]

  const docs = collectSessionDocs(entries)
  expect(docs.note).toEqual([{ kind: 'note', id: 'n_py', title: 'From Python', action: 'created', entryId: 'p1', at: 110 }])
  expect(docs.whiteboard).toEqual([{ kind: 'whiteboard', id: 'wb_py', title: 'wb_py', action: 'edited', entryId: 'p2', at: 120 }])
  expect(docs.deck).toEqual([{ kind: 'deck', id: 'dk_py', title: 'dk_py', action: 'opened', entryId: 'p3', at: 130 }])
  expect(docs.notebook).toEqual([{ kind: 'notebook', id: 'nb_py', title: 'nb_py', action: 'edited', entryId: 'p4', at: 140 }])
})

test('JSON-string tool args are parsed just like object args, and malformed JSON does not throw', () => {
  const entries: Entry[] = [
    tool('e1', 'doc_create', JSON.stringify({ kind: 'board', title: 'String Board' }), {
      result: ok('created board b_str (theuth://notes/b_str)'),
      at: 100,
    }),
    tool('e2', 'deck_section_patch', JSON.stringify({ deck_id: 'dk_str' }), { result: ok('ok'), at: 200 }),
    tool('e3', 'show_view', JSON.stringify({ path: '/notebooks/nb_str', title: 'From JSON' }), { result: ok('ok'), at: 300 }),
    tool('e4', 'doc_read', '{not valid json', { result: ok('...'), at: 400 }),
  ]

  const docs = collectSessionDocs(entries)
  expect(docs.board).toEqual([{ kind: 'board', id: 'b_str', title: 'String Board', action: 'created', entryId: 'e1', at: 100 }])
  expect(docs.deck).toEqual([{ kind: 'deck', id: 'dk_str', title: 'dk_str', action: 'edited', entryId: 'e2', at: 200 }])
  expect(docs.notebook).toEqual([{ kind: 'notebook', id: 'nb_str', title: 'From JSON', action: 'opened', entryId: 'e3', at: 300 }])
  expect(docs.note).toEqual([])
})

test('user attachment marker lines and legacy [doc ...] lines are collected as opened', () => {
  const entries: Entry[] = [
    user(
      'u1',
      [
        '[attached note n1 "Design Notes" · 4 KB]',
        '[attached note b1 "Kanban" · 2 KB]',
        '[attached whiteboard wb1 "Architecture" · 5 cards]',
        '[attached notebook nb1 "Literature" · 3 sources]',
        '[attached knowledge arch/adr-1 "ADR 1"]',
        '[attached file attachments/a.pdf "a.pdf"]',
        '[doc n2 "Legacy Note"]',
        '[doc knowledge:facts/x "Legacy Knowledge"]',
        'Please review these.',
        '[attached note ignored_in_body "Not a leading marker"]',
      ].join('\n'),
      500,
    ),
  ]

  const docs = collectSessionDocs(entries, {
    notes: [{ id: 'b1', kind: 'board', title: 'Kanban Board' }],
  })
  expect(docs.note).toEqual([
    { kind: 'note', id: 'n2', title: 'Legacy Note', action: 'opened', entryId: 'u1', at: 500 },
    { kind: 'note', id: 'n1', title: 'Design Notes', action: 'opened', entryId: 'u1', at: 500 },
  ])
  expect(docs.board).toEqual([
    { kind: 'board', id: 'b1', title: 'Kanban Board', action: 'opened', entryId: 'u1', at: 500 },
  ])
  expect(docs.whiteboard).toEqual([
    { kind: 'whiteboard', id: 'wb1', title: 'Architecture', action: 'opened', entryId: 'u1', at: 500 },
  ])
  expect(docs.notebook).toEqual([
    { kind: 'notebook', id: 'nb1', title: 'Literature', action: 'opened', entryId: 'u1', at: 500 },
  ])
})

test('tool results with isError: true are completely ignored', () => {
  const entries: Entry[] = [
    tool('e1', 'doc_create', { title: 'Bad Note', notebook: 'nb_err' }, { result: err('created note n_err (theuth://notes/n_err)'), at: 100 }),
    tool('e2', 'doc_insert', { doc: 'n_err2' }, { result: err('permission denied'), at: 200 }),
    tool('e3', 'wb_create', { title: 'Bad WB' }, { result: err('created whiteboard "Bad WB" wb_err — ...'), at: 300 }),
    tool('e4', 'deck_create', { title: 'Bad Deck' }, { result: err('Created Deck "Bad Deck" (dk_err)'), at: 400 }),
    tool('e5', 'notebook_create', { title: 'Bad NB' }, { result: err('created notebook nb_err2 (theuth://notebooks/nb_err2)'), at: 500 }),
    tool('e6', 'show_note', { doc: 'n_err3' }, { result: err('not found'), at: 600 }),
  ]

  const docs = collectSessionDocs(entries)
  for (const kind of DOC_DASH_KINDS) {
    expect(docs[kind]).toEqual([])
  }
})

test('action precedence: created > edited > opened, keeping latest entryId and at', () => {
  const entries: Entry[] = [
    // created -> edited -> opened keeps created, latest entryId/at
    tool('e1', 'doc_create', { title: 'Plan' }, { result: ok('created note n1 (theuth://notes/n1)'), at: 100 }),
    tool('e2', 'doc_insert', { doc: 'n1', markdown: 'step 1' }, { result: ok('ok'), at: 200 }),
    tool('e3', 'doc_read', { doc: 'n1' }, { result: ok('...'), at: 300 }),
    // opened -> edited -> opened upgrades to edited and keeps edited, latest entryId/at
    tool('e4', 'doc_read', { doc: 'n2' }, { result: ok('...'), at: 400 }),
    tool('e5', 'doc_replace', { doc: 'n2', blocks: ['a'], markdown: 'b' }, { result: ok('ok'), at: 500 }),
    tool('e6', 'show_note', { doc: 'n2' }, { result: ok('note view opened · Updated Title · tile note:n2'), at: 600 }),
  ]

  const docs = collectSessionDocs(entries)
  expect(docs.note).toEqual([
    { kind: 'note', id: 'n2', title: 'Updated Title', action: 'edited', entryId: 'e6', at: 600 },
    { kind: 'note', id: 'n1', title: 'Plan', action: 'created', entryId: 'e3', at: 300 },
  ])
})

test('titles prefer meta lookup over args/output and fall back to id', () => {
  const entries: Entry[] = [
    tool('e1', 'doc_create', { title: 'Old Note Title' }, { result: ok('created note n1 (theuth://notes/n1)'), at: 100 }),
    tool('e2', 'deck_create', { title: 'Old Deck Title' }, { result: ok('Created Deck "Old Deck Title" (dk1)'), at: 200 }),
    tool('e3', 'notebook_create', { title: 'Old NB Title' }, { result: ok('created notebook nb1 (theuth://notebooks/nb1)'), at: 300 }),
    tool('e4', 'deck_read', { deck_id: 'dk_untitled' }, { result: ok('...'), at: 400 }),
  ]

  const docs = collectSessionDocs(entries, {
    notes: new Map([['n1', { id: 'n1', kind: 'note', title: 'Meta Note Title' }]]),
    decks: new Map([['dk1', { id: 'dk1', title: 'Meta Deck Title' }]]),
    notebooks: new Map([['nb1', { id: 'nb1', title: 'Meta NB Title' }]]),
  })

  expect(docs.note[0]?.title).toBe('Meta Note Title')
  expect(docs.deck.map((d) => [d.id, d.title])).toEqual([
    ['dk_untitled', 'dk_untitled'],
    ['dk1', 'Meta Deck Title'],
  ])
  expect(docs.notebook[0]?.title).toBe('Meta NB Title')
})

test('dedupe and newest-first ordering: re-touching an earlier doc promotes it to the top', () => {
  const entries: Entry[] = [
    tool('e1', 'doc_read', { doc: 'n1' }, { result: ok('...'), at: 100 }),
    tool('e2', 'doc_read', { doc: 'n2' }, { result: ok('...'), at: 200 }),
    tool('e3', 'doc_read', { doc: 'n3' }, { result: ok('...'), at: 300 }),
    // Re-touch n1 so it becomes newest
    tool('e4', 'doc_insert', { doc: 'n1', markdown: 'update' }, { result: ok('ok'), at: 400 }),
  ]

  const docs = collectSessionDocs(entries)
  expect(docs.note).toEqual([
    { kind: 'note', id: 'n1', title: 'n1', action: 'edited', entryId: 'e4', at: 400 },
    { kind: 'note', id: 'n3', title: 'n3', action: 'opened', entryId: 'e3', at: 300 },
    { kind: 'note', id: 'n2', title: 'n2', action: 'opened', entryId: 'e2', at: 200 },
  ])
})

test('boundNotebook is not duplicated when already touched in transcript', () => {
  const entries: Entry[] = [
    tool('e1', 'notebook_add', { notebook: 'nb1', item: 'n1' }, { result: ok('added'), at: 100 }),
  ]

  const docs = collectSessionDocs(entries, {
    boundNotebook: 'nb1',
    notebooks: [{ id: 'nb1', title: 'Active Notebook' }],
  })
  expect(docs.notebook).toEqual([
    { kind: 'notebook', id: 'nb1', title: 'Active Notebook', action: 'edited', entryId: 'e1', at: 100 },
  ])
})

test('wb_create structured result and receipt fallbacks when args omit ids', () => {
  const structuredResult = { output: 'ok', isError: false, files: [], structured: { whiteboard: 'wb_struct', title: 'Structured Canvas' } } as ToolResult
  const entries: Entry[] = [
    tool('e1', 'wb_create', {}, { result: structuredResult, at: 100 }),
    tool('e2', 'show_whiteboard', {}, { result: ok('opened whiteboard "Receipt WB"\ntheuth://whiteboards/wb_rcpt'), at: 200 }),
    tool('e3', 'show_deck', {}, { result: ok('view opened · Ops Deck · /decks/dk_rcpt · tile t1'), at: 300 }),
    tool('e4', 'show_note', {}, { result: ok('note view opened · Receipt Note · tile note:n_rcpt'), at: 400 }),
  ]

  const docs = collectSessionDocs(entries)
  expect(docs.whiteboard).toEqual([
    { kind: 'whiteboard', id: 'wb_rcpt', title: 'Receipt WB', action: 'opened', entryId: 'e2', at: 200 },
    { kind: 'whiteboard', id: 'wb_struct', title: 'Structured Canvas', action: 'created', entryId: 'e1', at: 100 },
  ])
  expect(docs.deck).toEqual([
    { kind: 'deck', id: 'dk_rcpt', title: 'Ops Deck', action: 'opened', entryId: 'e3', at: 300 },
  ])
  expect(docs.note).toEqual([
    { kind: 'note', id: 'n_rcpt', title: 'Receipt Note', action: 'opened', entryId: 'e4', at: 400 },
  ])
})

test('tool entries fall back to finishedAt/startedAt when at is absent', () => {
  const e1: ToolEntry = { ...tool('e1', 'doc_read', { doc: 'n1' }, { result: ok('ok') }), startedAt: 500, finishedAt: 650 }
  const e2: ToolEntry = { ...tool('e2', 'doc_read', { doc: 'n2' }, { result: ok('ok') }), startedAt: 700 }
  const docs = collectSessionDocs([e1, e2])
  expect(docs.note).toEqual([
    { kind: 'note', id: 'n2', title: 'n2', action: 'opened', entryId: 'e2', at: 700 },
    { kind: 'note', id: 'n1', title: 'n1', action: 'opened', entryId: 'e1', at: 650 },
  ])
})
