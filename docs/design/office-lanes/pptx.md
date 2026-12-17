You are an omp worker building one lane of theuth's native Microsoft Office support (task T-464).
Repo: /Users/sky/Develop/skymoore/theuth (remote `bd` = BaseDatum/Theuth). Never edit the owner's checkout at that path.
Your worktree: /Users/sky/Develop/skymoore/theuth-wt/office-pptx on branch th/office-pptx. If it does not exist yet, create it:
  cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/office-pptx /Users/sky/Develop/skymoore/theuth-wt/office-pptx bd/th/office-contract
If it exists (you are a continuation worker), `cd` into it, read `git log --oneline bd/th/office-contract..HEAD` and the
lane's WIP notes in the last commit message, and resume.

READ FIRST: docs/design/office-formats-contract.md (the contract: libraries, specs, edit ops, registry ids, tests,
evidence, gates). Then read crates/formats/src/lib.rs (the Format trait, Ctx, OpResult, edit_target) and one existing
family for the pattern: crates/formats-drawio (lib.rs register, tests/ with fixtures) or crates/formats-sched.
Libraries: use only the crates and versions the contract names; check their docs on docs.rs (primary source) for
the API instead of guessing. Do not add a dependency outside your Cargo.toml block; if you must, MIT/Apache/BSD/
Zlib only, and say so in the report.

YOU OWN ONLY: crates/formats-office/src/pptx/**, crates/formats-office/tests/pptx*.rs, crates/formats-office/tests/fixtures/pptx/**, the `# --- lane pptx ---` block of crates/formats-office/Cargo.toml (plus a dev-dependency line `tools = { workspace = true }` if absent).
Do not edit any other file. If a shared file needs a change, put the exact change in your final report.
Keep every signature in the skeleton (you may add functions).

TIME: you are cut off at about 3600 s. Commit early and often (`git -c commit.gpgsign=false commit`), at least
every 15 minutes, with messages saying what works and what is next, so a continuation worker can resume from git.
At about 45 minutes stop adding features: make the gates pass on what exists, commit, push, report.

WORK (contract §5 pptx spec, §6 pptx ops, §7 pptx row):
0. Spike first (≤10 min): with ppt-rs 0.2.39 (features ["pdf-native"]; it does not build without it) create a
   3-slide deck, import a .potx/.pptx template and set a layout placeholder's text. If template placeholders
   cannot be filled through ppt-rs, switch the template path (only) to the `pptx` 0.1.0 crate (MIT) and say so.
1. `pptx::create(spec, out)`: title, bullets (levels), two_column, image, table, chart (column/bar/line/pie),
   speaker notes, 16:9/4:3, properties; with `template`: use its masters/layouts (by built-in kind or layout
   name), `fill` {{key}} text, keep_template_slides. `.potx`/`.ppsx` output content types when `out` ends so.
   Run ppt-rs's `validate_package_bytes` (or its validation API) on every output in tests. Real `spec_schema()`.
2. Registry format `pptx` (pptx/pptm/potx/potm/ppsx/ppsm): inspect (slide count, titles, layouts, notes, images,
   tables, charts, has_macros), query ({slide?, contains?}), convert to md/txt/json (slide per `##`), diff
   (per-slide text changes).
3. `edit`: every op in §6 (replace, fill, add_slide, remove_slide, move_slide, set_notes). Untouched parts byte
   for byte; a pptm's vbaProject.bin survives.
TESTS (crates/formats-office/tests/pptx.rs …): the acceptance deck (≥5 slides: title, bullets, table, chart,
image, notes) read back by ppt-rs import AND theuth's reader (`tools::doc::to_markdown`, pptx Format) asserting
every slide title; structure check (§9c); a generated template .potx filled with `fill` and placeholders; each
edit op; malformed input → Err.
EVIDENCE: /tmp/office-evidence/pptx/acceptance.pptx + `qlmanage -t -s 1200 -o /tmp/office-evidence/pptx …`.
GATES: `cargo test -p formats-office --no-fail-fast`, `cargo clippy -p formats-office --tests --no-deps -- -D
warnings`, `cargo check -p theuth --bin t`, `just check-ios`.

MACHINE RULES (333 is shared; follow verbatim):
- Every cargo command takes a slot: `SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done`, then `rmdir /tmp/theuth-fmt-slot-$SLOT` on every exit path.
- CARGO_BUILD_JOBS=4. Use your own CARGO_TARGET_DIR=/tmp/office-<lane>-target and delete it when the lane has landed or been merged. Set PAGER=cat.
- Keep `df -g /` at 40 GiB free or more. If it drops below, pause and delete your own finished targets first.
- Landing on bd/main: `until mkdir /tmp/theuth-merge.lock 2>/dev/null; do sleep 10; done`; git fetch bd; merge bd/main; `git push bd HEAD:main`; then `rmdir /tmp/theuth-merge.lock` on every path. Never delete someone else's lock.
- Never run `just release`, tag, or touch release workflows. A release v2.49.0 CI run is in flight, and other workers are landing small fixes on main.
- A test that fails, then passes alone twice, is a load flake: one line in the report, no fix.
- Wire changes must be additive: run `just wire-schema-accept` and check that the fixture diff adds only.
- Gates before landing: cargo test for the touched crates with --no-fail-fast; `cargo clippy` on them with `--tests --no-deps -D warnings`; `cargo check -p theuth --bin t`; `just check-ios`; and if the UI changed, `bun run check` and vitest for the touched files in crates/desktop/ui.

Your lane does NOT land on bd/main. When the gates pass for your crate(s): commit, `git push bd th/office-pptx`,
then stop. (`just check-ios` and `cargo check -p theuth --bin t` still run in your worktree before pushing.)
Delete /tmp/office-pptx-target only if your report says the branch is pushed and green.

REPORT: send ONLY one final message, no progress or "waiting" messages. It holds: branch + head sha, what works
(per format and op), test counts (passed/failed/ignored) and clippy/check-ios results as you read them, the
evidence files under /tmp/office-evidence/pptx/, deviations from the contract (and why), shared-file changes you
need, and what is unverified.
