You are an omp worker building one lane of theuth's native Microsoft Office support (task T-464).
Repo: /Users/sky/Develop/skymoore/theuth (remote `bd` = BaseDatum/Theuth). Never edit the owner's checkout at that path.
Your worktree: /Users/sky/Develop/skymoore/theuth-wt/office-xlsx on branch th/office-xlsx. If it does not exist yet, create it:
  cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/office-xlsx /Users/sky/Develop/skymoore/theuth-wt/office-xlsx bd/th/office-contract
If it exists (you are a continuation worker), `cd` into it, read `git log --oneline bd/th/office-contract..HEAD` and the
lane's WIP notes in the last commit message, and resume.

READ FIRST: docs/design/office-formats-contract.md (the contract: libraries, specs, edit ops, registry ids, tests,
evidence, gates). Then read crates/formats/src/lib.rs (the Format trait, Ctx, OpResult, edit_target) and one existing
family for the pattern: crates/formats-drawio (lib.rs register, tests/ with fixtures) or crates/formats-sched.
Libraries: use only the crates and versions the contract names; check their docs on docs.rs (primary source) for
the API instead of guessing. Do not add a dependency outside your Cargo.toml block; if you must, MIT/Apache/BSD/
Zlib only, and say so in the report.

YOU OWN ONLY: crates/formats-office/src/xlsx/**, crates/formats-office/tests/xlsx*.rs, crates/formats-office/tests/fixtures/xlsx/**, the `# --- lane xlsx ---` block of crates/formats-office/Cargo.toml (plus a dev-dependency line `tools = { workspace = true }` if absent; the docx/pptx lanes may add the same line, which merges trivially).
Do not edit any other file. If a shared file needs a change, put the exact change in your final report.
Keep every signature in the skeleton (you may add functions).

TIME: you are cut off at about 3600 s. Commit early and often (`git -c commit.gpgsign=false commit`), at least
every 15 minutes, with messages saying what works and what is next, so a continuation worker can resume from git.
At about 45 minutes stop adding features: make the gates pass on what exists, commit, push, report.

WORK (contract §5 xlsx spec, §6 xlsx ops, §7 xlsx/xlsb/xls rows):
1. `xlsx::create(spec, out)` with rust_xlsxwriter: sheets, typed cells, formulas, per-cell/column number formats,
   styles, header_style, merges, freeze panes, column widths, autofilter, tables, charts (column, bar, line, pie,
   doughnut, scatter, area), document properties; `.xltx` output when `out` ends so (template content type).
   `spec_schema()` returns a real JSON Schema of the spec with descriptions.
2. Registry formats `xlsx` (xlsx/xlsm/xltx/xltm), `xlsb`, `xls` via calamine: inspect (sheets, dimensions,
   defined names, tables, chart count, has_macros), query ({sheet?, range?, header?, limit?} → rows, capped by
   ctx.max_rows with truncated), render (a sheet range → PNG table via the formats table/render helpers),
   convert (csv per sheet, json, xlsx values-only from xls/xlsb/xlsm with a warning that macros are dropped,
   png), diff (cell-level changes between two workbooks).
3. `edit` for xlsx/xlsm/xltx/xltm with umya-spreadsheet, every op in §6; respect formats::edit_target. Prove in
   tests that styles on untouched cells, other sheets, defined names and an xlsm's vbaProject.bin survive.
TESTS (crates/formats-office/tests/xlsx.rs and friends): create the acceptance workbook (formulas, number formats,
a table, a column chart, freeze panes, widths), then read it back with calamine AND theuth's reader
(`tools::doc::to_markdown`, xlsx Format) and assert cells/formula results text; structure check (§9c); every
registry op on a small committed or generated xls/xlsb fixture (generate xlsb/xls fixtures only if you cannot;
otherwise commit tiny ones with SOURCES.md); every edit op; malformed input returns Err, never panics.
EVIDENCE: write the acceptance workbook to /tmp/office-evidence/xlsx/acceptance.xlsx and run
`qlmanage -t -s 1200 -o /tmp/office-evidence/xlsx /tmp/office-evidence/xlsx/acceptance.xlsx` (Quick Look PNG).
GATES for your lane: `cargo test -p formats-office --no-fail-fast`, `cargo clippy -p formats-office --tests
--no-deps -- -D warnings`, `cargo check -p theuth --bin t`, `just check-ios`.

MACHINE RULES (333 is shared; follow verbatim):
- Every cargo command takes a slot: `SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done`, then `rmdir /tmp/theuth-fmt-slot-$SLOT` on every exit path.
- CARGO_BUILD_JOBS=4. Use your own CARGO_TARGET_DIR=/tmp/office-<lane>-target and delete it when the lane has landed or been merged. Set PAGER=cat.
- Keep `df -g /` at 40 GiB free or more. If it drops below, pause and delete your own finished targets first.
- Landing on bd/main: `until mkdir /tmp/theuth-merge.lock 2>/dev/null; do sleep 10; done`; git fetch bd; merge bd/main; `git push bd HEAD:main`; then `rmdir /tmp/theuth-merge.lock` on every path. Never delete someone else's lock.
- Never run `just release`, tag, or touch release workflows. A release v2.49.0 CI run is in flight, and other workers are landing small fixes on main.
- A test that fails, then passes alone twice, is a load flake: one line in the report, no fix.
- Wire changes must be additive: run `just wire-schema-accept` and check that the fixture diff adds only.
- Gates before landing: cargo test for the touched crates with --no-fail-fast; `cargo clippy` on them with `--tests --no-deps -D warnings`; `cargo check -p theuth --bin t`; `just check-ios`; and if the UI changed, `bun run check` and vitest for the touched files in crates/desktop/ui.

Your lane does NOT land on bd/main. When the gates pass for your crate(s): commit, `git push bd th/office-xlsx`,
then stop. (`just check-ios` and `cargo check -p theuth --bin t` still run in your worktree before pushing.)
Delete /tmp/office-xlsx-target only if your report says the branch is pushed and green.

REPORT: send ONLY one final message, no progress or "waiting" messages. It holds: branch + head sha, what works
(per format and op), test counts (passed/failed/ignored) and clippy/check-ios results as you read them, the
evidence files under /tmp/office-evidence/xlsx/, deviations from the contract (and why), shared-file changes you
need, and what is unverified.
