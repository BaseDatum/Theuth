// Design 248: Attention Inbox fixtures —
// 1. `attentionFixture(now)`: 34 items covering every kind, enriched with Design 248 P2 engine fields
//    (`lane`, `effort`, `asker`, `ask_line`, `outcomes`, `waiting_behind`, `why_here`).
// 2. `design248Fixture(now)`: the reference scene from `docs/design/248-attention-inbox-redesign/`
//    (Vault redesign, Release v2.44, Channel setup, Listing scraper, eng-lead desk, 12 digest items).
import type {
  AttentionAsker,
  AttentionEffort,
  AttentionItem,
  AttentionLane,
  AttentionReason,
  AttentionSignal,
  ItemOutcome,
  WaitingAgent,
} from '@/rpc/bindings/method.roster.output'
import { effortHue } from '@/components/attention/model'

/** A fixed instant for tests: 2026-11-21 14:00:00 UTC. */
export const ATTENTION_FIXTURE_NOW = Date.UTC(2026, 10, 21, 14, 0, 0)

const R1 = '019a2070-0000-7000-8000-000000000001'
const BUILDER = '019a2070-0000-7000-8000-000000000011'
const TESTER = '019a2070-0000-7000-8000-000000000013'
const OPS = '019a2070-0000-7000-8000-000000000002'
const RESEARCH = '019a2070-0000-7000-8000-000000000003'
const READER = '019a2070-0000-7000-8000-000000000031'
const TALK = '019a2070-0000-7000-8000-000000000004'
const LAB = '019a2070-0000-7000-8000-000000000005'
const WRITER = '019a2070-0000-7000-8000-000000000006'
const DIGEST = '019a2070-0000-7000-8000-000000000007'
const MIGRATE = '019a2070-0000-7000-8000-000000000008'
const SCRATCH = '019a2070-0000-7000-8000-000000000009'
const CHANGELOG = '019a2070-0000-7000-8000-000000000010'

/** Session id → what the engine resolves through the lineage (project on the root; path root first). */
const LINEAGE: Record<string, Pick<AttentionItem, 'project' | 'root_session' | 'parent_session' | 'path'>> = {
  [R1]: { project: 'release-2.5', root_session: R1, parent_session: null, path: ['Ship 2.5 release'] },
  [BUILDER]: { project: 'release-2.5', root_session: R1, parent_session: R1, path: ['Ship 2.5 release', 'builder'] },
  [TESTER]: { project: 'release-2.5', root_session: R1, parent_session: R1, path: ['Ship 2.5 release', 'tester'] },
  [OPS]: { project: 'theuth', root_session: OPS, parent_session: null, path: ['ops desk'] },
  [RESEARCH]: { project: null, root_session: RESEARCH, parent_session: null, path: ['Competitor research'] },
  [READER]: { project: null, root_session: RESEARCH, parent_session: RESEARCH, path: ['Competitor research', 'reader'] },
  [TALK]: { project: 'theuth', root_session: TALK, parent_session: null, path: ['Talk view polish'] },
  [LAB]: { project: null, root_session: LAB, parent_session: null, path: ['Stripe export (lab)'] },
  [WRITER]: { project: 'docs', root_session: WRITER, parent_session: null, path: ['writer desk'] },
  [DIGEST]: { project: 'docs', root_session: DIGEST, parent_session: null, path: ['Weekly digest'] },
  [MIGRATE]: { project: 'theuth', root_session: MIGRATE, parent_session: null, path: ['Migrate the tasks store'] },
  [SCRATCH]: { project: null, root_session: SCRATCH, parent_session: null, path: ['Scratch: regex help'] },
  [CHANGELOG]: { project: 'release-2.5', root_session: CHANGELOG, parent_session: null, path: ['Changelog draft'] },
}

const at = (session: string): Pick<AttentionItem, 'session' | 'project' | 'root_session' | 'parent_session' | 'path'> => ({ session, ...LINEAGE[session]! })
const r = (signal: AttentionSignal, points: number, text: string): AttentionReason => ({ signal, points, text })

const BLANK: Omit<AttentionItem, 'id' | 'kind' | 'title' | 'at_ms' | 'score' | 'reasons'> = {
  detail: null,
  task: null,
  task_key: null,
  agent: null,
  session: null,
  approval: null,
  decision: null,
  packet: null,
  ask: null,
  turn: null,
  waiting_since_ms: null,
  summary: null,
  next_steps: [],
  context: null,
  priority: null,
  rank: 5,
  alert: null,
  risk: null,
  tool: null,
  deadline_ms: null,
  expires_ms: null,
  blocks: 0,
  session_live: false,
  project: null,
  root_session: null,
  parent_session: null,
  path: [],
  stop: null,
  lane: null,
  effort: null,
  asker: null,
  ask_line: null,
  outcomes: [],
  waiting_behind: [],
  why_here: null,
}

function defaultLane(i: AttentionItem): AttentionLane {
  switch (i.kind) {
    case 'approval':
    case 'ask':
    case 'decision':
    case 'secret':
    case 'handoff':
    case 'contact_first':
      return 'stopped'
    case 'resume':
      return i.id.startsWith('resume:boot:') || i.detail !== null ? 'digest' : 'stopped'
    case 'blocked':
      return i.id.startsWith('autoresearch:launch:') ? 'stopped' : 'when_you_can'
    case 'home':
      return i.id.startsWith('node:') ? 'stopped' : 'when_you_can'
    case 'node':
    case 'review':
    case 'hire':
      return 'when_you_can'
    case 'budget':
      return i.detail?.includes('paused') ? 'when_you_can' : 'digest'
    case 'plugin':
      return i.id.startsWith('plugin-notify:') ? 'digest' : 'when_you_can'
    case 'mail':
      return 'when_you_can'
    case 'finished':
      return i.stop?.outcome === 'failed' || i.stop?.outcome === 'timed_out' ? 'when_you_can' : 'digest'
    default:
      return 'digest'
  }
}

function enrich(raw: AttentionItem): AttentionItem {
  const lane = raw.lane ?? defaultLane(raw)
  const effort: AttentionEffort =
    raw.effort ??
    (raw.agent
      ? { id: `desk:${raw.agent}`, name: `${raw.agent} desk`, kind: 'desk', project: raw.project, hue: effortHue(`desk:${raw.agent}`) }
      : raw.root_session
        ? { id: `root:${raw.root_session}`, name: raw.path[0] ?? raw.title, kind: 'root', project: raw.project, hue: effortHue(`root:${raw.root_session}`) }
        : { id: `root:${raw.id}`, name: raw.title, kind: 'root', project: raw.project, hue: effortHue(`root:${raw.id}`) })
  const role = raw.path.at(-1) ?? raw.agent ?? effort.name
  const asker: AttentionAsker = raw.asker ?? {
    session: raw.session,
    role,
    harness: raw.session ? 'theuth' : null,
    mission: raw.context?.request ?? (raw.path[0] ? `Work on ${raw.path[0]}.` : null),
    status: raw.session_live ? `Waiting on ${raw.kind}` : null,
    todo: null,
  }
  const ask_line = raw.ask_line ?? (raw.kind === 'ask' && raw.ask?.questions[0]?.question ? raw.ask.questions[0].question : raw.title)
  const outcomes: ItemOutcome[] =
    raw.outcomes && raw.outcomes.length > 0
      ? raw.outcomes
      : raw.kind === 'approval'
        ? [
            { action: 'allow', label: 'Allow', consequence: raw.blocks > 0 ? `continues; ${raw.blocks} waiting resume.` : 'continues with the tool call.' },
            { action: 'deny', label: 'Deny', consequence: `${asker.role} stops and reports back.` },
          ]
        : []
  const waiting_behind: WaitingAgent[] =
    raw.waiting_behind && raw.waiting_behind.length > 0
      ? raw.waiting_behind
      : raw.blocks > 0
        ? Array.from({ length: raw.blocks }, (_, k) => ({
            session: `${raw.session ?? raw.id}:wait-${k + 1}`,
            role: k === 0 ? 'Test runner' : `Worker ${k + 1}`,
            status: 'Waiting for this step to finish',
          }))
        : []
  const why_here =
    raw.why_here ??
    (lane === 'stopped' ? `stops ${1 + waiting_behind.length} ${1 + waiting_behind.length === 1 ? 'agent' : 'agents'}` : raw.kind)
  return { ...raw, lane, effort, asker, ask_line, outcomes, waiting_behind, why_here }
}

const item = (over: Partial<AttentionItem> & Pick<AttentionItem, 'id' | 'kind' | 'title' | 'at_ms' | 'score' | 'reasons'>): AttentionItem =>
  enrich({ ...BLANK, ...over })

/** The 34-item multi-kind fixture at `now`, enriched with Design 248 P2 engine fields. */
export function attentionFixture(now: number): AttentionItem[] {
  return [
    item({
      id: 'approval:019a2072-0000-7000-8000-000000000001',
      kind: 'approval',
      title: 'builder wants to run shell',
      ask_line: 'Wants to delete relay-canary deployment in prod to roll back 2.5.',
      detail: 'kubectl delete deployment relay-canary -n prod',
      at_ms: now - 180_000,
      waiting_since_ms: now - 180_000,
      approval: '019a2072-0000-7000-8000-000000000001',
      priority: 'high',
      risk: 'destructive',
      tool: 'shell',
      ...at(BUILDER),
      rank: 107,
      context: { request: 'Ship 2.5: roll the canary back if the error rate stays above 2 %.', last_reply: 'Error rate is 3.1 % for ten minutes; rolling the canary back.' },
      deadline_ms: now + 120_000,
      blocks: 2,
      session_live: true,
      score: 1213,
      reasons: [r('base', 600, 'approval'), r('live', 300, 'agent waiting on you'), r('risk', 100, 'destructive'), r('blocks', 80, 'blocks 2 agents'), r('task', 80, 'high priority · ranked project'), r('deadline', 50, 'denies itself in 2:00'), r('age', 3, 'waiting 3 min')],
    }),
    item({
      id: 'ask:019a2073-0000-7000-8000-000000000002',
      kind: 'ask',
      title: 'tester asks: Run the slow integration suite too?',
      ask_line: 'Run the slow integration suite too? It adds forty minutes.',
      detail: 'Yes · No · Only the relay tests',
      at_ms: now - 1_500_000,
      waiting_since_ms: now - 1_500_000,
      priority: 'high',
      ...at(TESTER),
      rank: 107,
      ask: { type: 'AskRequested', id: '019a2073-0000-7000-8000-000000000002', session: TESTER, questions: [{ id: 'slow', question: 'Run the slow integration suite too? It adds forty minutes.', options: [{ label: 'Yes' }, { label: 'No' }, { label: 'Only the relay tests' }], recommended: 2 }] },
      deadline_ms: now + 300_000,
      blocks: 1,
      session_live: true,
      score: 1212,
      reasons: [r('base', 600, 'question'), r('live', 300, 'agent waiting on you'), r('deadline', 167, 'times out in 5:00'), r('task', 80, 'high priority · ranked project'), r('blocks', 40, 'blocks 1 agent'), r('age', 25, 'waiting 25 min')],
    }),
    item({
      id: 'decision:019a2071-0000-7000-8000-000000000001:decision:019a2074-0000-7000-8000-000000000001',
      kind: 'decision',
      title: 'Roll back 2.4.1 now, or ship the hotfix in forty minutes?',
      detail: 'ops · Ship 2.4.1',
      at_ms: now - 60_000,
      waiting_since_ms: now - 60_000,
      task: '019a2071-0000-7000-8000-000000000001',
      agent: 'ops',
      decision: 'decision:019a2074-0000-7000-8000-000000000001',
      packet: 'decision:019a2074-0000-7000-8000-000000000001',
      priority: 'urgent',
      ...at(OPS),
      rank: 209,
      blocks: 3,
      session_live: true,
      score: 1121,
      reasons: [r('base', 600, 'decision'), r('live', 300, 'agent waiting on you'), r('blocks', 120, 'blocks 3 agents'), r('task', 100, 'urgent priority · ranked project'), r('age', 1, 'waiting 1 min')],
    }),
    item({ id: 'approval:019a2072-0000-7000-8000-000000000004', kind: 'approval', title: 'ops wants to run fetch', detail: 'GET https://api.crunchbase.com/v4/entities/organizations/initech', at_ms: now - 240_000, waiting_since_ms: now - 240_000, agent: 'ops', approval: '019a2072-0000-7000-8000-000000000004', risk: 'mutating', tool: 'fetch', ...at(OPS), deadline_ms: now + 60_000, session_live: true, score: 1084, reasons: [r('base', 600, 'approval'), r('live', 300, 'agent waiting on you'), r('deadline', 150, 'denies itself in 1:00'), r('risk', 30, 'mutating'), r('age', 4, 'waiting 4 min')] }),
    item({ id: 'approval:019a2072-0000-7000-8000-000000000003', kind: 'approval', title: 'ops wants to run fetch', detail: 'GET https://api.crunchbase.com/v4/entities/organizations/globex', at_ms: now - 120_000, waiting_since_ms: now - 120_000, agent: 'ops', approval: '019a2072-0000-7000-8000-000000000003', risk: 'mutating', tool: 'fetch', ...at(OPS), deadline_ms: now + 180_000, session_live: true, score: 932, reasons: [r('base', 600, 'approval'), r('live', 300, 'agent waiting on you'), r('risk', 30, 'mutating'), r('age', 2, 'waiting 2 min')] }),
    item({ id: 'approval:019a2072-0000-7000-8000-000000000002', kind: 'approval', title: 'ops wants to run fetch', detail: 'GET https://api.crunchbase.com/v4/entities/organizations/acme', at_ms: now - 60_000, waiting_since_ms: now - 60_000, agent: 'ops', approval: '019a2072-0000-7000-8000-000000000002', risk: 'mutating', tool: 'fetch', ...at(OPS), deadline_ms: now + 240_000, session_live: true, score: 931, reasons: [r('base', 600, 'approval'), r('live', 300, 'agent waiting on you'), r('risk', 30, 'mutating'), r('age', 1, 'waiting 1 min')] }),
    item({ id: 'approval:019a2072-0000-7000-8000-000000000005', kind: 'approval', title: 'reader wants to run browser', detail: 'log in to stripe.com as sky@theuth.dev', at_ms: now - 30_000, waiting_since_ms: now - 30_000, approval: '019a2072-0000-7000-8000-000000000005', risk: 'mutating', tool: 'browser', ...at(READER), deadline_ms: now + 270_000, session_live: true, score: 930, reasons: [r('base', 600, 'approval'), r('live', 300, 'agent waiting on you'), r('risk', 30, 'mutating')] }),
    item({ id: 'ask:019a2073-0000-7000-8000-000000000001', kind: 'ask', title: 'Competitor research asks: Which three competitors should the table cover?', detail: '2 questions', at_ms: now - 600_000, waiting_since_ms: now - 600_000, ...at(RESEARCH), ask: { type: 'AskRequested', id: '019a2073-0000-7000-8000-000000000001', session: RESEARCH, questions: [{ id: 'which', question: 'Which three competitors should the table cover?', options: [{ label: 'Acme, Globex, Initech', description: 'The three in last quarter’s deck.' }, { label: 'The top three by revenue', description: 'Needs the Crunchbase pull first.' }], recommended: 0 }, { id: 'depth', question: 'How deep per competitor: one row or one page?', options: [] }] }, deadline_ms: now + 1_200_000, session_live: true, score: 910, reasons: [r('base', 600, 'question'), r('live', 300, 'agent waiting on you'), r('age', 10, 'waiting 10 min')] }),
    item({ id: 'handoff:019a2076-0000-7000-8000-000000000001', kind: 'handoff', title: 'Stripe export (lab) needs you: Stripe wants a one-time code from your phone', detail: 'lab', at_ms: now - 360_000, waiting_since_ms: now - 360_000, ...at(LAB), deadline_ms: now + 1_440_000, session_live: true, score: 906, reasons: [r('base', 600, 'hand-off'), r('live', 300, 'agent waiting on you'), r('age', 6, 'waiting 6 min')] }),
    item({ id: 'secret:019a2075-0000-7000-8000-000000000001', kind: 'secret', title: 'Stripe export (lab) asks for a secret: STRIPE_API_KEY', detail: 'lab', at_ms: now - 120_000, waiting_since_ms: now - 120_000, ...at(LAB), deadline_ms: now + 1_680_000, session_live: true, score: 902, reasons: [r('base', 600, 'secret request'), r('live', 300, 'agent waiting on you'), r('age', 2, 'waiting 2 min')] }),
    item({ id: 'secret:019a2075-0000-7000-8000-000000000002', kind: 'secret', title: 'writer asks for a secret: Postgres login', detail: 'this Mac', at_ms: now - 1_680_000, waiting_since_ms: now - 1_680_000, agent: 'writer', ...at(WRITER), deadline_ms: now + 120_000, score: 845, reasons: [r('base', 600, 'secret request'), r('deadline', 217, 'times out in 2:00'), r('age', 28, 'waiting 28 min')] }),
    item({ id: 'decision:019a2071-0000-7000-8000-000000000002:decision:019a2074-0000-7000-8000-000000000002', kind: 'decision', title: 'Keep the pricing change in Highlights, or move it under Changes?', detail: 'writer · Release notes 2.5', at_ms: now - 2_700_000, waiting_since_ms: now - 2_700_000, task: '019a2071-0000-7000-8000-000000000002', agent: 'writer', decision: 'decision:019a2074-0000-7000-8000-000000000002', packet: 'decision:019a2074-0000-7000-8000-000000000002', priority: 'medium', ...at(WRITER), score: 695, reasons: [r('base', 600, 'decision'), r('task', 50, 'medium priority'), r('age', 45, 'waiting 45 min')] }),
    item({ id: `resume:${TALK}:019a2077-0000-7000-8000-000000000001`, kind: 'resume', title: 'Talk view polish was interrupted by a restart — resume?', at_ms: now - 1_200_000, waiting_since_ms: now - 1_200_000, ...at(TALK), score: 620, reasons: [r('base', 600, 'interrupted turn'), r('age', 20, 'waiting 20 min')] }),
    item({ id: 'autoresearch:launch:blurb-tone:3', kind: 'blocked', title: 'Study blurb-tone: launch #3 needs your press · exposure 10 %', at_ms: now - 720_000, waiting_since_ms: now - 720_000, ...at(TALK), score: 612, reasons: [r('base', 600, 'launch waits for your press'), r('age', 12, 'waiting 12 min')] }),
    item({ id: 'contact_first:maria:calendar', kind: 'contact_first', title: 'maria (maria-mbp) wants to reach calendar — Allow once · Always · Block', detail: '1 waiting · a contact outside your mesh', at_ms: now - 420_000, waiting_since_ms: now - 420_000, score: 607, reasons: [r('base', 600, 'first contact'), r('age', 7, 'waiting 7 min')] }),
    item({ id: 'node:engine-studio-0002', kind: 'node', title: 'studio-mac is unreachable', detail: 'last seen 2026-11-21 11:02 UTC', at_ms: now - 10_800_000, waiting_since_ms: now - 10_800_000, score: 510, reasons: [r('base', 450, 'engine unreachable'), r('age', 60, 'waiting 3 h')] }),
    item({ id: 'misplaced:019a2071-0000-7000-8000-000000000003', kind: 'home', title: "analyst isn't on this Mac; it's on lab", detail: 'Move it there with Move to ▸', at_ms: now - 300_000, waiting_since_ms: now - 300_000, task: '019a2071-0000-7000-8000-000000000003', agent: 'analyst', priority: 'medium', score: 505, reasons: [r('base', 450, 'agent elsewhere'), r('task', 50, 'medium priority'), r('age', 5, 'waiting 5 min')] }),
    item({ id: 'show:toolu_01AZQL17aTdoAMD49A3uZkDa', kind: 'show', title: 'Ship 2.5 release showed you Canary error rate', detail: 'image · 44.0 KB · v2', at_ms: now - 240_000, waiting_since_ms: now - 240_000, priority: 'high', ...at(R1), rank: 107, session_live: true, score: 504, reasons: [r('live', 300, 'session running'), r('base', 120, 'shown to you'), r('task', 80, 'high priority · ranked project'), r('age', 4, 'waiting 4 min')] }),
    item({ id: 'node:engine-lab-0001', kind: 'home', title: 'lab is offline — 2 tasks are waiting', detail: 'Waiting: Nightly export, Index rebuild. Nothing runs elsewhere while it is off. Move them here, or keep waiting.', at_ms: now - 1_800_000, waiting_since_ms: now - 1_800_000, score: 480, reasons: [r('base', 450, 'machine offline'), r('age', 30, 'waiting 30 min')] }),
    item({ id: 'contact_roster:rec-7f3a', kind: 'node', title: 'joan’s roster lists a machine you never paired', detail: 'remove that machine from your mesh, then ask joan to remove you and pair again', at_ms: now - 120_000, waiting_since_ms: now - 120_000, score: 452, reasons: [r('base', 450, 'mesh alert'), r('age', 2, 'waiting 2 min')] }),
    item({ id: 'blocked:019a2071-0000-7000-8000-000000000005', kind: 'blocked', title: '“Vendor DPA review” is blocked', detail: 'on person:legal', at_ms: now - 5_400_000, waiting_since_ms: now - 5_400_000, task: '019a2071-0000-7000-8000-000000000005', agent: 'analyst', priority: 'medium', score: 410, reasons: [r('base', 300, 'blocked task'), r('age', 60, 'waiting 1 h'), r('task', 50, 'medium priority')] }),
    item({ id: 'review:019a2071-0000-7000-8000-000000000004', kind: 'review', title: 'The relay now retries with jitter; the flaky test passed 200 of 200 runs.', detail: '“Fix the relay reconnect storm” · by builder', at_ms: now - 1_800_000, waiting_since_ms: now - 1_800_000, task: '019a2071-0000-7000-8000-000000000004', agent: 'builder', packet: 'review:019a2071-0000-7000-8000-000000000004', priority: 'high', ...at(MIGRATE), rank: 207, score: 410, reasons: [r('base', 300, 'review'), r('task', 80, 'high priority · ranked project'), r('age', 30, 'waiting 30 min')] }),
    item({ id: 'hire:summarizer', kind: 'hire', title: 'research proposes hiring summarizer (Summarizer)', detail: 'reports to theuth · budget 20 USD/month', at_ms: now - 7_200_000, waiting_since_ms: now - 7_200_000, agent: 'summarizer', score: 360, reasons: [r('base', 300, 'hire'), r('age', 60, 'waiting 2 h')] }),
    item({ id: 'budget:research', kind: 'budget', title: 'research spent 61.20 of 60.00 USD (102 %)', detail: 'paused at the cap; un-pause to override for the month', at_ms: now - 900_000, waiting_since_ms: now - 900_000, agent: 'research', score: 315, reasons: [r('base', 300, 'budget paused'), r('age', 15, 'waiting 15 min')] }),
    item({ id: 'autoresearch:paused:blurb-tone:budget', kind: 'blocked', title: 'Study blurb-tone paused: budget reached', at_ms: now - 480_000, waiting_since_ms: now - 480_000, ...at(TALK), score: 308, reasons: [r('base', 300, 'blocked task'), r('age', 8, 'waiting 8 min')] }),
    item({ id: `finished:${MIGRATE}:019a2078-0000-7000-8000-000000000002`, kind: 'finished', title: 'Migrate the tasks store failed', detail: 'migration 0010 failed: UNIQUE constraint failed: wakes.key', at_ms: now - 300_000, summary: 'migration 0010 failed: UNIQUE constraint failed: wakes.key', priority: 'urgent', ...at(MIGRATE), rank: 209, expires_ms: now + 2_400_000, stop: { outcome: 'failed', reason: 'error', error: 'migration 0010 failed: UNIQUE constraint failed: wakes.key' }, score: 255, reasons: [r('base', 150, 'failed'), r('task', 100, 'urgent priority · ranked project'), r('age', 5, 'stopped 5 min ago')] }),
    item({ id: `finished:${CHANGELOG}:019a2078-0000-7000-8000-000000000004`, kind: 'finished', title: 'Changelog draft timed out', detail: 'peer work deadline passed after 40 min', at_ms: now - 2_400_000, summary: 'Drafted Highlights and Changes; Fixes not started.', ...at(CHANGELOG), next_steps: ['Finish the Fixes section'], expires_ms: now + 300_000, stop: { outcome: 'timed_out', reason: 'timed_out', error: 'peer work deadline passed after 40 min' }, score: 190, reasons: [r('base', 150, 'timed out'), r('age', 40, 'stopped 40 min ago')] }),
    item({ id: 'budget:analyst', kind: 'budget', title: 'analyst spent 48.00 of 60.00 USD (80 %)', detail: 'at 80 %: the cap pauses it', at_ms: now - 12_000_000, waiting_since_ms: now - 12_000_000, agent: 'analyst', score: 180, reasons: [r('base', 120, 'budget at 80 %'), r('age', 60, 'waiting 3 h')] }),
    item({ id: 'show:toolu_01AZQL17aTdoAMD49A3uZkDb', kind: 'show', title: 'Talk view polish showed you Talk view, before and after', detail: 'image · 210.0 KB · v1', at_ms: now - 2_400_000, waiting_since_ms: now - 2_400_000, ...at(TALK), score: 160, reasons: [r('base', 120, 'shown to you'), r('age', 40, 'waiting 40 min')] }),
    item({ id: `resume:boot:${now - 180_000}`, kind: 'resume', title: 'Restarted 13:57 · 3 sessions resumed · 2 subagents back', at_ms: now - 180_000, waiting_since_ms: now - 180_000, score: 123, reasons: [r('base', 120, 'restart notice'), r('age', 3, 'waiting 3 min')] }),
    item({ id: `finished:${SCRATCH}:019a2078-0000-7000-8000-000000000003`, kind: 'finished', title: 'Scratch: regex help was cancelled', at_ms: now - 1_200_000, ...at(SCRATCH), expires_ms: now + 1_500_000, stop: { outcome: 'cancelled', reason: 'cancelled', error: null }, score: 100, reasons: [r('base', 80, 'cancelled'), r('age', 20, 'stopped 20 min ago')] }),
    item({ id: `finished:${DIGEST}:019a2078-0000-7000-8000-000000000001`, kind: 'finished', title: 'Weekly digest finished', detail: 'Digest sent to 14 readers; two links were dead and are dropped.', at_ms: now - 600_000, summary: 'Digest sent to 14 readers; two links were dead and are dropped.', ...at(DIGEST), next_steps: ['Replace the two dead links', 'Move the send to Monday 08:00'], alert: { id: `finished:${DIGEST}:019a2078-0000-7000-8000-000000000001@${now - 600_000}`, class: 'finished', why: 'turn ended: Digest sent to 14 readers; two links were dead and are dropped.', at_ms: now - 600_000 }, expires_ms: now + 2_100_000, stop: { outcome: 'finished', reason: 'end_turn', error: null }, score: 90, reasons: [r('base', 80, 'finished'), r('age', 10, 'stopped 10 min ago')] }),
    item({ id: 'double:019a2079-0000-7000-8000-000000000002', kind: 'double', title: 'double answered Approve for “Bundle the docs deploy”', at_ms: now - 3_000_000, ...at(READER), score: 70, reasons: [r('age', 50, '50 min ago'), r('base', 20, 'answered by your double')] }),
    item({ id: 'double:019a2079-0000-7000-8000-000000000001', kind: 'double', title: 'double answers Allow for `git push origin feat/relay-jitter` in 14 s — take over', detail: new Date(now + 14_000).toISOString(), at_ms: now - 16_000, ...at(OPS), deadline_ms: now + 14_000, session_live: true, score: 37, reasons: [r('base', 20, 'answered by your double'), r('deadline', 17, 'double answers in 0:14')] }),
  ]
}

export const ATTENTION_FIXTURE: AttentionItem[] = attentionFixture(ATTENTION_FIXTURE_NOW)

/** 205: two `show_web` pages (kind `web_view`) at `now`. */
export function webViewFixture(now: number): AttentionItem[] {
  return [
    item({ id: 'web_view:5f1c0a9e7d3b2c41', kind: 'web_view', title: 'Checkout preview', detail: 'http://localhost:5173/checkout?cart=demo', at_ms: now - 300_000, priority: 'high', ...at(BUILDER), rank: 107, session_live: true, score: 205, reasons: [r('base', 120, 'web page'), r('task', 80, 'high priority · ranked project'), r('age', 5, '5 min ago')] }),
    item({ id: 'web_view:a07e44d2c9b81f30', kind: 'web_view', title: 'Stripe API reference: Exports', detail: 'https://docs.stripe.com/api/reporting/report_run', at_ms: now - 900_000, ...at(RESEARCH), score: 135, reasons: [r('base', 120, 'web page'), r('age', 15, '15 min ago')] }),
  ]
}

/**
 * Design 248 visual reference fixture matching `docs/design/248-attention-inbox-redesign/inbox-{desktop,phone}.html`:
 * - Lane 1 (4 stopped): Vault redesign (Build fixer + Migration writer, Test runner waiting behind), Release v2.44 (Release captain), Channel setup (Telegram secret)
 * - Lane 2 (3 when_you_can): Listing scraper (Decision T-412, ops Budget paused), eng-lead desk (Hire docs-writer)
 * - Lane 3 (12 digest): 4 finished, 2 shown, 6 double answered, 1 notice ("p50 back online")
 */
export function design248Fixture(now: number): AttentionItem[] {
  const vaultEffort: AttentionEffort = { id: 'item:vault-redesign', name: 'Vault redesign', kind: 'item', project: 'vault', hue: 9 }
  const releaseEffort: AttentionEffort = { id: 'item:release-244', name: 'Release v2.44', kind: 'item', project: 'theuth', hue: 8 }
  const channelEffort: AttentionEffort = { id: 'root:channel-setup', name: 'Channel setup', kind: 'root', project: null, hue: 4 }
  const scraperEffort: AttentionEffort = { id: 'item:listing-scraper', name: 'Listing scraper', kind: 'item', project: 'scraper', hue: 3 }
  const engLeadEffort: AttentionEffort = { id: 'desk:eng-lead', name: 'eng-lead desk', kind: 'desk', project: 'theuth', hue: 1 }

  const make = (over: Partial<AttentionItem> & Pick<AttentionItem, 'id' | 'kind' | 'title' | 'at_ms' | 'lane' | 'effort' | 'asker'>): AttentionItem => ({
    ...BLANK,
    score: 0,
    reasons: [],
    ...over,
  })

  return [
    // Lane 1 — Vault redesign (stops 3 agents, 11 min)
    make({
      id: 'approval:248-build-fixer',
      kind: 'approval',
      lane: 'stopped',
      title: 'Build fixer wants to run shell',
      ask_line: 'Wants to delete target/ for a clean rebuild (about 6 min).',
      detail: 'rm -rf target/',
      tool: 'shell',
      risk: 'destructive',
      approval: '248-build-fixer',
      session: 'sess-build-fixer',
      root_session: 'sess-vault-lead',
      parent_session: 'sess-vault-lead',
      path: ['theuth', 'Vault lead', 'Build fixer'],
      project: 'vault',
      session_live: true,
      blocks: 1,
      at_ms: now - 11 * 60_000,
      waiting_since_ms: now - 11 * 60_000,
      deadline_ms: now + 4 * 60_000,
      effort: vaultEffort,
      asker: {
        session: 'sess-build-fixer',
        role: 'Build fixer',
        harness: 'claude-acp',
        mission: 'Get the vault workspace building and green after the schema split, without touching the public API.',
        status: 'Running cargo build after the schema split',
        todo: [3, 7],
      },
      outcomes: [
        { action: 'allow', label: 'Allow', consequence: 'it rebuilds; Test runner resumes when it finishes.' },
        { action: 'deny', label: 'Deny', consequence: 'Build fixer stops and reports back to Vault lead.' },
      ],
      waiting_behind: [
        { session: 'sess-test-runner', role: 'Test runner', status: 'Waiting for a fresh build' },
      ],
      why_here: 'stops 2 agents · 11 min',
    }),
    make({
      id: 'ask:248-migration-writer',
      kind: 'ask',
      lane: 'stopped',
      title: 'Migration writer asks about v1 export',
      ask_line: 'Keep the v1 export endpoint for one more release, or remove it now?',
      detail: 'Keep one release · Remove now',
      session: 'sess-migration-writer',
      root_session: 'sess-vault-lead',
      parent_session: 'sess-vault-lead',
      path: ['theuth', 'Vault lead', 'Migration writer'],
      project: 'vault',
      session_live: true,
      at_ms: now - 6 * 60_000,
      waiting_since_ms: now - 6 * 60_000,
      effort: vaultEffort,
      asker: {
        session: 'sess-migration-writer',
        role: 'Migration writer',
        harness: 'theuth',
        mission: 'Ship the v2 vault export schema migration cleanly without breaking synced clients.',
        status: 'Writing the v2 export migration',
        todo: [5, 9],
      },
      ask: {
        type: 'AskRequested',
        id: '248-migration-writer',
        session: 'sess-migration-writer',
        questions: [
          {
            id: 'v1-export',
            question: 'Keep the v1 export endpoint for one more release, or remove it now?',
            options: [
              { label: 'Keep one release', description: 'adds a deprecation header; removal moves to v2.45.' },
              { label: 'Remove now', description: '2 integration tests and the CLI export --v1 flag go too.' },
            ],
            recommended: 0,
          },
        ],
      },
      outcomes: [
        { action: 'option:0', label: 'Keep', consequence: 'adds a deprecation header; removal moves to v2.45.' },
        { action: 'option:1', label: 'Remove', consequence: '2 integration tests and the CLI export --v1 flag go too.' },
      ],
      why_here: 'stops 1 agent · 6 min',
    }),

    // Lane 1 — Release v2.44 (stops 2 agents, 3 min)
    make({
      id: 'approval:248-release-captain',
      kind: 'approval',
      lane: 'stopped',
      title: 'Release captain wants to push tag to bd',
      ask_line: 'Push the tag and main to bd: git push bd main --tags',
      detail: 'git push bd main --tags',
      tool: 'shell',
      risk: 'mutating',
      approval: '248-release-captain',
      session: 'sess-release-captain',
      root_session: 'sess-release-captain',
      path: ['Release captain'],
      project: 'theuth',
      session_live: true,
      blocks: 1,
      at_ms: now - 3 * 60_000,
      waiting_since_ms: now - 3 * 60_000,
      effort: releaseEffort,
      asker: {
        session: 'sess-release-captain',
        role: 'Release captain',
        harness: 'theuth',
        mission: 'Cut v2.44.0: bump, tag, push and watch CI publish every platform and TestFlight.',
        status: 'Tagging v2.44.0',
        todo: [6, 8],
      },
      outcomes: [
        { action: 'allow', label: 'Allow', consequence: 'CI publishes all platforms and TestFlight (~25 min).' },
        { action: 'deny', label: 'Deny', consequence: 'release stays local; iOS build waits.' },
      ],
      waiting_behind: [
        { session: 'sess-ci-watcher', role: 'CI watcher', status: 'Waiting for the tag' },
      ],
      why_here: 'stops 2 agents · 3 min',
    }),

    // Lane 1 — Channel setup (stops 1 agent, 2 min)
    make({
      id: 'secret:248-telegram-token',
      kind: 'secret',
      lane: 'stopped',
      title: 'Channel setup needs Telegram bot token',
      ask_line: 'Needs the Telegram bot token.',
      detail: 'this Mac',
      session: 'sess-channel-setup',
      root_session: 'sess-channel-setup',
      path: ['Channel setup'],
      project: null,
      session_live: true,
      at_ms: now - 2 * 60_000,
      waiting_since_ms: now - 2 * 60_000,
      effort: channelEffort,
      asker: {
        session: 'sess-channel-setup',
        role: 'Channel setup',
        harness: 'theuth',
        mission: 'Connect the Telegram channel bot and verify owner pairing.',
        status: 'Linking the Telegram bot',
        todo: null,
      },
      why_here: 'stops 1 agent · 2 min',
    }),

    // Lane 2 — When you can (3 items)
    make({
      id: 'decision:248-proxy',
      kind: 'decision',
      lane: 'when_you_can',
      title: 'Proxy provider for T-412: Bright Data $480/mo or ScraperAPI $149/mo',
      ask_line: 'Proxy provider for T-412: Bright Data $480/mo or ScraperAPI $149/mo',
      task: 'task-412',
      task_key: 'T-412',
      agent: 'ops',
      decision: 'decision:248-proxy',
      project: 'scraper',
      at_ms: now - 120 * 60_000,
      waiting_since_ms: now - 120 * 60_000,
      effort: scraperEffort,
      asker: { session: null, role: 'ops', harness: null, mission: 'Keep the listing scraper funded and rotating cleanly.', status: null, todo: null },
      why_here: 'decision · 2 h',
    }),
    make({
      id: 'budget:248-ops',
      kind: 'budget',
      lane: 'when_you_can',
      title: 'ops is paused at 100 % of its December budget ($60)',
      ask_line: 'ops is paused at 100 % of its December budget ($60)',
      detail: 'paused at the cap; un-pause to override for the month',
      agent: 'ops',
      project: 'scraper',
      at_ms: now - 40 * 60_000,
      waiting_since_ms: now - 40 * 60_000,
      effort: scraperEffort,
      asker: { session: null, role: 'ops', harness: null, mission: null, status: null, todo: null },
      why_here: 'budget · 40 min',
    }),
    make({
      id: 'hire:248-docs-writer',
      kind: 'hire',
      lane: 'when_you_can',
      title: 'Proposes docs-writer, reports to eng-lead, $20/mo',
      ask_line: 'Proposes docs-writer, reports to eng-lead, $20/mo',
      agent: 'docs-writer',
      project: 'theuth',
      at_ms: now - 24 * 60 * 60_000,
      waiting_since_ms: now - 24 * 60 * 60_000,
      effort: engLeadEffort,
      asker: { session: null, role: 'eng-lead', harness: null, mission: null, status: null, todo: null },
      why_here: 'hire · 1 d',
    }),

    // Lane 3 — Since you looked (12 digest items: 4 finished, 2 shown, 5 double answered, 1 notice)
    ...[1, 2, 3, 4].map((n) =>
      make({
        id: `finished:248-${n}`,
        kind: 'finished',
        lane: 'digest',
        title: `Completed background task #${n}`,
        ask_line: `Completed background task #${n}`,
        at_ms: now - (10 + n * 5) * 60_000,
        stop: { outcome: 'finished', reason: 'end_turn', error: null },
        effort: vaultEffort,
        asker: { session: `sess-fin-${n}`, role: `Worker ${n}`, harness: 'theuth', mission: null, status: null, todo: null },
      }),
    ),
    ...[1, 2].map((n) =>
      make({
        id: `show:248-${n}`,
        kind: 'show',
        lane: 'digest',
        title: n === 1 ? 'Canary error rate chart' : 'Vault schema diff report',
        ask_line: n === 1 ? 'Canary error rate chart' : 'Vault schema diff report',
        at_ms: now - (20 + n * 5) * 60_000,
        effort: releaseEffort,
        asker: { session: `sess-show-${n}`, role: 'Release captain', harness: 'theuth', mission: null, status: null, todo: null },
      }),
    ),
    ...[1, 2, 3, 4, 5].map((n) =>
      make({
        id: `double:248-${n}`,
        kind: 'double',
        lane: 'digest',
        title: `double answered Allow for routine check #${n}`,
        ask_line: `double answered Allow for routine check #${n}`,
        at_ms: now - (30 + n * 4) * 60_000,
        effort: scraperEffort,
        asker: { session: null, role: 'double', harness: null, mission: null, status: null, todo: null },
      }),
    ),
    make({
      id: 'resume:boot:248-p50',
      kind: 'resume',
      lane: 'digest',
      title: 'p50 back online',
      ask_line: 'p50 back online',
      detail: 'reconnected cleanly',
      at_ms: now - 15 * 60_000,
      effort: engLeadEffort,
      asker: { session: null, role: 'mesh', harness: null, mission: null, status: null, todo: null },
    }),
  ]
}

/** `?mock=crowded`: returns the Design 248 mock fixture when `?mock=248`, else the 34-item multi-kind fixture + web views. */
export function inboxFixture(now: number): AttentionItem[] {
  if (typeof location !== 'undefined' && new URLSearchParams(location.search).get('mock') === '248') {
    return design248Fixture(now)
  }
  return [...attentionFixture(now), ...webViewFixture(now)]
}
