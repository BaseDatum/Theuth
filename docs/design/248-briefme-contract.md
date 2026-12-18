# 248 — "Brief me" build contract (P3 + P4)

Status: **build contract · 2026-12-17 · branch `th/briefme`** (base `bd/main` `d0baf0126`). Owner approved design 248
with D1–D13 as recommended (2026-12-16) and "yes, swarm P3 and P4" (2026-12-17 17:22). Read
[`248-attention-inbox-redesign.md`](248-attention-inbox-redesign.md) §5, §6.3, §9 first; this file only fixes what the
lanes must agree on: crate layout, wire types, RPCs, events, Talk responder mode, file ownership and the order of work.
Where this file and the design disagree on a *detail*, this file wins; where it is silent, the design wins; where both
are silent, the owning lane decides and writes it in its `as-built` section below.

P1–P2 are on main: `AttentionItem` carries `lane`, `effort`, `asker`, `ask_line`, `outcomes: Vec<ItemOutcome>`,
`waiting_behind`, `why_here` (`crates/roster/src/attention.rs`). Email no longer raises items (`3dc994275`). The
briefing reads those fields; it never re-derives them.

## 1. Crate and dependencies

- New crate **`crates/briefing`** (package `briefing`, version `2.22.2` frozen like its siblings, `[lints] workspace`,
  feature `ts` like `talk`). Deps allowed: `runtime`, `rpc-core`, `rpc-core-macros`, `jsonrpsee`, `wire`, `tools`,
  `roster`, `tasks`, `agent`, `decision`, `markdown`, `kameo`, `tokio`, `serde`, `serde_json`, `schemars`, `uuid`,
  `tracing`, `anyhow`, `async-trait`, `rusqlite` (or whatever roster's store uses). **`briefing` must not depend on
  `talk`, `voice`, `telegram`, `signal`, `whatsapp`, `slack`, `desktop`.** Those depend on `briefing`.
- Registered in `crates/theuth/src/main.rs` (`briefing::rpc_module(server.clone())` next to `talk::rpc_module`) and its
  actor spawned where the talk actor is spawned. Config section `briefing:` (§6).
- Actor name: `briefing::BRIEFING_ACTOR = "briefing"`. Rust callers (talk, channels) use the actor messages in §3;
  clients use the RPCs in §4. Both go through the same code.

## 2. Wire types (`crates/briefing/src/wire.rs`, all `Serialize + Deserialize + JsonSchema`, `ts` exported)

```rust
/// "brf_<ulid>".
pub struct BriefingId(pub String);

#[serde(rename_all = "snake_case")]
pub enum BriefingSurface { Desktop, Phone, Telegram, Signal, Whatsapp, Slack, Test }

#[serde(rename_all = "snake_case")]
pub enum UtteranceKind { Overview, Item, More, ReadBack, Confirm, Boundary, Recap, Notice }

#[serde(rename_all = "snake_case")]
pub enum Earcon { Done, Declined, Error }

/// One spoken sentence and where every word of it came from (§5.5 traceability).
pub struct BriefingSentence {
    pub text: String,                 // already redacted; what TTS says
    pub refs: Vec<String>,            // "<item_id>.<field>", e.g. "approval:42.asker.role"
    #[serde(default)] pub item: Option<String>,
}

pub struct BriefingUtterance {
    pub seq: u32,                     // per briefing, monotonic
    pub kind: UtteranceKind,
    #[serde(default)] pub item: Option<String>,
    pub sentences: Vec<BriefingSentence>,
    #[serde(default)] pub earcon: Option<Earcon>,
    pub expects_answer: bool,
    #[serde(default)] pub labels: Vec<String>,   // answer chips for the screen / channel buttons
    pub words: u32,
    #[serde(default)] pub polished: bool,        // true only if a polish pass was accepted
}

/// Channel surfaces get the whole queue as a numbered list next to the overview voice note.
pub struct BriefingListEntry { pub n: u32, pub item: String, pub line: String, pub labels: Vec<String> }

#[serde(rename_all = "snake_case")]
pub enum AnswerSource { Voice, Text, Button }

pub struct BriefingAnswer {
    pub briefing: BriefingId,
    pub transcript: String,
    pub source: AnswerSource,
    #[serde(default)] pub item: Option<String>,   // channels: the numbered item a clause answers; None = current
    #[serde(default)] pub label: Option<String>,  // Button: the pressed label; skips the classifier
}

pub struct MappedAnswer {
    pub label: String,                // an item label (an ItemOutcome.label) or a fixed one (§5)
    #[serde(default)] pub action: Option<String>, // ItemOutcome.action when an item label won
    pub confidence: f32,              // the decision model's raw margin
    #[serde(default)] pub note: Option<String>,   // "answer plus a note": the full transcript
    pub classifier: String,           // "decision:<checkpoint>" | "keywords" | "button"
}

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnswerOutcome {
    Acted { action: String, undo_until_ms: u64 },
    ReadBack,                          // waiting for yes/no
    Forwarded { session: String },     // talk to it / answer plus a note
    Moved,                             // skip / later / more / repeat / go back
    Undone { action: String },
    Paused,
    Ignored { reason: String },        // "echo" | "empty" | "no_current_item"
    NeedsScreen { reason: String },    // secret, hand-off, MFA/human-only, always-allow, two misses
    Failed { error: String },
}

#[serde(rename_all = "snake_case")]
pub enum BriefingStatus { Running, AwaitingReadBack, Paused, Done }

#[serde(rename_all = "snake_case")]
pub enum ItemBriefState { Pending, Current, Acted, Skipped, Later, Forwarded, NeedsScreen, AnsweredElsewhere, Failed }

pub struct BriefingItem {
    pub item: String,                 // AttentionItem.id
    pub lane: roster::attention::AttentionLane,
    pub state: ItemBriefState,
    #[serde(default)] pub action: Option<String>,
}

pub struct BriefingRecap {
    pub acted: u32, pub forwarded: u32, pub later: u32, pub skipped: u32,
    pub needs_screen: u32, pub answered_elsewhere: u32, pub failed: u32,
    pub text: String,
}

pub struct BriefingState {
    pub id: BriefingId,
    pub surface: BriefingSurface,
    pub status: BriefingStatus,
    pub started_ms: u64,
    pub cursor: u32,                   // index into items
    pub items: Vec<BriefingItem>,
    pub said: Vec<BriefingUtterance>,  // everything spoken so far, in order (the transcript panel)
    pub heard: Vec<BriefingHeard>,     // every answer: transcript + MappedAnswer + AnswerOutcome, with the seq it followed
    #[serde(default)] pub undo_until_ms: Option<u64>,
    #[serde(default)] pub recap: Option<BriefingRecap>,
    pub push_to_talk: bool,            // true when the surface reported no echo cancellation (§5.7)
}

pub struct BriefingHeard { pub after_seq: u32, pub transcript: String, pub answer: Option<MappedAnswer>, pub outcome: AnswerOutcome, pub at_ms: u64 }

/// What every call returns: the new state and what to say now, in order.
pub struct BriefingStep { pub state: BriefingState, pub say: Vec<BriefingUtterance>, #[serde(default)] pub list: Vec<BriefingListEntry> }

pub struct BriefingStart {
    pub surface: BriefingSurface,
    #[serde(default = "true")] pub resume: bool,          // resume a paused briefing < 30 min old
    #[serde(default)] pub skip_overview: Option<bool>,    // None = config
    #[serde(default)] pub aec: Option<bool>,              // surface reports echo cancellation; false → push_to_talk
    #[serde(default)] pub talk: Option<String>,           // the TalkId driving it, if any
}

/// One row of the briefing log (store + `briefing_log`).
pub struct BriefingLogRow { pub seq: u32, pub item: Option<String>, pub text: String, pub refs: Vec<String>,
    pub model: Option<String>, pub validator: String /* "template" | "accepted" | "rejected:<reason>" */, pub at_ms: u64 }
```

Names above are binding; lane 1 may add fields (additive, `#[serde(default)]`) and records them in §9.

## 3. Actor messages (Rust callers: talk, channel crates)

`briefing::Start(BriefingStart) → Result<BriefingStep, String>`, `Next { id } → BriefingStep`,
`Answer(BriefingAnswer) → BriefingStep`, `Undo { id } → BriefingStep`, `Stop { id } → BriefingState`,
`State { id: Option<BriefingId> } → Option<BriefingState>` (None = the newest Running/Paused one),
`Heard { id, seq }` (the client finished playing utterance `seq`; feeds the echo guard and the undo clock).
Each is `ask` → `Result<_, String>`.

## 4. RPCs (`briefing::rpc_module`, owner-only like `talk_*`)

| Method | Params | Result |
|---|---|---|
| `briefing_start` | `BriefingStart` | `BriefingStep` |
| `briefing_next` | `id` | `BriefingStep` |
| `briefing_answer` | `BriefingAnswer` | `BriefingStep` |
| `briefing_undo` | `id` | `BriefingStep` |
| `briefing_stop` | `id` | `BriefingState` |
| `briefing_state` | `id?` | `BriefingState \| null` |
| `briefing_heard` | `id, seq` | `()` |
| `briefing_log` | `id` | `Vec<BriefingLogRow>` |

Add them to the rpc surface the same way `talk_*` are (including any method lists / companion allow-lists that
`talk_start` appears in — grep for it). `just wire-schema-accept` once; the change must be additive.

## 5. Events

One new `WireEvent` variant **`Briefing(BriefingEvent)`** (follow knowledge
`procedure/theuth-add-a-tool-with-a-wire-event`: WireEvent, mirror, golden, schema pin, bindings):

```rust
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BriefingEventKind { Started, Said { utterance: BriefingUtterance }, Answered { heard: BriefingHeard },
    Undone { action: String }, Paused, Resumed, Ended { recap: BriefingRecap } }
pub struct BriefingEvent { pub briefing: BriefingId, pub surface: BriefingSurface, pub event: BriefingEventKind }
```

Old clients ignore unknown events. Every surface may render from `BriefingStep` alone; the event exists so a second
screen (desktop watching a phone briefing) stays in sync.

## 6. Behaviour lane 1 owns (summary of §5 of the design, made testable)

- **Queue**: snapshot of `attention_list` order at start, lane `stopped` first, then a `Boundary` utterance
  ("That's everything stopped on you. N more can wait — keep going?"), then `when_you_can` only on yes/"keep going".
  `digest` items are never briefed. Live: items gone from the attention view → `AnsweredElsewhere`, dropped silently;
  new `stopped` items are inserted after the current one with a `Notice` "New: …".
- **Never by voice** (§5.3): kinds `secret`, `handoff`, MFA / always-ask / human-only approvals (219), "always allow" →
  `NeedsScreen`, mentioned once in the overview ("One secret, for X, needs your screen.") and in the recap.
- **Script**: deterministic templates per kind from item fields only; overview ≤ 75 words, item ≤ 75 words (target
  ≤ 30); over budget → drop double's guess, then waiting-behind, never the ask or outcomes. Every sentence has refs.
  `tools::secrets::redact` on every sentence; paths → last two segments; command lines > 6 tokens described not read.
- **Polish** (D8): optional title-role model call, off by default (`briefing.polish: false`), ≤ 120 tokens, 2 s,
  temperature 0; **validator** always compiled and tested: every proper noun, number, path, tool name and option
  label in the output must appear in the item fields (normalised) and every option the template names must survive;
  fail → template, log `rejected:<reason>`.
- **Classify**: labels = the current item's `outcomes[].label` + fixed `tell me more · repeat · skip · later ·
  later today · tomorrow · talk to the agent · answer plus a note · let theuth decide · undo · go back · stop ·
  yes · no · keep going`. Behind a trait `AnswerClassifier` with two impls: `DecisionClassifier` (the decision crate
  in-process, `capture` = `briefing`) and `KeywordClassifier` (deterministic, used when the decision model is not
  installed and in tests). Below `briefing.readback_threshold` → `ReadBack`; two misses in a row on one item →
  `NeedsScreen`.
- **Self-echo guard** (§5.7): a transcript whose normalised token overlap with the last spoken utterance > 60 % →
  `Ignored { reason: "echo" }`.
- **Read-back** (D9): destructive (`risk: destructive`), irreversible (share_publish, external send, push to a shared
  branch, spend, delete), budget lifts, low confidence → `ReadBack` utterance "Delete the target folder — allow,
  right?"; act only on `yes`.
- **Act** only through existing paths: approvals `tools::approval::Resolve`; asks `agent::answer_ask`; decisions the
  `task_decide` path; reviews `task_move` verdict; hires; budgets; later/tomorrow → attention snooze presets.
  No privileges beyond the screen's.
- **Undo** (5 s, `briefing.undo_ms`): reversible actions are **held** for the undo window and committed when it
  expires, the next answer arrives, or the briefing stops — so "undo" is a true revert. Snooze/skip undo restore the
  item. The `Confirm` utterance (earcon + ≤ 3 words: "Allowed.", "Sent to Build fixer.", "Later, tomorrow.") is
  returned at once.
- **Talk to it** (D10 c): the transcript becomes an owner turn on `item.session`
  (`agent::OwnerSendInput(SendInput{ … "[briefing reply] <transcript>" … })`); the briefing moves on; the agent's reply
  comes back as a new attention item (the session's `finished:` item, lane ≥ when_you_can) — not spoken inline unless
  the owner said "stay with this one" (then `Next` waits for the reply and speaks its first sentence).
  "answer plus a note": the action runs and the note goes to the asker the same way.
- **Stop / pause / resume**: `stop` → `Paused`, cursor kept 30 min (`briefing.resume_ms`); `Start{resume:true}` within
  it → "Picking up — N left."
- **Recap** spoken and written to the digest (one `finished`-style digest line or the briefing log; lane 1 decides).
- **Store**: table `briefings` (+ `briefing_lines`) in the roster sqlite (or the store the attention state uses),
  holding surface, started/ended, items, answers, script rows with refs, model and validator verdict.
- **Config** `briefing:` — `enabled: true`, `polish: false`, `overview_words: 75`, `item_words: 75`,
  `readback_threshold` (default from a 50-row calibration note; 0.35 until calibrated), `undo_ms: 5000`,
  `resume_ms: 1800000`, `skip_overview: false`, `walk_when_you_can: ask` (`ask|always|never`).

## 7. Talk responder mode (lane 2 owns `crates/talk`)

- `StartTalk` gains `#[serde(default)] pub responder: Option<TalkResponder>`;
  `#[serde(tag = "kind", rename_all = "snake_case")] pub enum TalkResponder { Briefing { id: String } }`. Additive.
- In responder mode Talk keeps owning audio, VAD/turn end, barge-in, the heard-prefix ledger and TTS; at each user turn
  end it sends `briefing::Answer { source: Voice, transcript }` instead of `agent::SendInput`, and speaks the returned
  `say` utterances (sentences in order, earcons as short tones or skipped on the server sink); on playback end it sends
  `briefing::Heard`. When `say` is empty and the briefing is `Running`, it asks `Next`.
- `Degraded { mic_no_aec }` → barge-in off for the briefing and `push_to_talk: true` (hold the voice key).
- "brief me" said in any talk (exact phrase match after normalisation, plus the decision model when installed) switches
  that talk to responder mode with `briefing::Start{ surface: Desktop|Phone, talk: Some(id) }`; "stop" or the end of the
  briefing switches it back to the session.
- New RPC `talk_set_responder { id, responder: Option<TalkResponder> }` if the client needs to switch mid-talk.

## 8. File ownership (lane → paths). Touch nothing else without writing it in your notes; shared files are listed.

| Lane | Branch / worktree | Owns |
|---|---|---|
| 1 engine | `th/briefme-engine` · `theuth-wt/briefme-engine` | `crates/briefing/**`; registration lines in `crates/theuth/src/main.rs` and `crates/theuth/Cargo.toml`; root `Cargo.toml` workspace member + dep line; the `WireEvent::Briefing` variant in `crates/wire/**` and its golden/fixtures; roster store migration for `briefings`; additive helpers in `roster`/`agent`/`tasks` the action paths need |
| 2 desktop | `th/briefme-desktop` · `theuth-wt/briefme-desktop` | `crates/talk/**` (responder mode, "brief me" phrase, push-to-talk); `crates/desktop/ui/src/lib/briefing.ts` (client: RPCs + event store + `useBriefing()`), `crates/desktop/ui/src/components/briefing/**` (BriefingPanel, transcript with per-sentence refs + hover source field, chips, Undo, recap), the Inbox **Brief me** button in `components/attention/**`, voice-key binding, `lib/talk.ts` / `lib/speech.ts` edits, `src/dev/briefing-fixture.{html,tsx}`; desktop Rust only if the voice key needs it |
| 3 iPhone | `th/briefme-ios` · `theuth-wt/briefme-ios` | `crates/tauri-plugin-call/**` (CallKit "theuth" briefing call, `MPRemoteCommandCenter` / headset play-pause → `stop`/pause, next-track → `skip`), `crates/desktop/ui/src/lib/ios-call.ts`, `crates/desktop/ui/src/components/briefing/phone/**` (phone briefing screen per `briefing-phone.html`), the phone Inbox Brief me entry; uses lane 2's `lib/briefing.ts` read-only (request changes in notes) |
| 4 channels | `th/briefme-channels` · `theuth-wt/briefme-channels` | `crates/telegram/**` first (overview voice note via `voice::SynthesizeAs{OggOpus}` + numbered text list; replies: voice note → `voice::Transcribe` → clauses "one allow two later" → `briefing::Answer{item: Some(n→id)}`; text replies the same; read-backs as inline-keyboard buttons → `AnswerSource::Button`); then `crates/signal/**`, `crates/whatsapp/**`, `crates/slack/**` where voice in/out already exist; a shared clause parser lives in `crates/briefing/src/clauses.rs` **written by lane 4** (the one file in lane 1's crate it may add; tell lane 1 in notes) |
| 5 proof | `th/briefme-proof` · `theuth-wt/briefme-proof` | `crates/briefing/tests/e2e_*.rs`, `scripts/briefme-proof/**`, fake TTS/STT fixtures, `/tmp/briefme-proof-*`; the isolated dev engine run |
| 6 integrator | `th/briefme` · `theuth-wt/briefme` | merges, gate fixes, as-built notes, landing |

Conflict rule: if you must touch another lane's file, make the smallest additive edit and list it under "touched outside
my lane" in your notes and final message.

## 9. Order of work

1. Lane 1 pushes a **skeleton commit to `th/briefme-engine` within its first 30 minutes**: the crate with §2 types,
   §3 messages, §4 RPC signatures returning a fixed fake `BriefingStep`, registration, and `WireEvent::Briefing` — so
   the others compile against it. It writes `SKELETON: <sha>` as the first line of `/tmp/briefme-engine-notes.md`.
2. Lanes 2, 3, 4 start at once on recon and non-dependent work, merge `bd/th/briefme-engine` as soon as the skeleton is
   there (poll `git fetch bd && git log -1 bd/th/briefme-engine` every 2 minutes, max 45 minutes), and code against the
   contract. Lane 3 also merges `bd/th/briefme-desktop` once `lib/briefing.ts` exists there.
3. Lane 5 starts when lane 1's final arrives (or its branch has the real engine), merges all lane branches into its
   worktree, and produces the proofs.
4. Lane 6 merges engine → desktop → ios → channels → proof into `th/briefme`, runs every gate, lands P3 (engine +
   desktop) first if P4 is not ready.

## 10. Rules every lane carries (verbatim in each brief)

See `248-briefme-lanes/README.md`.

## 11. As-built (each lane appends a short subsection here at the end of its work)

### Lane 1 (engine) — as built

- `crates/briefing`: `wire.rs` (§2, ts-rs behind feature `ts`), `rpc.rs` (§4, `audience = "owner"`; no actor → `NOT_RUNNING` "briefing is disabled"),
  `engine.rs` (`Engine::new(BriefingConfig, Deps)`; `Deps` = `AttentionSource` + `ActionSink` + `Clock` + `AnswerClassifier` + `BriefingStore` + optional `Polisher`, all in `ports.rs`),
  `script.rs` (templates + validator), `classify.rs` (`KeywordClassifier`, `DecisionClassifier` over `decision::tool::Decide`, checkpoint `gliner`, `capture = "briefing"`, `WithFallback`),
  `live.rs` (real source/sink over attention, approval `Resolve`, `answer_ask`, `AnswerDecision`, `MoveTask`, hire/decline, limit lift, snooze/dismiss, `OwnerSendInput`), `store.rs` (roster migration `0010_briefings.sql`).
- `BriefingId` = `brf_` + uuid v7 simple. `BriefingEvent` carries the bus `type` tag, exposure Private.
- Every action (incl. talk-to-it forwards and snoozes) is held `undo_ms`, committed on expiry (actor `Tick`), the next answer, or stop.
- "later" = next briefing; "later today" = +3 h snooze; "tomorrow" = 09:00 local snooze. Recap lives in `briefings.recap` + the log, not a digest item.
- Extra `Ignored` reasons: `unclear`, `paused`, `nothing_to_undo`. `NeedsScreen` reasons: `secret|handoff|human_only|always_ask|always_allow|no_voice_path|no_session|two_misses|screen_only`.
- Polish: the validator is tested with a fake polisher; the live polisher was wired by the integrator (see lane 6 below).
- Lane 4 adds `pub mod clauses;` in `lib.rs` (not pre-declared). Desktop/iOS TS comes from the OpenRPC schema (`just wire-schema-accept` + `just ts`), not ts-rs.
- Touched outside the crate: workspace `Cargo.toml`, `crates/theuth` (Cargo, `main.rs` module/plugin/config template, `tests/wire_exposure.*`), `crates/rpc-compose` (Cargo, `client_mirror.rs`, wire golden + `fixtures/wire/briefing.events.json`), `crates/roster/migrations/0010_briefings.sql`, `crates/decision/src/tool.rs` (`Decide::run` pub).

### Lane 2 — desktop (`th/briefme-desktop`)

- `crates/talk/src/responder.rs`: `TalkResponder { kind: briefing, id }`, `BriefingPort` (seam to `briefing::BRIEFING_ACTOR`; a fake in tests), `Responder` (maps each briefing utterance to its ledger sentences; `Heard { seq }` once all played; `Next` when the last played utterance does not expect an answer; back to the session once `Paused`/`Done` and drained).
- RPCs: `talk_start(…, open_with?, responder?)`, `talk_set_responder(id, responder|null)` (attach speaks every `said` utterance after the newest `heard.after_seq`; `null`/replace pauses the briefing), `talk_push_to_talk(id, down)`.
- "brief me" = exact normalised phrase only (no decision-model fallback); "stop"/"stop briefing" always leaves responder mode (Talk calls `Stop` if the engine still says `Running`). In responder mode Talk ignores the session's agent events and approval announcements.
- Push-to-talk = `state.push_to_talk` or a device-sink talk without AEC: VAD onsets pass only while the key is held (its text/close follow). The voice key does not *start* a briefing (it is the island's dictation key); it only drives push-to-talk while one runs. Brief me starts from the Inbox header button or by saying it in a talk.
- Desktop start flow (`lib/briefing-talk.ts`): talk on (existing talk's session, else a draft) → `briefing_start({surface: desktop, aec, talk})` → `talk_set_responder`.
- Client: `lib/briefing.ts` (types mirror §2 until bindings, RPCs, store, `useBriefing`); topic `briefing.events@1`. Panel: `components/briefing/BriefingPanel.tsx` (+ `BriefingDock`, `model.ts`); fixture `src/dev/briefing-fixture.html?theme=dark&hover=3.1`.

### Lane 4 — channels (as built)

- `crates/briefing/src/clauses.rs` (lane 4's one file; `pub mod clauses;` in `lib.rs`): `parse(text, max) → Reply
  {BriefMe, Undo, Stop, Clauses(Vec<Clause{n,text}>), All, Unclear}` (digits, `#2`, words to twenty, ordinals; a number
  opens a clause at the start, after punctuation / "and" / "then", or mid-speech when on the list, unused, the clause
  before has words and the word before does not take a number — "use 2 threads" stays text); "allow all" → `ONE_BY_ONE`.
  The shared channel driver: `trait Briefer` (+ `ActorBriefer` over `Start/Answer/Undo/Stop`), `ChannelBrief`,
  `overview_sentences`, `list_text`, `answer_clauses` (one `Answer{item: Some(id of n)}` per clause), `press` (read-back
  Yes/No, `AnswerSource::Button`, `label: yes|no`), `confirm_text/confirm_spoken`, `recap`; `clauses::fake::FakeBriefer`
  (always compiled; scripted engine for channel tests).
- Telegram (`crates/telegram/src/brief.rs`): owner's private chat only; `/brief`, "brief me" text or voice → Start →
  Ogg Opus `sendVoice` ≤ 30 s (tail sentences dropped until it fits) then the numbered list; replies by text or voice;
  read-backs as inline Yes/No (`brf:y|n:<n>`), confirmation carries Undo (`brf:u`) until `undo_until_ms`; unnumbered
  text passes to the agent unless it replies to a briefing message. Signal / WhatsApp (`brief.rs` each): same flow, no
  buttons — read-back answered "3 yes"/"3 no", undo as text; WhatsApp sends PTT Ogg Opus, Signal MP3 like its clips.
  Slack (`brief.rs`): owner DM; MP3 clip upload + list; read-back / Undo as Block Kit buttons (`brf:y|n` value n, `brf:u`).
- Channels never call `Heard` / `Next`: every item is answered by number, so there is no cursor to advance.

### Lane 5 — proof (`th/briefme-proof`)

- Merges engine → desktop → channels (+ bd/main): desktop's stand-in `crates/briefing` replaced by the engine's; Cargo.lock gains `talk → briefing`.
- `crates/briefing/tests/e2e_scripted.rs`: fake attention world (approval paths resolve items, sessions that can take a turn record owner turns, snooze hides), fake TTS (1 s per utterance, then `heard(seq)` like Talk), fake STT (scripted transcripts), fake polisher (accepted for approvals, `rejected:invented:Marvin` for the ask). Queue: mutating approval, ask, approval from a session that takes turns, secret.
  - Brief order: allow → skip → talk to it → undo → talk to it again → recap. Only one action is held at a time (the next answer commits it), so the undo after item 3 reverts item 3's forward; the owner then says it again. A second run says "undo" on the approval inside its window (never resolved).
  - `BRIEFME_PROOF_OUT=<file.md>` writes the readable transcript (spoken script with refs, heard label / confidence / outcome, undo, recap, before/after attention, owner turns, action-path calls, log verdicts).
- `scripts/briefme-proof/briefme-live-proof.sh` (+ `briefme-fake-model.py`, `briefme-live-drive.py`): isolated `t --headless --data-dir /tmp/briefme-dev`, fake OpenAI-compatible model making real `shell` / `ask_user` calls, drives `briefing_*` over HTTP JSON-RPC, PASS/FAIL lines, report `/tmp/briefme-live-proof.md`. Shell approvals are `destructive`, so the live allow is read back and answered "yes".

### Lane 3 — iPhone (`th/briefme-ios`)

- Start: phone Inbox (mobile layout) **Brief me** → `briefMe(api, null, 'phone')` (`lib/briefing-talk.ts`, new `surface` arg) → CallKit call (`talk.open` → `call_start`) → `briefing_start{surface: phone, resume, aec: true, talk}` → `talk_set_responder`.
- Headset / AirPods (native, works locked): Swift `MPRemoteCommandCenter` (toggle/play/pause/next) → `NativeCallAction::RemoteCommand = 7` + `RemoteCommand` arg →
  `ios_call.rs` session: `briefing_state(null)`, acts only on a `surface: phone` briefing. Pause = `talk_set_responder(talk, null)`; resume =
  `briefing_start{resume}` + re-attach (Talk speaks what follows the last heard seq); next = detach + resume + `briefing_answer{label: skip, source: button}` + re-attach.
  CallKit mute (an AirPods press in a call) pauses; unmute resumes only a mute-made pause. Hang-up sends `talk_set_responder(talk, null)` before `talk_stop`.
- Screen `components/briefing/phone/`: call line ("Briefing · 1:48 · item 3 of 4"), current item card (said / you / read-back yes-no), chips, counts,
  keys mute · undo (in window) · skip · pause|resume · queue · end, transcript lines linked to items, recap. Fixture `src/dev/briefing-phone-fixture.html`.
- No new wire types or RPCs. `ios-call-event` unchanged.

### Lane 6 — integrator (`th/briefme-int`)

- Merged proof (= engine + desktop + channels + main) ← ios ← bd/main; only conflict: this §11 (every lane's subsection kept). `pub mod clauses;` and the `talk → briefing` lock edge kept.
- Screen answers speak: Talk subscribes to `BriefingEvent`. An attached talk re-reads `briefing_state` on its briefing's events and speaks every `said` utterance it has not seen (once, however many events one answer raises); an answer it did not send (a chip, skip, undo, read-back yes/no on the panel or phone sheet) or a pause elsewhere first cuts what is still playing. A paused briefing the talk left re-attaches on `Resumed` for the talk's surface (desktop = device sink, phone = client sink), so Resume on a screen speaks "Picking up — N left." too.
- `talk_set_responder(null)` (headset pause, hang-up, the panel's End) cuts the speech playing and pauses a briefing that is running or awaiting a read-back.
- iPhone: the mute-made pause (`paused_by_mute`) lives in `CallInputs` for the whole call, across reconnects. `MPRemoteCommandCenter` targets are added/removed on the main queue in call order (`RemoteCommandTargets.swift`, standalone swiftc test run in the check-ios workflow).
- Polish: `briefing.polish: true` wires `live::TitlePolisher` — one `SideCall` (title role, `CallKind::Polish`, 2 s) on the asking session; not prefetched; no live session → template, logged `rejected:error:…`. `Polisher::polish` gained the session argument.
- Wire accepted (additive): `briefing_*`, `talk_set_responder`, `talk_push_to_talk`, `talk_start` 5th optional `responder`, topic `briefing.events@1` (private). `lib/briefing.ts`, `briefing-talk.ts`, `briefing-ptt.ts` use the generated bindings (`makeApi`); hand-written stand-ins removed.
- Live proof: fake model window 1M (direct tools make a ~194k-token prompt); a talk-to-it steer waits inside the asker's turn while its own approval is pending (not in `list_queued`), so the driver allows that approval as the screen would before checking the history row.
