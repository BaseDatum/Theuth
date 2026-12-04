// The document dashes and tray cards: every note, board, whiteboard, deck and notebook this chat touched
// (`useSessionDocs`), one dash per populated kind right after the Links dash, and one full-width card per kind in the
// tray above the composer.
import { useNavigate } from '@tanstack/react-router'
import { Layers, LayoutPanelTop, type LucideIcon, MessageSquareText, Notebook, Presentation, StickyNote } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { useTileHost } from '@/components/tiles/host'
import { openNoteTile, openViewFromCard } from '@/components/tiles/open'
import { backgroundColors } from '@/lib/background-colors'
import { DOC_DASH_KINDS, type DocDashKind, type SessionDoc, type SessionDocsByKind } from '@/lib/chat-docs-types'
import { useScope } from '@/store/engine-scope'
import { useSessionField } from '@/store/sessions'
import { BackgroundCard } from './BackgroundCard'
import { useTranscriptJump } from './jump'
import { ActivityDash, DASH_HIT } from './SubagentStrip'
import { useOpenWhiteboard } from './WhiteboardViewCard'

/** The filter shows above this many items in a card. */
const FILTER_OVER = 8

type DocKindMeta = {
  singular: string
  plural: string
  heading: string
  icon: LucideIcon
}

export const DOC_KIND_META: Record<DocDashKind, DocKindMeta> = {
  note: { singular: 'note', plural: 'notes', heading: 'Notes', icon: StickyNote },
  board: { singular: 'board', plural: 'boards', heading: 'Boards', icon: LayoutPanelTop },
  whiteboard: { singular: 'whiteboard', plural: 'whiteboards', heading: 'Whiteboards', icon: Presentation },
  deck: { singular: 'deck', plural: 'decks', heading: 'Decks', icon: Layers },
  notebook: { singular: 'notebook', plural: 'notebooks', heading: 'Notebooks', icon: Notebook },
}

export const docCardId = (session: string, kind: DocDashKind) => `docs-${kind}-${session}`

const zeroCounts = (): Record<DocDashKind, number> => ({
  note: 0,
  board: 0,
  whiteboard: 0,
  deck: 0,
  notebook: 0,
})

const countsOf = (docs: SessionDocsByKind): Record<DocDashKind, number> => ({
  note: docs.note.length,
  board: docs.board.length,
  whiteboard: docs.whiteboard.length,
  deck: docs.deck.length,
  notebook: docs.notebook.length,
})

/**
 * Up to five dashes — one per populated document kind in `DOC_DASH_KINDS` order — rendered as a single category group
 * immediately after the Links dash. Clicking a dash opens the tray with that kind's card expanded; a new document of
 * that kind pulses its dash once.
 */
export function DocsDashes({ session, docs }: { session: string; docs: SessionDocsByKind }) {
  const { sessions: store } = useScope()
  const [beats, setBeats] = useState<Record<DocDashKind, number>>(zeroCounts)
  const seen = useRef<Record<DocDashKind, number>>(countsOf(docs))
  const prevSession = useRef(session)

  useEffect(() => {
    if (prevSession.current !== session) {
      prevSession.current = session
      seen.current = countsOf(docs)
      setBeats(zeroCounts())
      return
    }
    let grew: DocDashKind[] | null = null
    for (const kind of DOC_DASH_KINDS) {
      const len = docs[kind].length
      if (len > seen.current[kind]) {
        grew ??= []
        grew.push(kind)
      }
      seen.current[kind] = len
    }
    if (grew) {
      setBeats((prev) => {
        const next = { ...prev }
        for (const kind of grew) next[kind] += 1
        return next
      })
    }
  }, [session, docs.note.length, docs.board.length, docs.whiteboard.length, docs.deck.length, docs.notebook.length])

  const active = DOC_DASH_KINDS.filter((kind) => docs[kind].length > 0)
  if (!active.length) return null
  const total = active.reduce((sum, kind) => sum + docs[kind].length, 0)

  return (
    <div
      data-docs-dashes=""
      className="flex min-w-0 flex-wrap-reverse items-center gap-px"
      aria-label={`${total} ${total === 1 ? 'document' : 'documents'}`}
    >
      {active.map((kind) => {
        const count = docs[kind].length
        const meta = DOC_KIND_META[kind]
        const label = `${count} ${count === 1 ? meta.singular : meta.plural}`
        const beat = beats[kind]
        const open = () => {
          const st = store.getState()
          const already = st.sessions[session]?.todosShown && !!st.sessions[session]?.docsExpanded?.[kind]
          st.setTodosShown(session, true)
          st.setBackgroundExpanded(session, kind, true)
          if (already) document.getElementById(docCardId(session, kind))?.scrollIntoView({ block: 'nearest' })
        }
        return (
          <button
            key={kind}
            type="button"
            data-doc-dash={kind}
            title={label}
            aria-label={`${label} · show ${meta.plural}`}
            className={DASH_HIT}
            onClick={open}
          >
            <ActivityDash key={beat} color={backgroundColors[kind].bg} className={beat ? 'dash-pulse' : undefined} />
          </button>
        )
      })}
    </div>
  )
}

/** One full-width tray card per populated document kind, in `DOC_DASH_KINDS` order after the Links card. */
export function DocsCards({ session, docs, settled }: { session: string; docs: SessionDocsByKind; settled: boolean }) {
  const openDoc = useOpenSessionDoc(session)
  return (
    <>
      {DOC_DASH_KINDS.map((kind) =>
        docs[kind].length > 0 ? (
          <DocCard key={kind} session={session} kind={kind} items={docs[kind]} settled={settled} openDoc={openDoc} />
        ) : null,
      )}
    </>
  )
}

function DocCard({
  session,
  kind,
  items,
  settled,
  openDoc,
}: {
  session: string
  kind: DocDashKind
  items: SessionDoc[]
  settled: boolean
  openDoc(doc: SessionDoc): void
}) {
  const { sessions: store } = useScope()
  const docsExpanded = useSessionField(session, 'docsExpanded')
  const expanded = Boolean(docsExpanded?.[kind])
  const [query, setQuery] = useState('')
  const ref = useRef<HTMLDivElement>(null)
  const meta = DOC_KIND_META[kind]

  useEffect(() => {
    if (expanded && settled) ref.current?.scrollIntoView({ block: 'nearest' })
  }, [expanded, settled])

  const q = query.trim().toLowerCase()
  const shown =
    q && items.length > FILTER_OVER
      ? items.filter((d) => d.title.toLowerCase().includes(q) || d.action.toLowerCase().includes(q) || d.id.toLowerCase().includes(q))
      : items

  return (
    <div ref={ref} id={docCardId(session, kind)} data-doc-card={kind} className="shrink-0">
      <BackgroundCard
        title={`${meta.heading} · ${items.length}`}
        color={backgroundColors[kind].bg}
        summary={items[0]?.title}
        expanded={expanded}
        onExpanded={(open) => store.getState().setBackgroundExpanded(session, kind, open)}
        bodyScroll=""
      >
        {items.length > FILTER_OVER && (
          <input
            type="search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={`Filter ${meta.plural}`}
            aria-label={`Filter ${meta.plural}`}
            className="mb-1 h-9 w-full rounded-md border bg-transparent px-2 text-base outline-none placeholder:text-fg-tertiary focus-visible:ring-2 focus-visible:ring-ring md:h-7 md:text-xs"
          />
        )}
        {/* 5.5 rows of 36px: the half row says there is more below. */}
        <ul className="max-h-[198px] overflow-y-auto" aria-label={meta.heading}>
          {shown.map((doc) => (
            <DocRow key={doc.id} session={session} doc={doc} openDoc={openDoc} />
          ))}
          {!shown.length && <li role="status" className="py-1 text-fg-tertiary">No {meta.singular} matches.</li>}
        </ul>
      </BackgroundCard>
    </div>
  )
}

function DocRow({ session, doc, openDoc }: { session: string; doc: SessionDoc; openDoc(doc: SessionDoc): void }) {
  const Icon = DOC_KIND_META[doc.kind].icon
  return (
    <li className="flex min-h-9 items-center gap-1 pointer-coarse:min-h-11">
      <button
        type="button"
        title={doc.title}
        className="flex min-w-0 flex-1 items-center gap-2 rounded py-1 pr-1 text-left outline-none hover:bg-layer-2 focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:min-h-11"
        onClick={() => openDoc(doc)}
      >
        <Icon aria-hidden className="size-4 shrink-0 text-fg-tertiary" />
        <span className="min-w-0 flex-1 truncate font-medium">{doc.title}</span>
        <span className="shrink-0 text-fg-tertiary">{doc.action}</span>
      </button>
      {doc.entryId && (
        <button
          type="button"
          title="Jump to message"
          aria-label={`Jump to the message with ${doc.title}`}
          className="relative flex size-7 shrink-0 touch-manipulation items-center justify-center rounded text-fg-tertiary outline-none hover:bg-layer-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:size-10 after:absolute after:-inset-1.5"
          onClick={() => useTranscriptJump.getState().request(session, doc.entryId!)}
        >
          <MessageSquareText className="size-3.5" />
        </button>
      )}
    </li>
  )
}

function useOpenSessionDoc(session: string): (doc: SessionDoc) => void {
  const host = useTileHost()
  const navigate = useNavigate()
  const openWhiteboard = useOpenWhiteboard(session)
  return (doc) => {
    switch (doc.kind) {
      case 'note':
      case 'board':
        if (host && openNoteTile(host, { doc: doc.id, title: doc.title }) !== null) return
        void navigate({ to: '/notes/$id', params: { id: doc.id } })
        return
      case 'whiteboard':
        openWhiteboard({ doc: doc.id, title: doc.title })
        return
      case 'deck':
        openViewFromCard(
          { path: `/decks/${encodeURIComponent(doc.id)}`, title: doc.title },
          { session, navigate: (href) => void navigate({ href }) },
        )
        return
      case 'notebook':
        openViewFromCard(
          { path: `/notebooks/${encodeURIComponent(doc.id)}`, title: doc.title },
          { session, navigate: (href) => void navigate({ href }) },
        )
        return
    }
  }
}
