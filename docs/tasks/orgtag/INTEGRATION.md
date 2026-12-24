# Org Tag (`org:`) — Integrator Runbook (Machine 333)

This guide is for the integrator merging lanes `L1-roster-core`, `L2-agent-tools`, `L3-ui-agents-view`, and `L4-ui-agent-forms` onto `bd/main` and verifying the feature end to end on macOS machine 333.

Plan & contract: `docs/design/255-orgtag-plan.md`.

---

## 1. Machine 333 Hygiene & Slot Discipline

Machine 333 is shared across swarms. Before EVERY cargo / just / bun-heavy command, acquire a build slot:

```sh
SLOT=""; while [ -z "$SLOT" ]; do
  for i in 1 2 3 4 5; do
    mkdir /tmp/theuth-fmt-slot-$i 2>/dev/null && SLOT=$i && break
  done
  [ -z "$SLOT" ] && sleep 15
done
trap 'rmdir /tmp/theuth-fmt-slot-$SLOT' EXIT
```

Environment defaults:
- `CARGO_BUILD_JOBS=4`
- `CARGO_TARGET_DIR=/tmp/orgtag-integrate-target`
- `PAGER=cat`
- `git -c commit.gpgsign=false`
- Keep `>= 60 GiB` free (`df -g /`); remove `/tmp/orgtag-integrate-target` once merged and verified.
- Never touch `~/.theuth`, the owner's live running engine, or `/Users/sky/Develop/skymoore/theuth`.

---

## 2. Merge Order

1. Start from an integration worktree branched off `plan-orgtag` (rebased onto latest `bd/main` first; if `Cargo.lock` conflicts, take `bd/main`'s and re-resolve).
2. Merge lanes in order (all owned files are disjoint, so merges should be clean):
   - `L1-roster-core`
   - `L2-agent-tools`
   - `L3-ui-agents-view`
   - `L4-ui-agent-forms`
3. Verify no `todo!("implemented by L1-roster-core")` or `TODO: L3-ui-agents-view` stubs remain:
   ```sh
   rg -n "implemented by L1-roster-core|TODO: L3-ui-agents-view" crates/
   ```
   Expected: zero matches.

---

## 3. Exact Build, Schema & Test Commands

Run each heavy command inside a machine slot with `CARGO_BUILD_JOBS=4` and `CARGO_TARGET_DIR=/tmp/orgtag-integrate-target`:

### 3.1 Rust unit & integration tests + clippy
```sh
CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=/tmp/orgtag-integrate-target \
  cargo test -p roster --lib && \
CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=/tmp/orgtag-integrate-target \
  cargo test -p app --lib agent_draft && \
CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=/tmp/orgtag-integrate-target \
  cargo clippy -p roster -p app --tests --no-deps -- -D warnings
```

Key Rust tests to verify pass:
- `roster::org::tests::*` (trim, empty → None, control chars refused, >64 chars refused, exact 64 chars allowed, casing preserved)
- `roster::file::tests::*` (`org:` unquoted & quoted parse, `render_parse_round_trip` with `org`, `org` with special chars `:` / `#`, `org` omitted when `None`)
- `roster::types::tests::agent_file_json_round_trip_every_field` (`org` round-trips; omitted when `None`)
- `roster::tests::*` (`put_theuth` refuses `org` change; `PutAgent` normalizes & persists `org`; `ListAgents` and `ListEngineAgents` return `org`)
- `roster::tools::tests::*` (`org` in `file_of`, `merge_onto` preserve/update/clear-with-`""`, `agent_put_schema_documents_clear_values` includes `org`)
- `roster::tests::desk_roster_edits::*` (`agent_put` create/edit/clear `org`, `agent_propose` with `org`, `agents_list` text & structured JSON include `org`)
- `app::agent_draft::tests::*` (`org` validation, card meta `org \`...\``, replace clear instructions mention `org`)

### 3.2 OpenRPC Wire Schema & TypeScript Bindings Regeneration (REQUIRED)
Adding `org` to `AgentFile` changes the OpenRPC wire schema additively (`method.roster.{input,output,receiver}.AgentFile`). Regenerate the committed wire fixtures and desktop TS bindings:

```sh
CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=/tmp/orgtag-integrate-target \
  just wire-schema-accept && \
just ts
```

Verify the git diff on `crates/theuth/tests/fixtures/wire/openrpc-v1.json`:
- `org` appears under `method.roster.input.AgentFile`, `method.roster.output.AgentFile`, and `method.roster.receiver.AgentFile` as `type: ["string", "null"]`.
- `org` is **NOT** in any `"required"` array (strictly additive / optional).
- `crates/theuth/tests/fixtures/wire/methods.json` is unchanged (no new RPC methods).

### 3.3 Full `theuth` Binary Check + iOS Rust Check
```sh
CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=/tmp/orgtag-integrate-target \
  cargo check -p theuth --bin t && \
CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR=/tmp/orgtag-integrate-target \
  just check-ios
```

### 3.4 UI Typecheck & Vitest Suite (Desktop / Web / iOS shared UI)
```sh
cd crates/desktop/ui && \
bun run check && \
bunx vitest run \
  src/components/agents/org-groups.test.ts \
  src/components/agents/AgentsView.org.test.tsx \
  src/components/agents/AgentDetail.org.test.tsx \
  src/components/agents/AgentDetail.root.test.ts \
  src/components/agents/AgentDetail.reportsTo.test.ts \
  src/components/agents/AgentDetail.environments.test.ts \
  src/components/agents/AgentDetail.suggestions.test.ts \
  src/components/agents/HealthPopover.test.tsx \
  src/components/agents/OrgChart.test.ts \
  src/components/agents/tree.test.ts \
  src/components/agents/wizard.test.ts \
  src/components/tasks/home.test.ts
```

### 3.5 Swift `TheuthKit` Package Tests (macOS Companion)
```sh
cd crates/desktop/companion && swift test --filter TheuthKitTests
```

---

## 4. Live End-to-End Demonstration

Run against a throwaway data dir (never `~/.theuth`!):

```sh
DEMO_DIR=$(mktemp -d /tmp/orgtag-demo-XXXXXX)
mkdir -p "$DEMO_DIR/agents"
```

### Step 1 — Seed realistic multi-org roster files (mirroring T-876)
Write 4 files into `$DEMO_DIR/agents/`:
- `cos-4aday.md`:
  ```markdown
  ---
  title: Chief of Staff (4aDay)
  org: 4aDay
  ---
  Coordinate 4aDay work.
  ```
- `eng-4aday.md`:
  ```markdown
  ---
  title: Engineer (4aDay)
  reports_to: cos-4aday
  org: 4aDay
  ---
  Build 4aDay features.
  ```
- `pm-gsc.md`:
  ```markdown
  ---
  title: PM (GSC)
  org: gsc
  ---
  Coordinate GSC roadmap.
  ```
- `usage-watch.md`:
  ```markdown
  ---
  title: Usage Watch
  ---
  Watch usage across harnesses.
  ```

### Step 2 — Start isolated engine & inspect RPC output
Start the built `t` binary pointing at `--data-dir "$DEMO_DIR"` on an ephemeral port and call `agents_list` and `agent_get("eng-4aday")`:
- **Expected `agents_list` output:**
  - All 5 agents load with `status: "idle"` (zero `Invalid` entries — previously `org: gsc` failed with `unknown field 'org'`).
  - `cos-4aday` and `eng-4aday` carry `"org": "4aDay"`.
  - `pm-gsc` carries `"org": "gsc"`.
  - `usage-watch` and `theuth` omit `"org"` (not `null`, absent on wire).
- **Expected `agent_put` edit:**
  - Call `agent_put` setting `pm-gsc`'s `org` to `"GSC"` → `cat "$DEMO_DIR/agents/pm-gsc.md"` shows `org: "GSC"` in front matter; `agent_get("pm-gsc")` returns `"org": "GSC"`.
  - Call `agent_put` clearing `pm-gsc`'s `org` to `""` / omitted → `org:` line is removed from `pm-gsc.md`.

### Step 3 — Verify UI across Desktop/Web and Mobile/iOS viewports
Open the UI pointed at the demo engine at `/agents`:
1. **Desktop / Web wide viewport (1280×800):**
   - View defaults to **Groups** (3-way toggle: `Groups` \| `Org chart` \| `List`).
   - Three collapsible sections appear in exact order:
     1. `4aDay` (`2`) — cards for `Chief of Staff (4aDay)` and `Engineer (4aDay)`, each showing the `4aDay` `OrgBadge`.
     2. `GSC` (`1`) — card for `PM (GSC)` showing the `GSC` `OrgBadge`.
     3. `Ungrouped` (`2`) — cards for `theuth` and `Usage Watch` with no `OrgBadge`.
   - Clicking `4aDay` header collapses its cards and sets `aria-expanded="false"`; reloading the page keeps `4aDay` collapsed (`localStorage['theuth.agents-org-collapsed']`).
   - Switching to **List** shows the same 3 collapsible headers with `Engineer (4aDay)` indented under `Chief of Staff (4aDay)` inside `4aDay`, and `Usage Watch` indented under `theuth` inside `Ungrouped`.
   - Switching to **Org chart** shows the full pan/zoom `reports_to` tree (`theuth` → `cos-4aday` → `eng-4aday`, `pm-gsc`, `usage-watch`) with `OrgBadge` pills on tagged cards.
2. **Mobile / iOS narrow viewport (390×844 or iOS Simulator):**
   - Automatically renders the collapsible grouped List with 44px touch-height section headers (`4aDay (2)`, `GSC (1)`, `Ungrouped (2)`).
3. **Zero-org fallback check:**
   - Remove `org:` from all 4 files (hot reload or restart).
   - Reload `/agents`: view reverts to the 2-way toggle (`Org chart` \| `List`), no group headers, no `"Ungrouped"` section, no `OrgBadge`.
4. **Edit via UI:**
   - Open `/agents/usage-watch/runtime`, enter `Ops` in **Organisation**, click **Save changes** → `usage-watch.md` on disk gains `org: "Ops"`; `/agents` immediately shows an `Ops (1)` section.

Clean up `$DEMO_DIR` when done.

---

## 5. Known Risks & Watchpoints

1. **Exhaustive `AgentFile` / `AgentProposeArgs` struct literals outside touched crates:**
   - All workspace occurrences were grepped during planning (`crates/roster/src/{types,file,lib,tools,attention}.rs`, `crates/roster/src/tests/{desk_roster_edits,agent_environments,agent_limits}.rs`, `crates/app/src/agent_draft.rs`). If another concurrent branch merged onto `bd/main` added a new `AgentFile { ... }` or `AgentProposeArgs { ... }` literal, add `org: None` there during compile.
2. **Exact-key assertions in existing UI tests (`AgentDetail.root.test.ts`, `AgentDetail.reportsTo.test.ts`):**
   - Both tests assert `expect(Object.keys(sent).sort()).toEqual(Object.keys(before).sort())`. L4 must ensure untouched `org` does not inject an extra `org: undefined` key into `AgentDetail`'s draft state. Run both tests explicitly!
3. **Generated bindings prerequisite for `bun run check` / `vitest`:**
   - `crates/desktop/ui/src/rpc/bindings/` is gitignored and generated by `just wire-schema-accept && just ts`. Always run those two commands **before** `bun run check` or `vitest`, otherwise TypeScript will not see `AgentFile.org?: string | null`.
4. **`OrgChart` card height (`CARD.h = 112`):**
   - `OrgChart` places `OrgBadge` inline in the existing chip row (not as an extra stacked row) so cards stay within `CARD.h = 112` and SVG elbow edges do not clip behind cards. Verify visually on a card with `OrgBadge` + `ActivityChip` + `BudgetBar`.
5. **Dual-view `localStorage` edge case:**
   - If a user previously saved `theuth.agents-view = 'org'` before adding `org:` tags, opening `/agents` respects their explicit `'org'` choice (showing `OrgChart` with `OrgBadge`s and the new `Groups` toggle button right in the toolbar). When `localStorage` has no saved value, `/agents` opens in `Groups` view when `hasAnyOrg` is `true` and in `Org chart` view when `hasAnyOrg` is `false`.

---

## Integration result (2026-12-24)

Integrator: omp Opus 5.5, worktree `theuth-integ-1224` (branch `integ-1224` from `bd/main` 4f2ab27e0), machine 333.
Merged `plan-orgtag`, then `orgtag-l1` cb54ab908, `-l2` b506fefc1, `-l3` f23a547a5, `-l4` 9f8847a0b; all four merges were clean.
Runbook deviations, by the integration order: one shared warm target (`CARGO_TARGET_DIR=<worktree>/target`, `CARGO_BUILD_JOBS=6`), no `/tmp` slot loop.

### Checks

| Check | Result |
|---|---|
| lane stubs (`todo!(` / `TODO: L` in the changed code) | none |
| `cargo fmt -p roster -p app --check` | one rustfmt diff in `roster/src/org.rs` tests (L1); formatted |
| `cargo test -p roster --lib` | 286 passed, 0 failed |
| `cargo test -p app --lib agent_draft` | 7 passed, 0 failed |
| `cargo clippy -p roster -p app --tests --no-deps -- -D warnings` | clean |
| `just wire-schema-accept` | `openrpc-v1.json` +21 lines: `org: ["string","null"]` on the three `method.roster.{input,output,receiver}.AgentFile` schemas only, in no `required`; `methods.json` unchanged |
| `just ts-desktop` + `bun run check` (`tsc -b --noEmit`) | 0 errors (after `bun install` in `packages/apps`, whose missing `node_modules` caused unrelated errors) |
| vitest: the 12 runbook files | 12 files, 109 tests, 1 failure fixed (below) |
| vitest: all of `src/components/agents/` + `tasks/home.test.ts` | 25 files, 176 passed |
| `swift test --filter TheuthKitTests` (companion) | 24 passed |
| `cargo build -p theuth --bin t` | ok |
| `just check-ios` | see the commit message |

Test fixed: `org-groups.test.ts` "remote agents group into matching orgs…" expected `nodeOrg(X/lead) == '4aDay'`, but X/lead's own tag
is `'4aday'`. `nodeOrg` returns the node's own tag with its casing kept (design D2; `OrgBadge` shows the agent's own tag), while the
group header uses the canonical label (D8). The group key, label and count assertions are unchanged; only that row's expected value is corrected to `'4aday'`.

### Live demonstration (isolated engine, `--data-dir /tmp/orgtag-demo-*`, RPC 127.0.0.1:47611)

Note for anyone repeating this from inside a theuth session: the inherited `THEUTH_RPC__LISTEN` (the owner engine's port) and
`THEUTH_DATA_DIR` must be unset, or the engine collides with the owner's port. The debug `t` (3.4 GB) aborts at dyld
("map cache into shared region failed", the same >2 GiB issue `scripts/wire-schema.sh` documents), so the demo ran a `strip`ped, ad-hoc-signed copy.

`agents_list` over JSON-RPC, seeded with the runbook's four files:

```
  theuth       status=idle       org=(absent on wire)
  cos-4aday    status=idle       org='4aDay'
  eng-4aday    status=idle       org='4aDay'
  pm-gsc       status=idle       org='gsc'
  usage-watch  status=idle       org=(absent on wire)
```

`agent_put` with pm-gsc `org: "GSC"` wrote `org: "GSC"` to the file's front matter, and `agent_get` returned `"org": "GSC"`. `agent_put` with `org: null` removed the
`org:` line, and `agent_get` omitted the key. `"  Ops  "` was stored as `org: "Ops"`, `"   "` cleared it, and `"bad\u0007org"` was refused with
`-32602 org: control characters are not allowed`.

UI: Vite dev (`VITE_THEUTH_URL/TOKEN`) against that engine, in headless Chromium:
- 1280×800: radios `Groups | Org chart | List`, Groups selected by default. Sections in order `4aDay 2`, `GSC 1`, `Ungrouped 2`;
  `OrgBadge`s `4aDay`, `4aDay`, `GSC`, none on `theuth` or `Usage Watch`.
- Collapsing `4aDay` set `aria-expanded="false"`, and after a reload it stayed collapsed with `localStorage['theuth.agents-org-collapsed'] = ["4aday"]`.
- List view: the same three headers; Engineer is indented under Chief of Staff and Usage Watch under theuth. Org chart view: the
  `reports_to` tree with `4aDay` and `GSC` pills in the chip row, and cards that are not clipped.
- `/agents/usage-watch/runtime`: Organisation `Ops`, then Save changes, wrote `org: "Ops"` to `usage-watch.md`. `/agents` then showed
  `4aDay 2, GSC 1, Ops 1, Ungrouped 1`.
- 390×844: the grouped list with 44 px headers (`h=44` on each `[data-org-toggle]`).
- Zero-org fallback: with every `org:` line removed and the saved view cleared, the radios are `Org chart | List`, with no groups, no badges and no "Ungrouped".

The iOS Simulator was not run. The narrow viewport above is the shared UI's mobile layout.
