# Integrator Notes — `viewer-artifacts`

## 1. Wire RPC & Type Discrepancies vs Lane Brief
The lane brief listed several method names that do not exist in the generated wire layer (`rune-ui/src/wire/methods.rs` / `openrpc-v1.json`). All calls in `src/viewers/artifacts/` use only verified `crate::wire::methods` symbols:

| Brief name | Actual `crate::wire::methods` used | Notes |
|---|---|---|
| `ReadArtifactBytes` | `methods::ArtifactBytes` (+ `methods::GetAttachment` fallback) | Decoded off-thread via `s.rpc.call_map` into `DecodedPayload` — zero base64 decode in `view()`. |
| `ArtifactArchiveList` | `methods::GetArtifactListing` | Returns `types::ArchiveListing` (`entries`, `total_entries`, `total_size`, `truncated`, `format`, `encrypted`, `manifest`). |
| `SearchArtifacts` | `methods::ArtifactSearchMatch` + local filtering on `list` + `search_hits` | `ArtifactSearchMatch` returns `ArtifactMatchContext` (`r#match: TextMatch`) for the `Matched text` highlight banner. |
| `DeleteArtifact` | *(none on wire)* | Export dropdown includes `Delete…` opening a confirmation modal that hides the artifact locally (`hidden_call_ids`) and clearly states that server-side deletion is not yet exposed by the engine RPC. If a `DeleteArtifact` RPC is later added to `openrpc-v1.json`, wire it in `viewer.rs::view_delete_dialog`. |
| `ArtifactArchiveExtract` | *(none on wire)* | Single-entry archive extraction RPC does not exist yet on wire; `ArchiveView` inspects the selected entry's path, uncompressed/compressed sizes, Unix mode, and mtime, offers `Copy path`, and wires `Save archive…` to `methods::ExportArtifact`. |

## 2. Frozen Seam Field Note (`ArtifactsViewerState::details`)
- The frozen skeleton defined `pub details: BTreeMap<String, ArtifactManifest>` in `src/viewers/artifacts/mod.rs`.
- In the generated wire types (`src/wire/types/artifact.rs`), `ArtifactManifest` is actually the `Kind::WebArchive` JSON manifest, while `methods::GetArtifact` returns `types::Artifact`.
- To preserve the frozen seam verbatim without breaking any external caller/fixture, `pub details: BTreeMap<String, ArtifactManifest>` is kept unchanged, and `pub artifacts_by_call: BTreeMap<String, Artifact>` was added alongside it to hold `GetArtifact` results.

## 3. React File Name Parity
Actual React files on disk ported by this lane:
- `crates/desktop/ui/src/routes/artifacts.index.tsx` (referred to as `artifacts.tsx` in brief)
- `crates/desktop/ui/src/routes/artifacts.$callId.tsx` (referred to as `artifacts.$id.tsx` in brief)
- `crates/desktop/ui/src/components/artifacts/Viewer.tsx`
- `crates/desktop/ui/src/components/artifacts/ArchiveView.tsx`
- `crates/desktop/ui/src/components/artifacts/MermaidView.tsx`
- `crates/desktop/ui/src/components/artifacts/sessionLabel.ts` (referred to as `SessionLabel.tsx` in brief)

## 4. Integrator Wiring Checklist
No edits outside owned files are strictly required for compilation, assuming `library-core` completes `crate::library::origin::origin_back_band` (currently a `todo!()` in the skeleton).
- **Important**: Because `viewer.rs::view_detail` calls `crate::library::origin::origin_back_band(s, cx, host)`, ensure `library-core`'s implementation of `origin_back_band` is landed before running `view_detail` at runtime (otherwise the skeleton `todo!()` in `library/origin.rs` would panic).
- **Query param forwarding (optional enhancement)**: When `library/router.rs::on_route_enter` parses `/artifacts/$callId?q=...`, setting `s.viewers.artifacts.search_match_query = q;` before calling `artifacts::ensure_loaded(s, &call_id)` automatically fetches and displays the `Matched text` banner via `methods::ArtifactSearchMatch`.
- **Snapshot scenes (`scenes.rs`)**: To seed `scene_viewer_artifact` without RPC, populate `s.viewers.artifacts.artifacts_by_call` (and/or `list`) plus `s.viewers.artifacts.payload_cache` (or `archive_listings`) directly with `CachedPayload::Ready(...)`.

## Orchestrator review (parity — must fix)
The artifact `More` menu must be the original's `ArtifactMenu` (`components/chat/ArtifactCard.tsx` ~lines 299–345), in this order: `Copy` (text kinds) · `Save as…` (or the remote save label) · `Open` (local only) · `Open in explorer` (when not already in the explorer) · separator · `Attach to this chat` · `Attach to chat…` · `Add to whiteboard…` (boardable) · `Send with Bitwarden…` (when Bitwarden is connected) · separator · `Copy path`.
- Remove `Delete…` and its local-hide confirmation. The original has no delete and the engine has no `DeleteArtifact`, so a delete that only hides the artifact would mislead the user. Also remove `Open in split pane` from the menu.
- Add the missing attach, whiteboard and Bitwarden items, using the same RPCs the original uses.
- Header buttons follow `Viewer.tsx` (~lines 790–826): `PopoutButton` is hidden in its own popout window, and in a popout the Details rail starts closed. Check that the session link opens the chat in the popout window when popped out.
