You are an omp worker building one lane of theuth's native Microsoft Office support (task T-464).
Repo: /Users/sky/Develop/skymoore/theuth (remote `bd` = BaseDatum/Theuth). Never edit the owner's checkout at that path.
Your worktree: /Users/sky/Develop/skymoore/theuth-wt/office-msmisc on branch th/office-msmisc. If it does not exist yet, create it:
  cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/office-msmisc /Users/sky/Develop/skymoore/theuth-wt/office-msmisc bd/th/office-contract
If it exists (you are a continuation worker), `cd` into it, read `git log --oneline bd/th/office-contract..HEAD` and the
lane's WIP notes in the last commit message, and resume.

READ FIRST: docs/design/office-formats-contract.md (the contract: libraries, specs, edit ops, registry ids, tests,
evidence, gates). Then read crates/formats/src/lib.rs (the Format trait, Ctx, OpResult, edit_target) and one existing
family for the pattern: crates/formats-drawio (lib.rs register, tests/ with fixtures) or crates/formats-sched.
Libraries: use only the crates and versions the contract names; check their docs on docs.rs (primary source) for
the API instead of guessing. Do not add a dependency outside your Cargo.toml block; if you must, MIT/Apache/BSD/
Zlib only, and say so in the report.

YOU OWN ONLY: crates/formats-msmisc/** (its Cargo.toml included).
Do not edit any other file. If a shared file needs a change, put the exact change in your final report.
Keep every signature in the skeleton (you may add functions).

TIME: you are cut off at about 3600 s. Commit early and often (`git -c commit.gpgsign=false commit`), at least
every 15 minutes, with messages saying what works and what is next, so a continuation worker can resume from git.
At about 45 minutes stop adding features: make the gates pass on what exists, commit, push, report.

WORK (contract §2 rows msg/pst/access/emf/wmf, §7 rows): registry formats in crates/formats-msmisc:
1. `msg` (msg_parser 0.3.6): inspect (subject, from, to/cc/bcc, date, headers, body kinds, attachments with
   sizes), query ({field?}), convert eml (RFC 5322 with attachments as MIME parts), md, txt, json; attachments
   written into ctx.out_dir as outputs.
2. `pst` (outlook-pst 1.2, read only; .pst and .ost): inspect (store name, folder tree with message counts),
   query ({folder?, contains?, limit?} → messages: subject, from, date, size, has_attachments), convert csv/json
   of messages. Unicode and ANSI PSTs if the crate supports both; say which in the report.
3. `access` (jetdb 0.4; .mdb/.accdb): inspect (version, tables with columns/types/row counts, relationships,
   saved queries' names), query ({table, columns?, where?, limit?} → rows), convert csv per table, json.
   Password-protected files: Err with a clear message unless `args.password` is given.
4. `emf` and `wmf` (emf-core 0.1.2; it re-exports wmf-core): inspect (header bounds, record count, unsupported
   records seen), render → SVG and PNG (SVG→PNG via the `formats` render helper), convert svg/png.
5. OneNote .one and Publisher .pub are gaps (contract §11): do not implement.
Sniff per contract §7 (OLE heads are shared: pair with extension; Jet/ACE signature → 95).
TESTS (crates/formats-msmisc/tests/): small fixtures for each format. Prefer public-domain/MIT samples from the
crates' own repos (check the licence; record origin+licence in tests/fixtures/SOURCES.md; each ≤200 KB); a .pst
fixture may be skipped if none ≤ 2 MB with a clear licence exists (then say so). Malformed input → Err, never panic.
EVIDENCE: render outputs (SVG/PNG of the EMF/WMF, CSV of an Access table, EML of a msg) copied to
/tmp/office-evidence/msmisc/.
GATES: `cargo test -p formats-msmisc --no-fail-fast`, `cargo clippy -p formats-msmisc --tests --no-deps -- -D
warnings`, `cargo check -p formats-tools --features formats-msmisc`, `cargo check -p theuth --bin t`,
`just check-ios`.

MACHINE RULES (333 is shared; follow verbatim):
- Every cargo command takes a slot: `SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done`, then `rmdir /tmp/theuth-fmt-slot-$SLOT` on every exit path.
- CARGO_BUILD_JOBS=4. Use your own CARGO_TARGET_DIR=/tmp/office-<lane>-target and delete it when the lane has landed or been merged. Set PAGER=cat.
- Keep `df -g /` at 40 GiB free or more. If it drops below, pause and delete your own finished targets first.
- Landing on bd/main: `until mkdir /tmp/theuth-merge.lock 2>/dev/null; do sleep 10; done`; git fetch bd; merge bd/main; `git push bd HEAD:main`; then `rmdir /tmp/theuth-merge.lock` on every path. Never delete someone else's lock.
- Never run `just release`, tag, or touch release workflows. A release v2.49.0 CI run is in flight, and other workers are landing small fixes on main.
- A test that fails, then passes alone twice, is a load flake: one line in the report, no fix.
- Wire changes must be additive: run `just wire-schema-accept` and check that the fixture diff adds only.
- Gates before landing: cargo test for the touched crates with --no-fail-fast; `cargo clippy` on them with `--tests --no-deps -D warnings`; `cargo check -p theuth --bin t`; `just check-ios`; and if the UI changed, `bun run check` and vitest for the touched files in crates/desktop/ui.

Your lane does NOT land on bd/main. When the gates pass for your crate(s): commit, `git push bd th/office-msmisc`,
then stop. (`just check-ios` and `cargo check -p theuth --bin t` still run in your worktree before pushing.)
Delete /tmp/office-msmisc-target only if your report says the branch is pushed and green.

REPORT: send ONLY one final message, no progress or "waiting" messages. It holds: branch + head sha, what works
(per format and op), test counts (passed/failed/ignored) and clippy/check-ios results as you read them, the
evidence files under /tmp/office-evidence/msmisc/, deviations from the contract (and why), shared-file changes you
need, and what is unverified.
