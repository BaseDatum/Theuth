# Lane `gaps-3d-cards` — Integrator Notes & Exact Edits

## Summary
Rewrote `rune-ui/src/session/model3d_card.rs` to replace the flat 2D projection with SEAM D (`crate::three_d::{viewer, viewer_command, render_png, ViewerSpec, ViewerEvent, ViewerCmd, ModelSource, ModelFormat}`), achieving parity with the React 3D viewer components:
- `components/model3d/{Model3DStage,Model3DView,Scene3DView,fallback,camera,measure,rpc,useModel}.tsx/.ts`
- `components/chat/Model3dFence.tsx`
- `components/chat/surface/{registry.tsx,catalog.ts}` (`Model3D`, `Scene3D`)
- `components/artifacts/Viewer.tsx` (model & `.scene3d` artifacts)

### Seam D Compliance
- **Zero deviations** from the frozen SEAM D contract in `rune-ui/src/three_d/mod.rs`.
- Uses only `ModelFormat`, `ModelSource`, `ViewerSpec`, `ViewerEvent`, `ViewerCmd`, `viewer`, `viewer_command`, and `render_png` with their exact signatures.
- Coordinate picking note for `gaps-3d-render` integration: when `ViewerSpec.measure == true`, `model3d_card::parse_picked_point` parses `ViewerEvent::Picked(Some(payload))` in any of these formats: JSON `{"point":[x,y,z]}`, JSON `{"x":..,"y":..,"z":..}`, JSON `[x,y,z]`, `point:x,y,z`, or `(x, y, z)`. Non-coordinate `Picked(Some(label))` payloads render as the bottom-left hover/pick tooltip pill.
- No new Cargo dependencies required (`rune`, `serde`, `serde_json` only).
- `#![forbid(unsafe_code)]` compliant; zero blocking IO, base64 decode, raster decode, or JSON re-parsing on the UI thread.

---

## Required Integrator Edits (Outside Owned Files)

### 1. `rune-ui/src/main.rs`
Ensure `mod three_d;` is declared (shared with lane `gaps-3d-render`).

---

### 2. `rune-ui/src/session/mod.rs` (lines 603–612)
Wire `model3d_card::poll` into `session::poll` so off-main-thread base64 decodes, preview PNG rasterizations, and offscreen `render_png` screenshots update state and trigger save dialogs cleanly.

Replace lines 603–612:
```rust
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let a = scroll::poll(s, now, tx);
    let b = approvals_store::poll(s, now, tx);
    let c = cells::poll(s, now, tx);
    let d = media_player::poll(s, now, tx);
    let e = poll_copy_resets(s, now, tx);
    let f = job_card::poll(s, now, tx);
    let g = citations::poll(s, now, tx);
    let h = model3d_card::poll(s, now, tx);
    a || b || c || d || e || f || g || h
}
```

---

### 3. `rune-ui/src/app.rs` (line 150)
Register the Rune event-loop `Waker` so background model/preview/screenshot threads wake `poll` immediately without any timer fallback.

Replace line 150:
```rust
fn setup(_s: &mut State, waker: Waker) {
    crate::session::model3d_card::set_waker(waker);
}
```
*(Note: if other lanes also register `waker` in `setup`, pass `waker.clone()` to each.)*

---

### 4. `rune-ui/src/session/surface/catalog.rs` (lines 430–453)
Align `Model3D` and `Scene3D` schema validation with React's `surface/catalog.ts` (`artifact` + optional `view`/`height` for `Model3D`; `spec` + optional `height` for `Scene3D`), while retaining backward compatibility for legacy `code`/`path`/`scene` props.

Replace lines 430–453:
```rust
        "Model3D" => {
            let has_artifact = obj
                .get("artifact")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 512);
            let has_code = obj
                .get("code")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_path = obj
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_artifact && !has_code && !has_path {
                return Err("Model3D: requires `artifact`, `code`, or `path`".to_owned());
            }
            if let Some(view) = obj.get("view").and_then(Value::as_str) {
                if !matches!(
                    view.trim().to_ascii_lowercase().as_str(),
                    "iso" | "front" | "back" | "left" | "right" | "top" | "bottom" | "bot" | "hero"
                ) {
                    return Err(format!("Model3D: invalid view preset `{view}`"));
                }
            }
            if let Some(h) = obj.get("height").and_then(Value::as_f64) {
                if !(160.0..=1200.0).contains(&h) {
                    return Err("Model3D: height must be in 160..=1200".to_owned());
                }
            }
        }
        "Scene3D" => {
            let has_spec = obj.get("spec").is_some_and(|v| v.is_object() || v.is_string());
            let has_scene = obj.get("scene").is_some_and(|v| !v.is_null());
            let has_path = obj
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_spec && !has_scene && !has_path {
                return Err("Scene3D: requires `spec`, `scene`, or `path`".to_owned());
            }
            if let Some(h) = obj.get("height").and_then(Value::as_f64) {
                if !(160.0..=1200.0).contains(&h) {
                    return Err("Scene3D: height must be in 160..=1200".to_owned());
                }
            }
        }
```

---

### 5. `rune-ui/src/session/surface/registry.rs` (lines 2854–2882)
Delegate directly to `model3d_card::view_surface_model` and `model3d_card::view_surface_scene` instead of re-stringifying JSON props on every render frame.

Replace lines 2854–2882:
```rust
fn render_model3d(
    s: &State,
    cx: &mut Cx<State>,
    props: &Value,
    key: &str,
    session_id: &str,
) -> El {
    model3d_card::view_surface_model(s, cx, key, props, session_id).min_w(0.0)
}

fn render_scene3d(
    s: &State,
    cx: &mut Cx<State>,
    props: &Value,
    key: &str,
    session_id: &str,
) -> El {
    model3d_card::view_surface_scene(s, cx, key, props, session_id).min_w(0.0)
}
```

---

### 6. `rune-ui/src/session/surface/diagrams/mod.rs` (before `other =>` at line 90)
Support opening inline `Scene3D` / `Model3D` cards into a side `TileKind::Diagram` pane (used by the toolbar's `"Open in side pane"` button).

Insert before line 90 (`other => {`):
```rust
        // Interactive 3D cards opened in a dedicated Diagram pane
        "Model3D" => crate::session::model3d_card::view_surface_model(s, cx, key, props, session_id),
        "Scene3D" => crate::session::model3d_card::view_surface_scene(s, cx, key, props, session_id),
```

---

### 7. `rune-ui/src/session/message_assistant.rs` (lines 361–363) — Recommended
Pass `fence_streaming` to `model3d_card::view_fence` so streaming ` ```model3d ` / ` ```scene3d ` blocks render the `"Building 3D scene…"` placeholder instead of flashing `"Invalid 3D scene"` while tokens stream.

Replace lines 361–363:
```rust
                    CustomFenceKind::Model3d => {
                        model3d_card::view_fence(
                            s,
                            cx,
                            &fence_key,
                            &body,
                            fence_streaming,
                            false,
                            None,
                            ctx.session_id,
                        )
                    }
```

---

### 8. `rune-ui/src/session/artifact_panel.rs` (lines 973–982) — Optional Optimization
`model3d_card::view_model` already resolves both artifact IDs and paths (checking `s.session.slices` first, then `GetArtifact` -> `ListArtifacts`). Passing `art.path.as_deref().unwrap_or(&art.id)` skips the lookup when `art.path` is already present:
```rust
    if art.kind == "model" {
        return model3d_card::view_model(
            s,
            cx,
            art.path.as_deref().unwrap_or(&art.id),
            &art.name,
            art.preview.as_deref(),
            session_id,
        );
    }
```

---

## Design Decisions Recorded
1. **Off-main-thread decoding & zero idle polling**: RPC callbacks (`ArtifactBytes`, `GetAttachment`) hand base64 strings off to a background `std::thread::spawn` worker for `b64_decode`, `find_external_gltf_refs`, and `decode_raster_pixels`. Results are pushed into a mutex queue, flipping an `AtomicBool` (`DIRTY`) and invoking the registered `rune::Waker`. Idle frames in `model3d_card::poll` return `false` via a single `AtomicBool::swap` with zero mutex acquisition. If `set_waker` has not yet been wired, a 60 ms `tx.wake_after` fallback runs only while `IN_FLIGHT_WORKERS > 0`.
2. **Memoized `.scene3d` validation**: `parse_scene3d_cached` caches parsed `Arc<serde_json::Value>` and extracted `Scene3dInfo` (title, summary line, units, legend items, colorbar ramp/domain, label presence, default camera preset) by source hash (bounded at 64 entries) so `view()` never re-parses large JSON per frame.
3. **Bounded LRU byte cache**: `ModelLruCache` caps cached model payloads at 8 entries and 128 MiB total, matching React's `useModel.ts`.
4. **Hover/press styles**: All toolbar pills and interactive buttons use Rune's `El::hover_fill` / `El::press_fill` rather than app state, keeping hover completely free of redraw state churn.
5. **Defensive `view()` dispatch**: `model3d_card::view` keeps its exact legacy signature and auto-detects raw `Model3D`/`Scene3D` surface prop JSON objects as a fallback in case any caller hasn't switched to `view_surface_model` / `view_surface_scene` yet.
