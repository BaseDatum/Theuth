import '../settings/test-dom'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { backgroundColors } from '@/lib/background-colors'
import { DOC_DASH_KINDS, type DocDashKind, type SessionDoc, type SessionDocsByKind } from '@/lib/chat-docs-types'
import { useSessions } from '@/store/sessions'
import { DocsCards, DocsDashes } from './DocsTray'
import { useTranscriptJump } from './jump'

const navigate = vi.fn()
vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
}))

const tileHost = vi.hoisted(() => ({ value: null as string | null }))
vi.mock('@/components/tiles/host', () => ({
  useTileHost: () => tileHost.value,
}))

const openNoteTile = vi.fn((host: string) => (host ? 'note-tile' : null))
const openWhiteboardTile = vi.fn((host: string) => (host ? 'wb-tile' : null))
const openViewFromCard = vi.fn(() => 'view-tile')
vi.mock('@/components/tiles/open', () => ({
  openNoteTile: (...args: unknown[]) => openNoteTile(...(args as [string])),
  openWhiteboardTile: (...args: unknown[]) => openWhiteboardTile(...(args as [string])),
  openViewFromCard: (...args: unknown[]) => openViewFromCard(...(args as [])),
}))

const tick = () => new Promise<void>((r) => setTimeout(r, 0))
const run = (fn: () => unknown) => act(async () => { await fn(); await tick() })

let unmount = async () => {}
async function mount(node: ReactNode) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  await run(() => root.render(node))
  unmount = () => run(() => root.unmount())
}

const emptyDocs = (): SessionDocsByKind => ({
  note: [],
  board: [],
  whiteboard: [],
  deck: [],
  notebook: [],
})

const doc = (kind: DocDashKind, id: string, title: string, action: SessionDoc['action'] = 'edited', entryId?: string): SessionDoc => ({
  kind,
  id,
  title,
  action,
  ...(entryId ? { entryId } : {}),
})

beforeEach(() => {
  vi.clearAllMocks()
  tileHost.value = null
  useSessions.setState({ sessions: {} })
  useSessions.getState().ensure('s1')
  useTranscriptJump.getState().clear()
  Element.prototype.scrollIntoView = vi.fn()
})

afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
})

test('DocsDashes renders null when all kinds are empty and renders populated kinds in DOC_DASH_KINDS order', async () => {
  await mount(createElement(DocsDashes, { session: 's1', docs: emptyDocs() }))
  expect(document.querySelector('[data-docs-dashes]')).toBeNull()
  await unmount()

  await mount(
    createElement(DocsDashes, {
      session: 's1',
      docs: {
        ...emptyDocs(),
        notebook: [doc('notebook', 'nb1', 'Research')],
        note: [doc('note', 'n1', 'Scratch'), doc('note', 'n2', 'Plan')],
        deck: [doc('deck', 'd1', 'Pulse')],
      },
    }),
  )
  const dashes = [...document.querySelectorAll('[data-doc-dash]')]
  expect(dashes.map((d) => d.getAttribute('data-doc-dash'))).toEqual(['note', 'deck', 'notebook'])
})

test('DocsCards opens note/board via openNoteTile with host and falls back to /notes/$id without host; whiteboard, deck, notebook open via their openers', async () => {
  const docs: SessionDocsByKind = {
    note: [doc('note', 'n1', 'Meeting notes', 'created', 'e1')],
    board: [doc('board', 'b1', 'Sprint board', 'edited')],
    whiteboard: [doc('whiteboard', 'w1', 'Flow canvas', 'created', 'e3')],
    deck: [doc('deck', 'd/1', 'Workspace Pulse', 'opened', 'e4')],
    notebook: [doc('notebook', 'nb 1', 'Paper study', 'opened')],
  }
  const st = useSessions.getState()
  for (const kind of DOC_DASH_KINDS) st.setBackgroundExpanded('s1', kind, true)

  // With a tile host: note, board, whiteboard open in tiles; deck & notebook via openViewFromCard.
  tileHost.value = 's1'
  await mount(createElement(DocsCards, { session: 's1', docs, settled: true }))

  // Verify category marks use backgroundColors[kind].bg, lucide icons match each kind, and jump button only appears when entryId is set.
  const iconClass: Record<DocDashKind, string> = {
    note: '.lucide-sticky-note',
    board: '.lucide-layout-panel-top',
    whiteboard: '.lucide-presentation',
    deck: '.lucide-layers',
    notebook: '.lucide-notebook',
  }
  for (const kind of DOC_DASH_KINDS) {
    const card = document.querySelector(`[data-doc-card="${kind}"]`)!
    expect(card.querySelector('[data-category-mark]')!.className).toContain(backgroundColors[kind].bg)
    expect(card.querySelector(`li ${iconClass[kind]}`)).not.toBeNull()
  }
  expect(document.querySelector('[data-doc-card="note"] button[title="Jump to message"]')).not.toBeNull()
  expect(document.querySelector('[data-doc-card="board"] button[title="Jump to message"]')).toBeNull()
  expect(document.querySelector('[data-doc-card="notebook"] button[title="Jump to message"]')).toBeNull()

  // Jump button triggers useTranscriptJump.
  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="note"] button[title="Jump to message"]')!.click())
  expect(useTranscriptJump.getState()).toMatchObject({ session: 's1', entryId: 'e1' })

  // Click each row with host set.
  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="note"] li button')!.click())
  expect(openNoteTile).toHaveBeenCalledWith('s1', { doc: 'n1', title: 'Meeting notes' })

  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="board"] li button')!.click())
  expect(openNoteTile).toHaveBeenCalledWith('s1', { doc: 'b1', title: 'Sprint board' })

  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="whiteboard"] li button')!.click())
  expect(openWhiteboardTile).toHaveBeenCalledWith('s1', { doc: 'w1', title: 'Flow canvas' })

  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="deck"] li button')!.click())
  expect(openViewFromCard).toHaveBeenCalledWith(
    { path: '/decks/d%2F1', title: 'Workspace Pulse' },
    expect.objectContaining({ session: 's1' }),
  )

  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="notebook"] li button')!.click())
  expect(openViewFromCard).toHaveBeenCalledWith(
    { path: '/notebooks/nb%201', title: 'Paper study' },
    expect.objectContaining({ session: 's1' }),
  )

  // Without a tile host: note & board fall back to /notes/$id, whiteboard to /whiteboards/$id.
  await unmount()
  vi.clearAllMocks()
  tileHost.value = null
  await mount(createElement(DocsCards, { session: 's1', docs, settled: true }))

  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="note"] li button')!.click())
  expect(navigate).toHaveBeenCalledWith({ to: '/notes/$id', params: { id: 'n1' } })

  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="board"] li button')!.click())
  expect(navigate).toHaveBeenCalledWith({ to: '/notes/$id', params: { id: 'b1' } })

  await run(() => document.querySelector<HTMLButtonElement>('[data-doc-card="whiteboard"] li button')!.click())
  expect(navigate).toHaveBeenCalledWith({ to: '/whiteboards/$id', params: { id: 'w1' }, search: { session: 's1' } })
})

test('DocsCards shows search filter only past 8 items and filters matching rows', async () => {
  useSessions.getState().setBackgroundExpanded('s1', 'note', true)
  const eight = Array.from({ length: 8 }, (_, i) => doc('note', `n${i}`, `Note ${i}`))
  await mount(createElement(DocsCards, { session: 's1', docs: { ...emptyDocs(), note: eight }, settled: true }))
  expect(document.querySelector('input[aria-label="Filter notes"]')).toBeNull()
  await unmount()

  const nine = [...eight, doc('note', 'n8', 'Quarterly Roadmap', 'created')]
  await mount(createElement(DocsCards, { session: 's1', docs: { ...emptyDocs(), note: nine }, settled: true }))
  const input = document.querySelector<HTMLInputElement>('input[aria-label="Filter notes"]')!
  expect(input).not.toBeNull()
  // 16px on mobile prevents iOS Safari focus-zoom.
  expect(input.className).toContain('text-base')
  expect(input.className).toContain('md:text-xs')

  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
  await run(() => {
    setter.call(input, 'roadmap')
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  const rows = [...document.querySelectorAll('[data-doc-card="note"] ul > li')]
  expect(rows).toHaveLength(1)
  expect(rows[0]!.textContent).toContain('Quarterly Roadmap')

  await run(() => {
    setter.call(input, 'does-not-exist')
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  expect(document.querySelector('[data-doc-card="note"] [role="status"]')?.textContent).toBe('No note matches.')
})

test('dash-pulse CSS respects data-animations="off"', async () => {
  const { readFileSync } = await import('node:fs')
  const css = readFileSync(new URL('../../styles.css', import.meta.url), 'utf8')
  expect(css).toMatch(/\.dash-pulse\s*\{[\s\S]*?animation:\s*link-dash-pulse/)
  expect(css).toMatch(/:root\[data-animations="off"\]\s*\.dash-pulse\s*\{[\s\S]*?animation:\s*none/)
})
