// Design 248 §5 visual check, dev only: `bunx vite` then open `/src/dev/briefing-fixture.html`
// (`?theme=dark`, `?hover=<seq>.<sentence>` forces that transcript sentence's source tooltip open — default `3.1`,
// `?hover=none` for none). Renders the real BriefingPanel from a canned mid-briefing `BriefingState` (§5.1 examples):
// Migration writer answered with a note (Undo open, 3 s left), Build fixer's "delete the target folder" waiting on a
// read-back, Release captain's tag push still queued; the clock is frozen so screenshots are stable. Compare with
// `docs/design/248-attention-inbox-redesign/png/briefing-desktop-{light,dark}.png`.
import '@/styles.css'
import { StrictMode, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { BriefingPanel } from '@/components/briefing/BriefingPanel'
import { type BriefItemInfo, parseHover } from '@/components/briefing/model'
import type { BriefingLogRow, BriefingState, BriefingUtterance } from '@/lib/briefing'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const NOW = Date.UTC(2026, 11, 17, 17, 0, 0)
const ASK = 'ask:019a2073-91c0-7000-8000-000000000001'
const RM = 'approval:019a2072-7f20-7000-8000-000000000001'
const TAG = 'approval:019a2072-7f90-7000-8000-000000000002'

const ITEMS: Record<string, BriefItemInfo> = {
  [ASK]: { title: 'Migration writer', detail: 'keep the v1 export endpoint, or remove it', hue: 2 },
  [RM]: { title: 'Build fixer', detail: 'delete the target folder', hue: 2 },
  [TAG]: { title: 'Release captain', detail: 'push the tag v2.44.0 to bd', hue: 0 },
}

const s = (text: string, refs: string[], item: string | null = null) => ({ text, refs, item })
/** An utterance with the engine's defaults for the fields a fixture leaves out. */
type Said = Omit<BriefingUtterance, 'item' | 'earcon' | 'labels' | 'polished'> & Partial<BriefingUtterance>
const full = (u: Said): BriefingUtterance => ({ item: null, earcon: null, labels: [], polished: false, ...u })
const said: BriefingUtterance[] = (
  [
    {
      seq: 0,
      kind: 'overview',
      sentences: [
        s('Three things have agents stopped on you.', [`${ASK}.lane`, `${RM}.lane`, `${TAG}.lane`]),
        s('Vault redesign: Migration writer has a question,', [`${ASK}.effort.name`, `${ASK}.asker.role`], ASK),
        s(
          'and Build fixer wants to delete the target folder for a clean build; Test runner is waiting on it.',
          [`${RM}.asker.role`, `${RM}.ask_line`, `${RM}.waiting_behind`],
          RM,
        ),
        s('Release 2.44: Release captain wants to push the tag to bd.', [`${TAG}.effort.name`, `${TAG}.ask_line`], TAG),
        s('Start with Migration writer?', []),
      ],
      expects_answer: true,
      labels: ['go', 'skip'],
      words: 46,
    },
    {
      seq: 1,
      kind: 'item',
      item: ASK,
      sentences: [
        s('Migration writer, on Vault redesign, asks:', [`${ASK}.asker.role`, `${ASK}.effort.name`]),
        s('keep the v1 export endpoint for one more release, or remove it now?', [`${ASK}.ask_line`]),
        s('Removing it drops two integration tests and the export v1 flag.', [`${ASK}.outcomes[1].detail`]),
        s('Keep, or remove?', [`${ASK}.outcomes`]),
      ],
      expects_answer: true,
      labels: ['keep one release', 'remove now'],
      words: 33,
    },
    {
      seq: 2,
      kind: 'confirm',
      item: ASK,
      sentences: [s('Kept. Note sent to Migration writer.', [`${ASK}.asker.role`])],
      earcon: 'done',
      expects_answer: false,
      words: 6,
    },
    {
      seq: 3,
      kind: 'item',
      item: RM,
      sentences: [
        s('Build fixer, on Vault redesign,', [`${RM}.asker.role`, `${RM}.effort.name`]),
        s('wants to run rm -rf target for a clean rebuild — about six minutes.', [`${RM}.ask_line`, `${RM}.detail`]),
        s('Allow, and it continues and Test runner resumes. Deny, and it stops.', [
          `${RM}.outcomes`,
          `${RM}.waiting_behind`,
        ]),
        s('Your double says allow.', [`${RM}.double`]),
        s('Allow or deny?', [`${RM}.outcomes`]),
      ],
      expects_answer: true,
      labels: ['allow', 'deny'],
      words: 38,
      polished: true,
    },
    {
      seq: 4,
      kind: 'read_back',
      item: RM,
      sentences: [s('Delete the target folder — allow, right?', [`${RM}.ask_line`, `${RM}.risk`])],
      expects_answer: true,
      labels: ['yes', 'no'],
      words: 7,
    },
  ] satisfies Said[]
).map(full)

const STATE: BriefingState = {
  id: 'brf_01JFX7Q2M8Y4V6T0B3N5K9H2D1',
  surface: 'desktop',
  status: 'awaiting_read_back',
  started_ms: NOW - 72_000,
  cursor: 1,
  items: [
    { item: ASK, lane: 'stopped', state: 'acted', action: 'kept one release + note' },
    { item: RM, lane: 'stopped', state: 'current', action: null },
    { item: TAG, lane: 'stopped', state: 'pending', action: null },
  ],
  said,
  heard: [
    {
      after_seq: 1,
      transcript: 'keep it, and tell it to put the removal on the v2.45 milestone',
      answer: {
        label: 'keep one release',
        action: 'answer:0',
        confidence: 0.91,
        note: 'put the removal on the v2.45 milestone',
        classifier: 'decision:brief-v1',
      },
      outcome: { kind: 'acted', action: 'Kept one release', undo_until_ms: NOW + 3000 },
      at_ms: NOW - 21_000,
    },
    {
      after_seq: 3,
      transcript: 'allow',
      answer: { label: 'allow', action: 'allow', confidence: 0.97, note: null, classifier: 'decision:brief-v1' },
      outcome: { kind: 'read_back' },
      at_ms: NOW - 2_000,
    },
  ],
  undo_until_ms: NOW + 3000,
  recap: null,
  push_to_talk: true,
}

const LOG: BriefingLogRow[] = [
  {
    seq: 0,
    item: null,
    text: said[0]!.sentences.map((x) => x.text).join(' '),
    refs: said[0]!.sentences.flatMap((x) => x.refs),
    model: null,
    validator: 'template',
    at_ms: NOW - 72_000,
  },
  {
    seq: 1,
    item: ASK,
    text: said[1]!.sentences.map((x) => x.text).join(' '),
    refs: said[1]!.sentences.flatMap((x) => x.refs),
    model: 'title · qwen3-4b',
    validator: 'rejected:unknown number "v3"',
    at_ms: NOW - 44_000,
  },
  {
    seq: 3,
    item: RM,
    text: said[3]!.sentences.map((x) => x.text).join(' '),
    refs: said[3]!.sentences.flatMap((x) => x.refs),
    model: 'title · qwen3-4b',
    validator: 'accepted',
    at_ms: NOW - 14_000,
  },
  {
    seq: 4,
    item: RM,
    text: said[4]!.sentences[0]!.text,
    refs: said[4]!.sentences[0]!.refs,
    model: null,
    validator: 'template',
    at_ms: NOW - 1_500,
  },
]

const hover = parseHover(query.get('hover') ?? '3.1')

function Fixture() {
  const [focused, setFocused] = useState<string | null>(null)
  const act = (what: string) => async () => console.info(`briefing fixture: ${what}`)
  return (
    <div className="flex h-dvh flex-col bg-background">
      <BriefingPanel
        className="flex-1"
        state={STATE}
        log={LOG}
        describe={(id) => ITEMS[id]}
        onFocusItem={(id) => setFocused(id)}
        aec={false}
        now={NOW}
        hover={hover}
        actions={{
          answer: async (t, o) => console.info('briefing fixture: answer', t, o),
          undo: act('undo'),
          next: act('next'),
          pause: act('pause'),
          resume: act('resume'),
          end: act('end'),
        }}
      />
      {focused && (
        <p className="shrink-0 border-t border-border-subtle px-5 py-1.5 text-xs text-fg-tertiary">
          onFocusItem → <span className="font-mono">{focused}</span>
        </p>
      )}
    </div>
  )
}

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <Fixture />
  </StrictMode>,
)
