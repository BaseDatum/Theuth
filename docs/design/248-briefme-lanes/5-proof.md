# Lane 5 — end-to-end tests and proof

You are lane 5 ("proof") of the 248 "Brief me" build. Branch `th/briefme-proof`, worktree
`/Users/sky/Develop/skymoore/theuth-wt/briefme-proof`, target `/tmp/briefme-proof-target`, notes
`/tmp/briefme-proof-notes.md`. You own the files listed for lane 5 in contract §8. You start after lane 1 has
delivered the real engine.

## Goal

1. Merge `bd/th/briefme-engine`, `bd/th/briefme-desktop`, `bd/th/briefme-channels` (and `bd/th/briefme-ios` if
   pushed) into your branch (take bd/main's Cargo.lock on conflict and re-resolve).
2. **Scripted e2e test** `crates/briefing/tests/e2e_scripted.rs`: a fixture attention view with 3 lane-1 items — an
   approval (mutating, reversible), a review or ask, and an approval from a session that can take a turn — plus one
   secret item; a fake TTS (records text) and fake STT (returns scripted transcripts); run: overview → item 1 answered
   "approve"/"allow" → item 2 "skip" → item 3 "talk to it: use the release profile" → "undo" (on a reversible action
   inside the window) → recap. Assert the resulting attention-item state changes (approval resolved or not after undo,
   skipped item still pending, owner turn sent to item 3's session with `[briefing reply] …`, secret item
   `NeedsScreen`), word budgets, refs on every sentence, validator verdicts. Print the transcript in a readable form.
3. **Live run on an isolated dev engine** (knowledge `procedure/theuth-dev-engine-isolated-data-dir-fake-model-for-
   simulator-proof`; also `procedure/theuth-qa-subagent-spawn-proof-on-an-isolated-engine`): build `t` from your
   worktree, run it with `--data-dir /tmp/briefme-dev` (secrets `key_store: file`), its own RPC port, `THEUTH_RPC__LISTEN`
   unset, a fake OpenAI-compatible model that makes scripted tool calls so real approvals/asks appear in the attention
   view; drive `briefing_start{surface:test}` / `briefing_answer` / `briefing_undo` over RPC with the same three answers
   and undo; capture `attention_list` before/after and `briefing_log`. Never touch `~/.theuth` or the owner's engine.
   Stop the dev engine and remove `/tmp/briefme-dev` at the end.
4. Write `/tmp/briefme-proof-transcript.md`: the spoken script (overview + items with refs), each heard answer with its
   mapped label, confidence and outcome, the undo, the recap, and the before/after attention-item states.

## Gates for you

`cargo test -p briefing` (incl. your e2e), clippy on it, `cargo check -p theuth --bin t`. If you find engine bugs,
fix them minimally in your branch, list them under "touched outside my lane" with the reason.

## Common setup

- Repo `/Users/sky/Develop/skymoore/theuth`, remote `bd`. Integration branch `th/briefme` (on bd) carries the design and
  the contract. READ FIRST, in your worktree: `docs/design/248-attention-inbox-redesign.md` (§5 audio mode, §6.3 the
  briefing engine, §9 P3/P4 acceptance, §11 decisions — the owner approved D1–D13 as recommended) and
  `docs/design/248-briefme-contract.md` (binding wire types, RPCs, events, Talk responder mode, file ownership, order of
  work). Mocks: `docs/design/248-attention-inbox-redesign/briefing-desktop.html`, `briefing-phone.html` and `png/`.
- Create your worktree: `cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/briefme-proof
  /Users/sky/Develop/skymoore/theuth-wt/briefme-proof bd/th/briefme` (if the branch already exists on bd — you are a
  continuation — check it out from `bd/th/briefme-proof` instead and read `/tmp/briefme-proof-notes.md` first).
- Use theuth's code index if available, else rg. Context that changed recently: P1–P2 of 248 are on main
  (`AttentionItem.lane/effort/asker/ask_line/outcomes/waiting_behind/why_here` in `crates/roster/src/attention.rs`);
  inbound mail no longer raises Inbox items; Talk/call-mode work (`crates/talk`, `crates/tauri-plugin-call`,
  `crates/desktop/ui/src/lib/{talk,speech,ios-call}.ts`); Apple speech STT (design 247, `crates/voice-apple`).
- A fresh worktree's desktop UI needs `bun install` in `crates/desktop/ui`, `packages/apps` and `packages/documents`
  (or wherever the knowledge procedure `procedure/theuth-fresh-worktree-ui-setup` says) plus generated TS bindings
  before `bun run check`/vitest mean anything.
- Red-first: write the failing test, see it fail, then make it pass.
- Commit with `git -c commit.gpgsign=false commit`, push with `git push bd HEAD:th/briefme-proof`. Merge
  `bd/main` into your branch at least once before your final.
- Notes file `/tmp/briefme-proof-notes.md`: what is done, what is next, gate results, commits, decisions taken where
  the contract was silent, "touched outside my lane". At the end also append your as-built subsection to §11 of
  `docs/design/248-briefme-contract.md` (≤ 15 lines).
- Final message (the only message): branch + head sha, what works, gate commands with pass/fail counts, proof file
  paths, what is not done or unverified, files touched outside your lane.

## MACHINE RULES (verbatim, binding)

333 is shared with the typst, chatshare, netmon, deps and release-speed swarms. Every cargo/just/bun-heavy command takes a slot first:

```sh
SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done; trap 'rmdir /tmp/theuth-fmt-slot-$SLOT' EXIT
```

One cargo command per slot. CARGO_BUILD_JOBS=4, CARGO_TARGET_DIR=/tmp/briefme-proof-target, PAGER=cat, git -c commit.gpgsign=false. Keep 60 GiB+ free (df -g /); delete targets once merged. Others land on bd/main concurrently (deps-lead bumps Cargo.toml/Cargo.lock and is upgrading tauri): merge bd/main into your branch often; on a Cargo.lock conflict take bd/main's and re-resolve. Don't play audio out loud on this Mac's speakers during tests (the owner is working); use fake/file sinks.

Briefme cap: at most 3 briefme lanes build cargo at once. Before taking a machine slot above, take a briefme slot the same way: `mkdir /tmp/briefme-cargo-$i` for i in 1 2 3 (wait/retry every 15 s; `trap` removes it). Release both when the command ends. Never remove a slot or lock you did not create.

Never edit the owner's checkout `/Users/sky/Develop/skymoore/theuth` (git commands that only read it are fine). Never touch `~/.theuth` or the owner's running engine. Never tag or release. Never push to `bd main` (only the integrator lands).

omp cuts at about 3600 s: commit and push your branch every 15 min and keep /tmp/briefme-proof-notes.md current so a fresh worker can continue.

Send NO progress messages; one final message.

## GATES (verbatim, binding)

cargo test + clippy (--tests --no-deps -D warnings) on touched crates; cargo check -p theuth --bin t; just check-ios when an engine/desktop crate changed (always for lane 3); UI: bun run check + vitest; just wire-schema-accept for new wire types (additive); red-first tests. Proof: the briefing panel on desktop in light and dark, and the phone briefing screen on the iOS simulator (knowledge procedure/headless-ios-simulator-verification-333 and procedure/prove-a-theuth-ios-change-on-the-paired-ipad-simulator), saved to /tmp/briefme-proof-*.png; a transcript of a scripted 3-item briefing (overview + items + answers "approve", "skip", "talk to it: ..." + undo) with the resulting attention-item state changes; a Telegram voice-note round trip against a fake bot API, or the real bot if a test chat exists (don't message the owner's real chats).
