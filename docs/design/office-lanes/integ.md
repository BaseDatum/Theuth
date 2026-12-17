You are an omp worker building one lane of theuth's native Microsoft Office support (task T-464).
Repo: /Users/sky/Develop/skymoore/theuth (remote `bd` = BaseDatum/Theuth). Never edit the owner's checkout at that path.
Your worktree: /Users/sky/Develop/skymoore/theuth-wt/office-integ on branch th/office-integ. If it does not exist yet, create it:
  cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/office-integ /Users/sky/Develop/skymoore/theuth-wt/office-integ bd/th/office-contract
If it exists (you are a continuation worker), `cd` into it, read `git log --oneline bd/th/office-contract..HEAD` and the
lane's WIP notes in the last commit message, and resume.

READ FIRST: docs/design/office-formats-contract.md (the contract: libraries, specs, edit ops, registry ids, tests,
evidence, gates). Then read crates/formats/src/lib.rs (the Format trait, Ctx, OpResult, edit_target) and one existing
family for the pattern: crates/formats-drawio (lib.rs register, tests/ with fixtures) or crates/formats-sched.
Libraries: use only the crates and versions the contract names; check their docs on docs.rs (primary source) for
the API instead of guessing. Do not add a dependency outside your Cargo.toml block; if you must, MIT/Apache/BSD/
Zlib only, and say so in the report.

YOU OWN ONLY: merges of the lane branches; crates/formats-office/src/lib.rs; crates/formats-tools/src/office.rs, crates/formats-tools/src/lib.rs, crates/formats-tools/tests/office*.rs; Cargo.lock; docs/design/office-formats-contract.md (an as-built section). Lane-owned files only to resolve merge conflicts or fix a gate failure, each such fix named in the report.
Do not edit any other file. If a shared file needs a change, put the exact change in your final report.
Keep every signature in the skeleton (you may add functions).

TIME: you are cut off at about 3600 s. Commit early and often (`git -c commit.gpgsign=false commit`), at least
every 15 minutes, with messages saying what works and what is next, so a continuation worker can resume from git.
At about 45 minutes stop adding features: make the gates pass on what exists, commit, push, report.

WORK (Phase 2):
1. `git fetch bd` and merge, in this order, every lane branch that exists on bd: th/office-xlsx, th/office-docx,
   th/office-pptx, th/office-msmisc, th/office-exports (`git -c commit.gpgsign=false merge --no-ff`). Resolve
   conflicts (Cargo.toml lane blocks and dev-dependency lines, Cargo.lock: re-run cargo). Read each lane's last
   commit messages for shared-file change requests and apply them.
2. Write the `office_create` tool in crates/formats-tools/src/office.rs per contract §4 (args struct with
   schemars docs; description says output lands in <data_dir>/artifacts/formats/<session>/ unless `path` is
   given; risk mutating, destructive with overwrite of an existing path; blocking thread + deadline like the
   file_* tools; cfg(feature = "formats-office")); register it in register_on and mention it in the prompt
   paragraph. Tests in crates/formats-tools/tests/office_tool.rs (or src/tests.rs): arg parsing, path default,
   refuse existing path, risk, a real create per kind.
3. Conformance test crates/formats-tools/tests/office_conformance.rs: through `office_create` create the three
   acceptance files (xlsx with formulas, formats and a chart; docx with headings, a table and an image; pptx of
   ≥5 slides), run file_inspect/file_convert on each, read each back through `tools::doc::to_markdown`, structure-
   check each (§9c). Write them to /tmp/office-evidence/integ/ and Quick Look them:
   `qlmanage -t -s 1200 -o /tmp/office-evidence/integ /tmp/office-evidence/integ/*.{xlsx,docx,pptx}`.
   Also export a note and a board to .docx through the artifact export path (or the lane's test) into the same dir.
4. Full gate on th/office-integ: cargo test -p formats -p formats-office -p formats-msmisc -p office-export
   -p formats-tools -p artifact --no-fail-fast; clippy on the same with --tests --no-deps -D warnings;
   `cargo check -p theuth --bin t`; `just check-ios`; `just wire-schema-accept` additive; UI `bun run check` +
   vitest of ExportMenu.test.ts. Check deploy/*/Dockerfile member lists: if any builds a crate that now depends on
   formats-office/formats-msmisc/office-export, copy those crates there too.
5. Windows: push th/office-integ to bd; on P50 (knowledge `hosts/p50-windows`; use the powershell tool there,
   not shell; its remote `origin` is stale: `git fetch <bd url or remote> th/office-integ`) run
   `cargo test -p formats-office -p formats-msmisc -p office-export --no-fail-fast`. Linux: docker is not on 333;
   report it unverified unless you find another Linux node in `mesh_peers`.
6. Land per the machine rules (merge lock, fetch, merge bd/main, re-run `cargo check -p theuth --bin t` and the
   touched crates' tests if bd/main moved in a way that touches them, `git push bd HEAD:main`, rmdir lock).
   Then delete the worktrees and /tmp/office-*-target dirs of every merged lane (`git worktree remove`).

MACHINE RULES (333 is shared; follow verbatim):
- Every cargo command takes a slot: `SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done`, then `rmdir /tmp/theuth-fmt-slot-$SLOT` on every exit path.
- CARGO_BUILD_JOBS=4. Use your own CARGO_TARGET_DIR=/tmp/office-<lane>-target and delete it when the lane has landed or been merged. Set PAGER=cat.
- Keep `df -g /` at 40 GiB free or more. If it drops below, pause and delete your own finished targets first.
- Landing on bd/main: `until mkdir /tmp/theuth-merge.lock 2>/dev/null; do sleep 10; done`; git fetch bd; merge bd/main; `git push bd HEAD:main`; then `rmdir /tmp/theuth-merge.lock` on every path. Never delete someone else's lock.
- Never run `just release`, tag, or touch release workflows. A release v2.49.0 CI run is in flight, and other workers are landing small fixes on main.
- A test that fails, then passes alone twice, is a load flake: one line in the report, no fix.
- Wire changes must be additive: run `just wire-schema-accept` and check that the fixture diff adds only.
- Gates before landing: cargo test for the touched crates with --no-fail-fast; `cargo clippy` on them with `--tests --no-deps -D warnings`; `cargo check -p theuth --bin t`; `just check-ios`; and if the UI changed, `bun run check` and vitest for the touched files in crates/desktop/ui.

You DO land on bd/main (step 6).

REPORT: send ONLY one final message, no progress or "waiting" messages. It holds: branch + head sha, what works
(per format and op), test counts (passed/failed/ignored) and clippy/check-ios results as you read them, the
evidence files under /tmp/office-evidence/integ/, deviations from the contract (and why), shared-file changes you
need, and what is unverified.
