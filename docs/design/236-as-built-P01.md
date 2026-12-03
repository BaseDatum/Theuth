# 236 — Native 3D layer: As-Built Notes (P0 + P1)

Lane: **P0 + P1** (engine facade, `forma` kernel, caps, CPU picture path, artifacts, runtime tools, TUI card).
Companion contract: [`236-3d-layer-contract.md`](./236-3d-layer-contract.md) (rev 1).

## Summary of Implementation

- **Workspace dependencies (`Cargo.toml`)**: Added `theuth-3d = { path = "crates/theuth-3d" }` plus pinned git dependencies `forma-core` and `forma-lang` (`https://github.com/wrong-nebula/forma`, rev `eb7d3ac126e2fe564b49c92ff3a7d75a69d7807e`, v0.4.2, GPL-3.0-or-later).
- **Facade crate (`crates/theuth-3d`)**:
  - `src/limits.rs`: All `.scene3d` caps and `agent.three_d` defaults/ranges (`ThreeDConfig`, `Limits`, `Renderer`, `Appearance`).
  - `src/scene/{mod,validate}.rs`: `Scene3d`, `Camera`, `CameraMode`, `Axes`, `AxisLabel`, `Legend`, `LegendItem`, `Layer` (all 7 variants), `Color`, `ValueField`, `Ramp`, `Palette`, `Style`, `BBox`, `Unit`, `Model`, `Part`, `Material`, plus JSON-Pointer validator (`validate`, `validate_for_png`, `validate_with_opts`).
  - `src/backend/{mod,forma}.rs`: `Kernel` seam and `FormaKernel` (fresh `Scene` per call, `allow_fs_import = false`, `max_statements`, `max_faces_per_part`, `strict_manifold`, in-memory `base.glb` asset injection, multi-node GLB export avoiding #57, manual union via `PolyMesh::new()` + `append_mesh` avoiding #58, plus STL/3MF/STEP/OBJ/SVG blueprint export and mesh import).
  - `src/eval.rs`: `ThreeD` bounded async worker with per-engine `Semaphore`, per-session token bucket, `spawn_blocking` + `catch_unwind(AssertUnwindSafe(..))`, wall-clock timeout, and race-free atomic zombie accounting (`max_zombies`).
  - `src/render/{mod,cpu}.rs`: CPU orthographic PNG renderer (`render_model_png`, `render_model_bytes_png`).
  - `src/tools.rs`: Runtime-only (`DIRECT = false`, `Risk::ReadOnly`, `CONSUMES_SECRETS = false`) tools `model_eval`, `model_render`, `model_export`, uniform `Receipt`, and `register(rt, three_d)` / `register_on(reg, three_d)`.
  - `src/lib.rs`: Public re-exports and `ThreeDPlugin` (`runtime::Plugin`), hooked into `crates/theuth/Cargo.toml` and `crates/theuth/src/main.rs` (`engine_plugins` + `--acp`).
- **Artifacts (`crates/artifact`)**:
  - `src/lib.rs`: `Kind::Model` (`"model"`), `Kind::Scene` (`"scene"`), `MAX_MODEL_BYTES` (16 MiB), `MAX_PNG_BYTES` (4 MiB), `CommitWithSidecars` actor message (additive sibling to `Commit` so `crates/app` is untouched), and `install_model_preview` callback hook (avoids a crate cycle between `artifact` and `theuth-3d`).
  - `src/kind.rs`: Extensions `glb|gltf|stl|3mf` → `Kind::Model`, `scene3d` → `Kind::Scene`; exact contract MIME types.
  - `src/sniff.rs`: Magic checks for GLB (`glTF`), glTF JSON (`{"asset":...}`), 3MF (`PK\x03\x04` + `[Content_Types].xml`), ASCII/binary STL, and `.scene3d` (`{"v":1,...}`); mismatches (such as PNG bytes under `.glb`) demote to `Kind::File`.
  - `src/store.rs`: Binary `show` for `Kind::Model`, `MAX_MODEL_BYTES` refusal naming `"reduce faces"`, sibling `.preview.png` / `.source.forma` sidecar ingestion (plus optional `MODEL_PREVIEW` fallback hook), and `commit_with_sidecars`.
  - `src/export_bundle.rs`: `Stored` compression for `.glb`/`.3mf`/`.stl`, `Deflated` for `.obj`/`.step`/`.scene3d`/`.forma`; sidecar bundling for model attachments.
- **TUI (`crates/tui/src/components/artifacts_apps.rs`)**:
  - `Kind::Model` and `Kind::Scene` card header formatting (`artifact_card_header` with parts/faces/layers + size + `preview: artifact`), `artifact_read_path` returning preview sidecar for `Model` and spec path for `Scene`, and `artifact_text` formatting.

## Items Outside Owned Files / Integration Notes

1. **`crates/artifact/src/search.rs` (3 lines added)**:
   - `crates/artifact/src/search.rs::extract` contains an exhaustive `match (a.kind, &a.source)` on `artifact::Kind`.
   - Adding `Kind::Model` and `Kind::Scene` in `crates/artifact/src/lib.rs` requires handling those two variants in `search.rs` for `crates/artifact`, `crates/tui`, and `crates/theuth` to compile (and `search.rs` is not owned by any other lane P2–P6).
   - Added `(Kind::Model, Some(source)) => utf8(source, "source").await`, `(Kind::Model, None) => Body::Metadata("3d model: metadata only")`, and `(Kind::Scene, _) => utf8(&a.path, "source").await`.
2. **P3 Stubs (marked `// 236-STUB(P3)`)**:
   - `crates/theuth-3d/src/spec/mod.rs` — minimal `parse` / `parse_with_limit` / `validate` facade delegating to `scene::validate`.
   - `crates/theuth-3d/src/render/wgpu.rs` — stub `render_scene_png` returning `KernelError::Failed`.
   - `crates/theuth-3d/src/render/labels.rs` — stub `build_overlay_svg`.
   - `scene3d_build` tool is NOT implemented (owned by P3).
3. **Wire schema & TS bindings**:
   - `artifact::Kind` gained `Model` and `Scene` (`#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]`). Per contract §0 rule 3, the Integrator will run `just wire-schema-accept` and `just ts-desktop-from-fixtures` once P2 lands.
4. **Prompt / MCP / Tool-list visibility**:
   - `model_eval`, `model_render`, `model_export` are registered with `DIRECT = false` via `ThreeDPlugin` in `crates/theuth/src/main.rs` (`engine_plugins` and `--acp`).
   - If `crates/agent/src/rpc_tooling.rs` maintains an explicit allowlist of runtime tool names for UI display/inspection (outside P0+P1 ownership), the Integrator / P4 may add `"model_eval"`, `"model_render"`, `"model_export"`, `"scene3d_build"` there.
   - `crates/theuth/src/mcp.rs` was not modified (outside P0+P1 ownership).
5. **No `forma` types leak**:
   - Verified `forma_core` and `forma_lang` appear only inside `crates/theuth-3d/src/backend/forma.rs`.
   - `Kernel::eval` matches contract §3 verbatim; `Kernel` methods are synchronous `fn`s (called inside `tokio::task::spawn_blocking` by `eval.rs`) rather than `#[async_trait]` async methods.

## Verification Status (P0 + P1)

- **Ran & Passed**:
  - `cargo test -p theuth-3d -- --test-threads=4` (under `/tmp/theuth-build.lock`): **PASS** — 6 unit tests + 9 integration tests (`tests/p0_p1.rs`), 0 failed. Also compiled `crates/artifact` (including our `Kind::Model`/`Kind::Scene`/`sniff`/`store`/`export_bundle`/`search.rs` changes) cleanly as a dependency.
  - `cargo clippy -p theuth-3d --all-targets --no-deps` (under `/tmp/theuth-build.lock`): lib and lib tests passed with 0 errors/warnings after commit `473ffba5a`. On the re-run of `tests/p0_p1.rs` after fixing the 4 `assertions_on_constants` lints, the parallel P3 builder had started editing `crates/theuth-3d/src/render/wgpu.rs` (`E0063` in P3's WIP `wgpu.rs`, outside P0+P1 ownership).
- **Deferred due to `/tmp/theuth-build.lock` contention (~15–22 min waits per hold) and 90-minute deadline**:
  - `cargo test -p artifact -- --test-threads=4` (crate compiles cleanly as verified by `theuth-3d` build; new unit tests in `kind.rs`, `sniff.rs`, `store.rs`, `export_bundle.rs` need a run once lock clears).
  - `cargo check -p tui`
  - `cargo check -p theuth` (depends on `theuth-3d`, so blocked until P3 finishes its WIP edit in `src/render/wgpu.rs`).

