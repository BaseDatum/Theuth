// 207: the flat Attention list's fixture — 34 items in the engine's order (score desc, waiting_since asc, at_ms desc,
// id asc), every kind and every 207 field, scored with the default weights of `roster.attention.weights` at `now`.
// `?mock=crowded` serves `attentionFixture(Date.now())`; tests use `ATTENTION_FIXTURE` (a fixed instant). The scores
// and reasons are the engine's (207 contract §Scoring): crates/roster tests mirror this table.
import type { AttentionItem, AttentionReason, AttentionSignal } from '@/rpc/bindings/method.roster.output'

/** A fixed instant for tests: 2026-11-21 14:00:00 UTC. */
export const ATTENTION_FIXTURE_NOW = Date.UTC(2026, 10, 21, 14, 0, 0)

const R1 = '019a2070-0000-7000-8000-000000000001'
const BUILDER = '019a2070-0000-7000-8000-000000000011'
const LINTER = '019a2070-0000-7000-8000-000000000012'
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
  [R1]: { project: "release-2.5", root_session: R1, parent_session: null, path: ["Ship 2.5 release"] },
  [BUILDER]: { project: "release-2.5", root_session: R1, parent_session: R1, path: ["Ship 2.5 release", "builder"] },
  [LINTER]: { project: "release-2.5", root_session: R1, parent_session: BUILDER, path: ["Ship 2.5 release", "builder", "linter"] },
  [TESTER]: { project: "release-2.5", root_session: R1, parent_session: R1, path: ["Ship 2.5 release", "tester"] },
  [OPS]: { project: "theuth", root_session: OPS, parent_session: null, path: ["ops desk"] },
  [RESEARCH]: { project: null, root_session: RESEARCH, parent_session: null, path: ["Competitor research"] },
  [READER]: { project: null, root_session: RESEARCH, parent_session: RESEARCH, path: ["Competitor research", "reader"] },
  [TALK]: { project: "theuth", root_session: TALK, parent_session: null, path: ["Talk view polish"] },
  [LAB]: { project: null, root_session: LAB, parent_session: null, path: ["Stripe export (lab)"] },
  [WRITER]: { project: "docs", root_session: WRITER, parent_session: null, path: ["writer desk"] },
  [DIGEST]: { project: "docs", root_session: DIGEST, parent_session: null, path: ["Weekly digest"] },
  [MIGRATE]: { project: "theuth", root_session: MIGRATE, parent_session: null, path: ["Migrate the tasks store"] },
  [SCRATCH]: { project: null, root_session: SCRATCH, parent_session: null, path: ["Scratch: regex help"] },
  [CHANGELOG]: { project: "release-2.5", root_session: CHANGELOG, parent_session: null, path: ["Changelog draft"] },
}

const at = (session: string): Pick<AttentionItem, 'session' | 'project' | 'root_session' | 'parent_session' | 'path'> => ({ session, ...LINEAGE[session]! })
const r = (signal: AttentionSignal, points: number, text: string): AttentionReason => ({ signal, points, text })

const BLANK: Omit<AttentionItem, 'id' | 'kind' | 'title' | 'at_ms' | 'score' | 'reasons'> = {
  detail: null, task: null, task_key: null, agent: null, session: null, approval: null, decision: null, packet: null, ask: null, turn: null,
  waiting_since_ms: null, summary: null, next_steps: [], context: null, priority: null, rank: 5, alert: null,
  risk: null, tool: null, deadline_ms: null, expires_ms: null, blocks: 0, session_live: false,
  project: null, root_session: null, parent_session: null, path: [], stop: null,
}

const item = (over: Partial<AttentionItem> & Pick<AttentionItem, 'id' | 'kind' | 'title' | 'at_ms' | 'score' | 'reasons'>): AttentionItem => ({ ...BLANK, ...over })

/** The list as `attention_list` returns it at `now`. */
export function attentionFixture(now: number): AttentionItem[] {
  return [
    item({ id: "approval:019a2072-0000-7000-8000-000000000001", kind: 'approval', title: "builder wants to run shell", detail: "kubectl delete deployment relay-canary -n prod", at_ms: now - 180_000, waiting_since_ms: now - 180_000, approval: "019a2072-0000-7000-8000-000000000001", priority: "high", risk: "destructive", tool: "shell", ...at(BUILDER), rank: 107, context: { request: "Ship 2.5: roll the canary back if the error rate stays above 2 %.", last_reply: "Error rate is 3.1 % for ten minutes; rolling the canary back." }, deadline_ms: now + 120_000, blocks: 2, session_live: true, score: 1213, reasons: [r('base', 600, "approval"), r('live', 300, "agent waiting on you"), r('risk', 100, "destructive"), r('blocks', 80, "blocks 2 agents"), r('task', 80, "high priority · ranked project"), r('deadline', 50, "denies itself in 2:00"), r('age', 3, "waiting 3 min")] }),
    item({ id: "ask:019a2073-0000-7000-8000-000000000002", kind: 'ask', title: "tester asks: Run the slow integration suite too?", detail: "Yes · No · Only the relay tests", at_ms: now - 1_500_000, waiting_since_ms: now - 1_500_000, priority: "high", ...at(TESTER), rank: 107, ask: { type: 'AskRequested', id: "019a2073-0000-7000-8000-000000000002", session: TESTER, questions: [{"id": "slow", "question": "Run the slow integration suite too? It adds forty minutes.", "options": [{"label": "Yes"}, {"label": "No"}, {"label": "Only the relay tests"}], "recommended": 2}] }, deadline_ms: now + 300_000, blocks: 1, session_live: true, score: 1212, reasons: [r('base', 600, "question"), r('live', 300, "agent waiting on you"), r('deadline', 167, "times out in 5:00"), r('task', 80, "high priority · ranked project"), r('blocks', 40, "blocks 1 agent"), r('age', 25, "waiting 25 min")] }),
    item({ id: "decision:019a2071-0000-7000-8000-000000000001:decision:019a2074-0000-7000-8000-000000000001", kind: 'decision', title: "Roll back 2.4.1 now, or ship the hotfix in forty minutes?", detail: "ops · Ship 2.4.1", at_ms: now - 60_000, waiting_since_ms: now - 60_000, task: "019a2071-0000-7000-8000-000000000001", agent: "ops", decision: "decision:019a2074-0000-7000-8000-000000000001", packet: "decision:019a2074-0000-7000-8000-000000000001", priority: "urgent", ...at(OPS), rank: 209, blocks: 3, session_live: true, score: 1121, reasons: [r('base', 600, "decision"), r('live', 300, "agent waiting on you"), r('blocks', 120, "blocks 3 agents"), r('task', 100, "urgent priority · ranked project"), r('age', 1, "waiting 1 min")] }),
    item({ id: "approval:019a2072-0000-7000-8000-000000000004", kind: 'approval', title: "ops wants to run fetch", detail: "GET https://api.crunchbase.com/v4/entities/organizations/initech", at_ms: now - 240_000, waiting_since_ms: now - 240_000, agent: "ops", approval: "019a2072-0000-7000-8000-000000000004", risk: "mutating", tool: "fetch", ...at(OPS), deadline_ms: now + 60_000, session_live: true, score: 1084, reasons: [r('base', 600, "approval"), r('live', 300, "agent waiting on you"), r('deadline', 150, "denies itself in 1:00"), r('risk', 30, "mutating"), r('age', 4, "waiting 4 min")] }),
    item({ id: "approval:019a2072-0000-7000-8000-000000000003", kind: 'approval', title: "ops wants to run fetch", detail: "GET https://api.crunchbase.com/v4/entities/organizations/globex", at_ms: now - 120_000, waiting_since_ms: now - 120_000, agent: "ops", approval: "019a2072-0000-7000-8000-000000000003", risk: "mutating", tool: "fetch", ...at(OPS), deadline_ms: now + 180_000, session_live: true, score: 932, reasons: [r('base', 600, "approval"), r('live', 300, "agent waiting on you"), r('risk', 30, "mutating"), r('age', 2, "waiting 2 min")] }),
    item({ id: "approval:019a2072-0000-7000-8000-000000000002", kind: 'approval', title: "ops wants to run fetch", detail: "GET https://api.crunchbase.com/v4/entities/organizations/acme", at_ms: now - 60_000, waiting_since_ms: now - 60_000, agent: "ops", approval: "019a2072-0000-7000-8000-000000000002", risk: "mutating", tool: "fetch", ...at(OPS), deadline_ms: now + 240_000, session_live: true, score: 931, reasons: [r('base', 600, "approval"), r('live', 300, "agent waiting on you"), r('risk', 30, "mutating"), r('age', 1, "waiting 1 min")] }),
    item({ id: "approval:019a2072-0000-7000-8000-000000000005", kind: 'approval', title: "reader wants to run browser", detail: "log in to stripe.com as sky@theuth.dev", at_ms: now - 30_000, waiting_since_ms: now - 30_000, approval: "019a2072-0000-7000-8000-000000000005", risk: "mutating", tool: "browser", ...at(READER), deadline_ms: now + 270_000, session_live: true, score: 930, reasons: [r('base', 600, "approval"), r('live', 300, "agent waiting on you"), r('risk', 30, "mutating")] }),
    item({ id: "ask:019a2073-0000-7000-8000-000000000001", kind: 'ask', title: "Competitor research asks: Which three competitors should the table cover?", detail: "2 questions", at_ms: now - 600_000, waiting_since_ms: now - 600_000, ...at(RESEARCH), ask: { type: 'AskRequested', id: "019a2073-0000-7000-8000-000000000001", session: RESEARCH, questions: [{"id": "which", "question": "Which three competitors should the table cover?", "options": [{"label": "Acme, Globex, Initech", "description": "The three in last quarter’s deck."}, {"label": "The top three by revenue", "description": "Needs the Crunchbase pull first."}], "recommended": 0}, {"id": "depth", "question": "How deep per competitor: one row or one page?", "options": []}] }, deadline_ms: now + 1_200_000, session_live: true, score: 910, reasons: [r('base', 600, "question"), r('live', 300, "agent waiting on you"), r('age', 10, "waiting 10 min")] }),
    item({ id: "handoff:019a2076-0000-7000-8000-000000000001", kind: 'handoff', title: "Stripe export (lab) needs you: Stripe wants a one-time code from your phone", detail: "lab", at_ms: now - 360_000, waiting_since_ms: now - 360_000, ...at(LAB), deadline_ms: now + 1_440_000, session_live: true, score: 906, reasons: [r('base', 600, "hand-off"), r('live', 300, "agent waiting on you"), r('age', 6, "waiting 6 min")] }),
    item({ id: "secret:019a2075-0000-7000-8000-000000000001", kind: 'secret', title: "Stripe export (lab) asks for a secret: STRIPE_API_KEY", detail: "lab", at_ms: now - 120_000, waiting_since_ms: now - 120_000, ...at(LAB), deadline_ms: now + 1_680_000, session_live: true, score: 902, reasons: [r('base', 600, "secret request"), r('live', 300, "agent waiting on you"), r('age', 2, "waiting 2 min")] }),
    item({ id: "secret:019a2075-0000-7000-8000-000000000002", kind: 'secret', title: "writer asks for a secret: Postgres login", detail: "this Mac", at_ms: now - 1_680_000, waiting_since_ms: now - 1_680_000, agent: "writer", ...at(WRITER), deadline_ms: now + 120_000, score: 845, reasons: [r('base', 600, "secret request"), r('deadline', 217, "times out in 2:00"), r('age', 28, "waiting 28 min")] }),
    item({ id: "decision:019a2071-0000-7000-8000-000000000002:decision:019a2074-0000-7000-8000-000000000002", kind: 'decision', title: "Keep the pricing change in Highlights, or move it under Changes?", detail: "writer · Release notes 2.5", at_ms: now - 2_700_000, waiting_since_ms: now - 2_700_000, task: "019a2071-0000-7000-8000-000000000002", agent: "writer", decision: "decision:019a2074-0000-7000-8000-000000000002", packet: "decision:019a2074-0000-7000-8000-000000000002", priority: "medium", ...at(WRITER), score: 695, reasons: [r('base', 600, "decision"), r('task', 50, "medium priority"), r('age', 45, "waiting 45 min")] }),
    item({ id: `resume:${TALK}:019a2077-0000-7000-8000-000000000001`, kind: 'resume', title: "Talk view polish was interrupted by a restart — resume?", at_ms: now - 1_200_000, waiting_since_ms: now - 1_200_000, ...at(TALK), score: 620, reasons: [r('base', 600, "interrupted turn"), r('age', 20, "waiting 20 min")] }),
    item({ id: "autoresearch:launch:blurb-tone:3", kind: 'blocked', title: "Study blurb-tone: launch #3 needs your press · exposure 10 %", at_ms: now - 720_000, waiting_since_ms: now - 720_000, ...at(TALK), score: 612, reasons: [r('base', 600, "launch waits for your press"), r('age', 12, "waiting 12 min")] }),
    item({ id: "contact_first:maria:calendar", kind: 'contact_first', title: "maria (maria-mbp) wants to reach calendar — Allow once · Always · Block", detail: "1 waiting · a contact outside your mesh", at_ms: now - 420_000, waiting_since_ms: now - 420_000, score: 607, reasons: [r('base', 600, "first contact"), r('age', 7, "waiting 7 min")] }),
    item({ id: "node:engine-studio-0002", kind: 'node', title: "studio-mac is unreachable", detail: "last seen 2026-11-21 11:02 UTC", at_ms: now - 10_800_000, waiting_since_ms: now - 10_800_000, score: 510, reasons: [r('base', 450, "engine unreachable"), r('age', 60, "waiting 3 h")] }),
    item({ id: "misplaced:019a2071-0000-7000-8000-000000000003", kind: 'home', title: "analyst isn't on this Mac; it's on lab", detail: "Move it there with Move to ▸", at_ms: now - 300_000, waiting_since_ms: now - 300_000, task: "019a2071-0000-7000-8000-000000000003", agent: "analyst", priority: "medium", score: 505, reasons: [r('base', 450, "agent elsewhere"), r('task', 50, "medium priority"), r('age', 5, "waiting 5 min")] }),
    item({ id: "show:toolu_01AZQL17aTdoAMD49A3uZkDa", kind: 'show', title: "Ship 2.5 release showed you Canary error rate", detail: "image · 44.0 KB · v2", at_ms: now - 240_000, waiting_since_ms: now - 240_000, priority: "high", ...at(R1), rank: 107, session_live: true, score: 504, reasons: [r('live', 300, "session running"), r('base', 120, "shown to you"), r('task', 80, "high priority · ranked project"), r('age', 4, "waiting 4 min")] }),
    item({ id: "node:engine-lab-0001", kind: 'home', title: "lab is offline — 2 tasks are waiting", detail: "Waiting: Nightly export, Index rebuild. Nothing runs elsewhere while it is off. Move them here, or keep waiting.", at_ms: now - 1_800_000, waiting_since_ms: now - 1_800_000, score: 480, reasons: [r('base', 450, "machine offline"), r('age', 30, "waiting 30 min")] }),
    item({ id: "contact_roster:rec-7f3a", kind: 'node', title: "joan’s roster lists a machine you never paired", detail: "remove that machine from your mesh, then ask joan to remove you and pair again", at_ms: now - 120_000, waiting_since_ms: now - 120_000, score: 452, reasons: [r('base', 450, "mesh alert"), r('age', 2, "waiting 2 min")] }),
    item({ id: "blocked:019a2071-0000-7000-8000-000000000005", kind: 'blocked', title: "“Vendor DPA review” is blocked", detail: "on person:legal", at_ms: now - 5_400_000, waiting_since_ms: now - 5_400_000, task: "019a2071-0000-7000-8000-000000000005", agent: "analyst", priority: "medium", score: 410, reasons: [r('base', 300, "blocked task"), r('age', 60, "waiting 1 h"), r('task', 50, "medium priority")] }),
    item({ id: "review:019a2071-0000-7000-8000-000000000004", kind: 'review', title: "The relay now retries with jitter; the flaky test passed 200 of 200 runs.", detail: "“Fix the relay reconnect storm” · by builder", at_ms: now - 1_800_000, waiting_since_ms: now - 1_800_000, task: "019a2071-0000-7000-8000-000000000004", agent: "builder", packet: "review:019a2071-0000-7000-8000-000000000004", priority: "high", ...at(MIGRATE), rank: 207, score: 410, reasons: [r('base', 300, "review"), r('task', 80, "high priority · ranked project"), r('age', 30, "waiting 30 min")] }),
    item({ id: "hire:summarizer", kind: 'hire', title: "research proposes hiring summarizer (Summarizer)", detail: "reports to theuth · budget 20 USD/month", at_ms: now - 7_200_000, waiting_since_ms: now - 7_200_000, agent: "summarizer", score: 360, reasons: [r('base', 300, "hire"), r('age', 60, "waiting 2 h")] }),
    item({ id: "budget:research", kind: 'budget', title: "research spent 61.20 of 60.00 USD (102 %)", detail: "paused at the cap; un-pause to override for the month", at_ms: now - 900_000, waiting_since_ms: now - 900_000, agent: "research", score: 315, reasons: [r('base', 300, "budget paused"), r('age', 15, "waiting 15 min")] }),
    item({ id: "autoresearch:paused:blurb-tone:budget", kind: 'blocked', title: "Study blurb-tone paused: budget reached", at_ms: now - 480_000, waiting_since_ms: now - 480_000, ...at(TALK), score: 308, reasons: [r('base', 300, "blocked task"), r('age', 8, "waiting 8 min")] }),
    item({ id: `finished:${MIGRATE}:019a2078-0000-7000-8000-000000000002`, kind: 'finished', title: "Migrate the tasks store failed", detail: "migration 0010 failed: UNIQUE constraint failed: wakes.key", at_ms: now - 300_000, summary: "migration 0010 failed: UNIQUE constraint failed: wakes.key", priority: "urgent", ...at(MIGRATE), rank: 209, expires_ms: now + 2_400_000, stop: { outcome: 'failed', reason: "error", error: "migration 0010 failed: UNIQUE constraint failed: wakes.key" }, score: 255, reasons: [r('base', 150, "failed"), r('task', 100, "urgent priority · ranked project"), r('age', 5, "stopped 5 min ago")] }),
    item({ id: `finished:${CHANGELOG}:019a2078-0000-7000-8000-000000000004`, kind: 'finished', title: "Changelog draft timed out", detail: "peer work deadline passed after 40 min", at_ms: now - 2_400_000, summary: "Drafted Highlights and Changes; Fixes not started.", ...at(CHANGELOG), next_steps: ["Finish the Fixes section"], expires_ms: now + 300_000, stop: { outcome: 'timed_out', reason: "timed_out", error: "peer work deadline passed after 40 min" }, score: 190, reasons: [r('base', 150, "timed out"), r('age', 40, "stopped 40 min ago")] }),
    item({ id: "budget:analyst", kind: 'budget', title: "analyst spent 48.00 of 60.00 USD (80 %)", detail: "at 80 %: the cap pauses it", at_ms: now - 12_000_000, waiting_since_ms: now - 12_000_000, agent: "analyst", score: 180, reasons: [r('base', 120, "budget at 80 %"), r('age', 60, "waiting 3 h")] }),
    item({ id: "show:toolu_01AZQL17aTdoAMD49A3uZkDb", kind: 'show', title: "Talk view polish showed you Talk view, before and after", detail: "image · 210.0 KB · v1", at_ms: now - 2_400_000, waiting_since_ms: now - 2_400_000, ...at(TALK), score: 160, reasons: [r('base', 120, "shown to you"), r('age', 40, "waiting 40 min")] }),
    item({ id: `resume:boot:${now - 180_000}`, kind: 'resume', title: "Restarted 13:57 · 3 sessions resumed · 2 subagents back", at_ms: now - 180_000, waiting_since_ms: now - 180_000, score: 123, reasons: [r('base', 120, "restart notice"), r('age', 3, "waiting 3 min")] }),
    item({ id: `finished:${SCRATCH}:019a2078-0000-7000-8000-000000000003`, kind: 'finished', title: "Scratch: regex help was cancelled", at_ms: now - 1_200_000, ...at(SCRATCH), expires_ms: now + 1_500_000, stop: { outcome: 'cancelled', reason: "cancelled", error: null }, score: 100, reasons: [r('base', 80, "cancelled"), r('age', 20, "stopped 20 min ago")] }),
    item({ id: `finished:${DIGEST}:019a2078-0000-7000-8000-000000000001`, kind: 'finished', title: "Weekly digest finished", detail: "Digest sent to 14 readers; two links were dead and are dropped.", at_ms: now - 600_000, summary: "Digest sent to 14 readers; two links were dead and are dropped.", ...at(DIGEST), next_steps: ["Replace the two dead links", "Move the send to Monday 08:00"], alert: { id: `finished:${DIGEST}:019a2078-0000-7000-8000-000000000001@${now - 600_000}`, class: 'finished', why: "turn ended: Digest sent to 14 readers; two links were dead and are dropped.", at_ms: now - 600_000 }, expires_ms: now + 2_100_000, stop: { outcome: 'finished', reason: "end_turn", error: null }, score: 90, reasons: [r('base', 80, "finished"), r('age', 10, "stopped 10 min ago")] }),
    item({ id: "double:019a2079-0000-7000-8000-000000000002", kind: 'double', title: "double answered Approve for “Bundle the docs deploy”", at_ms: now - 3_000_000, ...at(READER), score: 70, reasons: [r('age', 50, "50 min ago"), r('base', 20, "answered by your double")] }),
    item({ id: "double:019a2079-0000-7000-8000-000000000001", kind: 'double', title: "double answers Allow for `git push origin feat/relay-jitter` in 14 s — take over", detail: new Date(now + 14_000).toISOString(), at_ms: now - 16_000, ...at(OPS), deadline_ms: now + 14_000, session_live: true, score: 37, reasons: [r('base', 20, "answered by your double"), r('deadline', 17, "double answers in 0:14")] }),
  ]
}

export const ATTENTION_FIXTURE: AttentionItem[] = attentionFixture(ATTENTION_FIXTURE_NOW)

/** 205: two `show_web` pages (kind `web_view`) at `now`: a dev server the builder opened (its checkout task's points, no
 * live bonus) and a docs page from the research chat. Kept apart from the 34-item table the engine mirrors. */
export function webViewFixture(now: number): AttentionItem[] {
  return [
    item({ id: "web_view:5f1c0a9e7d3b2c41", kind: 'web_view', title: "Checkout preview", detail: "http://localhost:5173/checkout?cart=demo", at_ms: now - 300_000, priority: "high", ...at(BUILDER), rank: 107, session_live: true, score: 205, reasons: [r('base', 120, "web page"), r('task', 80, "high priority · ranked project"), r('age', 5, "5 min ago")] }),
    item({ id: "web_view:a07e44d2c9b81f30", kind: 'web_view', title: "Stripe API reference: Exports", detail: "https://docs.stripe.com/api/reporting/report_run", at_ms: now - 900_000, ...at(RESEARCH), score: 135, reasons: [r('base', 120, "web page"), r('age', 15, "15 min ago")] }),
  ]
}

/** `?mock=crowded`: the 34-item table with the web pages in their score places (engine order). */
export function inboxFixture(now: number): AttentionItem[] {
  return [...attentionFixture(now), ...webViewFixture(now)].sort((a, b) => b.score - a.score)
}
