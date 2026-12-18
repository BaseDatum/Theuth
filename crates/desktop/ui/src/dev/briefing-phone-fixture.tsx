// Design 248 §5.4 visual check, dev only: `bunx vite` then open `/src/dev/briefing-phone-fixture.html` in a
// 390×844 viewport (`?theme=dark`; `?view=recap` shows a finished briefing).
// Renders the real PhoneBriefing from a canned mid-briefing `BriefingState` (the mock's call: item 3 of 4, Release
// captain's public push waiting on a read-back, Undo open); the clock is frozen so screenshots are stable. Compare
// with `docs/design/248-attention-inbox-redesign/png/briefing-phone-{light,dark}.png`.
import '@/styles.css'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import type { BriefItemInfo } from '@/components/briefing/model'
import { PhoneBriefing } from '@/components/briefing/phone/PhoneBriefing'
import type { BriefingSentence, BriefingState, BriefingUtterance } from '@/lib/briefing'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const NOW = Date.UTC(2026, 11, 17, 17, 0, 0)
const RM = 'approval:019a2072-7f20-7000-8000-000000000001'
const ASK = 'ask:019a2073-91c0-7000-8000-000000000001'
const TAG = 'approval:019a2072-7f90-7000-8000-000000000002'
const SECRET = 'secret:019a2074-0000-7000-8000-000000000003'

const ITEMS: Record<string, BriefItemInfo> = {
  [RM]: { title: 'Build fixer', detail: 'Vault redesign', hue: 2 },
  [ASK]: { title: 'Migration writer', detail: 'Vault redesign', hue: 2 },
  [TAG]: { title: 'Release captain', detail: 'Release v2.44', hue: 0 },
  [SECRET]: { title: 'Channel setup', detail: 'secret (screen only)', hue: 4 },
}

const s = (text: string, refs: string[], item: string | null = null): BriefingSentence => ({ text, refs, item })
const u = (
  seq: number,
  kind: BriefingUtterance['kind'],
  item: string | null,
  sentences: BriefingSentence[],
  extra: Partial<BriefingUtterance> = {},
): BriefingUtterance => ({
  seq,
  kind,
  item,
  sentences,
  expects_answer: false,
  labels: [],
  words: 0,
  earcon: null,
  polished: false,
  ...extra,
})

const said: BriefingUtterance[] = [
  u(
    0,
    'overview',
    null,
    [
      s('Four things have agents stopped on you; three more can wait.', [`${RM}.lane`]),
      s('One secret, for Channel setup, needs your screen.', [`${SECRET}.kind`], SECRET),
      s('Start with Build fixer?', []),
    ],
    { expects_answer: true, labels: ['go', 'skip'] },
  ),
  u(
    1,
    'item',
    RM,
    [
      s(
        'Build fixer, on Vault redesign, wants to run rm -rf target for a clean rebuild.',
        [`${RM}.asker.role`, `${RM}.ask_line`],
        RM,
      ),
      s('Allow or deny?', [`${RM}.outcomes`], RM),
    ],
    { expects_answer: true, labels: ['allow', 'deny'] },
  ),
  u(2, 'confirm', RM, [s('Allowed.', [], RM)], { earcon: 'done' }),
  u(
    3,
    'item',
    ASK,
    [s('Migration writer asks: keep the v1 export for one more release, or remove it now?', [`${ASK}.ask_line`], ASK)],
    {
      expects_answer: true,
      labels: ['keep one release', 'remove now'],
    },
  ),
  u(4, 'confirm', ASK, [s('Kept one release.', [], ASK)], { earcon: 'done' }),
  u(
    5,
    'item',
    TAG,
    [
      s(
        "Release captain wants to push the tag and main to bd — that's public.",
        [`${TAG}.asker.role`, `${TAG}.ask_line`],
        TAG,
      ),
      s(
        'Allow, and CI publishes every platform and TestFlight. Deny, and the release stays local.',
        [`${TAG}.outcomes`],
        TAG,
      ),
      s('Allow or deny?', [`${TAG}.outcomes`], TAG),
    ],
    { expects_answer: true, labels: ['allow', 'deny'] },
  ),
  u(6, 'read_back', TAG, [s('Public push — allow, right?', [`${TAG}.outcomes[0].label`], TAG)], {
    expects_answer: true,
    labels: ['yes', 'no'],
  }),
]

const running: BriefingState = {
  id: 'brf_fixture',
  surface: 'phone',
  status: 'awaiting_read_back',
  started_ms: NOW - 108_000,
  cursor: 2,
  items: [
    { item: RM, lane: 'stopped', state: 'acted', action: 'allow' },
    { item: ASK, lane: 'stopped', state: 'acted', action: 'keep one release' },
    { item: TAG, lane: 'stopped', state: 'current', action: null },
    { item: SECRET, lane: 'stopped', state: 'needs_screen', action: null },
  ],
  said,
  heard: [
    {
      after_seq: 1,
      transcript: 'allow',
      answer: null,
      outcome: { kind: 'acted', action: 'allow', undo_until_ms: NOW - 60_000 },
      at_ms: NOW - 70_000,
    },
    {
      after_seq: 3,
      transcript: 'keep it one more release',
      answer: null,
      outcome: { kind: 'acted', action: 'keep one release', undo_until_ms: NOW + 3000 },
      at_ms: NOW - 2_000,
    },
    { after_seq: 5, transcript: 'yeah go ahead', answer: null, outcome: { kind: 'read_back' }, at_ms: NOW - 1_000 },
  ],
  undo_until_ms: NOW + 3000,
  recap: null,
  push_to_talk: false,
}

const done: BriefingState = {
  ...running,
  status: 'done',
  cursor: 4,
  items: running.items.map((i) => (i.item === TAG ? { ...i, state: 'acted', action: 'allow' } : i)),
  undo_until_ms: null,
  recap: {
    acted: 3,
    forwarded: 0,
    later: 0,
    skipped: 0,
    needs_screen: 1,
    answered_elsewhere: 0,
    failed: 0,
    text: 'Three allowed. One needs your screen.',
  },
}

const noop = async () => undefined

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <div style={{ height: '100dvh' }}>
      <PhoneBriefing
        state={query.get('view') === 'recap' ? done : running}
        describe={(id) => ITEMS[id]}
        now={NOW}
        actions={{
          answer: noop,
          undo: noop,
          skip: noop,
          pause: noop,
          resume: noop,
          end: noop,
          mute: async () => undefined,
        }}
      />
    </div>
  </StrictMode>,
)
