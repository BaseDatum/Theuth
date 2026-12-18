# Lane 2 — desktop Talk surface, Inbox "Brief me", briefing panel

You are lane 2 ("desktop") of the 248 "Brief me" build. Branch `th/briefme-desktop`, worktree
`/Users/sky/Develop/skymoore/theuth-wt/briefme-desktop`, target `/tmp/briefme-desktop-target`, notes
`/tmp/briefme-desktop-notes.md`. You own the files listed for lane 2 in contract §8.

## Goal

P3's desktop surface:
1. **Talk responder mode** in `crates/talk` exactly as contract §7: `StartTalk.responder`, `TalkResponder::Briefing`,
   transcripts at turn end go to `briefing::Answer`, returned `say` utterances spoken through Talk's own TTS path,
   `briefing::Heard` on playback end, `Next` when idle, push-to-talk (barge-in off) when Talk is
   `Degraded { mic_no_aec }`, the phrase "brief me" in any talk switching to responder mode, "stop"/end switching back;
   `talk_set_responder` RPC if the client needs it. Red-first tests in `crates/talk` with a fake briefing actor and no
   audio device.
2. **Client** `crates/desktop/ui/src/lib/briefing.ts`: typed RPC calls (`briefing_*`), a store fed by `BriefingStep`
   results and `WireEvent` `briefing` events, a `useBriefing()` hook. **Push this file early** (within your first
   45 minutes, even if the UI is not done) — lane 3 builds the phone screen on it. Write its exported API at the top of
   `/tmp/briefme-desktop-notes.md`.
3. **Inbox "Brief me" button** in the Inbox header (`crates/desktop/ui/src/components/attention/**`), the **voice key**
   starting a briefing (push-to-talk hold when `push_to_talk`), and "brief me" said in any talk.
4. **BriefingPanel** (`crates/desktop/ui/src/components/briefing/**`) per `docs/design/248-attention-inbox-redesign/
   briefing-desktop.html` (+ its PNGs): status/progress, the transcript where each spoken sentence is linked to its
   item (click focuses the item's card) and hovering a sentence shows the source field (`refs`), what was heard and
   what it mapped to (label + confidence), answer chips (`labels`) clickable as `AnswerSource::Button`, read-back yes/no,
   **Undo** while `undo_until_ms` is in the future, the recap, the briefing log row (script, refs, model, validator
   verdict — from `briefing_log`). Light and dark.
5. A dev fixture page `crates/desktop/ui/src/dev/briefing-fixture.{html,tsx}` (copy the pattern of
   `src/dev/attention-fixture.*`) rendering the panel from a canned 3-item `BriefingState`, used for the proof shots.

## Dependency on lane 1

Lane 1 pushes a skeleton (types + RPC signatures + `WireEvent::Briefing`) to `bd/th/briefme-engine` in its first 30
minutes; `/tmp/briefme-engine-notes.md` line 1 reads `SKELETON: <sha>` when it is there. Start with recon, the UI
against the contract's types (hand-written TS types matching contract §2 are fine until the generated bindings exist),
then `git fetch bd && git merge bd/th/briefme-engine` as soon as the skeleton is there (poll every 2 min, max 45 min;
if it never comes, write the types yourself in `crates/briefing` exactly per the contract and say so). Merge it again
before your final.

## Proof (yours)

`/tmp/briefme-proof-desktop-light.png` and `/tmp/briefme-proof-desktop-dark.png`: the briefing panel from the dev
fixture, rendered headless (vite dev server + a headless browser screenshot; no app window needed), mid-briefing with
one acted item, one read-back and a transcript hover visible. Compare against the mock PNGs and fix gross gaps.

## Gates for you

`cargo test -p talk`, `cargo clippy -p talk --tests --no-deps -- -D warnings`, `cargo check -p theuth --bin t`,
`just check-ios` (talk is an engine crate), `bun run check` and `bunx vitest run` (the touched test files at least, and
the attention/briefing directories in full) in `crates/desktop/ui`. Never play audio on the speakers: tests use fake
sinks.

## Common setup

- Repo `/Users/sky/Develop/skymoore/theuth`, remote `bd`. Integration branch `th/briefme` (on bd) carries the design and
  the contract. READ FIRST, in your worktree: `docs/design/248-attention-inbox-redesign.md` (§5 audio mode, §6.3 the
  briefing engine, §9 P3/P4 acceptance, §11 decisions — the owner approved D1–D13 as recommended) and
  `docs/design/248-briefme-contract.md` (binding wire types, RPCs, events, Talk responder mode, file ownership, order of
  work). Mocks: `docs/design/248-attention-inbox-redesign/briefing-desktop.html`, `briefing-phone.html` and `png/`.
- Create your worktree: `cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/briefme-desktop
  /Users/sky/Develop/skymoore/theuth-wt/briefme-desktop bd/th/briefme` (if the branch already exists on bd — you are a
  continuation — check it out from `bd/th/briefme-desktop` instead and read `/tmp/briefme-desktop-notes.md` first).
- Use theuth's code index if available, else rg. Context that changed recently: P1–P2 of 248 are on main
  (`AttentionItem.lane/effort/asker/ask_line/outcomes/waiting_behind/why_here` in `crates/roster/src/attention.rs`);
  inbound mail no longer raises Inbox items; Talk/call-mode work (`crates/talk`, `crates/tauri-plugin-call`,
  `crates/desktop/ui/src/lib/{talk,speech,ios-call}.ts`); Apple speech STT (design 247, `crates/voice-apple`).
- A fresh worktree's desktop UI needs `bun install` in `crates/desktop/ui`, `packages/apps` and `packages/documents`
  (or wherever the knowledge procedure `procedure/theuth-fresh-worktree-ui-setup` says) plus generated TS bindings
  before `bun run check`/vitest mean anything.
- Red-first: write the failing test, see it fail, then make it pass.
- Commit with `git -c commit.gpgsign=false commit`, push with `git push bd HEAD:th/briefme-desktop`. Merge
  `bd/main` into your branch at least once before your final.
- Notes file `/tmp/briefme-desktop-notes.md`: what is done, what is next, gate results, commits, decisions taken where
  the contract was silent, "touched outside my lane". At the end also append your as-built subsection to §11 of
  `docs/design/248-briefme-contract.md` (≤ 15 lines).
- Final message (the only message): branch + head sha, what works, gate commands with pass/fail counts, proof file
  paths, what is not done or unverified, files touched outside your lane.

## MACHINE RULES (verbatim, binding)

333 is shared with the typst, chatshare, netmon, deps and release-speed swarms. Every cargo/just/bun-heavy command takes a slot first:

```sh
SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done; trap 'rmdir /tmp/theuth-fmt-slot-$SLOT' EXIT
```

One cargo command per slot. CARGO_BUILD_JOBS=4, CARGO_TARGET_DIR=/tmp/briefme-desktop-target, PAGER=cat, git -c commit.gpgsign=false. Keep 60 GiB+ free (df -g /); delete targets once merged. Others land on bd/main concurrently (deps-lead bumps Cargo.toml/Cargo.lock and is upgrading tauri): merge bd/main into your branch often; on a Cargo.lock conflict take bd/main's and re-resolve. Don't play audio out loud on this Mac's speakers during tests (the owner is working); use fake/file sinks.

Briefme cap: at most 3 briefme lanes build cargo at once. Before taking a machine slot above, take a briefme slot the same way: `mkdir /tmp/briefme-cargo-$i` for i in 1 2 3 (wait/retry every 15 s; `trap` removes it). Release both when the command ends. Never remove a slot or lock you did not create.

Never edit the owner's checkout `/Users/sky/Develop/skymoore/theuth` (git commands that only read it are fine). Never touch `~/.theuth` or the owner's running engine. Never tag or release. Never push to `bd main` (only the integrator lands).

omp cuts at about 3600 s: commit and push your branch every 15 min and keep /tmp/briefme-desktop-notes.md current so a fresh worker can continue.

Send NO progress messages; one final message.

## GATES (verbatim, binding)

cargo test + clippy (--tests --no-deps -D warnings) on touched crates; cargo check -p theuth --bin t; just check-ios when an engine/desktop crate changed (always for lane 3); UI: bun run check + vitest; just wire-schema-accept for new wire types (additive); red-first tests. Proof: the briefing panel on desktop in light and dark, and the phone briefing screen on the iOS simulator (knowledge procedure/headless-ios-simulator-verification-333 and procedure/prove-a-theuth-ios-change-on-the-paired-ipad-simulator), saved to /tmp/briefme-proof-*.png; a transcript of a scripted 3-item briefing (overview + items + answers "approve", "skip", "talk to it: ..." + undo) with the resulting attention-item state changes; a Telegram voice-note round trip against a fake bot API, or the real bot if a test chat exists (don't message the owner's real chats).
