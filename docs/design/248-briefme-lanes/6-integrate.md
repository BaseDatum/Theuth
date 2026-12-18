# Lane 6 — integrator: full gate, proofs check, landing

You are the integrator of the 248 "Brief me" build. Branch `th/briefme`, worktree
`/Users/sky/Develop/skymoore/theuth-wt/briefme` (exists), target `/tmp/briefme-int-target`, notes
`/tmp/briefme-int-notes.md`.

## Goal

1. Merge into `th/briefme`, in order: `bd/th/briefme-engine`, `bd/th/briefme-desktop`, `bd/th/briefme-ios`,
   `bd/th/briefme-channels`, `bd/th/briefme-proof` (those that exist — the brief that started you says which are
   ready), then `bd/main`. Cargo.lock conflicts: take bd/main's and re-resolve.
2. Full gate on the merged tree: `cargo test` + `cargo clippy --tests --no-deps -- -D warnings` on every touched crate
   (`git diff --name-only bd/main...HEAD | cut -d/ -f2 | sort -u` under `crates/`), `cargo check -p theuth --bin t`,
   `just check-ios`, `cargo test -p theuth --test wire_schema_snapshot` (after `just wire-schema-accept` only if the
   change is additive — read the diff), `bun run check` + `bunx vitest run` in `crates/desktop/ui`. Fix integration
   breakage minimally; record each fix.
3. Check the proofs exist and look right: `/tmp/briefme-proof-desktop-{light,dark}.png`,
   `/tmp/briefme-proof-phone-{light,dark}.png`, `/tmp/briefme-proof-transcript.md`, `/tmp/briefme-proof-telegram.txt`.
   Open the PNGs and read the transcript; re-run `cargo test -p briefing --test e2e_scripted -- --nocapture` on the
   merged tree.
4. LAND (knowledge `procedure/theuth-merge-a-branch-without-the-build-lock`: a `trap` does not fire when a shell job
   is killed, so remove the lock with an explicit `rmdir` on every exit path, and never hold it through tests):
   a. outside the lock: `git fetch bd && git merge bd/main`, re-run `cargo check -p theuth --bin t` plus the
      touched-crate tests; commit; push `th/briefme`.
   b. `until mkdir /tmp/theuth-merge.lock 2>/dev/null; do sleep 10; done` (wait if held; never remove someone else's),
      then `git fetch bd`; if `git merge-base --is-ancestor bd/main HEAD` fails (main moved), `rmdir` the lock and go
      back to (a); else `git push bd HEAD:main; rc=$?; rmdir /tmp/theuth-merge.lock`.
   c. verify `git ls-remote bd refs/heads/main` equals your HEAD.
   Push from your worktree, never from the owner's checkout. P3 (engine + desktop) may land alone if P4 is not ready —
   the brief that started you says which. Never tag or release.
5. Clean up: remove the lane worktrees under `/Users/sky/Develop/skymoore/theuth-wt/briefme-*` that are merged (check
   `git cherry` / no uncommitted changes first), delete `/tmp/briefme-*-target`, and the lane branches on bd only if
   they are fully merged into main.
6. Append the as-built summary to §11 of `docs/design/248-briefme-contract.md` before landing.

Final message: landed sha(s), the merge commits, the gate commands with pass/fail counts, the proof paths, fixes you
made, anything left unverified.

## Common setup

- Repo `/Users/sky/Develop/skymoore/theuth`, remote `bd`. Integration branch `th/briefme` (on bd) carries the design and
  the contract. READ FIRST, in your worktree: `docs/design/248-attention-inbox-redesign.md` (§5 audio mode, §6.3 the
  briefing engine, §9 P3/P4 acceptance, §11 decisions — the owner approved D1–D13 as recommended) and
  `docs/design/248-briefme-contract.md` (binding wire types, RPCs, events, Talk responder mode, file ownership, order of
  work). Mocks: `docs/design/248-attention-inbox-redesign/briefing-desktop.html`, `briefing-phone.html` and `png/`.
- Your worktree `/Users/sky/Develop/skymoore/theuth-wt/briefme` on `th/briefme` already exists; `git pull` it from `bd/th/briefme` first. Lane notes are in `/tmp/briefme-{engine,desktop,ios,channels,proof}-notes.md`.
- Use theuth's code index if available, else rg. Context that changed recently: P1–P2 of 248 are on main
  (`AttentionItem.lane/effort/asker/ask_line/outcomes/waiting_behind/why_here` in `crates/roster/src/attention.rs`);
  inbound mail no longer raises Inbox items; Talk/call-mode work (`crates/talk`, `crates/tauri-plugin-call`,
  `crates/desktop/ui/src/lib/{talk,speech,ios-call}.ts`); Apple speech STT (design 247, `crates/voice-apple`).
- A fresh worktree's desktop UI needs `bun install` in `crates/desktop/ui`, `packages/apps` and `packages/documents`
  (or wherever the knowledge procedure `procedure/theuth-fresh-worktree-ui-setup` says) plus generated TS bindings
  before `bun run check`/vitest mean anything.
- Red-first: write the failing test, see it fail, then make it pass.
- Commit with `git -c commit.gpgsign=false commit`, push with `git push bd HEAD:th/briefme`. Merge
  `bd/main` into your branch at least once before your final.
- Notes file `/tmp/briefme-int-notes.md`: what is done, what is next, gate results, commits, decisions taken where
  the contract was silent, "touched outside my lane". At the end also append your as-built subsection to §11 of
  `docs/design/248-briefme-contract.md` (≤ 15 lines).
- Final message (the only message): branch + head sha, what works, gate commands with pass/fail counts, proof file
  paths, what is not done or unverified, files touched outside your lane.

## MACHINE RULES (verbatim, binding)

333 is shared with the typst, chatshare, netmon, deps and release-speed swarms. Every cargo/just/bun-heavy command takes a slot first:

```sh
SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done; trap 'rmdir /tmp/theuth-fmt-slot-$SLOT' EXIT
```

One cargo command per slot. CARGO_BUILD_JOBS=4, CARGO_TARGET_DIR=/tmp/briefme-int-target, PAGER=cat, git -c commit.gpgsign=false. Keep 60 GiB+ free (df -g /); delete targets once merged. Others land on bd/main concurrently (deps-lead bumps Cargo.toml/Cargo.lock and is upgrading tauri): merge bd/main into your branch often; on a Cargo.lock conflict take bd/main's and re-resolve. Don't play audio out loud on this Mac's speakers during tests (the owner is working); use fake/file sinks.

Briefme cap: at most 3 briefme lanes build cargo at once. Before taking a machine slot above, take a briefme slot the same way: `mkdir /tmp/briefme-cargo-$i` for i in 1 2 3 (wait/retry every 15 s; `trap` removes it). Release both when the command ends. Never remove a slot or lock you did not create.

Never edit the owner's checkout `/Users/sky/Develop/skymoore/theuth` (git commands that only read it are fine). Never touch `~/.theuth` or the owner's running engine. Never tag or release. Never push to `bd main` (only the integrator lands).

omp cuts at about 3600 s: commit and push your branch every 15 min and keep /tmp/briefme-int-notes.md current so a fresh worker can continue.

Send NO progress messages; one final message.

## GATES (verbatim, binding)

cargo test + clippy (--tests --no-deps -D warnings) on touched crates; cargo check -p theuth --bin t; just check-ios when an engine/desktop crate changed (always for lane 3); UI: bun run check + vitest; just wire-schema-accept for new wire types (additive); red-first tests. Proof: the briefing panel on desktop in light and dark, and the phone briefing screen on the iOS simulator (knowledge procedure/headless-ios-simulator-verification-333 and procedure/prove-a-theuth-ios-change-on-the-paired-ipad-simulator), saved to /tmp/briefme-proof-*.png; a transcript of a scripted 3-item briefing (overview + items + answers "approve", "skip", "talk to it: ..." + undo) with the resulting attention-item state changes; a Telegram voice-note round trip against a fake bot API, or the real bot if a test chat exists (don't message the owner's real chats).