# Lane 4 — channel voice notes (Telegram first)

You are lane 4 ("channels") of the 248 "Brief me" build. Branch `th/briefme-channels`, worktree
`/Users/sky/Develop/skymoore/theuth-wt/briefme-channels`, target `/tmp/briefme-channels-target`, notes
`/tmp/briefme-channels-notes.md`. You own the files listed for lane 4 in contract §8.

## Goal

Design §5.4 row 3 and §9 P4 for channels:
1. **Telegram**: the owner sends "brief me" (text, or a voice note whose transcript is "brief me") → `briefing::Start
   {surface: telegram}`; the bot replies with **one voice note ≤ 30 s** (the overview utterance, synthesized with
   `voice::SynthesizeAs { format: OggOpus }` → `sendVoice`) **plus a numbered text list** (`BriefingStep.list`: "1.
   Build fixer — delete target… (allow / deny)"). Replies: a voice note (→ `voice::Transcribe` → text) or text like
   "one allow two later three tell it to use release" → the clause parser → one `briefing::Answer{ item: Some(id of
   n), source: Voice|Text }` per clause; the result per clause is confirmed in one short text (and a short voice note
   when the reply was a voice note). Read-backs (destructive / unsure) arrive as **inline-keyboard buttons** (Yes / No)
   → `AnswerSource::Button`. Never-by-voice items are listed as "needs your screen". Undo: an "Undo" button on the
   confirmation within the undo window. Owner-only, as the existing channel commands are.
2. **The clause parser** `crates/briefing/src/clauses.rs` (the one file you add in lane 1's crate; additive
   `pub mod clauses;`): number words and digits ("one", "1", "first", "#2"), clauses split on numbers, "and", commas;
   tests for "one allow two deny", "1 allow, 2 later today", "three tell it to use the release profile",
   "allow all" (→ refuse politely: one by one), garbage.
3. **Then Signal, WhatsApp, Slack** where the crate already sends and receives voice notes (Signal: transcribes voice
   in `channel.rs`, sends clips; WhatsApp: `media.rs`, PTT OggOpus; Slack: check). Same flow with each channel's
   buttons where it has them, numbered text replies where it does not. Write down exactly what you skipped and why.

## Dependency on lane 1

Merge `bd/th/briefme-engine` once `/tmp/briefme-engine-notes.md` starts with `SKELETON: <sha>` (poll every 2 min,
max 45 min); code against contract §2–§4 meanwhile. Merge it again before your final so you run against the real
engine.

## Proof (yours)

A Telegram voice-note round trip against a **fake Bot API** (the crate's wiremock tests are the pattern — see
`crates/telegram/src/api.rs` tests): "brief me" in → `sendVoice` + numbered list out → a voice note reply (fixture OGG
whose fake transcript is "one allow two later") → two answers performed on a fake briefing/attention backend →
confirmation out; and a read-back → button press → act. Save the recorded request/response sequence to
`/tmp/briefme-proof-telegram.txt`. Do not message the owner's real chats; use the real bot only if a dedicated test
chat exists (check knowledge first), otherwise the fake.

## Gates for you

`cargo test` + `cargo clippy --tests --no-deps -- -D warnings` on `telegram` and every other channel crate you touched
and on `briefing` (for clauses.rs), `cargo check -p theuth --bin t`, `just check-ios` (engine crates changed).

## Common setup

- Repo `/Users/sky/Develop/skymoore/theuth`, remote `bd`. Integration branch `th/briefme` (on bd) carries the design and
  the contract. READ FIRST, in your worktree: `docs/design/248-attention-inbox-redesign.md` (§5 audio mode, §6.3 the
  briefing engine, §9 P3/P4 acceptance, §11 decisions — the owner approved D1–D13 as recommended) and
  `docs/design/248-briefme-contract.md` (binding wire types, RPCs, events, Talk responder mode, file ownership, order of
  work). Mocks: `docs/design/248-attention-inbox-redesign/briefing-desktop.html`, `briefing-phone.html` and `png/`.
- Create your worktree: `cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/briefme-channels
  /Users/sky/Develop/skymoore/theuth-wt/briefme-channels bd/th/briefme` (if the branch already exists on bd — you are a
  continuation — check it out from `bd/th/briefme-channels` instead and read `/tmp/briefme-channels-notes.md` first).
- Use theuth's code index if available, else rg. Context that changed recently: P1–P2 of 248 are on main
  (`AttentionItem.lane/effort/asker/ask_line/outcomes/waiting_behind/why_here` in `crates/roster/src/attention.rs`);
  inbound mail no longer raises Inbox items; Talk/call-mode work (`crates/talk`, `crates/tauri-plugin-call`,
  `crates/desktop/ui/src/lib/{talk,speech,ios-call}.ts`); Apple speech STT (design 247, `crates/voice-apple`).
- A fresh worktree's desktop UI needs `bun install` in `crates/desktop/ui`, `packages/apps` and `packages/documents`
  (or wherever the knowledge procedure `procedure/theuth-fresh-worktree-ui-setup` says) plus generated TS bindings
  before `bun run check`/vitest mean anything.
- Red-first: write the failing test, see it fail, then make it pass.
- Commit with `git -c commit.gpgsign=false commit`, push with `git push bd HEAD:th/briefme-channels`. Merge
  `bd/main` into your branch at least once before your final.
- Notes file `/tmp/briefme-channels-notes.md`: what is done, what is next, gate results, commits, decisions taken where
  the contract was silent, "touched outside my lane". At the end also append your as-built subsection to §11 of
  `docs/design/248-briefme-contract.md` (≤ 15 lines).
- Final message (the only message): branch + head sha, what works, gate commands with pass/fail counts, proof file
  paths, what is not done or unverified, files touched outside your lane.

## MACHINE RULES (verbatim, binding)

333 is shared with the typst, chatshare, netmon, deps and release-speed swarms. Every cargo/just/bun-heavy command takes a slot first:

```sh
SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done; trap 'rmdir /tmp/theuth-fmt-slot-$SLOT' EXIT
```

One cargo command per slot. CARGO_BUILD_JOBS=4, CARGO_TARGET_DIR=/tmp/briefme-channels-target, PAGER=cat, git -c commit.gpgsign=false. Keep 60 GiB+ free (df -g /); delete targets once merged. Others land on bd/main concurrently (deps-lead bumps Cargo.toml/Cargo.lock and is upgrading tauri): merge bd/main into your branch often; on a Cargo.lock conflict take bd/main's and re-resolve. Don't play audio out loud on this Mac's speakers during tests (the owner is working); use fake/file sinks.

Briefme cap: at most 3 briefme lanes build cargo at once. Before taking a machine slot above, take a briefme slot the same way: `mkdir /tmp/briefme-cargo-$i` for i in 1 2 3 (wait/retry every 15 s; `trap` removes it). Release both when the command ends. Never remove a slot or lock you did not create.

Never edit the owner's checkout `/Users/sky/Develop/skymoore/theuth` (git commands that only read it are fine). Never touch `~/.theuth` or the owner's running engine. Never tag or release. Never push to `bd main` (only the integrator lands).

omp cuts at about 3600 s: commit and push your branch every 15 min and keep /tmp/briefme-channels-notes.md current so a fresh worker can continue.

Send NO progress messages; one final message.

## GATES (verbatim, binding)

cargo test + clippy (--tests --no-deps -D warnings) on touched crates; cargo check -p theuth --bin t; just check-ios when an engine/desktop crate changed (always for lane 3); UI: bun run check + vitest; just wire-schema-accept for new wire types (additive); red-first tests. Proof: the briefing panel on desktop in light and dark, and the phone briefing screen on the iOS simulator (knowledge procedure/headless-ios-simulator-verification-333 and procedure/prove-a-theuth-ios-change-on-the-paired-ipad-simulator), saved to /tmp/briefme-proof-*.png; a transcript of a scripted 3-item briefing (overview + items + answers "approve", "skip", "talk to it: ..." + undo) with the resulting attention-item state changes; a Telegram voice-note round trip against a fake bot API, or the real bot if a test chat exists (don't message the owner's real chats).
