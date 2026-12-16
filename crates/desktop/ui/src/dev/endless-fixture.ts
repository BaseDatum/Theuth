// 137 §11.3: the endless RPCs answered from memory so the ∞ badge and the Memory panel render against an engine that
// predates `session_memory` / `endless_zoom` / `endless_recall`. Dev only, behind `VITE_ENDLESS_FIXTURE=1` (or
// `localStorage.endless-fixture = "1"`); with it on, every session is treated as endless. The connection is still the engine's.

import { receiveComponent } from '@/rpc/bindings/receive'
import type { Api } from '@/rpc/bindings/client'
import type { EndlessConfig, EpochsSettings, MemoryDefaults } from "@/rpc/bindings/method.agent.output"
import type { SessionMemory } from "@/rpc/bindings/method.agent.output"
import type { ViewLine } from "@/rpc/bindings/method.agent.output"

/**
 * `"1"` turns the fixture on; `"backfill"` also serves the R1-D4 capped-backfill memory; `"stalled"` a failing frontier (137F), `"retrying"` the same while its retry runs;
 * 137G: `"backlog"` 4,812 waiting lines (4,512 folded), `"paused-user"` / `"paused-spend"` the same paused, `"folded"` after Fold now (excerpt lines). `null` = off.
 */
const flag = (): string | null => (import.meta.env.DEV ? globalThis.localStorage?.getItem('endless-fixture') || import.meta.env.VITE_ENDLESS_FIXTURE || null : null)
export const endlessFixtureOn = (): boolean => !!flag()

const line = (id: number, n: number, text: string, built = true): ViewLine => (receiveComponent("method.agent.output.ViewLine", { id, n, text, built, level: Math.log2(n) }))

/** A 71-line view in the shape the fold produces: coarse bands oldest first, then one line per recent message. */
const view: ViewLine[] = [
  line(0, 64, 'user asks for a summary-tree memory mode; talk sketches the tree, the fixed view and a zoom tool; work: lab replay over two desk logs shows the shape holds (84–96 % of view bytes stable per turn).'),
  line(64, 32, 'user: name it endless; talk: D1–D15 drafted, slack fold at 12.5 %, compactor context frozen per turn; tool: cargo test -p agent green on fold invariants.'),
  line(96, 32, 'work: guards G1–G5 written (copy, grounding, status words, format, non-empty); echo: the SCALE-copy regression line kept as a fixture; note: retries stay in one conversation.'),
  line(128, 16, 'user wants the New chat switch with the ∞ label; talk agrees on the Private option as the quality bar.'),
  line(144, 16, 'tool: list_sessions shows 212 rows; work: SessionSummary.memory added so the sidebar can draw the glyph.'),
  line(160, 8, 'user: how much does the compactor cost? talk: Haiku-class $0.015 per node with the frozen context, output tokens ~37 % of it.'),
  line(168, 8, 'work: settle wait capped at 45 s; past it unbuilt short units render verbatim, long ones as "(not summarized yet: zoom it)".'),
  line(176, 4, 'user pastes the engine log; tool: grep finds the view_rebase counter at turn 31, 3 blocks hit.'),
  line(180, 4, 'talk: the Memory panel groups the view by band and zooms a line into its two children.'),
  line(184, 2, 'user: make the badge pulse only while settling; talk: motion-safe only.'),
  line(186, 2, 'tool: vitest run NewChatPane — 3 passed.'),
  line(188, 1, 'user: and a Settings → Memory page with the view size slider.'),
  line(189, 1, 'talk: 16–256 KB, step 8, with ≈ bytes ÷ 3 tokens beside it.'),
  line(190, 1, 'tool: tsc --noEmit — 0 errors.'),
  line(191, 1, 'user: ship it while I sleep.', false),
]

const units: Record<number, string> = {
  184: 'Make the badge pulse only while the compactor is settling — a steady badge otherwise, please.',
  185: 'Done: `motion-safe:animate-pulse` keyed on `settling`; reduced-motion users get a static glyph.',
  186: '$ bunx vitest run src/components/chat/NewChatPane.test.ts\n ✓ CreateOptions renders the ∞ switch\n ✓ the panel appears when on\n ✓ createOptions passes memory\n\n Test Files  1 passed (1)\n      Tests  3 passed (3)',
  187: 'Three green. Moving to the header badge.',
  188: 'And a Settings → Memory page with the view size slider.',
  189: '16–256 KB, step 8, with ≈ bytes ÷ 3 tokens beside it.',
  190: '$ bunx tsc --noEmit -p .\n(no output)',
  191: 'Ship it while I sleep.',
}

const children = (id: number, n: number): ViewLine[] => {
  if (n === 1) return [line(id, 1, units[id] ?? `user: message ${id} in full — ${view.find((l) => id >= l.id && id < l.id + l.n)?.text ?? ''}`)]
  const half = n / 2
  const parent = view.find((l) => l.id === id && l.n === n)?.text ?? `${id}+${n}`
  return [line(id, half, `${parent.split(';')[0]}.`), line(id + half, half, `${parent.split(';').slice(1).join(';').trim() || parent}`)]
}

const memory: SessionMemory = receiveComponent("method.agent.output.SessionMemory", {
  mode: 'endless',
  view,
  settling: true,
  unbuilt: 1,
  units: 192,
  stats: {
    calls: 311,
    guard_trips: { copy: 4, grounding: 2, status: 1, format: 3, empty: 0, size: 6 },
    input_tokens: 1_204_000,
    cache_read_tokens: 1_150_000,
    cache_write_tokens: 42_000,
    output_tokens: 61_000,
    usd_estimate: 4.37,
  },
  model: 'anthropic/claude-haiku-4-5',
  view_bytes: 128_000,
  backfill: null,
  model_override: null,
  model_source: 'settings',
  spend_today_usd: 0.42,
  // 201: the tail and its marks, the generation, lines on a draft, the resolved profile.
  tail_mode: 'fixed',
  tail_low: 24_000,
  tail_high: 64_000,
  tail_override: null,
  tail_bytes: 41_200,
  generation: 3,
  drafts: 2,
  profile: 'standard',
  profile_reason: 'the model reads more than 32 k tokens',
  // 201 §9–§11: the ledger's open entries, zooms this generation, a tool-list change waiting for the next trim.
  ledger: { goals: 1, decisions: 4, constraints: 2, open_tasks: 3, artefacts: 5, suggested: 2, bytes: 2_300 },
  zooms: 7,
  tools_pending: true,
})

/** `"backlog"` (137G): a long-stuck chat — 4,812 lines wait, the oldest 4,512 folded into one placeholder line, the newest shown raw. */
const backlog: SessionMemory = receiveComponent("method.agent.output.SessionMemory", {
  ...memory,
  units: 5_868,
  unbuilt: 4_812,
  view: [
    ...view.slice(0, 6),
    { ...line(1_056, 1, '(4512 lines not yet summarized — recall searches them)', false), n: 4_512 },
    line(5_865, 1, 'tool: read_file crates/agent/src/endless/pump.rs (2,031 lines)', false),
    line(5_866, 1, 'user: check why the desk stopped answering wakes', false),
    line(5_867, 1, 'tool: grep "settle" → 41 hits in 6 files', false),
  ],
  backlog: { lines: 4_812, folded: 4_512, eta_secs: 660, paused: false, paused_by: null },
})
const paused = (by: 'user' | 'spend'): SessionMemory => (receiveComponent("method.agent.output.SessionMemory", { ...backlog, settling: false, backlog: { lines: 4_812, folded: 4_512, eta_secs: 0, paused: true, paused_by: by }, spend_today_usd: by === 'spend' ? 5.12 : 0.42 }))

/** `"folded"` (137G): after Fold now — the waiting lines are excerpts (`mechanical`), the pump merges on. */
const folded: SessionMemory = receiveComponent("method.agent.output.SessionMemory", {
  ...backlog,
  settling: false,
  unbuilt: 0,
  backlog: null,
  view: [
    ...view.slice(0, 6),
    { ...line(1_056, 1, '…endless pump: frontier stuck at l0 i471 since 10-10 … 400 from Haiku: prompt is too long …'), mechanical: true },
    { ...line(1_057, 1, '…desk wake loop: 3 retries, then task blocked … mention answered …'), mechanical: true },
    { ...line(5_866, 1, 'user: check why the desk stopped answering wakes'), mechanical: true },
    line(5_867, 1, 'Traced the settle wait; grep found 41 call sites.'),
  ],
})

/** `localStorage.endless-fixture = "backfill"`: the R1-D4 capped-backfill shape — sentinel first line, projected cost in the footer. */
const backfilling: SessionMemory = receiveComponent("method.agent.output.SessionMemory", {
  ...memory,
  settling: false,
  unbuilt: 0,
  view: [line(0, 2_412, '(earlier history, not summarized; recall searches it)', false), ...view.map((l) => ({ ...l, id: l.id + 2_412 }))],
  backfill: { done: 812, total: 2_000, eta_secs: 3_540, usd_estimate: 2.9 },
})

/** `"stalled"` / `"retrying"` (137F): the frontier keeps failing on a local model, newer lines wait; Retry now answers `retrying`. */
const stalled = (retrying: boolean): SessionMemory => (receiveComponent("method.agent.output.SessionMemory", {
  ...memory,
  unbuilt: 3,
  stalled: {
    failures: 4,
    error: 'ollama/qwen3:8b: request timed out after 120 s (no first token); the model is still loading or the machine is out of memory, try a smaller model or a cloud one',
    next_retry_at: retrying ? null : new Date(Date.now() + 40_000).toISOString(),
    model: 'ollama/qwen3:8b',
    blocking: true,
  },
}))

/** The fold / pause / model RPCs' answer since the page loaded; the flag's memory before the first. */
let changed: SessionMemory | null = null

const current = (): SessionMemory => {
  if (changed) return changed
  const f = flag()
  return f === 'backfill'
    ? backfilling
    : f === 'stalled' || f === 'retrying'
      ? stalled(f === 'retrying')
      : f === 'backlog'
        ? backlog
        : f === 'paused-user'
          ? paused('user')
          : f === 'paused-spend'
            ? paused('spend')
            : f === 'folded'
              ? folded
              : memory
}

let settings: EndlessConfig = receiveComponent("method.agent.output.EndlessConfig", {
  default_chat: false,
  default_desk: true,
  default_meeting: false,
  view_bytes: 128_000,
  meeting_view_bytes: 32_000,
  node_bytes: 512,
  slack: 0.125,
  settle_secs: 45,
  jobs: 8,
  tries: 5,
  retry_secs: 10,
  cap_chars: 30_000,
  backfill_max_units: 2_000,
  model: null,
  tail_mode: 'fixed',
  tail_low_bytes: 24_000,
  tail_high_bytes: 64_000,
  tail_low_share: 0.1,
  tail_high_share: 0.25,
  cold_after_secs: 0,
  tail_cache_ttl: 'auto',
  profile: 'auto',
  merge_at: 0.75,
  ledger: true,
  ledger_bytes: 4_000,
  ledger_suggestions: true,
  prefetch_bytes: 2_000,
  age_by_use: true,
  describe_images: 'auto',
})

let memoryDefaults: MemoryDefaults = {
  chat: 'epochs',
  desk: 'endless',
  meeting: 'epochs',
}

let epochsSettings: EpochsSettings = {
  compact_at: 0.8,
  tail_tokens: 40_000,
  image_tokens: 30_000,
  target_tokens: 120_000,
}

const wrapped = new WeakMap<Api, Api>()

/** The engine's `Api` with the 137 methods answered here when the fixture is on; the same object otherwise. One wrapper per `api` (`useApi` callers key effects on it). */
export function endlessFixture(api: Api): Api {
  if (!endlessFixtureOn()) return api
  const hit = wrapped.get(api)
  if (hit) return hit
  const fixture: Api = {
    ...api,
    // The two newest root chats (not desks, not archived) draw the sidebar's ∞ glyph (`SessionSummary.memory`).
    list_sessions: () =>
      api.list_sessions().then((rows) => {
        let left = 2
        return rows.map((r) => (r.parent === null && !r.archived && !r.desk && left-- > 0 ? { ...r, memory: 'endless' as const } : r))
      }),
    session_memory: () => Promise.resolve(current()),
    endless_retry: () => {
      const { promise, resolve } = Promise.withResolvers<SessionMemory>()
      setTimeout(() => resolve(flag() === 'stalled' || flag() === 'retrying' ? stalled(true) : current()), 800)
      return promise
    },
    endless_fold: () => {
      changed = { ...folded, model: current().model, model_override: current().model_override, model_source: current().model_source }
      return Promise.resolve(changed)
    },
    endless_pause: (_s, p) => {
      const m = current()
      changed = m.backlog ? { ...m, settling: !p, backlog: { ...m.backlog, paused: p, paused_by: p ? 'user' : null, eta_secs: p ? 0 : 660 } } : m
      return Promise.resolve(changed)
    },
    set_session_compactor_model: (_s, model = null) => {
      changed = { ...current(), model: model ?? memory.model, model_override: model, model_source: model ? 'chat' : 'settings' }
      return Promise.resolve(changed)
    },
    set_session_compactor_effort: (_s, effort = null) => {
      changed = { ...current(), effort, effort_override: effort }
      return Promise.resolve(changed)
    },
    endless_zoom: (_s, id, n) => Promise.resolve(children(id, n)),
    endless_recall: (_s, query) => {
      const q = query.toLowerCase()
      return Promise.resolve(
        Object.entries(units)
          .filter(([, t]) => t.toLowerCase().includes(q))
          .map(([id, t]) => line(Number(id), 1, t.split('\n')[0] ?? t)),
      )
    },
    set_session_memory: () => Promise.resolve(memory),
    set_session_view_bytes: (_s, bytes) => {
      memory.view_bytes = bytes
      return Promise.resolve(memory)
    },
    set_session_tail: (_s, tail = null) => {
      const marks = tail ?? { mode: 'fixed' as const, low: 24_000, high: 64_000 }
      changed = { ...current(), tail_override: tail, tail_mode: marks.mode, tail_low: marks.mode === 'fixed' ? marks.low : 0, tail_high: marks.mode === 'fixed' ? marks.high : 0 }
      return Promise.resolve(changed)
    },
    endless_settings_get: () => Promise.resolve(settings),
    endless_settings_set: (next) => {
      const prev = settings
      settings = receiveComponent('method.agent.output.EndlessConfig', next)
      if (settings.default_chat !== prev.default_chat) memoryDefaults = { ...memoryDefaults, chat: settings.default_chat ? 'endless' : 'epochs' }
      if (settings.default_desk !== prev.default_desk) memoryDefaults = { ...memoryDefaults, desk: settings.default_desk ? 'endless' : 'epochs' }
      if (settings.default_meeting !== prev.default_meeting) memoryDefaults = { ...memoryDefaults, meeting: settings.default_meeting ? 'endless' : 'epochs' }
      return Promise.resolve(settings)
    },
    memory_defaults_get: () => Promise.resolve(memoryDefaults),
    memory_defaults_set: (next) => {
      memoryDefaults = { ...next }
      settings = {
        ...settings,
        default_chat: next.chat === 'endless',
        default_desk: next.desk === 'endless',
        default_meeting: next.meeting === 'endless',
      }
      return Promise.resolve(memoryDefaults)
    },
    epochs_settings_get: () => Promise.resolve(epochsSettings),
    epochs_settings_set: (next) => {
      epochsSettings = { ...next }
      return Promise.resolve(epochsSettings)
    },
  }
  wrapped.set(api, fixture)
  return fixture
}
