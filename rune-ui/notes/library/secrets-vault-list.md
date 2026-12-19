# Integrator Notes — Lane `secrets-vault-list`

## 1. Required Edit Outside Owned Files

### `rune-ui/src/viewers/secrets/mod.rs`
Rune's `El::on_edit` requires a `for<'a> Fn(&'a mut State) -> &'a mut TextEdit` projection into `State`, and `vault_list_pane` + `sso` maintain persistent search `TextEdit`, external connection pagination, namespace collapse state, Environments tab data, and SSO 2FA `TextEdit` state.

Add two `Default` fields to `SecretsVaultState` (around lines 90–91 of `rune-ui/src/viewers/secrets/mod.rs`):

```rust
    pub password_busy: bool,
    pub password_error: Option<String>,
    pub list: vault_list_pane::VaultListState,
    pub sso: sso::SsoState,
}
```

Both `vault_list_pane::VaultListState` and `sso::SsoState` derive `Default`, so `#[derive(Default)]` on `SecretsVaultState` continues to work with zero changes to `State::default()`.

## 2. Optional WakeKey Recommendation (No Change Required to Compile)

- `vault_list_pane.rs` currently reuses `crate::bg::wake_keys::VAULT_UNSEAL_POLL` for the 220 ms external-search debounce timer so `rune-ui/src/bg.rs` did not need to be modified.
- If `secrets-vault-conn` (`unseal.rs`) actively arms `VAULT_UNSEAL_POLL` while the vault is unsealed (unlikely, since unseal polling runs while sealed), the integrator can optionally add `pub const VAULT_EXT_DEBOUNCE: WakeKey = WakeKey::new(41);` in `rune-ui/src/bg.rs` and switch `vault_list_pane.rs:schedule_external_search_debounce` to use it.

## 3. Cross-Lane Seam & State Sync Conventions

All existing frozen fields on `SecretsVaultState` are kept 100% synchronized by `vault_list_pane` and `vault_view`:

1. **Selection sync (`selected_key` / `selected_connection` <-> `list.selection`)**:
   - Local secret selected: `selected_key = Some(name)`, `selected_connection = None`.
   - External connection selected: `selected_key = None`, `selected_connection = Some(conn)`.
   - External item selected: `selected_key = Some(entry.r#ref)`, `selected_connection = Some(conn)` (rich `ExtEntry` + `deleted` flag preserved in `list.selection`).
   - Bitwarden Send selected: `selected_key = Some(send.id)`, `selected_connection = Some(conn)`.
   - External mutations to `selected_key`/`selected_connection` by peer lanes (`vault_detail_pane`, `add_secret_modal`) or headless scenes are automatically reconciled by `vault_list_pane::effective_selection(s)`.
2. **Filter sync (`category_filter` / `connection_filter` <-> `VaultFilter`)**:
   - `VaultFilter::All` -> `(None, None)`
   - `VaultFilter::Local` -> `(Some("local"), None)`
   - `VaultFilter::Expiring` -> `(Some("expiring"), None)`
   - `VaultFilter::Recent` -> `(Some("recent"), None)`
   - `VaultFilter::Kind(k)` -> `(Some(k), None)` (`"login"`, `"api_key"`, `"env"`, `"note"`)
   - `VaultFilter::Conn(conn)` -> `(None, Some(conn))` (also auto-expands `conn` and fetches its entries if `ready`).
3. **Search sync (`query` <-> `list.query_edit`)**:
   - Typing in the search input updates both `list.query_edit` and `s.viewers.secrets.query`.
   - Programmatic changes to `s.viewers.secrets.query` (e.g., headless scenes) are mirrored back into `list.query_edit` in `poll`.
4. **SSO integration (`sso::start_sso_login`)**:
   - `secrets-vault-conn` can trigger Bitwarden SSO directly via `super::sso::start_sso_login(s, conn, org_identifier, tx)` and cancel via `super::sso::cancel_sso(s)`. `vault_view::view` automatically mounts `sso::view_banner(s, cx)` below the top bar whenever an SSO run or 2FA prompt is active.
5. **Send file picker (`vault_list_pane::trigger_send_file`)**:
   - Opens native `tx.open_file`, and on pick sets `s.viewers.secrets.send_dialog.open = true` and `s.viewers.secrets.send_dialog.secret_key = Some(path_string)` for `send_dialog` (`secrets-vault-detail`).
6. **Routes & Isolation**:
   - `/secrets` and `/vault` open the unlocked `Secrets` tab (or `unlock_host::view` when `vault_status.state != "unsealed"`).
   - `/vault/environments` opens directly to the `Environments` tab (`VaultEnvironmentsView` port with Machine root, approved/draft/archived environments, approve/archive/unarchive/delete RPCs + delete confirmation dialog).
   - Note on React source filename: the brief referenced `routes/vault.environments.tsx`, whereas the actual TanStack route file in the repo is `crates/desktop/ui/src/routes/vault_.environments.tsx` (ported completely).
   - `VaultEnvironmentsView`'s `NewFromParentDialog` and `/vault/environments/$name` detail subroute are not in `rune-ui/src/library/router.rs` (`parse_view_path` only routes `/vault/environments`), so the Environments tab renders the full list, Machine root inventory summary, refresh, approve, archive, unarchive, and delete confirmation dialog inline without broken dead links.
   - Strictly isolated from `/library`: no imports from or registrations into `library::*` lists, chips, counts, or omnibox.
