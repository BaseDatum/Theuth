# Lane 3 — iPhone call mode, AirPods/headset controls, phone briefing screen

You are lane 3 ("ios") of the 248 "Brief me" build. Branch `th/briefme-ios`, worktree
`/Users/sky/Develop/skymoore/theuth-wt/briefme-ios`, target `/tmp/briefme-ios-target`, notes
`/tmp/briefme-ios-notes.md`. You own the files listed for lane 3 in contract §8.

## Goal

P4's iPhone surface (design §5.4 first row, §9 P4):
1. **Brief me on the phone Inbox** and **the CallKit "theuth" call** start a briefing: `briefing_start{surface: phone,
   aec: true}` and a Talk on `Sink::Client` with `responder: Briefing{id}` (contract §7), using the existing call-mode
   path (`crates/desktop/ui/src/lib/ios-call.ts`, `crates/tauri-plugin-call` `native.rs` `start_outgoing`, `speech_*`,
   16 kHz capture). CallKit's voice-processing audio session gives echo cancellation, so barge-in stays on.
2. **AirPods / headset remote commands** (`MPRemoteCommandCenter` or the CallKit equivalent while in a call):
   play/pause (single press) → pause (`briefing_stop`, cursor kept) / resume (`briefing_start{resume:true}`);
   next-track (double press) → `skip` (`briefing_answer{source: button, label: "skip"}`). Plumb native → plugin event
   → `ios-call.ts` → briefing client. Hanging up the call pauses.
3. **Phone briefing screen** (`crates/desktop/ui/src/components/briefing/phone/**`) per
   `docs/design/248-attention-inbox-redesign/briefing-phone.html` and its PNGs: current item card, live transcript
   lines linked to items, answer chips, read-back yes/no, Undo, pause/next, recap. Built on lane 2's
   `crates/desktop/ui/src/lib/briefing.ts` (`useBriefing()`): merge `bd/th/briefme-desktop` once that file exists there
   (poll every 2 min; lane 2 pushes it in its first ~45 min and writes its API at the top of
   `/tmp/briefme-desktop-notes.md`). Until then build against the contract's types with a local fake.

## Dependency on lane 1

Merge `bd/th/briefme-engine` once `/tmp/briefme-engine-notes.md` starts with `SKELETON: <sha>` (poll every 2 min,
max 45 min); code against contract §2–§4 meanwhile.

## Proof (yours)

`/tmp/briefme-proof-phone-light.png` and `/tmp/briefme-proof-phone-dark.png`: the phone briefing screen on the iOS
simulator (knowledge `procedure/headless-ios-simulator-verification-333` for a locked console — simctl + idb; and
`procedure/prove-a-theuth-ios-change-on-the-paired-ipad-simulator`; for a live engine behind it use
`procedure/theuth-dev-engine-isolated-data-dir-fake-model-for-simulator-proof` — an isolated data dir under /tmp, its
own RPC port, `THEUTH_RPC__LISTEN` unset, never `~/.theuth`, never the owner's engine or simulator pairing). If a live
engine is out of reach in your time, render the phone screen from a canned `BriefingState` dev fixture inside the
simulator's webview or a phone-sized headless browser, and say which in your final. Do not create a CallKit call that
rings audibly on the Mac.

## Gates for you

`just check-ios` (always), `cargo test -p tauri-plugin-call` and clippy on it if it has Rust changes,
`cargo check -p theuth --bin t`, `bun run check` + vitest for touched UI files in `crates/desktop/ui`. Real-device
AirPods and barge-in on a real iPhone are not testable here: list them as unverified, with the exact manual test steps
for the owner in your notes.

## Common setup

- Repo `/Users/sky/Develop/skymoore/theuth`, remote `bd`. Integration branch `th/briefme` (on bd) carries the design and
  the contract. READ FIRST, in your worktree: `docs/design/248-attention-inbox-redesign.md` (§5 audio mode, §6.3 the
  briefing engine, §9 P3/P4 acceptance, §11 decisions — the owner approved D1–D13 as recommended) and
  `docs/design/248-briefme-contract.md` (binding wire types, RPCs, events, Talk responder mode, file ownership, order of
  work). Mocks: `docs/design/248-attention-inbox-redesign/briefing-desktop.html`, `briefing-phone.html` and `png/`.
- Create your worktree: `cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/briefme-ios
  /Users/sky/Develop/skymoore/theuth-wt/briefme-ios bd/th/briefme` (if the branch already exists on bd — you are a
  continuation — check it out from `bd/th/briefme-ios` instead and read `/tmp/briefme-ios-notes.md` first).
- Use theuth's code index if available, else rg. Context that changed recently: P1–P2 of 248 are on main
  (`AttentionItem.lane/effort/asker/ask_line/outcomes/waiting_behind/why_here` in `crates/roster/src/attention.rs`);
  inbound mail no longer raises Inbox items; Talk/call-mode work (`crates/talk`, `crates/tauri-plugin-call`,
  `crates/desktop/ui/src/lib/{talk,speech,ios-call}.ts`); Apple speech STT (design 247, `crates/voice-apple`).
- A fresh worktree's desktop UI needs `bun install` in `crates/desktop/ui`, `packages/apps` and `packages/documents`
  (or wherever the knowledge procedure `procedure/theuth-fresh-worktree-ui-setup` says) plus generated TS bindings
  before `bun run check`/vitest mean anything.
- Red-first: write the failing test, see it fail, then make it pass.
- Commit with `git -c commit.gpgsign=false commit`, push with `git push bd HEAD:th/briefme-ios`. Merge
  `bd/main` into your branch at least once before your final.
- Notes file `/tmp/briefme-ios-notes.md`: what is done, what is next, gate results, commits, decisions taken where
  the contract was silent, "touched outside my lane". At the end also append your as-built subsection to §11 of
  `docs/design/248-briefme-contract.md` (≤ 15 lines).
- Final message (the only message): branch + head sha, what works, gate commands with pass/fail counts, proof file
  paths, what is not done or unverified, files touched outside your lane.

## MACHINE RULES (verbatim, binding)

333 is shared with the typst, chatshare, netmon, deps and release-speed swarms. Every cargo/just/bun-heavy command takes a slot first:

```sh
SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done; trap 'rmdir /tmp/theuth-fmt-slot-$SLOT' EXIT
```

One cargo command per slot. CARGO_BUILD_JOBS=4, CARGO_TARGET_DIR=/tmp/briefme-ios-target, PAGER=cat, git -c commit.gpgsign=false. Keep 60 GiB+ free (df -g /); delete targets once merged. Others land on bd/main concurrently (deps-lead bumps Cargo.toml/Cargo.lock and is upgrading tauri): merge bd/main into your branch often; on a Cargo.lock conflict take bd/main's and re-resolve. Don't play audio out loud on this Mac's speakers during tests (the owner is working); use fake/file sinks.

Briefme cap: at most 3 briefme lanes build cargo at once. Before taking a machine slot above, take a briefme slot the same way: `mkdir /tmp/briefme-cargo-$i` for i in 1 2 3 (wait/retry every 15 s; `trap` removes it). Release both when the command ends. Never remove a slot or lock you did not create.

Never edit the owner's checkout `/Users/sky/Develop/skymoore/theuth` (git commands that only read it are fine). Never touch `~/.theuth` or the owner's running engine. Never tag or release. Never push to `bd main` (only the integrator lands).

omp cuts at about 3600 s: commit and push your branch every 15 min and keep /tmp/briefme-ios-notes.md current so a fresh worker can continue.

Send NO progress messages; one final message.

## GATES (verbatim, binding)

cargo test + clippy (--tests --no-deps -D warnings) on touched crates; cargo check -p theuth --bin t; just check-ios when an engine/desktop crate changed (always for lane 3); UI: bun run check + vitest; just wire-schema-accept for new wire types (additive); red-first tests. Proof: the briefing panel on desktop in light and dark, and the phone briefing screen on the iOS simulator (knowledge procedure/headless-ios-simulator-verification-333 and procedure/prove-a-theuth-ios-change-on-the-paired-ipad-simulator), saved to /tmp/briefme-proof-*.png; a transcript of a scripted 3-item briefing (overview + items + answers "approve", "skip", "talk to it: ..." + undo) with the resulting attention-item state changes; a Telegram voice-note round trip against a fake bot API, or the real bot if a test chat exists (don't message the owner's real chats).
