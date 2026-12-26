import '../settings/test-dom'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { act, type ReactNode, useState } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import {
  type AttachRef,
  DRAG_TYPE,
  KIND_LABEL,
  compose,
  droppedRef,
  frontpageRef,
  isKind,
  marker,
  parse,
} from '@/lib/attach'
import { parseFrontpageLink } from '@/lib/deep-links'
import { EMPTY, useDrafts } from '@/lib/drafts'
import { isDraft, resetPanes, tileLeaf, tileSpec, usePanes, placeView } from '@/lib/panes'
import { tiling, unmount as unmountPanes } from '@/lib/panes.testing'
import { expand } from '@/lib/pastes'
import { DeckNoteSection } from './deck-markdown'
import { FRONTPAGE_ASK_PROMPT, askAboutFrontpage } from './frontpage-ask'
import { buildOpml, parseOpml, planOpmlImport } from './frontpage-opml'
import {
  type FrontPageConfigData,
  type FrontPageModelPricing,
  type FrontpageGetResult,
  frontpageRefFromGetResult,
  resolveFrontpagePasteLink,
  setFrontpageLocalResolver,
} from './frontpage-rpc'
import { FrontPageSettingsPanel, estimateEditionCostUsd, formatEstCost } from './FrontPageSettingsPanel'
import { DeckView } from './DeckView'
import { makeStub } from './deck.fixtures'
import type { DeckDetail, ScriptRevision } from './types'

const DECK_ID = 'fp7cq2mz9x4kd1rw8tbn3e6hya'
const STORY_ID = 'st-8e41c0a2d7'
const ITEM_ID = 'it-5f0b9e13c2a47d68'

const STORY_LINK = `theuth://decks/${DECK_ID}/stories/${STORY_ID}@41`
const ITEM_LINK = `theuth://decks/${DECK_ID}/items/${ITEM_ID}`
const EDITION_LINK = `theuth://decks/${DECK_ID}/editions/41`

const SAMPLE_MODELS: FrontPageModelPricing[] = [
  {
    id: 'default',
    label: 'Default',
    note: '· my subagent model (claude-haiku-4.5)',
    isDefault: true,
    inputPerMillionUsd: 1.0,
    outputPerMillionUsd: 5.0,
  },
  {
    id: 'openai/gpt-5.2-mini',
    label: 'gpt-5.2-mini',
    inputPerMillionUsd: 0.6,
    outputPerMillionUsd: 3.0,
  },
  {
    id: 'anthropic/claude-sonnet-4.7',
    label: 'claude-sonnet-4.7',
    inputPerMillionUsd: 3.0,
    outputPerMillionUsd: 15.0,
  },
  {
    id: 'ollama/qwen3-14b',
    label: 'local · qwen3-14b',
    note: '(this Mac)',
    local: true,
    inputPerMillionUsd: 0,
    outputPerMillionUsd: 0,
  },
]

function sampleConfig(): FrontPageConfigData {
  return {
    feeds: [
      {
        id: 'f-orbit',
        url: 'https://orbitweekly.example/feed',
        title: 'Orbit Weekly',
        weight: 'more',
        muted: false,
        outcome: 'ok',
        items_24h: 14,
      },
      {
        id: 'f-kestrel',
        url: 'https://kestrel.example/atom.xml',
        title: 'Kestrel Science',
        weight: 'more',
        muted: false,
        outcome: 'not_modified',
        items_24h: 6,
      },
      {
        id: 'f-ledger',
        url: 'https://ledger.example/markets.rss',
        title: 'The Ledger',
        weight: 'normal',
        muted: false,
        outcome: 'ok',
        summary_only: true,
        items_24h: 9,
      },
      {
        id: 'f-celeb',
        url: 'https://celebroundup.example/rss',
        title: 'Celeb Roundup',
        weight: 'normal',
        muted: true,
        outcome: 'ok',
        items_24h: 48,
      },
      {
        id: 'f-pixel',
        url: 'https://pixelalmanac.example/feed',
        title: 'Pixel Almanac',
        weight: 'normal',
        muted: false,
        outcome: 'gone',
        dead_since: '2026-12-12T00:00:00Z',
        items_24h: 0,
      },
    ],
    model: null,
    brief: 'I care about space launches, Rust and local-first software.',
    limits: {
      input_tokens: 30_000,
      output_tokens: 2_500,
      usd_per_edition: 0.05,
      usd_per_day: 0.5,
      editions_per_day: 24,
      min_gap_min: 60,
      window_hours: 48,
      max_items: 150,
    },
    spend: {
      day: '2026-12-16',
      usd: 0.21,
      editions: 6,
      cap_usd: 0.5,
    },
    window_item_count: 142,
    last_import: null,
  }
}

let host: HTMLDivElement | null = null
let root: Root | null = null

function mount(node: ReactNode): HTMLDivElement {
  host = document.createElement('div')
  document.body.appendChild(host)
  root = createRoot(host)
  act(() => {
    root!.render(node)
  })
  return host
}

async function flush(): Promise<void> {
  await act(async () => {
    await Promise.resolve()
    await Promise.resolve()
  })
}

function setNativeValue(el: HTMLInputElement | HTMLTextAreaElement, value: string): void {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set
  setter?.call(el, value)
  el.dispatchEvent(new Event('input', { bubbles: true }))
  el.dispatchEvent(new Event('change', { bubbles: true }))
}

beforeEach(() => {
  useDrafts.setState({ by: {}, edits: {} })
  resetPanes()
})

afterEach(() => {
  if (root) {
    act(() => {
      root!.unmount()
    })
    root = null
  }
  if (host) {
    host.remove()
    host = null
  }
  unmountPanes()
  setFrontpageLocalResolver(null)
})

// ---- 1. Attachment marker line (249 §9.5) --------------------------------------------------------------------------

describe('249 §9.5 frontpage attachment line', () => {
  test('formats story, item, and edition marker lines verbatim per §9.5 and round-trips through parse()', () => {
    expect(isKind('frontpage')).toBe(true)
    expect(KIND_LABEL.frontpage).toBe('Front page')

    const story = frontpageRef({
      type: 'story',
      deckId: DECK_ID,
      storyId: STORY_ID,
      edition: 41,
      title: 'A reusable upper stage flies and lands for the first time',
      sourceCount: 3,
      deckTitle: 'My front page',
    })
    expect(marker(story)).toBe(
      `[attached frontpage ${DECK_ID}/stories/${STORY_ID}@41 "A reusable upper stage flies and lands for the first time" · story · 3 sources · edition 41 · My front page]`,
    )

    const item = frontpageRef({
      type: 'item',
      deckId: DECK_ID,
      itemId: ITEM_ID,
      title: 'Petrel upper stage returns to the pad after 41-minute flight',
      feed: 'Orbit Weekly',
      publishedLabel: 'Dec 15 21:04',
      deckTitle: 'My front page',
    })
    expect(marker(item)).toBe(
      `[attached frontpage ${DECK_ID}/items/${ITEM_ID} "Petrel upper stage returns to the pad after 41-minute flight" · item · Orbit Weekly · Dec 15 21:04 · My front page]`,
    )

    const edition = frontpageRef({
      type: 'edition',
      deckId: DECK_ID,
      edition: 41,
      timeLabel: '14:05',
      storyCount: 6,
      deckTitle: 'My front page',
    })
    expect(marker(edition)).toBe(
      `[attached frontpage ${DECK_ID}/editions/41 "My front page, edition 41" · edition · 14:05 · 6 stories]`,
    )

    const composed = compose([story, item, edition], FRONTPAGE_ASK_PROMPT)
    expect(parse(composed)).toEqual({
      refs: [story, item, edition],
      body: FRONTPAGE_ASK_PROMPT,
    })
  })
})

// ---- 2. Paste and drag parse (249 §9.5) ----------------------------------------------------------------------------

describe('249 §9.5 paste and drag parse', () => {
  const storyResponse: FrontpageGetResult = {
    status: 'ok',
    kind: 'story',
    ref: STORY_LINK,
    deck: { id: DECK_ID, title: 'My front page' },
    edition: { n: 41, at: '2026-12-16T14:05:00Z', model: 'claude-haiku-4.5' },
    headline: 'A reusable upper stage flies and lands for the first time',
    sentences: [{ text: 'Halcyon Launch says its Petrel upper stage returned.', items: [ITEM_ID] }],
    items: [
      { ref: ITEM_LINK, title: 'Petrel flight', link: 'https://orbitweekly.example/petrel', feed: 'Orbit Weekly' },
      { ref: `theuth://decks/${DECK_ID}/items/it-222`, title: 'Pad landing', link: 'https://northwind.example/pad', feed: 'Northwind Tech' },
      { ref: `theuth://decks/${DECK_ID}/items/it-333`, title: 'Heat shield', link: 'https://kestrel.example/shield', feed: 'Kestrel Science' },
    ],
  }

  test('resolves a bare front-page link paste (theuth:// and /decks/…) into a frontpage AttachRef', async () => {
    setFrontpageLocalResolver((ref) => (ref === STORY_LINK ? storyResponse : { status: 'not_found', ref }))

    const fromTheuth = await resolveFrontpagePasteLink(STORY_LINK)
    expect(fromTheuth).toEqual({
      kind: 'frontpage',
      id: `${DECK_ID}/stories/${STORY_ID}@41`,
      title: 'A reusable upper stage flies and lands for the first time',
      meta: 'story · 3 sources · edition 41 · My front page',
    })

    const fromRoute = await resolveFrontpagePasteLink(`/decks/${DECK_ID}/stories/${STORY_ID}@41`)
    expect(fromRoute).toEqual(fromTheuth)
  })

  test('leaves unresolved links and links inside longer pastes as plain text (returns null)', async () => {
    setFrontpageLocalResolver((ref) => ({ status: 'not_found', ref, why: 'aged out' }))

    // Unresolved sole link -> stays text
    expect(await resolveFrontpagePasteLink(STORY_LINK)).toBeNull()

    // Link inside a longer paste -> never converted to chip
    setFrontpageLocalResolver(() => storyResponse)
    expect(await resolveFrontpagePasteLink(`Check this out: ${STORY_LINK}`)).toBeNull()
    expect(await resolveFrontpagePasteLink(`${STORY_LINK}\n${ITEM_LINK}`)).toBeNull()
    expect(await resolveFrontpagePasteLink('https://orbitweekly.example/petrel')).toBeNull()
  })

  test('droppedRef parses application/x-theuth-attach frontpage payloads', () => {
    const ref: AttachRef = {
      kind: 'frontpage',
      id: `${DECK_ID}/stories/${STORY_ID}@41`,
      title: 'A reusable upper stage flies and lands for the first time',
      meta: 'story · 3 sources · edition 41 · My front page',
    }
    const dt = {
      getData: (type: string) => (type === DRAG_TYPE ? JSON.stringify(ref) : ''),
    } as unknown as DataTransfer
    expect(droppedRef(dt)).toEqual(ref)
    expect(parseFrontpageLink(EDITION_LINK)?.attachId).toBe(`${DECK_ID}/editions/41`)
    expect(frontpageRefFromGetResult(storyResponse)).toEqual(ref)
  })
})

// ---- 3. Ask about this (D15) & source chip hover menu --------------------------------------------------------------

describe('249 D15 Ask about this & source chip menu', () => {
  test('reuses an open chat pane beside the deck, prefills editable prompt, and NEVER sends automatically', () => {
    tiling(['chat-beside'])
    const deckLeaf = tileLeaf(`view::${encodeURIComponent('/decks/fp')}`)
    placeView('chat-beside', deckLeaf, 'left', tileSpec('view', '', { path: '/decks/fp' }))
    usePanes.setState({ focused: 'chat-beside' })
    const sendSpy = vi.fn()
    window.addEventListener('theuth:send', sendSpy)

    const ref = frontpageRef({
      type: 'story',
      deckId: DECK_ID,
      storyId: STORY_ID,
      edition: 41,
      title: 'A reusable upper stage flies and lands for the first time',
      sourceCount: 3,
      deckTitle: 'My front page',
    })

    const res = askAboutFrontpage(ref)
    expect(res.target).toBe('existing-chat')
    expect(res.leaf).toBe('chat-beside')
    expect(res.session).toBe('chat-beside')
    expect(res.sent).toBe(false)
    expect(sendSpy).not.toHaveBeenCalled()

    const draft = useDrafts.getState().by['chat-beside'] ?? EMPTY
    expect(draft.text).toBe(FRONTPAGE_ASK_PROMPT)
    const expanded = expand(draft.text, draft.pastes)
    expect(expanded.text).toBe(`${marker(ref)}\n${FRONTPAGE_ASK_PROMPT}`)
    window.removeEventListener('theuth:send', sendSpy)
  })

  test('does not overwrite already-typed user text in an open chat beside the deck', () => {
    tiling(['chat-beside'])
    usePanes.setState({ focused: 'chat-beside' })
    useDrafts.getState().setText('chat-beside', 'Compare this with last year:')

    const ref = frontpageRef({
      type: 'item',
      deckId: DECK_ID,
      itemId: ITEM_ID,
      title: 'Petrel flight',
      feed: 'Orbit Weekly',
      deckTitle: 'My front page',
    })

    const res = askAboutFrontpage(ref)
    expect(res.sent).toBe(false)
    const draft = useDrafts.getState().by['chat-beside']!
    expect(draft.text).toBe('Compare this with last year:')
    expect(expand(draft.text, draft.pastes).text).toBe(`${marker(ref)}\nCompare this with last year:`)
  })

  test('opens a new chat pane beside the deck when no chat pane is open, prefills prompt, never auto-sends', () => {
    const deckLeaf = tileLeaf(`view::${encodeURIComponent('/decks/fp')}`)
    tiling([])
    placeView('', deckLeaf, 'right', tileSpec('view', '', { path: '/decks/fp' }))
    usePanes.setState({ selected: deckLeaf, focused: null })

    const ref = frontpageRef({
      type: 'story',
      deckId: DECK_ID,
      storyId: STORY_ID,
      edition: 41,
      title: 'A reusable upper stage flies and lands for the first time',
      sourceCount: 3,
      deckTitle: 'My front page',
    })

    const res = askAboutFrontpage(ref, { deckLeaf })
    expect(res.target).toBe('new-chat')
    expect(res.session).toBeNull()
    expect(res.leaf).toBeTruthy()
    expect(isDraft(res.leaf)).toBe(true)
    expect(res.sent).toBe(false)
    expect(usePanes.getState().leaves).toContain(res.leaf!)

    const draft = useDrafts.getState().by['']!
    expect(draft.text).toBe(FRONTPAGE_ASK_PROMPT)
    expect(expand(draft.text, draft.pastes).text).toBe(`${marker(ref)}\n${FRONTPAGE_ASK_PROMPT}`)
  })

  test('renders Ask about this chip and source chip hover menu (Open original, Ask about this item, Copy link) in note sections', async () => {
    const onAskAbout = vi.fn()
    const onOpenExternal = vi.fn()
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', {
      value: { writeText },
      configurable: true,
    })

    const md = [
      `Halcyon Launch flew its Petrel upper stage. [Orbit Weekly](https://orbitweekly.example/petrel "${ITEM_LINK}")`,
      '',
      `[Ask about this](${STORY_LINK})`,
    ].join('\n')

    const frameData = {
      frontpage: {
        edition: { n: 41, timeLabel: '14:05', storyCount: 6 },
        stories: {
          [STORY_ID]: {
            id: STORY_ID,
            headline: 'A reusable upper stage flies and lands for the first time',
            edition: 41,
            sourceCount: 3,
          },
        },
        items: {
          [ITEM_ID]: {
            id: ITEM_ID,
            title: 'Petrel upper stage returns to the pad after 41-minute flight',
            feed: 'Orbit Weekly',
            publishedLabel: 'Dec 15 21:04',
          },
        },
      },
    }

    const container = mount(
      <DeckNoteSection
        content={md}
        data={frameData}
        deckId={DECK_ID}
        deckTitle="My front page"
        onAskAbout={onAskAbout}
        onOpenExternal={onOpenExternal}
      />,
    )

    // 1. Clicking "Ask about this" calls onAskAbout with canonical story ref
    const askBtn = container.querySelector(`[data-frontpage-story="${STORY_ID}"]`) as HTMLButtonElement
    expect(askBtn).toBeTruthy()
    act(() => {
      askBtn.click()
    })
    await flush()
    expect(onAskAbout).toHaveBeenCalledTimes(1)
    expect(onAskAbout.mock.calls[0]![0]).toEqual({
      kind: 'frontpage',
      id: `${DECK_ID}/stories/${STORY_ID}@41`,
      title: 'A reusable upper stage flies and lands for the first time',
      meta: 'story · 3 sources · edition 41 · My front page',
    })

    // 2. Dragging "Ask about this" sets DRAG_TYPE payload
    const setData = vi.fn()
    const dragEvt = new Event('dragstart', { bubbles: true, cancelable: true })
    Object.defineProperty(dragEvt, 'dataTransfer', {
      value: { setData, effectAllowed: '' },
    })
    act(() => {
      askBtn.dispatchEvent(dragEvt)
    })
    expect(setData).toHaveBeenCalledWith(DRAG_TYPE, JSON.stringify(onAskAbout.mock.calls[0]![0]))

    // 3. Hovering source chip opens menu with Open original, Ask about this item, Copy link
    const sourceWrap = container.querySelector(`[data-frontpage-source-chip="${ITEM_ID}"]`)!
    expect(sourceWrap).toBeTruthy()
    act(() => {
      sourceWrap.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }))
    })
    await flush()

    const openBtn = container.querySelector('[data-source-menu-action="open"]') as HTMLButtonElement
    expect(openBtn).toBeTruthy()
    act(() => {
      openBtn.click()
    })
    expect(onOpenExternal).toHaveBeenCalledWith('https://orbitweekly.example/petrel')

    // Re-open and test Ask about this item
    act(() => {
      sourceWrap.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }))
    })
    await flush()
    const askItemBtn = container.querySelector('[data-source-menu-action="ask"]') as HTMLButtonElement
    expect(askItemBtn).toBeTruthy()
    act(() => {
      askItemBtn.click()
    })
    await flush()
    expect(onAskAbout).toHaveBeenCalledTimes(2)
    expect(onAskAbout.mock.calls[1]![0]).toEqual({
      kind: 'frontpage',
      id: `${DECK_ID}/items/${ITEM_ID}`,
      title: 'Petrel upper stage returns to the pad after 41-minute flight',
      meta: 'item · Orbit Weekly · Dec 15 21:04 · My front page',
    })

    // Re-open and test Copy link
    act(() => {
      sourceWrap.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }))
    })
    await flush()
    const copyBtn = container.querySelector('[data-source-menu-action="copy"]') as HTMLButtonElement
    expect(copyBtn).toBeTruthy()
    act(() => {
      copyBtn.click()
    })
    await flush()
    expect(writeText).toHaveBeenCalledWith(ITEM_LINK)
  })
})

// ---- 4. Deep-link focus & aged-out notice (P3-7) -------------------------------------------------------------------

describe('249 P3-7 deep link focus and aged-out notice in DeckView', () => {
  function makeFrontpageDeckState(): { detail: DeckDetail; activeData: unknown } {
    const detail: DeckDetail = {
      doc: {
        doc_id: DECK_ID,
        title: 'My front page',
        description: 'Personal front page',
        layout: 'grid',
        columns: 12,
        focus: null,
        script_ref: { active_rev: 3, updated_at: 1700000000 },
        sections: [
          {
            id: 's1',
            alias: 'lead',
            kind: 'note',
            title: 'Masthead & lead',
            content: `Lead story\n\n[Ask about this](${STORY_LINK})`,
            col_span: 12,
            archived: false,
            rev: 1,
            rank: 1,
            created_at: 1700000000,
            created_by: 'owner',
            updated_at: 1700000000,
            updated_by: 'owner',
          },
        ],
        archived_sections: [],
      },
      runtime: {
        deck_id: DECK_ID,
        session_id: 'sess-fp-1',
        state: 'scheduled_idle',
        active_rev: 3,
        run_epoch: 1,
        step_count: 10,
        stale: false,
        consecutive_failures: 0,
        checkout_alive: true,
      },
      active_script: {
        deck_id: DECK_ID,
        rev: 3,
        code: 'async def collect(): pass',
        code_sha256: 'abc',
        revision_sha256: 'def',
        declared_actions: [
          { name: 'add_feed', title: 'Add feed', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
          { name: 'set_brief', title: 'Set brief', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
        ],
        mode: 'oneshot',
        interval_secs: 1800,
        status: 'approved',
        proposed_by: 'owner',
        change_summary: 'Front page template',
        created_at: '2026-12-16T10:00:00Z',
      },
    }
    return { detail, activeData: { config: sampleConfig(), spend: sampleConfig().spend } }
  }

  test('highlights a matching story for 2 s and shows aged-out notice for a missing story', async () => {
    const { detail, activeData } = makeFrontpageDeckState()
    const liveState = makeStub(detail, { activeData })
    let setAnchorExternal: ((a: { type: 'story'; id: string; edition: number }) => void) | null = null
    function DeckHarness() {
      const [anchor, setAnchor] = useState<{ type: 'story'; id: string; edition: number }>({
        type: 'story',
        id: STORY_ID,
        edition: 41,
      })
      setAnchorExternal = setAnchor
      return (
        <TooltipProvider>
          <DeckView deckId={DECK_ID} frontpageAnchor={anchor} liveState={liveState} />
        </TooltipProvider>
      )
    }
    const router = createRouter({
      routeTree: createRootRoute({ component: DeckHarness }),
      history: createMemoryHistory({ initialEntries: ['/'] }),
    })
    await router.load()

    const container = mount(<RouterProvider router={router} />)
    await flush()

    const el = container.querySelector(`[data-frontpage-story="${STORY_ID}"]`)
    expect(el?.getAttribute('data-frontpage-highlighted')).toBe('true')

    // Aged-out story triggers the §9.3 notice
    setFrontpageLocalResolver((ref) => ({ status: 'not_found', ref }))
    act(() => {
      setAnchorExternal?.({ type: 'story', id: 'st-expired999', edition: 1 })
    })
    await flush()

    const notice = container.querySelector('[data-frontpage-aged-out]')
    expect(notice?.textContent).toContain('This story is no longer kept in My front page (90 days).')
  })
})

// ---- 5. Settings panel declared actions & read-only mode (P4, D8) --------------------------------------------------

describe('249 P4 FrontPageSettingsPanel declared actions', () => {
  const activeScript: ScriptRevision = {
    deck_id: DECK_ID,
    rev: 3,
    code: 'async def collect(): pass',
    code_sha256: 'abc',
    revision_sha256: 'def',
    declared_actions: [],
    mode: 'oneshot',
    interval_secs: 1800,
    status: 'approved',
    proposed_by: 'owner',
    change_summary: 'Front page',
    created_at: '2026-12-16T10:00:00Z',
  }

  test('dispatches declared actions for add_feed, set_feed (weight & mute), set_brief, set_model, set_limits, write_now', async () => {
    const invokeAction = vi.fn().mockResolvedValue({ ok: true })
    const onChangeDailyLimits = vi.fn().mockResolvedValue(undefined)

    const container = mount(
      <FrontPageSettingsPanel
        deckId={DECK_ID}
        deckTitle="My front page"
        config={sampleConfig()}
        models={SAMPLE_MODELS}
        activeScript={activeScript}
        invokeAction={invokeAction}
        onChangeDailyLimits={onChangeDailyLimits}
      />,
    )

    // Add feed
    const urlInput = container.querySelector('[data-fp-add-feed-input]') as HTMLInputElement
    act(() => {
      setNativeValue(urlInput, 'https://example.org/rss.xml')
    })
    act(() => {
      ;(container.querySelector('[data-fp-add-feed-btn]') as HTMLButtonElement).click()
    })
    await flush()
    expect(invokeAction).toHaveBeenCalledWith('add_feed', { url: 'https://example.org/rss.xml' }, { silent: true })

    // Change feed weight (f-orbit: more -> less)
    const orbitRow = container.querySelector('[data-fp-feed-row="f-orbit"]')!
    act(() => {
      ;(orbitRow.querySelector('[data-fp-weight="less"]') as HTMLButtonElement).click()
    })
    await flush()
    expect(invokeAction).toHaveBeenCalledWith('set_feed', { feed_id: 'f-orbit', weight: 'less' }, { silent: true })

    // Mute feed (f-orbit: muted false -> true)
    act(() => {
      ;(container.querySelector('[data-fp-mute-toggle="f-orbit"]') as HTMLButtonElement).click()
    })
    await flush()
    expect(invokeAction).toHaveBeenCalledWith('set_feed', { feed_id: 'f-orbit', muted: true }, { silent: true })

    // Editorial brief Save triggers set_brief
    const briefInput = container.querySelector('[data-fp-brief-input]') as HTMLTextAreaElement
    act(() => {
      setNativeValue(briefInput, 'Focus on Rust and orbital launches.')
    })
    const saveBriefBtn = container.querySelector('[data-fp-brief-save]') as HTMLButtonElement
    expect(saveBriefBtn).toBeTruthy()
    act(() => {
      saveBriefBtn.click()
    })
    await flush()
    expect(invokeAction).toHaveBeenCalledWith(
      'set_brief',
      { brief: 'Focus on Rust and orbital launches.' },
      { silent: true },
    )

    // Model picker calls set_model
    act(() => {
      ;(container.querySelector('[data-fp-model-option="openai/gpt-5.2-mini"]') as HTMLButtonElement).click()
    })
    await flush()
    expect(invokeAction).toHaveBeenCalledWith('set_model', { model: 'openai/gpt-5.2-mini' }, { silent: true })

    // Budget daily cap calls onChangeDailyLimits + set_limits
    const dailyInput = container.querySelector('[data-fp-usd-day-input]') as HTMLInputElement
    act(() => {
      dailyInput.focus()
      setNativeValue(dailyInput, '1.00')
    })
    act(() => {
      dailyInput.blur()
      dailyInput.dispatchEvent(new FocusEvent('focusout', { bubbles: true }))
    })
    await flush()
    expect(onChangeDailyLimits).toHaveBeenCalledWith(1)
    expect(invokeAction).toHaveBeenCalledWith(
      'set_limits',
      expect.objectContaining({ usd_per_day: 1 }),
      { silent: true },
    )

    // Write now calls write_now
    act(() => {
      ;(container.querySelector('[data-fp-write-now-btn]') as HTMLButtonElement).click()
    })
    await flush()
    expect(invokeAction).toHaveBeenCalledWith('write_now', {}, { silent: true })
  })

  test('P4-3: read-only viewer sees all mutating controls disabled and invokeAction is never called', () => {
    const invokeAction = vi.fn().mockResolvedValue({ ok: true })
    const container = mount(
      <FrontPageSettingsPanel
        deckId={DECK_ID}
        config={sampleConfig()}
        models={SAMPLE_MODELS}
        activeScript={activeScript}
        readOnly
        invokeAction={invokeAction}
      />,
    )

    expect(container.querySelector('[data-fp-readonly-badge]')?.textContent).toContain('Read-only')
    expect((container.querySelector('[data-fp-add-feed-input]') as HTMLInputElement).disabled).toBe(true)
    expect((container.querySelector('[data-fp-add-feed-btn]') as HTMLButtonElement).disabled).toBe(true)
    expect((container.querySelector('[data-fp-write-now-btn]') as HTMLButtonElement).disabled).toBe(true)
    expect((container.querySelector('[data-fp-brief-input]') as HTMLTextAreaElement).disabled).toBe(true)

    act(() => {
      ;(container.querySelector('[data-fp-model-option="openai/gpt-5.2-mini"]') as HTMLButtonElement).click()
    })
    expect(invokeAction).not.toHaveBeenCalled()
  })

  test('estimates per-edition model cost accurately and shows $0.00 for local models', () => {
    const haiku = estimateEditionCostUsd(SAMPLE_MODELS[0]!, 142, 30_000, 2_500)
    expect(haiku).toBeGreaterThan(0.02)
    expect(haiku).toBeLessThan(0.04)
    expect(formatEstCost(haiku)).toBe('≈ $0.03')

    const local = estimateEditionCostUsd(SAMPLE_MODELS[3]!, 142, 30_000, 2_500)
    expect(local).toBe(0)
    expect(formatEstCost(local, true)).toBe('$0.00')
  })
})

// ---- 6. OPML round-trip (P4-1) -------------------------------------------------------------------------------------

describe('249 P4-1 OPML import and export round-trip', () => {
  test('imports 40 feeds, counts and skips duplicates, and export round-trips the full list cleanly', () => {
    const fortyFeeds = Array.from({ length: 40 }, (_, i) => ({
      url: `https://feed-${i + 1}.example/rss.xml`,
      title: `Feed & News #${i + 1} "Special"`,
    }))

    const exportedXml = buildOpml(fortyFeeds, 'My front page')
    const parsed = parseOpml(exportedXml)
    expect(parsed.totalInFile).toBe(40)
    expect(parsed.invalidCount).toBe(0)
    expect(parsed.feeds).toEqual(fortyFeeds)

    // Plan import against 10 existing feeds (with host case normalization) + 1 duplicate inside file
    const existing = fortyFeeds.slice(0, 10).map((f) => f.url.replace('.example', '.EXAMPLE'))
    const withInternalDup = exportedXml.replace(
      '</body>',
      `    <outline type="rss" text="Dup" xmlUrl="https://feed-11.example/rss.xml" />\n  </body>`,
    )
    const plan = planOpmlImport(withInternalDup, existing)
    expect(plan.totalInFile).toBe(41)
    expect(plan.skippedDuplicates).toBe(11)
    expect(plan.toAdd).toHaveLength(30)
    expect(plan.toAdd[0]).toEqual(fortyFeeds[10])

    // Re-exporting existing + added round-trips all 40 unique feeds
    const roundTripped = parseOpml(buildOpml([...fortyFeeds.slice(0, 10), ...plan.toAdd]))
    expect(roundTripped.feeds).toEqual(fortyFeeds)
  })

  test('imports OPML file via settings panel button and calls import_opml declared action', async () => {
    const invokeAction = vi.fn().mockResolvedValue({ ok: true })
    const container = mount(
      <FrontPageSettingsPanel
        deckId={DECK_ID}
        config={sampleConfig()}
        models={SAMPLE_MODELS}
        invokeAction={invokeAction}
      />,
    )

    const xml = buildOpml([
      { url: 'https://orbitweekly.example/feed', title: 'Orbit Weekly' }, // duplicate
      { url: 'https://brandnew.example/atom.xml', title: 'Brand New Blog' },
    ])
    const file = new File([xml], 'reader-export.opml', { type: 'text/xml' })
    Object.defineProperty(file, 'text', { value: () => Promise.resolve(xml) })

    const input = container.querySelector('[data-fp-opml-input]') as HTMLInputElement
    Object.defineProperty(input, 'files', { value: [file], configurable: true })
    act(() => {
      input.dispatchEvent(new Event('change', { bubbles: true }))
    })
    await flush()

    expect(invokeAction).toHaveBeenCalledWith(
      'import_opml',
      { feeds: [{ url: 'https://brandnew.example/atom.xml', title: 'Brand New Blog' }] },
      { silent: true },
    )
    expect(container.querySelector('[data-fp-last-import]')?.textContent).toContain(
      'Last import: 2 feeds in reader-export.opml · 1 already present, skipped · 1 added',
    )
  })
})

// ---- 7. Smooth setup, live bind recovery, and fire-and-forget Write now (T-817) ------------------------------------

describe('T-817 front-page setup, live bind report, and fire-and-forget write_now', () => {
  test('auto-opens Settings on a fresh front-page deck with 0 feeds and clears stale missing_key once live data arrives', async () => {
    const emptyConfig: FrontPageConfigData = {
      ...sampleConfig(),
      feeds: [],
    }
    const detail: DeckDetail = {
      doc: {
        doc_id: DECK_ID,
        title: 'My front page',
        description: 'Personal front page',
        layout: 'grid',
        columns: 12,
        focus: null,
        script_ref: { active_rev: 1, updated_at: 1700000000 },
        sections: [
          {
            id: 's1',
            alias: 's1',
            kind: 'note',
            title: 'Masthead & lead',
            content: '{{page.masthead_md}}\n\n{{page.lead_md}}',
            col_span: 12,
            archived: false,
            rev: 1,
            rank: 1,
            created_at: 1700000000,
            created_by: 'owner',
            updated_at: 1700000000,
            updated_by: 'owner',
          },
        ],
        archived_sections: [],
      },
      runtime: {
        deck_id: DECK_ID,
        session_id: 'sess-fp-fresh',
        state: 'scheduled_idle',
        active_rev: 1,
        run_epoch: 1,
        step_count: 1,
        stale: false,
        consecutive_failures: 0,
        checkout_alive: true,
      },
      active_script: {
        deck_id: DECK_ID,
        rev: 1,
        code: 'async def collect(): pass',
        code_sha256: 'abc',
        revision_sha256: 'def',
        declared_actions: [
          { name: 'add_feed', title: 'Add feed', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
          { name: 'write_now', title: 'Write now', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
        ],
        mode: 'oneshot',
        interval_secs: 1800,
        status: 'approved',
        proposed_by: 'owner',
        change_summary: 'Front page template',
        created_at: '2026-12-16T10:00:00Z',
      },
      bind_report: [
        {
          section_id: 's1',
          title: 'Masthead & lead',
          kind: 'note',
          bind: 'page.masthead_md, page.lead_md',
          status: 'missing_key',
          detail: 'missing {{path}} key(s): page.masthead_md, page.lead_md',
        },
      ],
    }

    const activeData = {
      config: emptyConfig,
      page: {
        masthead_md: '## My front page',
        lead_md: '_Your first edition is being written…_',
      },
    }
    const liveState = makeStub(detail, {
      activeData,
      liveFrame: {
        deck_id: DECK_ID,
        script_rev: 1,
        run_epoch: 1,
        seq: 2,
        data: activeData,
        emitted_at: '2026-12-16T10:00:05Z',
      },
    })

    const router = createRouter({
      routeTree: createRootRoute({
        component: () => (
          <TooltipProvider>
            <DeckView deckId={DECK_ID} liveState={liveState} />
          </TooltipProvider>
        ),
      }),
      history: createMemoryHistory({ initialEntries: ['/'] }),
    })
    await router.load()

    const container = mount(<RouterProvider router={router} />)
    await flush()

    // Settings panel auto-opens for a fresh 0-feed front page deck
    expect(container.querySelector(`[data-frontpage-settings="${DECK_ID}"]`)).toBeTruthy()
    // Stale backend missing_key is replaced by live Bound status
    expect(container.querySelector('[data-deck-bind-badge="missing_key"]')).toBeNull()
    expect(container.querySelector('[data-deck-bind-badge="bound"]')).toBeTruthy()
  })

  test('fire-and-forget write_now closes settings panel when backend queues the edition', async () => {
    const invokeAction = vi.fn().mockResolvedValue({
      ok: true,
      result: { status: 'queued', queued: true, reason: 'write_now' },
    })
    const onClose = vi.fn()
    const container = mount(
      <FrontPageSettingsPanel
        deckId={DECK_ID}
        config={sampleConfig()}
        models={SAMPLE_MODELS}
        invokeAction={invokeAction}
        onClose={onClose}
      />,
    )

    act(() => {
      ;(container.querySelector('[data-fp-write-now-btn]') as HTMLButtonElement).click()
    })
    await flush()

    expect(invokeAction).toHaveBeenCalledWith('write_now', {}, { silent: true })
    expect(onClose).toHaveBeenCalledTimes(1)
  })
})

// ---- 8. No-script recovery banner & Re-apply front page script (T-889) ---------------------------------------------

describe('T-889 no-script banner and front-page script re-apply', () => {
  function makeNoScriptDetail(sections: DeckDetail['doc']['sections']): DeckDetail {
    return {
      doc: {
        doc_id: DECK_ID,
        title: 'My front page',
        description: 'Personal front page written from your RSS feeds.',
        layout: 'grid',
        columns: 12,
        focus: null,
        script_ref: { active_rev: null, pending_rev: null, updated_at: 1700000000 },
        sections,
        archived_sections: [],
      },
      runtime: {
        deck_id: DECK_ID,
        session_id: 'sess-no-script',
        state: 'stopped',
        active_rev: null,
        pending_rev: null,
        run_epoch: 0,
        step_count: 0,
        stale: false,
        consecutive_failures: 0,
        checkout_alive: false,
      },
      active_script: null,
      pending_script: null,
    }
  }

  async function renderDeck(detail: DeckDetail, overrides: Partial<ReturnType<typeof makeStub>> = {}) {
    const liveState = makeStub(detail, overrides)
    const router = createRouter({
      routeTree: createRootRoute({
        component: () => (
          <TooltipProvider>
            <DeckView deckId={DECK_ID} liveState={liveState} />
          </TooltipProvider>
        ),
      }),
      history: createMemoryHistory({ initialEntries: ['/'] }),
    })
    await router.load()
    const container = mount(<RouterProvider router={router} />)
    await flush()
    return { container, liveState }
  }

  test('shows no-script banner without front-page action for a generic deck with no active or pending script', async () => {
    const detail = makeNoScriptDetail([
      {
        id: 's1',
        alias: 's1',
        kind: 'note',
        title: 'Overview',
        content: 'Plain markdown note',
        col_span: 12,
        archived: false,
        rev: 1,
        rank: 1,
        created_at: 1700000000,
        created_by: 'owner',
        updated_at: 1700000000,
        updated_by: 'owner',
      },
    ])
    const { container } = await renderDeck(detail)
    const banner = container.querySelector('[data-deck-no-script-banner]')
    expect(banner).toBeTruthy()
    expect(banner?.textContent).toContain('This deck has no script on this engine.')
    expect(container.querySelector('[data-deck-reapply-frontpage-script]')).toBeNull()
  })

  test('shows Re-apply front page script action with pointer-coarse sizing and invokes reapplyTemplateScript', async () => {
    const detail = makeNoScriptDetail([
      {
        id: 's1',
        alias: 's1',
        kind: 'note',
        title: 'Masthead & lead',
        content: '{{page.masthead_md}}\n\n{{page.lead_md}}',
        col_span: 12,
        archived: false,
        rev: 1,
        rank: 1,
        created_at: 1700000000,
        created_by: 'owner',
        updated_at: 1700000000,
        updated_by: 'owner',
      },
    ])
    const reapplyTemplateScript = vi.fn(async () => ({
      deck_id: DECK_ID,
      rev: 1,
      code: 'DECK_ID = "dk"',
      code_sha256: 'abc',
      revision_sha256: 'def',
      declared_actions: [],
      mode: 'oneshot' as const,
      interval_secs: 1800,
      status: 'pending_review' as const,
      proposed_by: 'owner:test',
      change_summary: 'Front page RSS template',
      created_at: '2026-12-26T00:00:00Z',
    }))

    const { container } = await renderDeck(detail, { reapplyTemplateScript })
    const banner = container.querySelector('[data-deck-no-script-banner]')
    expect(banner).toBeTruthy()
    expect(banner?.textContent).toContain('This deck has no script on this engine.')

    const btn = container.querySelector<HTMLButtonElement>('[data-deck-reapply-frontpage-script]')
    expect(btn).toBeTruthy()
    expect(btn?.textContent).toContain('Re-apply front page script')
    expect(btn?.className).toContain('pointer-coarse:min-h-11')

    act(() => {
      btn!.click()
    })
    await flush()

    expect(reapplyTemplateScript).toHaveBeenCalledTimes(1)
    expect(reapplyTemplateScript).toHaveBeenCalledWith('front-page')
  })

  test('hides no-script banner when a pending script or active_rev is present', async () => {
    const withPending = makeNoScriptDetail([
      {
        id: 's1',
        alias: 's1',
        kind: 'note',
        title: 'Masthead & lead',
        content: '{{page.masthead_md}}',
        col_span: 12,
        archived: false,
        rev: 1,
        rank: 1,
        created_at: 1700000000,
        created_by: 'owner',
        updated_at: 1700000000,
        updated_by: 'owner',
      },
    ])
    withPending.pending_script = {
      deck_id: DECK_ID,
      rev: 1,
      code: 'async def collect(): pass',
      code_sha256: 'abc',
      revision_sha256: 'def',
      declared_actions: [],
      mode: 'oneshot',
      interval_secs: 1800,
      status: 'pending_review',
      proposed_by: 'owner:test',
      change_summary: 'Pending review',
      created_at: '2026-12-26T00:00:00Z',
    }
    const { container: c1 } = await renderDeck(withPending)
    expect(c1.querySelector('[data-deck-no-script-banner]')).toBeNull()
    expect(c1.querySelector('[data-deck-pending-review]')).toBeTruthy()

    const withActive = makeNoScriptDetail([])
    withActive.runtime.active_rev = 1
    const { container: c2 } = await renderDeck(withActive)
    expect(c2.querySelector('[data-deck-no-script-banner]')).toBeNull()
  })
})
