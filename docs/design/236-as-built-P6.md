# 236 — Native 3D layer: As-Built Notes (P6)

Lane: **P6** (hardening, system skill, third-party notices, as-built integration notes).
Companion design: [`236-3d-layer.md`](./236-3d-layer.md) (§5, §9, §11, §13 P6, §14).
Companion contract: [`236-3d-layer-contract.md`](./236-3d-layer-contract.md) (rev 1, §4, §12 row P6).

---

## 1. Deliverables Implemented

### 1.1 System skill — `skills/system/forma/SKILL.md` (216 lines, ≤ 400-line target)
- Follows the YAML front-matter schema parsed by `crates/agent/src/skills.rs` (`name: forma`, `description: ...`) and the voice/conventions of existing bundled skills (`crates/decks/decks.md`, `crates/theuth/harness.md`).
- Covers in order:
  1. **When to use 3D and when NOT to** (2D charts/tables/mermaid first; explicit non-goals: no B-rep fillets, no sketcher/constraints, no assembly mates, no animation/rigging/physics, faceted `.step`).
  2. **All four Python-only (`DIRECT = false`, `Risk::ReadOnly`) runtime tools** (`model_eval`, `model_render`, `model_export`, `scene3d_build`) with exact contract §4 arguments, uniform `Receipt` fields, worked Python calls, and the `render=True` visual iteration loop (`render=False` for parameter sweeps, `base=<id>` for `load("base.glb")`).
  3. **Forma-Pipe language cheat-sheet** distilled from `/tmp/forma-scout` (`SKILL.md`, `llms.txt`, `docs/reference/language-and-formats.md`, `grammar/forma_pipe.gbnf`, and `forma-native spec`): Z-up & `units(...)`, primitives, booleans (including batch `at=[...]`), semantic edge/face selectors, relational placement (`on`, `align`, `align_z0`), materials, spatial queries (`section`, `clearance`), `del("helper")` cleanup, modeling rules, and `agent.three_d` caps/refusals.
  4. **Three worked Forma-Pipe examples**, all verified directly against `/tmp/forma-scout/out/forma-native eval --strict` (`WT=ok NM=0 B=0`):
     - Brushed-steel 5-hole mounting flange (`units("mm")`, batch `cut`, `section`) — `OK [9.85ms] parts=1 unit=mm`, `V=330 F=676 WT=ok NM=0 B=0 g=5`, `loops=6`.
     - Beveled hollow enclosure with lid (`bevel(vertical, ...)`, `shell`, `on(..., gap=1.5)`, `clearance`) — `OK [1.21ms] parts=2 unit=mm`, `CLEAR min_dist=1.5000`.
     - Helical threaded hex bolt (`cyl(..., segs=6)`, `thread`, `align_z0(0.38)`, overlapping `add`, `del("head")`/`del("shank")`) — `OK [7.06ms] parts=1`, `V=1354 F=2704 WT=ok NM=0 B=0 g=0`.
  5. **`.scene3d` data-visualization spec** (`v: 1`, camera bounds, all 7 layer kinds and caps, hex & `{by, ramp}` colors, finite-numbers rule, graph `pos` rule for PNG rendering, and 3 recipes).
  6. **Showing results** (`show(path=...)`, json-render `Model3D`/`Scene3D` with exact contract §7 props, ```` ```model3d ```` fenced blocks, plus Deck `model_3d` sections and whiteboard `model` cards).
- Verified zero MCP mentions (`rg -i mcp` returns no matches).

### 1.2 Third-party notices & license audit — `THIRD-PARTY-NOTICES` (append-only)
- Appended formatted notice blocks matching the file's existing `====` / `Used by:` / `----` / full-text structure for:
  - `forma-core 0.4.2` & `forma-lang 0.4.2` — `GPL-3.0-or-later`, `<https://github.com/wrong-nebula/forma>`, rev `eb7d3ac126e2fe564b49c92ff3a7d75a69d7807e` (verbatim GPLv3 text from upstream `LICENSE`).
  - `wgpu 30.0.2` (exact locked version in `Cargo.lock`) — `MIT OR Apache-2.0`, `<https://github.com/gfx-rs/wgpu>`.
  - Desktop UI 3D viewer packages (`crates/desktop/ui/package.json` / installed `node_modules`):
    - `three 0.187.0` (`MIT`, `<https://github.com/mrdoob/three.js>`)
    - `@react-three/fiber 9.8.2` (`MIT`, `<https://github.com/pmndrs/react-three-fiber>`)
    - `@react-three/drei 10.7.9` (`MIT`, `<https://github.com/pmndrs/drei>`)
    - `d3-force-3d 3.0.8` (`MIT`, `<https://github.com/vasturiano/d3-force-3d>`)
- **`deny.toml` and `about.toml` audit:**
  - Both `deny.toml` (`[licenses].allow`, lines 11, 21, 23) and `about.toml` (`accepted`, lines 5, 14, 16) **already allow `"GPL-3.0-or-later"`, `"MIT"`, and `"Apache-2.0"`**. Neither file required editing.
  - Note: `cargo-deny` and `cargo-about` are not installed in this environment. Before cutting a release, the Integrator should run `cargo deny check licenses` (to verify all `wgpu` 30.0.2 transitive crates pass) and `scripts/third-party-notices.sh` (ensuring the Desktop UI JS 3D notices section is preserved, since `cargo-about` scans `Cargo.lock` only).

### 1.3 Deterministic fuzz & cap-refusal suite — `crates/theuth-3d/tests/fuzz_scene3d.rs`
- Zero new crate dependencies; uses an inline seeded `XorShift64` generator.
- `theuth_3d::spec` (`parse`, `parse_artifact`, `serialize`, `validate`, `validate_for_png`) was already public in the worktree (landed by P3), so all tests target the real public API without feature gating or stubs.
- Four tests:
  1. `fuzz_scene3d_json_2000_cases`: 2,000 deterministic cases across all 7 layer kinds (valid round-trips, structured JSON mutations, raw byte/UTF-8/nesting/truncation fuzzing, and direct non-finite `NaN`/`±Inf` struct validation). Asserts zero panics, strict adherence to every contract §2 cap on accepted specs, non-empty `SpecError` messages on rejections, and `< 15 s` total runtime.
  2. `fuzz_forma_scripts_2000_cases`: 2,000 deterministic `Dialect::Pipe` and `Dialect::Compact` scripts (1,880 through `FormaKernel::eval_observed` + `catch_unwind`, 120 through `ThreeD::eval_script`), mixing valid parametric parts, byte/line mutations, token soup, `load(...)` sandbox probes, and extreme numeric dimensions. Asserts zero panics (`KernelError::Panic` never returned), bounded per-case and total runtime, finite vertices, valid triangle indices, and `tris <= max_faces_per_part` on every `Ok(Model)`.
  3. `skill_worked_examples_evaluate_cleanly_in_theuth_3d`: runs all three worked Forma-Pipe scripts from `skills/system/forma/SKILL.md` through `ThreeD::eval_script(..., strict_manifold: true)` and `export_model(..., Format::Glb)`, asserting `WT=ok`, `NM=0`, expected part counts (`1`, `2`, `1`), and `glTF` magic.
  4. `all_config_and_spec_caps_produce_actionable_refusals`: proves refusal behavior and actionable refusal text for `enabled = false`, `allow_fs_import = false` (`load("secret.glb")`), `max_statements`, `max_faces_per_part`, `evals_per_min`, `eval_ms` + `max_zombies`, `glb_max_bytes` (`"reduce faces"`), `png_max_bytes`, `scene_max_bytes` (inline 256 KiB and artifact 1 MiB), and every `.scene3d` layer cap (`MAX_LAYERS`, `MAX_POINTS`, `MAX_SEGMENTS`, `MAX_TRIANGLES`, `MAX_SURFACE`, `MAX_NODES`, `MAX_EDGES`, `MAX_BARS`, `MAX_LABELS`).

---

## 2. Integrator Action Items (Files Outside P6 Ownership)

1. **Register `skills/system/forma/SKILL.md` for installation into `~/.theuth/skills`:**
   - `crates/agent/src/skills.rs` discovers both `<data_dir>/skills/*.md` and `<data_dir>/skills/<dir>/SKILL.md`, while bundled skills are installed at startup by `first_run` in `crates/theuth/src/main.rs#L1660-L1688` (binary-owned `include_str!` entries like `decks::DECKS_SKILL` and `surface::visualize_skill()`).
   - **One-line registration needed:** expose `pub const FORMA_SKILL: &str = include_str!("../../../skills/system/forma/SKILL.md");` from `crates/theuth-3d/src/lib.rs` (or `crates/theuth/src/main.rs`) and add `("forma.md", theuth_3d::FORMA_SKILL.to_owned())` to the `first_run` array in `crates/theuth/src/main.rs#L1665-L1683` (plus a `first_run` smoke test mirroring `first_run_installs_and_registers_decks_builtin_skill`), **or** install it in `ThreeDPlugin::start` (`crates/theuth-3d/src/lib.rs`) when `agent.three_d.enabled` is true.
2. **Fix cross-lane exhaustive `PictureLang::Model3d` match in `crates/artifact/src/export_bundle.rs:743`:**
   - P4 added `PictureLang::Model3d` to `crates/surface/src/pictures.rs:40`.
   - `crates/artifact/src/export_bundle.rs:742-748` (`diagram_source_ext`, owned by P1, already closed) has an exhaustive `match lang` missing `PictureLang::Model3d => "scene3d"` (or `"model3d"`). This currently prevents `crates/artifact` — and therefore `crates/theuth-3d` tests — from compiling until wired.
   - `crates/artifact/src/snapshot.rs:71` (`impl From<PictureLang> for FenceLang`) was also mid-edit by P4 during our test runs (P4 modified `snapshot.rs` immediately after our second retry).
3. **Document `agent.three_d` in `crates/theuth/harness.md`:**
   - Mentioned in design §13 P6 but outside this lane's prompt-owned file list; left untouched. Add under `agent:` in `crates/theuth/harness.md`:
     ```yaml
     three_d: {enabled: true, max_statements: 512, max_faces_per_part: 50000, eval_ms: 2000, max_zombies: 2, concurrent: 2, evals_per_min: 30, glb_max_bytes: 16777216, png_max_bytes: 4194304, scene_max_bytes: 262144, renderer: auto, preview_size: 1024, appearance: auto}
     ```
4. **Re-run P6 Rust test gate once `crates/artifact` compiles:**
   - `cargo test -p theuth-3d --test fuzz_scene3d -- --test-threads=4`
   - `cargo clippy -p theuth-3d --all-targets --no-deps`

---

## 3. Contract / Design Mismatches Observed

- **`skills/system/run-workflow/SKILL.md` absent:** The prompt referenced `skills/system/run-workflow/SKILL.md` for front-matter conventions, but no `skills/` directory existed in the repository (bundled skills currently live beside their owning crates, e.g. `crates/decks/decks.md`, `crates/theuth/harness.md`). Created `skills/system/forma/SKILL.md` at the exact contract §12 path using `crates/agent/src/skills.rs`'s `FrontMatter` (`name`, `description`).
- **Cross-lane compile break on `PictureLang::Model3d`:** Adding `PictureLang::Model3d` in P4 (`crates/surface/src/pictures.rs`) requires updating `diagram_source_ext` in `crates/artifact/src/export_bundle.rs:743`, which belongs to P1's ownership row rather than P4's.

---

## 4. Verification Log

| Check | Outcome | Notes |
|---|---|---|
| `wc -l skills/system/forma/SKILL.md` & `rg -i mcp` | **PASS** | 216 lines (≤ 400); 0 MCP matches |
| `/tmp/forma-scout/out/forma-native eval --strict` on all 3 skill examples extracted directly from `skills/system/forma/SKILL.md` | **PASS** | Example 1 (`flange`, 9.85 ms, `WT=ok NM=0`), Example 2 (`base`+`lid`, 1.21 ms, `CLEAR min_dist=1.5000`), Example 3 (`bolt`, 7.06 ms, `WT=ok NM=0`) |
| `cargo test -p theuth-3d --test fuzz_scene3d -- --test-threads=4` (attempt 1, under `/tmp/theuth-build.lock`) | **BLOCKED (external)** | Failed compiling dependency `crates/surface` (P4 WIP raw-string literals at `pictures.rs:632`, `prompt.rs:155`, `render.rs:1960`, `slack.rs:819`) |
| `cargo test -p theuth-3d --test fuzz_scene3d -- --test-threads=4` (attempt 2 after 10 min wait, under `/tmp/theuth-build.lock`) | **BLOCKED (external)** | `surface`, `wgpu`, `forma-core`, `forma-lang` all compiled cleanly; failed compiling dependency `crates/artifact` (`E0004: non-exhaustive patterns: PictureLang::Model3d not covered` at `crates/artifact/src/export_bundle.rs:743` and `crates/artifact/src/snapshot.rs:71`) |
| `cargo clippy -p theuth-3d --all-targets --no-deps` | **DEFERRED** | Same `crates/artifact` upstream compile block |
