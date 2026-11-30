import { expect, test, vi } from 'vitest'
import {
  activePaneOf,
  type ComposerHandle,
  type PaneFocusState,
  resolveAttachTarget,
  resolveDictateTarget,
  resolveFocusTarget,
  shouldRefocus,
} from './composer-focus'

/** A stand-in element: `contains` and optional `closest` are the only DOM the rules read. */
function el(...inside: object[]): Element {
  const node = {
    contains: (n: Node | null) => n === (node as unknown as Node) || (n !== null && inside.includes(n)),
    closest: () => null,
  }
  return node as unknown as Element
}

function makeHandle(
  overrides: Partial<ComposerHandle> & { box?: Element | null; pane?: string | null; session?: string | null } = {},
): ComposerHandle {
  const id = overrides.id ?? Symbol('composer')
  const box = overrides.box ?? el()
  const pane = overrides.pane ?? null
  const session = overrides.session ?? null
  return {
    id,
    getBox: () => box,
    getPane: () => pane,
    getSession: () => session,
    canAutoFocus: () => true,
    canDictate: () => true,
    isDictating: () => false,
    onDictate: vi.fn(),
    onFocus: vi.fn(),
    onAttach: vi.fn(),
    onAttachOpen: vi.fn(),
    ...overrides,
  }
}

const NO_PANES: PaneFocusState = { leaves: [], selected: null, focused: null }

test('shouldRefocus: nothing focused (body/null) or the composer’s own box → yes; another input or dialog → no; touch → never', () => {
  const body = el()
  const button = el()
  const box = el(button)
  const other = el()
  expect(shouldRefocus(null, box, false, body)).toBe(true)
  expect(shouldRefocus(body, box, false, body)).toBe(true)
  expect(shouldRefocus(button, box, false, body)).toBe(true)
  expect(shouldRefocus(other, box, false, body)).toBe(false)
  expect(shouldRefocus(other, null, false, body)).toBe(false)
  // A phone keeps its keyboard down whatever has focus.
  expect(shouldRefocus(null, box, true, body)).toBe(false)
  expect(shouldRefocus(button, box, true, body)).toBe(false)
})

test('activePaneOf prefers a live selected leaf (including tiles) and falls back to focused', () => {
  expect(activePaneOf({ leaves: ['s1', 'tile:term'], selected: 'tile:term', focused: 's1' })).toBe('tile:term')
  expect(activePaneOf({ leaves: ['s1', 'tile:term'], selected: 's1', focused: 's1' })).toBe('s1')
  // Stale selected leaf falls back to focused.
  expect(activePaneOf({ leaves: ['s1'], selected: 'tile:closed', focused: 's1' })).toBe('s1')
  expect(activePaneOf({ leaves: [], selected: null, focused: 's1' })).toBe('s1')
  expect(activePaneOf(NO_PANES)).toBeNull()
})

test('resolveDictateTarget routes to at most one composer: active dictation → DOM focus → active-pane last-focused → active pane', () => {
  const ta1 = el()
  const ta2 = el()
  const sessionComposer = makeHandle({ box: el(ta1), pane: 's1', session: 's1' })
  const termComposer = makeHandle({ box: el(ta2), pane: 'tile:term', session: null, canAutoFocus: () => false })
  const panes: PaneFocusState = { leaves: ['s1', 'tile:term'], selected: 's1', focused: 's1' }

  // DOM focus in session composer → only session composer.
  expect(resolveDictateTarget([sessionComposer, termComposer], termComposer.id, panes, ta1)).toBe(sessionComposer)

  // DOM focus in terminal composer (even while `panes.focused` stays `'s1'`) → only terminal composer.
  const termSelected: PaneFocusState = { leaves: ['s1', 'tile:term'], selected: 'tile:term', focused: 's1' }
  expect(resolveDictateTarget([sessionComposer, termComposer], sessionComposer.id, termSelected, ta2)).toBe(termComposer)

  // Focus moved away mid-dictation: the composer currently dictating still wins so Ctrl+D stops it.
  const dictatingSession = makeHandle({ ...sessionComposer, isDictating: () => true })
  expect(resolveDictateTarget([dictatingSession, termComposer], termComposer.id, termSelected, ta2)).toBe(dictatingSession)

  // No DOM focus in either composer: active pane wins over stale last-focused composer in another pane.
  expect(resolveDictateTarget([sessionComposer, termComposer], termComposer.id, panes, null)).toBe(sessionComposer)
  expect(resolveDictateTarget([sessionComposer, termComposer], sessionComposer.id, termSelected, null)).toBe(termComposer)

  // Selected frame with no composer of its own (e.g. artifact tile) falls back to `panes.focused`.
  const artifactSelected: PaneFocusState = { leaves: ['s1', 'tile:term', 'tile:art'], selected: 'tile:art', focused: 's1' }
  expect(resolveDictateTarget([sessionComposer, termComposer], null, artifactSelected, null)).toBe(sessionComposer)
})

test('resolveFocusTarget skips autoFocus=false composers and picks only the active pane composer', () => {
  const sessionComposer = makeHandle({ pane: 's1', session: 's1', canAutoFocus: () => true })
  const termComposer = makeHandle({ pane: 'tile:term', session: null, canAutoFocus: () => false })
  const wbComposer = makeHandle({ pane: 'tile:wb', session: null, canAutoFocus: () => true })

  // Terminal tile selected: TerminalComposer has autoFocus=false, so Shift+Esc focuses the focused chat.
  const termSelected: PaneFocusState = { leaves: ['s1', 'tile:term'], selected: 'tile:term', focused: 's1' }
  expect(resolveFocusTarget([sessionComposer, termComposer], termComposer.id, termSelected, null)).toBe(sessionComposer)

  // Whiteboard tile selected: WhiteboardComposer has autoFocus=true and lives in the selected pane.
  const wbSelected: PaneFocusState = { leaves: ['s1', 'tile:wb'], selected: 'tile:wb', focused: 's1' }
  expect(resolveFocusTarget([sessionComposer, wbComposer], sessionComposer.id, wbSelected, null)).toBe(wbComposer)

  // Chat pane selected: only chat composer gets focus, never whiteboard.
  const chatSelected: PaneFocusState = { leaves: ['s1', 'tile:wb'], selected: 's1', focused: 's1' }
  expect(resolveFocusTarget([sessionComposer, wbComposer], wbComposer.id, chatSelected, null)).toBe(sessionComposer)
})

test('resolveAttachTarget routes attachments to at most one composer matching session', () => {
  const ta1 = el()
  const ta2 = el()
  const draftComposer = makeHandle({ box: el(ta1), pane: 'draft:1', session: null })
  const termComposer = makeHandle({ box: el(ta2), pane: 'tile:term', session: null })
  const panes: PaneFocusState = { leaves: ['draft:1', 'tile:term'], selected: 'draft:1', focused: 'draft:1' }

  // Both have session=null, but only the active/focused composer receives the attachment.
  expect(resolveAttachTarget([draftComposer, termComposer], draftComposer.id, panes, ta1, null)).toBe(draftComposer)
  expect(resolveAttachTarget([draftComposer, termComposer], termComposer.id, { ...panes, selected: 'tile:term' }, ta2, null)).toBe(termComposer)
  expect(resolveAttachTarget([draftComposer, termComposer], null, panes, null, null)).toBe(draftComposer)
})
