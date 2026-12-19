# Lane Notes: `secrets-vault-detail`

## Owned Files Implemented
- `rune-ui/src/viewers/secrets/reveal.rs`
- `rune-ui/src/viewers/secrets/destination_picker.rs`
- `rune-ui/src/viewers/secrets/add_secret_modal.rs`
- `rune-ui/src/viewers/secrets/send_dialog.rs`
- `rune-ui/src/viewers/secrets/vault_detail_pane.rs`

All frozen signatures and public struct fields from `CONTRACT.md` and `rune-ui/src/viewers/secrets/mod.rs` were kept verbatim.

## Integrator Wiring Checklist

### 1. Mount modals in `vault_view.rs` (`secrets-vault-list`)
`vault_detail_pane.rs` mounts only its own destructive-action confirmation dialog (`"secrets-detail/confirm-dialog"`). Ensure `rune-ui/src/viewers/secrets/vault_view.rs` mounts the three vault modals at the top of the Secrets Vault view (mirroring `VaultView.tsx`) so there are no duplicate overlay keys:

```rust
if let Some(modal) = super::add_secret_modal::view(s, cx) {
    root = root.child(modal);
}
if let Some(modal) = super::send_dialog::view(s, cx) {
    root = root.child(modal);
}
if let Some(modal) = super::add_connection::view(s, cx) {
    root = root.child(modal);
}
```

### 2. Scrub revealed plaintext on route leave / vault lock
`reveal::poll(s, now, tx)` (already wired in `rune-ui/src/viewers/secrets/mod.rs`) automatically zeroizes and clears `s.viewers.secrets.revealed` whenever:
- A 30 s reveal timer expires (`WakeKey::SECRETS_REVEAL`),
- `s.viewers.secrets.vault_status.state != "unsealed"`, or
- `(s.viewers.secrets.selected_key, s.viewers.secrets.selected_connection)` changes.

To also scrub immediately when the user navigates away from `/secrets` or `/vault` (before the 30 s timer elapses), call `crate::viewers::secrets::reveal::clear_all_revealed(s, tx)` from the router/vault unmount hook when leaving the Secrets route.

### 3. Optional external-entry metadata cache handoff from `vault_list_pane.rs`
`vault_detail_pane::view` matches `vault_list_pane.rs`'s selection convention:
- Local secret: `selected_connection = None, selected_key = Some(name)`
- Connection: `selected_connection = Some(conn), selected_key = None`
- Send: `selected_connection = Some(conn), selected_key = Some(send_id)`
- External item: `selected_connection = Some(conn), selected_key = Some(ref_text)`

(It also accepts prefixed keys `local:<name>`, `conn:<conn>`, `send:<id>`, `ext:<conn>:<ref>` for scenes.)

When `vault_list_pane.rs` receives a `ListExternalSecrets` page, calling:
```rust
super::vault_detail_pane::cache_external_entries(&conn, page.entries.clone());
```
populates `ExternalItemDetail` with full `ExtEntry` metadata (keys, location, revisions, `recoverable_until`) immediately without requiring the user to press `Load metadata`.

### 4. Notes on React source & security decisions
- The brief listed `crates/desktop/ui/src/components/library/secrets/reveal.ts`; the actual React source in the repository is `crates/desktop/ui/src/components/library/secrets/Reveal.tsx`, which was ported in full into `reveal.rs`.
- Because `rune-ui/src/main.rs` sets `#![deny(unsafe_code)]`, `reveal::zero_string` and `reveal::zero_text_edit` perform safe best-effort scrubbing (`replace_range` with NUL bytes + `std::hint::black_box` + `clear` + `shrink_to_fit`).
- Because `rune-ui/src/viewers/secrets/mod.rs` is read-only for this lane, native Rune `TextEdit` buffers for `vault_detail_pane.rs` inline inputs (`detail_import_name_edit`, `detail_import_note_edit`, `detail_unlock_pw_edit`, `detail_browse_filter_edit`) and `destination_picker.rs` (`dest_draft`) are stored as `pub(super)` fields inside `AddSecretModalState` so every input binds cleanly via `El::on_edit` to `State`.
- No edits to `Cargo.toml`, `theme.rs`, `icons.rs`, `app.rs`, `main.rs`, or `secrets/mod.rs` are required for this lane.

## Orchestrator review (parity — must fix)
`VaultDetailPane.tsx` has no `Load metadata` button. An external item shows the metadata it already has, and the original loads anything else by itself. Remove the button. If a lazy fetch is needed, run it when the item is selected (the `cache_external_entries` note covers this). Every other control (Version history, Restore vN, Danger zone, Import, Browse items, Copy ref, Revisions) matches.
