# Lane `secrets-vault-conn` — Integrator Notes

## Owned Files Implemented
All 8 owned files under `rune-ui/src/viewers/secrets/` are implemented with zero `todo!()` placeholders:
- `add_connection.rs`
- `conn_settings.rs`
- `password_form.rs`
- `settings_tab.rs`
- `unlock_card.rs`
- `unlock_host.rs`
- `unseal.rs`
- `vault_settings.rs`

## Frozen Seam Adherence & Additions
- All frozen `pub` function signatures and struct fields in `add_connection.rs`, `conn_settings.rs`, `password_form.rs`, `settings_tab.rs`, `unlock_card.rs`, `unlock_host.rs`, `unseal.rs`, and `vault_settings.rs` are preserved verbatim.
- **`AddConnectionState` extension**: Added `pub ui: ConnLaneState` (which implements `Default`) to `AddConnectionState` so all `TextEdit` models and transient UI state for all 8 files live inside `State` without editing `secrets/mod.rs`. All 8 frozen fields on `AddConnectionState` remain unchanged and synced. Note: Any external code constructing `AddConnectionState` should use `AddConnectionState::default()` (or `..Default::default()`).

## Recommended Integrator Edits (Outside Owned Files)

### 1. Mount `add_connection::view` in `rune-ui/src/viewers/secrets/vault_view.rs`
In `vault_view::view`, mount the modal dialog returned by `super::add_connection::view(s, cx)` once at the top level of the Secrets screen so opening the dialog from either the Secrets tab or the Settings tab renders a single portaled modal without duplicate portal keys:
```rust
if let Some(add_conn_modal) = super::add_connection::view(s, cx) {
    root = root.child(add_conn_modal);
}
```
Also in `vault_view::ensure_loaded(s)`:
```rust
super::unseal::ensure_loaded(s);
```
(Note: `unseal::poll` already triggers `unseal::ensure_loaded(s)` on first tick inside `/secrets` or `/vault`, so this is belt-and-suspenders.)

### 2. Optional global floating overlay for pending unseal / external unlock prompts
`unlock_host::view_overlay(s, cx) -> Option<El>` renders a bottom-right floating stack of pending `UnsealPrompt` (`UnsealRequestView`) and `UnlockRequestCard` (`UnlockRequestView`) cards matching `UnsealHost.tsx` + `UnlockHost.tsx`.
- If you want those prompts to appear globally even outside `/secrets`, mount `crate::viewers::secrets::unlock_host::view_overlay(s, cx)` in `rune-ui/src/app.rs` and update `s.viewers.secrets.unseal_requests` / `s.viewers.secrets.add_conn.ui.unlock_requests` on incoming engine push events in `secrets/vault_view.rs::on_event`.
- Per the lane contract, `unseal::poll` strictly cancels `WakeKey::VAULT_UNSEAL_POLL` as soon as the vault unseals (with no pending requests) OR when the user navigates away from `/secrets`/`/vault`.

### 3. Bitwarden SSO loopback callback capture (`rune-ui/src/viewers/secrets/sso.rs`)
- In the Tauri app (`crates/desktop/ui/src/components/library/secrets/sso.ts`), the Tauri command `sso_listen` binds a temporary loopback HTTP server to capture Bitwarden's OAuth redirect automatically.
- In `unlock_card.rs`, SSO login calls `ConnectionSsoBegin`, opens `authorize_url` via `tx.open_url_redacted(&authorize_url)` (Rune's redacted URL opener for OAuth links), and renders a manual `"Authorization code"` input (accepting either the raw code or full callback URL) + `"Complete sign-in"` button calling `ConnectionSsoComplete` (including full `LoginStep::NeedTwoFactor` follow-up).
- If the integrator wants automatic loopback capture in Rune, spawn a short-lived `std::net::TcpListener` on `127.0.0.1:<redirect_port>` via `crate::bg::spawn_then` in `secrets/sso.rs` and populate `s.viewers.secrets.add_conn.ui.login_sso_callback_edit` + invoke `ConnectionSsoComplete`.

### 4. Supported Connection Providers
- The React app (`AddConnection.tsx`) and the engine OpenRPC wire type `ConnConfig` support `Bitwarden` (`us`, `eu`, `self_hosted` / Vaultwarden with optional API/Identity/Web vault URL overrides) and `AWS Secrets Manager` (`profile`, `region`, `kms_key_id`, `prefix`). There are no `1Password` or `Env file` variants in `ConnConfig` or `AddConnection.tsx`.

### 5. Dead-code & unused-import cleanliness
- Verify with `cargo check` during integration that `vault_settings.rs` and `conn_settings.rs` have zero warnings; `secrets/mod.rs` already has `#![allow(dead_code, unused_imports, unused_variables)]`.
