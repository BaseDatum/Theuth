# 248 — Attention inbox redesign: "Needs you" on screen, "Brief me" by voice

Status: **design v1 for sign-off · 2026-12-16 · nothing built.** Written against `bd/main` `e46f14b30`. Supersedes the
*presentation* decisions of 104 (attention inbox), 132 (rows and order), 207 (flat scored list) and 208 (graph in the
Inbox); keeps their engine sources, wire diffs, dismiss semantics and screens. Builds on 239 (explained and grouped
approvals), 126 (double), 76/145 (Talk), 171/195 (iPhone call mode and phone calls), 247 (Apple speech STT),
217 (status bar). Number 248 was free on `bd/main` (highest was 247).

Mocks (open in a browser; `#dark` in the URL switches the theme): [`248-attention-inbox-redesign/`](248-attention-inbox-redesign/)

| Screen | HTML | Light | Dark |
|---|---|---|---|
| Inbox, desktop | [inbox-desktop.html](248-attention-inbox-redesign/inbox-desktop.html) | [png](248-attention-inbox-redesign/png/inbox-desktop-light.png) | [png](248-attention-inbox-redesign/png/inbox-desktop-dark.png) |
| Inbox, phone | [inbox-phone.html](248-attention-inbox-redesign/inbox-phone.html) | [png](248-attention-inbox-redesign/png/inbox-phone-light.png) | [png](248-attention-inbox-redesign/png/inbox-phone-dark.png) |
| Briefing, desktop (Talk) | [briefing-desktop.html](248-attention-inbox-redesign/briefing-desktop.html) | [png](248-attention-inbox-redesign/png/briefing-desktop-light.png) | [png](248-attention-inbox-redesign/png/briefing-desktop-dark.png) |
| Briefing, phone (call mode + Telegram) | [briefing-phone.html](248-attention-inbox-redesign/briefing-phone.html) | [png](248-attention-inbox-redesign/png/briefing-phone-light.png) | [png](248-attention-inbox-redesign/png/briefing-phone-dark.png) |

## 0. Decisions in one screen (proposed — the owner rules on §11)

1. **The Inbox answers one question: "what is stopped on me, who is asking, and what happens when I answer?"** Everything
   else (monitoring, receipts, FYIs) leaves the list.
2. **Three lanes, not one score.** *Stopped on you* (an agent waits on this answer now) · *When you can* (yours, nobody
   is idle behind it) · *Since you looked* (a digest, read once, never a to-do). Only lane 1 counts on the badge, so
   zero is reachable.
3. **Grouped by effort, rooted at you.** One card per effort (a root chat, a desk, or a task item), the requests inside
   it, and the agents stuck behind each request shown *under* the request. The hierarchy points at the owner.
4. **Every request opens with the asker's identity**: effort colour and glyph, a role name ("Build fixer", not
   `w2-a7f3`), the mission (one fixed line), what it is doing now, then the ask in plain words and what each answer does.
5. **Predictable order, printed on screen**: lane → efforts by agents waiting, then longest wait → requests by longest
   wait. No hidden weights; the reason a card is where it is reads "stops 2 agents · 11 min".
6. **The graph leaves the Inbox** and becomes its own *Activity* view (the pop-out window already exists).
7. **Audio mode = "Brief me"**: a ≤ 30 s spoken overview of what is waiting, ordered by impact, then one item at a time
   (each ≤ 30 s, typically ~12 s), answered by voice. One briefing engine, three places: desktop Talk, iPhone call mode,
   channel voice notes (Telegram first).
8. **The script never invents.** It is filled from item fields by a template; an optional small-model polish pass is
   accepted only if every name and number it says is found in the item. Every spoken sentence links to its item.
9. **The decision model, not an LLM, maps the spoken answer to an action**, over labels the item itself offers plus a
   fixed set (*more, repeat, skip, later, talk to it, undo, stop*). Unsure, destructive or irreversible → it reads the
   choice back and waits for "yes". Secrets, hand-offs and "always allow" are never answered by voice.
10. **Build smallest-useful first**: P1 is UI-only (lanes, effort grouping, asker row from data that already exists,
   graph out). Engine identity (role, mission, outcomes) is P2; audio on desktop P3; phone and channels P4.

## 1. The problem

### 1.1 In the owner's words

- 2026-12-06: *"Something is off about how it works now and I can't put my finger on it, so I don't often use it."*
- 2026-12-06: *"a big part of what's pushing me away is that it's not easy to quickly understand, ok which agent is this
  and what are they working on?"*
- 2026-12-09: *"the attention inbox in audio mode so you're like a ceo and there's a max 30 second audio describing the
  attention item, then listens your reply, decision model decides from transcribed audio the action you chose or to
  start an llm turn with your audio on the session that sent the attention item, then audio confirmation, next item."*
- 2026-12-16: *"Honestly the way that it is now is useless. I never use it, so it needs a complete redesign."*

The Inbox exists so that one person can run a lot of parallel work without holding it in their head. If the owner of
the machine that ships it never opens it, it has failed at that job, whatever its feature list says.

### 1.2 Why it fails, with evidence

| # | Failure | Evidence (`bd/main` `e46f14b30`) |
|---|---|---|
| F1 | **"Who is asking" is one small grey line.** The header is `From ‹project · Root › child› · ‹agent› · ‹age›` in `text-xs text-fg-tertiary`, after a kind chip. There is no role, no mission, no "doing what now". | `crates/desktop/ui/src/components/attention/source.tsx:47-58`; the card leads with the kind chip `Card.tsx:163` |
| F2 | **The item carries no identity to show.** `AttentionItem` has `agent` ("the desk the session belongs to"), `session`, `path` and `root_session`, but no role name, mission or live status. The only context is the agent's last assistant text, fetched per card. | `crates/roster/src/attention.rs:124-246` (`agent` :142-143, `path` :237), `source.tsx:96-111` |
| F3 | **Ordered by a hidden score.** Base points per class (600 stops an agent, 450 mesh, 300 yours, 120 shown, 150/80 stopped, 20 double) plus live +300, blocks, deadline, risk, task, age; the list is sorted by the sum. You cannot predict the order, so you cannot trust it. | `crates/roster/src/score.rs:54-97` (classes), `:205` (`score`), `:325` (`order`); applied `attention.rs:1870-1872`; fields `attention.rs:193-199` |
| F4 | **Blockers and FYIs are mixed.** 18 kinds share one list; a "session finished" receipt, a shown artifact and "double answered" sit beside an approval that has stopped an agent. The badge never reaches zero. | `attention.rs:66-117` (18 `AttentionKind` variants); `score.rs:87-93` (`Show`, `WebView`, `Finished`, `Double` are list items) |
| F5 | **One item = one request.** Ten requests from one effort look like ten unrelated chores. The only grouping is a stack of same-session, same-tool approvals. | `crates/desktop/ui/src/components/attention/model.ts:125-132` (`stackKey` = `stack:<session>:<tool>`) |
| F6 | **Two tools stuck together.** The 208 graph (every live session, pulses, edges) renders above the to-do list inside the Inbox: a monitoring view inside a to-do view. | `Page.tsx:411` (`<GraphRegion …>` above the list) |
| F7 | **The hierarchy points away from the owner.** The path and the graph start at the roots and go down; the owner, the actual bottleneck, appears nowhere in the picture. | `source.tsx:37` (`pathText(item)` = root › … › child); 208 §7 |
| F8 | **Screen-only.** No channel (Telegram, Signal, Slack, WhatsApp) reads attention items, and Talk cannot walk them. Away from the desk the Inbox does not exist. | `git grep -l attention crates/telegram/src crates/signal/src crates/slack/src` → nothing |

F1/F2 are the "which agent is this and what is it working on" complaint. F3–F6 are the "something is off" complaint:
the list is not a to-do list you can finish. F8 is the CEO complaint.

## 2. Principles

1. **Start from the owner as the bottleneck.** The screen measures what is stopped on you, and the cost of waiting
   (agents idle × minutes), not what agents are doing.
2. **Who is asking for what, at a glance.** Identity before content: you recognise the asker before reading a word
   (colour, glyph, role), then one line says what it is for, then the ask.
3. **Blockers are not FYIs.** Only things an agent is waiting on are to-dos. Everything else is a digest you skim once.
4. **Reach zero.** The badge counts only lane 1. Answering, deferring or delegating all remove an item; a digest is
   cleared by looking at it.
5. **Predictable order.** The rule fits in one sentence and is printed on the screen. Equal inputs, equal order on every
   client.
6. **Answer where you are.** Every request can be answered on its card without opening the session; the full screen
   (diff, packet, page) is one click away in a side pane, never a navigation.
7. **One model, three renderings.** The same engine view (lane, effort, asker, ask, outcomes) renders as a card, as a
   spoken brief and as a channel message. No surface computes its own idea of "important".
8. **Routine work never reaches you.** Anything double, a desk or a rule could answer is answered there and shows up in
   the digest; voice and screen both offer "let theuth decide".
9. **Never invent, never surprise.** Spoken words come from item fields; destructive or irreversible answers are read
   back before they run; every voice action has an undo window.
10. **For any theuth user.** No assumption about one person's machines, agents or projects; empty states teach.

## 3. Information architecture

```mermaid
flowchart TD
  You(["You — the bottleneck"])
  You --> L1["Stopped on you<br/>an agent is idle until you answer<br/><i>counts on the badge</i>"]
  You --> L2["When you can<br/>yours, nobody idle behind it"]
  You --> L3["Since you looked<br/>digest: finished · shown · double answered · notices"]
  L1 --> E1["Effort card: Vault redesign"]
  L1 --> E2["Effort card: Release v2.44"]
  E1 --> R1["Request: Build fixer wants rm -rf target/"]
  R1 --> W1["waiting behind it: Test runner"]
  E1 --> R2["Request: Migration writer asks a question"]
  L2 --> E3["Effort card: Listing scraper"]
  E3 --> R3["Decision T-412: proxy provider"]
  L3 --> D1["4 finished · 2 shown · double answered 6 · p50 back online"]
  You -.-> B(("Brief me<br/>audio"))
  B -.reads.-> L1
  B -.reads.-> L2
```

### 3.1 Lanes

The lane is a pure function of fields the engine already has (`score.rs:54-97` `base_class`, plus `session_live` and
`blocks`). P1 computes it in the UI; P2 moves it to the engine as `AttentionItem.lane`.

| Lane | Rule | Kinds (today's ids) |
|---|---|---|
| **Stopped on you** | An agent or task is waiting on this answer now | `approval`, `ask`, `secret`, `handoff`, `decision`, `contact_first`, `resume:<session>`, `autoresearch:launch:*`, `home`/`node` with tasks waiting |
| **When you can** | It is yours to act on, but nothing is idle behind it | `review`, `hire`, `blocked` (on you, not left to the agent), `budget` paused/limit, `plugin:*` approvals, `finished` with outcome `failed`/`timed out` ("went wrong") |
| **Since you looked** | Information only | `finished` (clean), `show`, `web_view`, `double`, notices (`resume:boot:*`, `watchdog:*`, `guardrail:*`, budget at 80 %, `plugin-notify:*`), node back online |

A lane-1 item whose agent stops waiting (its session ends, the approval times out) drops to the digest with what
happened ("timed out — denied"), so the owner learns it without it nagging.

### 3.2 Efforts and askers

- **Effort** = the unit the owner thinks in. In order of preference: the task **item** (`crates/tasks/src/types.rs:1135`,
  "the level above tasks") when the request comes from a task checkout; else the **desk** (a hired agent's stream);
  else the **root session** (`AttentionItem.root_session`, `attention.rs:229`). Each effort has a stable colour and
  glyph derived from its id (a hash into a 10-colour palette tuned for both themes), shown identically in the sidebar,
  chat tabs, the Inbox, Activity and the briefing transcript.
- **Asker** = the session that raised the request: role name, harness badge (`claude-acp`, `codex`, theuth), live
  status line (`set_status`), todo progress (3/7) and mission.
- **Waiting behind** = the sessions transitively awaiting the asker (207 D5's `blocks`, extended from a count to names).

### 3.3 Grouping modes

A segmented control on the lane header: **Effort** (default) · **Asker** · **Oldest first** (flat). The order rule for
each is printed as a one-line caption under the control.

### 3.4 Order (the whole rule)

> Lanes top to bottom. Within a lane, efforts with more agents waiting first, then the one waiting longest. Within an
> effort, the request waiting longest first. Ties: oldest request id.

Deadline (an approval that will time out) does not reorder; it adds a red "times out in 2 min" chip. That keeps the
order stable while still warning.

## 4. The visual redesign

### 4.1 The main screen (desktop)

See [inbox-desktop.html](248-attention-inbox-redesign/inbox-desktop.html). Layout, left to right inside the existing
workspace pane:

1. **Header**: "Needs you" · `4 stopped on you · 5 agents waiting · longest 11 min` · **Brief me** (headphones icon)
   · grouping control · search (`/`).
2. **Lane 1 — Stopped on you.** Effort cards, expanded.
3. **Lane 2 — When you can.** Effort cards, requests collapsed to one line each; click to expand.
4. **Lane 3 — Since you looked.** One digest card: counts by kind as chips, an expandable list, **Mark seen**.
5. **Peek pane (right, 360 px)**: the selected request's asker — mission, brief (first 3 lines of the spawn brief or
   task brief), last 3 actions, todo list, who waits behind it, and the full detail screen (today's `ApprovalScreen`,
   `DecisionScreen`, `ReviewScreen`… reused). "Open session" moves to the peek pane footer.

### 4.2 The effort card

```
┌─ ◆ Vault redesign · project vault · 3 agents · you ← theuth ← Vault lead ─────────── stops 2 agents · 11 min ┐
│  ● Build fixer   claude-acp   "Running cargo build after the schema split" · 3/7                            │
│    Wants to delete target/ for a clean rebuild (~6 min). DESTRUCTIVE                                         │
│    Allow → continues; Test runner resumes.   Deny → Build fixer stops and reports.                           │
│    double: allow (L1)   times out in 4 min                       [Allow] [Deny] [Send back…] [Later ▾] [⋯]   │
│    └ waiting behind it: ● Test runner                                                                         │
│  ● Migration writer   theuth   "Writing the v2 export migration" · 5/9                                       │
│    Keep the v1 export endpoint for one release, or remove it now?                                            │
│    [Keep one release]  [Remove now]  [Reply…]                                                                │
└──────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Card anatomy, top to bottom:

| Row | Content | Source today → after |
|---|---|---|
| Effort header | colour bar + glyph, effort name, project, agent count, the chain *you ← desk ← lead* (rooted at you), the reason ("stops 2 agents · 11 min") | `path`, `root_session`, `project`, `blocks`, `waiting_since_ms` exist; effort id/name new (P2) |
| Asker row | dot in effort colour, **role name** (semibold, `--foreground`), harness badge, live status line in quotes, todo progress | role new (P2; P1 falls back to session title); status/todo exist in the sidebar's session list |
| The ask | one plain sentence; risk word (DESTRUCTIVE / PUBLIC / SPENDS) as a coloured tag | approvals: 239 explanation line; asks: the question; decisions: packet title; P2 adds `ask_line` for every kind |
| Outcomes | "Allow → …  Deny → …" one line each | new `outcomes` field (P2); P1 shows nothing rather than guessing |
| Assist | double's guess with its ladder level; deadline chip | `double` predictions (126 §10), `deadline_ms`/`expires_ms` exist |
| Actions | primary actions inline, then *Send back…* (reply to the agent), *Later ▾* (1 h · tonight · tomorrow · next briefing), *⋯* (open, copy link, let theuth decide, dismiss) | `actions.tsx`, `queries.ts` reused |
| Waiting behind | the agents idle behind this request, in effort colour | `blocks` count exists; names new (P2) |

Several approvals of the same tool from one effort fold into one row "3 × `cargo build` in vault/" with Allow all /
review each — 239's same-tool group, now placed inside its effort instead of as a separate stack.

### 4.3 Actions and keyboard

| Action | Key | Notes |
|---|---|---|
| Primary answer (Allow / option 1 / Approve / Hire) | `A` or `1` | options `1`–`4` for asks and decisions |
| Deny / Decline | `D` | |
| Send back with a note | `R` | opens a one-line reply; the note becomes a user turn on the asker's session |
| Later | `L` | presets; "next briefing" puts it at the top of the next audio briefing |
| Let theuth decide | `T` | hands the item to the `theuth` desk (escalation in reverse); not offered for always-ask / human-only |
| Open in peek | `Space` / `Enter` | |
| Next / previous | `J` / `K` | moves across efforts |
| Focus mode | `F` | one request full-width, the next pre-loaded; for clearing a backlog fast |

Bulk select (207 R7) stays, scoped to a lane.

### 4.4 Phone

See [inbox-phone.html](248-attention-inbox-redesign/inbox-phone.html). One column; lanes become a three-segment control
with counts (`4 · 3 · 12`); effort cards are full width; the asker row wraps to two lines; actions are a bottom row of
two primary buttons plus a `⋯` sheet. Swipe right = primary, swipe left = Later (destructive swipes keep their
confirmation, as today `swipe.ts`). A large **Brief me** button sits under the header; it starts call mode (§5.4).
Tapping a request opens a sheet with the peek content.

### 4.5 The agent hierarchy

The tree is drawn *from the owner outward*, and only where it explains a request:

- In the effort header: `you ← theuth ← Vault lead` (who would answer it if you did not).
- Under each request: *waiting behind it* — the agents idle until you answer.
- In the peek pane: the effort's tree, collapsed to the path that leads to the request, with running siblings folded
  into "3 others running fine".

The full live graph (208) moves to **Activity** (`/activity`, reusing `graph/Window.tsx` and the pop-out). Nothing in
the Inbox pulses.

### 4.6 Empty and first-run states

- Zero in lane 1: "Nothing is stopped on you." plus the digest. The badge disappears.
- First run: three sentences on what lands here and a link to Settings › Double ("teach theuth what it may answer").

## 5. Audio mode — "Brief me"

### 5.1 Shape

```mermaid
stateDiagram-v2
  [*] --> Overview: "brief me" / button / call
  Overview --> Item: "go" or silence 2 s
  Overview --> Item: "start with <effort>"
  Item --> Listen: brief ends or barge-in
  Listen --> Classify
  Classify --> Act: sure and reversible
  Classify --> ReadBack: unsure, destructive or irreversible
  ReadBack --> Act: "yes"
  ReadBack --> Listen: "no"
  Classify --> Forward: talk to it / action + note
  Classify --> Item: more / repeat
  Classify --> Next: skip / later
  Classify --> Paused: stop
  Act --> Confirm: earcon + 2 words, 5 s undo
  Forward --> Confirm
  Confirm --> Next
  Next --> Item: items left
  Next --> Recap: none left
  Paused --> Item: "resume" within 30 min
  Recap --> [*]
```

1. **Overview (≤ 30 s, hard ceiling).** Counts, then one line per lane-1 effort, then the count of lane 2. Example
   (71 words, ~27 s at 2.6 words/s):

   > "Four things have agents stopped on you; three more can wait. Vault redesign: Build fixer wants to delete the target
   > folder for a clean build, and Test runner is waiting on it; Migration writer has a question. Release 2.44: Release
   > captain wants to push the tag to bd. One secret, for Channel setup, needs your screen. Start with Build fixer?"

2. **Per-item brief (≤ 30 s ceiling, target ≤ 12 s).** Template order = the card order: *who, working on what, wants
   what, what each answer does, double's guess, the question.*

   > "Build fixer, on Vault redesign, wants to run rm -rf target for a clean rebuild — about six minutes. Allow, and it
   > continues and Test runner resumes. Deny, and it stops. Your double says allow. Allow or deny?"

3. **Answer → action → confirmation.** An earcon (two distinct tones: done / declined) plus at most three words
   ("Allowed." "Sent to Build fixer." "Later, tomorrow."). It only speaks at length when something failed.

4. **Recap** at the end, spoken and written to the digest: "Four allowed, one sent to Build fixer, two for later. One
   needs your screen."

Lane 2 is walked after lane 1 only if the owner says "keep going" at the lane boundary ("That's everything stopped on
you. Three more can wait — keep going?").

### 5.2 Answering by voice

Speech → text uses the existing Talk path (voice crate STT; Apple speech on-device, 247). The transcript is classified
by the **decision model** (`crates/decision`, the `decide_many` engine; ~0.1 s, no API tokens) against labels the item
offers plus a fixed set:

| Label set | Labels |
|---|---|
| Item labels (from `outcomes`) | approval: *allow · deny*; ask/decision: each option's text; review: *approve · send back*; hire: *hire · decline*; budget: *lift limit · keep paused* |
| Fixed | *tell me more · repeat · skip · later (with a time) · talk to the agent · answer plus a note · let theuth decide · undo · go back · stop* |

Rules:

- **Answer plus a note** ("allow, but tell it to use the release profile"): the action runs and the transcript goes to
  the asker as a user turn: `[briefing reply] allow — tell it to use the release profile`. The decision model only has
  to pick the label; it never splits sentences.
- **Talk to the agent**: the transcript becomes an LLM turn on the asking session; the briefing moves on; the agent's
  reply comes back as a new item (D10). "Stay with this one" keeps a back-and-forth inside the briefing.
- **Tell me more**: reads the long form (the 239 explanation, the packet's summary, the last assistant sentence), still
  template-filled, ≤ 30 s.
- **Later**: "later" = next briefing; "later today", "tomorrow" map to the snooze presets.
- **Confidence**: below the per-label threshold (calibrated on the first 50 labelled answers, as the `decide` skill
  prescribes) → read back; two misses in a row → "I'll leave that one on your screen" and move on.
- **Training**: every classified answer is logged with `capture` so `decide_label` can learn from corrections ("no, I
  said deny" is itself a label).

### 5.3 Confirm-before-acting

| Answer | Behaviour |
|---|---|
| Reversible, confident (allow a `mutating` call, answer an ask, later, skip, approve a review) | Act at once; "undo" within 5 s reverts (deny-after-allow is not a revert for a tool that already ran — such calls are classed irreversible below) |
| **Destructive** (`risk: destructive`), **irreversible** (`share_publish`, external send, push to a shared branch, spend, delete), **budget lifts**, or **low confidence** | Read back: "Delete the target folder — allow, right?" Act only on an explicit yes |
| **Never by voice**: secrets (values must be typed), hand-offs (need the desktop), MFA/always-ask/human-only (219), "always allow" | Skipped with "needs your screen"; stays in lane 1; counted in the recap |
| Send back / talk to agent | No read-back; the transcript is shown in the transcript panel and can be edited within the undo window on screen |

These mirror the screen rules: double never goes above L1 for destructive (126 §0.4); always-ask stays human (219).

### 5.4 Where it runs

| Surface | How it starts | Audio path | Notes |
|---|---|---|---|
| **iPhone call mode** (the target use: walking, AirPods) | **Brief me** on the phone Inbox, or the CallKit "theuth" call | `ios-call.ts` + `crates/tauri-plugin-call` (`native.rs:72-126` `start_outgoing`, `speech_*`), 16 kHz capture, Talk with `Sink::Client` | Walking-meeting use. CallKit's audio session gives voice processing (echo cancellation), so barge-in is viable; AirPods buttons map to pause/next |
| **Desktop Talk** | **Brief me** in the Inbox, the voice key, or saying "brief me" in any talk | `lib/talk.ts`, `lib/speech.ts`, `crates/talk` (`StartTalk`, `lib.rs:207`) | When Talk reports `Degraded { mic_no_aec }` barge-in is off and the briefing uses push-to-talk (hold the voice key) — see §5.7 |
| **Channel voice notes** (Telegram first, then WhatsApp/Signal) | Send "brief me" (text or voice) | channel bot → voice note out, voice note in | Asynchronous: one voice note ≤ 30 s plus a numbered text list; the owner replies "one allow, two deny, three tell it to use release" — the classifier runs per numbered clause; read-backs arrive as buttons |
| **Phone call (Telnyx, 195)** — later | Optional: theuth calls you when lane 1 has waited > N min | `telephony` crate | D6; off by default |

### 5.5 How the script is generated and kept honest

```mermaid
flowchart LR
  I["Attention view item<br/>(lane, effort, asker, ask_line, outcomes, double, waiting_behind)"] --> T["Template fill<br/>deterministic, per kind"]
  T --> P{"polish on?"}
  P -- no --> S["Script + refs"]
  P -- yes --> M["Title-role model<br/>≤ 120 tokens, 2 s"]
  M --> V{"Validator: every name, number,<br/>path and verb-object in the item?"}
  V -- pass --> S
  V -- fail --> S2["Template script<br/>(logged as rejected)"]
  S2 --> S
  S --> SP["markdown::spoken → TTS"]
  S --> TR["Transcript panel: each sentence<br/>links to its item and field"]
```

- **Inputs are only item fields.** No session history, no memory, no web. The 239 explanation (already produced by the
  title model when the approval arrives, `ModelRole::Title`, 6 s, 180 tokens) is an input *field*, generated and shown
  on screen before it is ever spoken.
- **Template first.** One template per kind; slots are fields. The template is the shipping path and always available
  (no network, no tokens).
- **Optional polish** (D8): one title-role call per item, prefetched while the previous item plays, ≤ 120 output tokens,
  2 s timeout, temperature 0. The prompt gives the fields and the template output and asks for a smoother sentence. The
  output must pass the **validator**: every proper noun, number, path, tool name and option label in the output must
  appear in the input fields (normalised), and every option the template names must still be named. Fail → template.
  *As built (P3):* `briefing.polish: true` sends one `SideCall` (title role, `CallKind::Polish`, 2 s) per item when it
  is spoken — not prefetched — on the asking session, so it needs that session live and native; otherwise, or on
  timeout, the template is spoken and the log row says `rejected:error:…` / `rejected:timeout`. The side call has no
  token or temperature knobs; the prompt asks for one or two sentences and the validator enforces the word budget.
  Off by default (D8) until the rejection rate is measured < 5 %.
- **Budget**: words, not seconds — overview ≤ 75 words, item ≤ 75 words (target ≤ 30). Over budget → drop slots in a
  fixed order (double's guess, then the waiting-behind clause), never the ask or the outcomes.
- **Traceability**: each sentence carries `refs: [item_id.field]`; the on-screen transcript underlines each sentence and
  hovering shows the field it came from. A briefing log row stores script, refs, model (if any), validator verdict.
- **Redaction**: secret placeholders and registered secret values are never spoken (`tools::secrets::redact`, as 239
  does for explanations); paths are shortened to the last two segments; command lines longer than six tokens are
  described, not read.

### 5.6 Interruption and resume

- **Barge-in**: speaking during a brief stops TTS (Talk's existing barge-in) and goes straight to Listen.
- **Stop / pause**: "stop" (or hanging up the call, or the AirPods button) pauses; the briefing cursor (queue snapshot,
  position, answered ids) is kept engine-side for 30 minutes. "Brief me" within that window resumes: "Picking up —
  two left."
- **The queue is live**: an item answered on another surface is dropped silently (counted in the recap as "1 answered
  on screen"); a new lane-1 item is inserted after the current item and announced "New: …".
- **Undo**: "undo" within 5 s, or the Undo button on the transcript panel, reverts the last reversible action.
- **Failure**: an action RPC that fails is said once ("That didn't go through — it's still on your screen") and the item
  stays.

### 5.7 Prerequisite: Talk must not hear itself

Today Talk on the client sink can pick up its own voice (knowledge `facts/theuth-talk-self-echo-and-sentence-tail-bugs-2026-12-06`;
the speech policy treated audio as played at publish, not at playback). A briefing that hears itself would *act* on its
own words. Rules: (1) barge-in only where the platform gives echo cancellation (CallKit, macOS voice processing) and the
client reports playback position; (2) otherwise push-to-talk; (3) the classifier ignores any transcript whose text
overlaps the last spoken sentence by > 60 % (a cheap self-echo guard).

## 6. Data model and engine changes

### 6.1 New fields on `AttentionItem` (all additive, optional on the wire)

| Field | Type | Filled by |
|---|---|---|
| `lane` | `stopped \| when_you_can \| digest` | `score.rs` `base_class` + `session_live` + `blocks` (replaces `score` for ordering) |
| `effort` | `{ id, name, kind: item\|desk\|root, project, hue }` | lineage: task item → desk → root session |
| `asker` | `{ session, role, harness, mission, status, todo: [done,total] }` | role/mission new (§6.2); status and todo from the session row |
| `ask_line` | `String` (≤ 140 chars) | approvals: 239 explanation; asks: question text; decisions: packet title; reviews: task title + "ready for review"; others: today's `title` |
| `outcomes` | `[{ action, label, consequence }]` | per kind; approvals: "continues; N resume" / "stops and reports"; asks/decisions: options; the asking agent may supply consequences (§6.2) |
| `waiting_behind` | `[{ session, role }]` | 207 D5 walk, names instead of a count |
| `order` | in `AttentionChanged` already (207 D10) | now computed by the §3.4 rule |

Deprecated (kept one release for old clients, then removed): `score`, `reasons` (replaced by a one-line `why_here`
string, e.g. "stops 2 agents · 11 min"), `rank`.

### 6.2 Identity at the source

- **Role names**: `spawn_subagent` gains an optional `role` (≤ 3 words). Absent → the title model names it from the
  brief at spawn (one side call, the same budget as session titles). Desks use their roster title; root chats their
  session title; external harness children inherit the spawn's role.
- **Mission**: the first sentence of the spawn brief, or the task title for task checkouts, or the desk's charter
  first line; fixed for the session's life (so the owner learns it once).
- **Consequences**: `ask_user` and `escalate()` gain an optional `if_yes` / `if_no` (escalate already has `if_wrong`);
  approvals get consequences from the 239 explanation call by extending its schema with `on_allow` / `on_deny`
  (same call, +40 tokens).

### 6.3 New: the briefing engine

A plugin crate `crates/briefing` (00 §1: one owner per concern), with:

- `briefing_start { surface }` → briefing id; `briefing_next`, `briefing_answer { transcript }`, `briefing_undo`,
  `briefing_stop`, `briefing_state` RPCs; `BriefingEvent` on the bus (script, refs, action taken, recap).
- A Talk **responder mode**: `StartTalk { …, responder: Briefing(id) }` — Talk keeps owning audio, barge-in, the ledger
  and TTS; the briefing replaces the LLM turn as the thing that produces the next utterance. No second audio stack
  (the same rule 195 §0.1 applied to calls).
- Actions go through the existing paths only: approval actor `Resolve`, `agent::answer_ask`, `decide`, `task_move`
  review verdicts, hire, snooze/dismiss (207 §5). The briefing has no privileges the screen does not have.
- Store: `briefings` table (id, surface, started/ended, items, answers, script rows with refs and validator verdicts) in
  the roster sqlite.
- Channel adapters (Telegram first) call the same RPCs and render a voice note + numbered list.

```mermaid
flowchart LR
  subgraph Engine
    R["roster: attention derive<br/>+ lane, effort, asker, outcomes"] --> V["attention view<br/>(AttentionChanged + order)"]
    V --> B["briefing crate<br/>queue · script · classify · act"]
    B --> D["decision model<br/>(labels)"]
    B --> TM["title model<br/>(optional polish)"]
    B --> ACT["existing action paths<br/>approval · ask · decide · task_move · hire"]
    T["talk crate<br/>(responder: Briefing)"] <--> B
  end
  V --> UI["Desktop / iPad / phone Inbox"]
  T <--> DT["Desktop Talk"]
  T <--> IC["iPhone call mode (CallKit)"]
  B <--> CH["Telegram / WhatsApp / Signal<br/>voice notes"]
```

## 7. Reuse, replace, delete

| Today | Fate | Why |
|---|---|---|
| Attention sources and `derive` (`attention.rs`), dismiss/snooze (207 §5), `AttentionChanged` diffs | **Reuse** | Correct and tested; the redesign is a view over them |
| Detail screens (`ApprovalScreen`, `AskScreen`, `DecisionScreen`, `ReviewScreen`, `ShowScreen`, `PacketBoard`…) | **Reuse** in the peek pane | Full detail stays one click away |
| `actions.tsx`, `queries.ts`, `swipe.ts`, `BulkBar.tsx` | **Reuse** | Same RPCs |
| 239 explanation + same-tool groups | **Reuse**, placed inside effort cards; explanation becomes `ask_line` | Already the plain-words "why" |
| Double chip and predictions (126) | **Reuse**; "double answered" items move to the digest | |
| `score.rs` weights and `order`; `rank` | **Replace** by lane + §3.4 order; keep `base_class` | Hidden score is F3 |
| `source.tsx` `Source` header | **Replace** by the effort header + asker row | F1 |
| `Card.tsx` frame (kind chip first), `StackCard`, `model.ts` `stackEntries` | **Replace** by `EffortCard` / `RequestRow` | F5 |
| `Toolbar.tsx` sorts and kind chips | **Replace** by the grouping control + search; kind filter moves into search (`kind:approval`) | One rule, printed |
| `graph/**` inside the Inbox (`Page.tsx:411` `GraphRegion`) | **Move** to `/activity` (reusing `graph/Window.tsx`, pop-out) | F6 |
| `useContextLine` per-card `load_session` fetch | **Delete** after P2 (mission + status + 239 line replace it) | N queries per screen |
| Status bar "needs you" count (`StatusBar.tsx:211`) | **Change** to lane-1 count | Reach zero |
| `attention.weights` config | **Deprecate** one release, then delete | |

## 8. Migration

- Wire: all new fields additive and optional (the rpc-core compatibility classifier accepts added optional output
  fields; no new `AttentionKind`, no new enum output variants — 207 D1's lesson). Companions and old desktops keep
  reading `score`/`order`.
- `order` keeps its meaning ("engine order") but is computed by the new rule from P2; old clients therefore get the new
  order for free.
- Snoozes, dismissals and `attention_state` rows carry over unchanged.
- Settings: `attention.view.grouping` (effort | asker | flat), `attention.badge` (lane1 | lane1+2), `briefing.*`
  (polish on/off, words budget, surfaces, read-back threshold).
- The graph's prefs (`graph/prefs.ts`) move with it to Activity.

## 9. Build plan (smallest useful first)

```mermaid
gantt
  dateFormat X
  axisFormat %s
  section Screen
  P1 Lanes, effort cards, graph out (UI only) :p1, 0, 3
  P2 Identity in the engine (role, mission, outcomes, lane, order) :p2, after p1, 4
  section Voice
  P3 Briefing on desktop Talk :p3, after p2, 4
  P4 iPhone call mode + Telegram voice notes :p4, after p3, 4
  section Later
  P5 Chain of command + proactive briefing :p5, after p4, 3
```

| Phase | Scope | Acceptance |
|---|---|---|
| **P1 — the screen, UI only** | Lanes computed client-side from `base_class`-equivalent kind/id rules + `session_live` + `blocks`; effort cards grouped by `root_session` (or task); asker row from session title / desk name / harness + sidebar status line; digest card; badge = lane 1; grouping control; order rule caption; graph moved to `/activity`; phone layout | With a fixture of 20 items of every kind: lane 1 shows exactly the waiting kinds; badge equals lane-1 count; same input → same order on desktop and phone; no `GraphRegion` in `/attention`; `Mark seen` empties the digest; a11y: every action reachable by keyboard; light and dark match the mocks |
| **P2 — identity in the engine** | `lane`, `effort`, `asker`, `ask_line`, `outcomes`, `waiting_behind`, `why_here`; `spawn_subagent role`; mission capture; 239 schema `on_allow/on_deny`; `ask_user`/`escalate` `if_yes/if_no`; §3.4 order in the engine; `useContextLine` removed | Every lane-1 item has a non-empty role, mission and ask line; approvals show both outcomes; `cargo test -p roster` order tests rewritten to the new rule; wire snapshot passes as additive; no extra RPC per card |
| **P3 — briefing on desktop** | `crates/briefing`, Talk responder mode, templates per kind, validator, decision-model labels, read-back rules, undo, recap, transcript panel, push-to-talk fallback | Fixture briefing: overview ≤ 75 words; every item ≤ 75 words; validator rejects an injected invented name; destructive allow requires "yes"; a secret item is skipped with "needs your screen"; "undo" within 5 s reverts; self-echo guard drops a replayed brief; recap counts match actions |
| **P4 — phone and channels** | iPhone call mode entry (Brief me on phone, CallKit), AirPods controls; Telegram voice-note briefing with numbered replies; WhatsApp/Signal adapters | On an iPhone with AirPods a full briefing of 5 items runs hands-free; a Telegram reply "one allow two later" performs both; read-backs arrive as buttons |
| **P5 — chain of command, proactive** | Desks and double answer first ("let theuth decide" by default for classes at L2+); optional scheduled briefing; optional outbound call when lane 1 waits > N min | Measured: lane-1 arrivals per day drop; no human-only item is answered by a desk |

## 10. Risks

- **Self-echo** (§5.7) — the briefing must not ship barge-in on a client without echo cancellation.
- **Wrong action by voice** — mitigated by item-scoped labels (an approval can only be allowed or denied), read-back
  for anything destructive, undo, and logging for correction.
- **Identity quality** — a generated role name can be bad; the mission line is fixed at spawn and never regenerated, so
  the owner learns it once; an agent can be renamed from the peek pane.
- **Grouping hides urgency** — an urgent request inside a quiet effort: the order rule ranks efforts by their most
  waited-on request, and deadline chips are shown on the effort header too.

## 11. Open decisions for the owner

| # | Decision | Options | Recommendation |
|---|---|---|---|
| D1 | **The graph** | (a) move to its own *Activity* view · (b) keep in the Inbox, collapsed · (c) delete it | **(a)** — the Inbox becomes a to-do list; the graph keeps its pop-out users |
| D2 | **Default grouping** | (a) by effort · (b) by asker · (c) flat, oldest first | **(a)** — matches "what are they working on"; asker and flat stay one click away |
| D3 | **What the badge counts** | (a) lane 1 only · (b) lanes 1 + 2 · (c) a dot, no number | **(a)** — the only way to reach zero honestly |
| D4 | **Where FYIs go** | (a) a digest lane in the Inbox · (b) out of the Inbox entirely (sidebar unread dots) · (c) stay as items | **(a)** — one place to look, but never a to-do |
| D5 | **Order within a lane** | (a) agents waiting, then longest wait · (b) strictly oldest first · (c) keep today's score | **(a)** — puts the most expensive wait first and is still one sentence |
| D6 | **How a briefing starts** | (a) on demand only (button, "brief me", call) · (b) also a scheduled routine (e.g. 9:00) · (c) also proactive: theuth calls when lane 1 waits > N min | **(a)** for P3–P4; (b) as a routine the owner can add in P5; (c) off by default |
| D7 | **First audio surface** | (a) iPhone call mode · (b) desktop Talk · (c) Telegram voice notes | **(b) then (a)** — desktop is where the briefing can be tested against the screen and push-to-talk works without the echo fix; the call mode follows immediately in P4 (the CEO walking case) |
| D8 | **Script generation** | (a) templates only · (b) templates + small-model polish behind a validator · (c) free LLM script | **(b)**, with polish off until the validator's rejection rate is measured < 5 % |
| D9 | **Voice confirmation** | (a) read back only destructive / irreversible / unsure · (b) read back everything · (c) never, undo only | **(a)** — matches the screen's rules; everything else has 5 s undo |
| D10 | **Agent replies after "talk to it"** | (a) come back as a new item later · (b) stay in a back-and-forth now · (c) (a) by default, (b) on "stay with this one" | **(c)** |
| D11 | **Role names** | (a) required `role` on every spawn · (b) optional, title-model fallback · (c) always generated | **(b)** — no friction for agents, always a name for the owner |
| D12 | **Overview first?** | (a) ≤ 30 s overview, then items · (b) straight into items | **(a)** — the CEO question is "what's waiting", then "deal with it"; "skip the overview" is a setting |
| D13 | **Chain of command (desks answer before you)** | (a) P5 as designed · (b) now, in P2 · (c) never | **(a)** — first make the owner's own view good; then shrink lane 1 |
