You are an omp worker building one lane of theuth's native Microsoft Office support (task T-464).
Repo: /Users/sky/Develop/skymoore/theuth (remote `bd` = BaseDatum/Theuth). Never edit the owner's checkout at that path.
Your worktree: /Users/sky/Develop/skymoore/theuth-wt/office-exports on branch th/office-exports. If it does not exist yet, create it:
  cd /Users/sky/Develop/skymoore/theuth && git fetch bd && git worktree add -b th/office-exports /Users/sky/Develop/skymoore/theuth-wt/office-exports bd/th/office-contract
If it exists (you are a continuation worker), `cd` into it, read `git log --oneline bd/th/office-contract..HEAD` and the
lane's WIP notes in the last commit message, and resume.

READ FIRST: docs/design/office-formats-contract.md (the contract: libraries, specs, edit ops, registry ids, tests,
evidence, gates). Then read crates/formats/src/lib.rs (the Format trait, Ctx, OpResult, edit_target) and one existing
family for the pattern: crates/formats-drawio (lib.rs register, tests/ with fixtures) or crates/formats-sched.
Libraries: use only the crates and versions the contract names; check their docs on docs.rs (primary source) for
the API instead of guessing. Do not add a dependency outside your Cargo.toml block; if you must, MIT/Apache/BSD/
Zlib only, and say so in the report.

YOU OWN ONLY: crates/office-export/**, crates/artifact/src/export.rs, the doc_export parts of crates/artifact/src/tools.rs, crates/artifact/Cargo.toml, crates/desktop/ui/src/components/notes/ExportMenu.tsx and ExportMenu.test.ts, and the generated wire fixtures/bindings that `just wire-schema-accept` / the bindings generator rewrite for ExportFormat.
Do not edit any other file. If a shared file needs a change, put the exact change in your final report.
Keep every signature in the skeleton (you may add functions).

TIME: you are cut off at about 3600 s. Commit early and often (`git -c commit.gpgsign=false commit`), at least
every 15 minutes, with messages saying what works and what is next, so a continuation worker can resume from git.
At about 45 minutes stop adding features: make the gates pass on what exists, commit, push, report.

WORK (contract §8):
1. `office_export::markdown_to_docx(title, md, assets)` with docx-rs and pulldown-cmark: headings → Heading1..6
   (styles defined), paragraphs with bold/italic/code/links, nested lists, GFM tables, fenced code (monospace,
   shaded), block quotes, images from `assets` by name (PNG/JPEG; sized to page width), horizontal rules →
   page-friendly separators. `markdown_to_pptx(title, md, assets)` with ppt-rs (features ["pdf-native"]): a
   title slide, one slide per `##` section (bullets from lists/paragraphs, tables, images, code as monospace),
   overflow split into continuation slides. Must not panic on any markdown.
2. `ExportFormat::{Docx, Pptx}` (serde `docx`/`pptx`) in crates/artifact/src/export.rs, wired through
   export_doc_gated like Pdf (ext, bytes, the same print assets the UI sends for PDF: diagrams rendered as images;
   look at how Pdf uses `assets` and the board/note markdown, including board excerpts and json-render blocks
   which arrive as assets). Update the doc_export tool description and its `format` doc to list docx and pptx.
   Wire change is additive: run `just wire-schema-accept` and confirm the fixture diff only adds.
3. UI: ExportMenu.tsx gains "Word (.docx)…" and "PowerPoint (.pptx)…" (EXT map; docx/pptx get the same
   exportAssets as pdf); extend ExportMenu.test.ts.
4. Decks (DocKind::Deck) → pptx is a stretch; skip unless trivial and say so.
TESTS: office-export unit tests (every markdown construct; the docx and pptx read back by theuth's reader
`tools::doc::to_markdown` as a dev-dependency, asserting headings, table cells, list items and an image
reference survive; structure check §9c), artifact export tests for format docx and pptx on a note and on a board
fixture (sections, an excerpt, a diagram asset) keeping structure, ExportMenu vitest.
EVIDENCE: /tmp/office-evidence/exports/note.docx, board.docx, board.pptx + `qlmanage -t -s 1200 -o
/tmp/office-evidence/exports …` PNGs.
GATES: `cargo test -p office-export -p artifact --no-fail-fast`, `cargo clippy -p office-export -p artifact
--tests --no-deps -- -D warnings`, `cargo check -p theuth --bin t`, `just check-ios` (artifact is on iOS:
office-export must compile for aarch64-apple-ios), `just wire-schema-accept` additive check, and in
crates/desktop/ui `bun run check` plus `bunx vitest run src/components/notes/ExportMenu.test.ts`.

MACHINE RULES (333 is shared; follow verbatim):
- Every cargo command takes a slot: `SLOT=""; while [ -z "$SLOT" ]; do for i in 1 2 3 4 5; do mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break; done; [ -z "$SLOT" ] && sleep 15; done`, then `rmdir /tmp/theuth-fmt-slot-$SLOT` on every exit path.
- CARGO_BUILD_JOBS=4. Use your own CARGO_TARGET_DIR=/tmp/office-<lane>-target and delete it when the lane has landed or been merged. Set PAGER=cat.
- Keep `df -g /` at 40 GiB free or more. If it drops below, pause and delete your own finished targets first.
- Landing on bd/main: `until mkdir /tmp/theuth-merge.lock 2>/dev/null; do sleep 10; done`; git fetch bd; merge bd/main; `git push bd HEAD:main`; then `rmdir /tmp/theuth-merge.lock` on every path. Never delete someone else's lock.
- Never run `just release`, tag, or touch release workflows. A release v2.49.0 CI run is in flight, and other workers are landing small fixes on main.
- A test that fails, then passes alone twice, is a load flake: one line in the report, no fix.
- Wire changes must be additive: run `just wire-schema-accept` and check that the fixture diff adds only.
- Gates before landing: cargo test for the touched crates with --no-fail-fast; `cargo clippy` on them with `--tests --no-deps -D warnings`; `cargo check -p theuth --bin t`; `just check-ios`; and if the UI changed, `bun run check` and vitest for the touched files in crates/desktop/ui.

Your lane does NOT land on bd/main. When the gates pass for your crate(s): commit, `git push bd th/office-exports`,
then stop. (`just check-ios` and `cargo check -p theuth --bin t` still run in your worktree before pushing.)
Delete /tmp/office-exports-target only if your report says the branch is pushed and green.

REPORT: send ONLY one final message, no progress or "waiting" messages. It holds: branch + head sha, what works
(per format and op), test counts (passed/failed/ignored) and clippy/check-ios results as you read them, the
evidence files under /tmp/office-evidence/exports/, deviations from the contract (and why), shared-file changes you
need, and what is unverified.
