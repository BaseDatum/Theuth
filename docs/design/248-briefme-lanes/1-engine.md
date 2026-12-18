# Lane 1 — briefing engine (`crates/briefing`)

You are lane 1 ("engine") of the 248 "Brief me" build. Branch `th/briefme-engine`, worktree
`/Users/sky/Develop/skymoore/theuth-wt/briefme-engine`, target `/tmp/briefme-engine-target`, notes
`/tmp/briefme-engine-notes.md`. Model work only on the files lane 1 owns in contract §8.

## Goal

Build the engine side of P3 exactly as `docs/design/248-briefme-contract.md` §1–§6 describe: the `crates/briefing`
plugin crate (queue snapshot, script templating + validator, optional small-model polish off by default, answer mapping
through the decision model behind an `AnswerClassifier` trait with a deterministic `KeywordClassifier` fallback, actions
on attention items through the existing paths only, read-back rules, held-then-committed actions so undo is a true
revert, talk-to-it turns on the asking session, self-echo guard, redaction, recap, pause/resume cursor, the `briefings`
store and log rows), the RPCs `briefing_*`, the actor messages, the `WireEvent::Briefing` variant, the `briefing:` config
section, and registration in `crates/theuth`.

## Order

1. **First 30 minutes: skeleton.** Crate with every §2 type, §3 message, §4 RPC (returning a fixed fake step),
   registration in theuth main + workspace, `WireEvent::Briefing` with the wire golden/schema updated
   (`just wire-schema-accept`, additive). `cargo check -p briefing` and `cargo check -p theuth --bin t` green. Commit,
   push `th/briefme-engine`, and write `SKELETON: <sha>` as the FIRST line of `/tmp/briefme-engine-notes.md`. Other
   lanes are waiting on this; do not gold-plate it.
2. Then the real engine, red-first, with fixture tests that cover every P3 acceptance line of design §9:
   overview ≤ 75 words; every item ≤ 75 words; the validator rejects an injected invented name (polish output
   containing a name not in the item → template + `rejected:` log row); destructive allow requires "yes"; a secret item
   is skipped with "needs your screen"; "undo" within 5 s reverts (the held action never reached the approval actor);
   the self-echo guard drops a replayed brief; recap counts match actions; talk-to-it sends one owner turn to the item's
   session with `[briefing reply] …`; an item answered elsewhere is dropped and counted; a new lane-1 item mid-briefing
   gets a "New: …" notice; pause then start within 30 min resumes.
3. Make the classifier real: wire `DecisionClassifier` to the in-process decision engine (`crates/decision`, the
   engine behind `decide_many`; labels = item outcome labels + the fixed set; `capture = "briefing"`), falling back to
   `KeywordClassifier` when the model files are missing. Keep tests on the keyword/fake classifier (no model download).
4. Export TS bindings for the wire types the same way `talk` does (feature `ts`) so lane 2 can import them; note the
   generated file path in your notes.

## Constraints

- No dependency on `talk`, `voice`, channel crates or `desktop` (they depend on you).
- Actions only through the existing paths (approval `Resolve`, `answer_ask`, `task_decide`, `task_move` verdict, hire,
  budget, attention snooze). Never answer secrets, hand-offs, MFA/always-ask/human-only, or "always allow".
- Never speak a secret: `tools::secrets::redact` on every sentence and log row.
- Lane 4 will add `crates/briefing/src/clauses.rs` (numbered-reply parser) — leave a `pub mod clauses;` slot or accept
  their additive edit; lane 5 adds `crates/briefing/tests/e2e_*.rs`. Expose what they need: a constructor that takes
  an injected attention source, action sink, clock and classifier so tests can run without the full engine.

## Gates for you

`cargo test -p briefing`, `cargo clippy -p briefing --tests --no-deps -- -D warnings`, the same for every other crate
you touched (wire, roster, agent, theuth), `cargo check -p theuth --bin t`, `just check-ios` (you touch engine crates),
the wire schema snapshot test after `just wire-schema-accept`.

## Common setup

- Repo `/Users/sky/Develop/skymoore/theuth`, remote `bd`. Integration branch `th/briefme` (on bd) carries the design and
  the contract. READ FIRST, in your worktree: `docs/design/248-attention-inbox-redesign.md` (§5 audio mode, §6.3 the
  briefing engine, §9 P3/P4 acceptance, §11 decisions — the owner approved D1–D13 as recommended) and
  `docs/design/248-briefme-contract.md` (binding wire types, RPCs, events, Talk responder mode, file ownership, order of
  work). Mocks: `docs/design/248-attention-inbox-redesign/briefing-desktop.html`, `briefing-phone.html` and `png/`.
- Create your worktree: `cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/briefme-engine
  /Users/sky/Develop/skymoore/theuth-wt/briefme-engine bd/th/briefme` (if the branch already exists on bd — you are a
  continuation — check it out from `bd/th/briefme-engine` instead and read `/tmp/briefme-engine-notes.md` first).
- Use theuth's code index if available, else rg. Context that changed recently: P1–P2 of 248 are on main
  (`AttentionItem.lane/effort/asker/ask_line/outcomes/waiting_behind/why_here` in `crates/roster/src/attention.rs`);
  inbound mail no longer raises Inbox items; Talk/call-mode work (`crates/talk`, `crates/tauri-plugin-call`,
  `crates/desktop/ui/src/lib/{talk,speech,ios-call}.ts`); Apple speech STT (design 247, `crates/voice-apple`).
- A fresh worktree's desktop UI needs `bun install` in `crates/desktop/ui`, `packages/apps` and `packages/documents`
  (or wherever the knowledge procedure `procedure/theuth-fresh-worktree-ui-setup` says) plus generated TS bindings
  before `bun run check`/vitest mean anything.
- Red-first: write the failing test, see it fail, then make it pass.
- Commit with `git -c commit.gpgsign=false commit`, push with `git push bd HEAD:th/briefme-engine`. Merge
  `bd/main` into your branch at least once before your final.
- Notes file `/tmp/briefme-engine-notes.md`: what is done, what is next, gate results, commits, decisions taken where
  the contract was silent, "touched outside my lane". At the end also append your as-built subsection to §11 of
  `docs/design/248-briefme-contract.md` (≤ 15 lines).
- Final message (the only message): branch + head sha, what works, gate commands with pass/fail counts, proof file
  paths, what is not done or unverified, files touched outside your lane.

## MACHINE RULES (verbatim, binding)

333 is shared with the typst, chatshare, netmon, deps and release-speed swarms. Every cargo/just/bun-heavy command takes a slot first:

```sh
SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done; trap 'rmdir /tmp/theuth-fmt-slot-$SLOT' EXIT
```

One cargo command per slot. CARGO_BUILD_JOBS=4, CARGO_TARGET_DIR=/tmp/briefme-engine-target, PAGER=cat, git -c commit.gpgsign=false. Keep 60 GiB+ free (df -g /); delete targets once merged. Others land on bd/main concurrently (deps-lead bumps Cargo.toml/Cargo.lock and is upgrading tauri): merge bd/main into your branch often; on a Cargo.lock conflict take bd/main's and re-resolve. Don't play audio out loud on this Mac's speakers during tests (the owner is working); use fake/file sinks.

Briefme cap: at most 3 briefme lanes build cargo at once. Before taking a machine slot above, take a briefme slot the same way: `mkdir /tmp/briefme-cargo-$i` for i in 1 2 3 (wait/retry every 15 s; `trap` removes it). Release both when the command ends. Never remove a slot or lock you did not create.

Never edit the owner's checkout `/Users/sky/Develop/skymoore/theuth` (git commands that only read it are fine). Never touch `~/.theuth` or the owner's running engine. Never tag or release. Never push to `bd main` (only the integrator lands).

omp cuts at about 3600 s: commit and push your branch every 15 min and keep /tmp/briefme-engine-notes.md current so a fresh worker can continue.

Send NO progress messages; one final message.

## GATES (verbatim, binding)

cargo test + clippy (--tests --no-deps -D warnings) on touched crates; cargo check -p theuth --bin t; just check-ios when an engine/desktop crate changed (always for lane 3); UI: bun run check + vitest; just wire-schema-accept for new wire types (additive); red-first tests. Proof: the briefing panel on desktop in light and dark, and the phone briefing screen on the iOS simulator (knowledge procedure/headless-ios-simulator-verification-333 and procedure/prove-a-theuth-ios-change-on-the-paired-ipad-simulator), saved to /tmp/briefme-proof-*.png; a transcript of a scripted 3-item briefing (overview + items + answers "approve", "skip", "talk to it: ..." + undo) with the resulting attention-item state changes; a Telegram voice-note round trip against a fake bot API, or the real bot if a test chat exists (don't message the owner's real chats).
