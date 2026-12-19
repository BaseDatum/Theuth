# Surface 3 Lane Notes: `session-approvals`

## Owned Files Implemented
1. `rune-ui/src/session/approval_card.rs` (`ApprovalCard.tsx` + `approvals-level.ts`)
2. `rune-ui/src/session/approval_group_card.rs` (`ApprovalGroupCard.tsx` + `approval-groups-core.ts`)
3. `rune-ui/src/session/batch_approval_card.rs` (`BatchApprovalCard.tsx` + `secret-batch-core.ts`)
4. `rune-ui/src/session/ask_card.rs` (`AskCard.tsx` + `ask-drafts.ts`)
5. `rune-ui/src/session/element_form_card.rs` (`ElementFormCard.tsx` + `lib/element-form.ts`)
6. `rune-ui/src/session/secret_cards.rs` (`SecretRequestCard.tsx` + `SecretShowCard.tsx` + `secret-expiry.ts` + `lib/secret-show-wire.ts`)
7. `rune-ui/src/session/todo_card.rs` (`TodoCard.tsx` + `BackgroundCard.tsx` todo presentation)

All 9 frozen seams in `CONTRACT.md` / `rune-ui/src/session/mod.rs` were kept verbatim.

## Crate Dependencies
No new crate dependencies are required. Only existing workspace crates (`rune`, `serde_json`, `std`) and internal `crate::*` modules (`app`, `composer_meta`, `icons`, `session`, `theme`, `ui`, `wire`) are imported. Nothing imports `trellis`.

## Assumptions About Other Lanes

### `session-store` (`approvals_store.rs` & `reduce.rs`)
Because `SessionState` in `rune-ui/src/session/mod.rs` is frozen, these cards read structured metadata from the existing `serde_json::Value` fields populated by `session-store`:
- **`PendingApproval.detail`**:
  - Optional `args` object (or top-level `command`/`cmd`/`script`/`code`/`query`/`url`/`path`, plus `old_string`/`new_string`/`diff`/`patch` for inline diff preview).
  - Optional `env` / `env_name` / `environment` and `pattern` / `allow_pattern` for environment ask-all banners and 1h allow-pattern actions (`AddEnvAllowPattern`, `SetSessionEnvironments`).
  - Optional `explanation` / `explain` (`{ status: "explaining" | "ready" | "failed", text, caution, flagged, error }` or plain string) updated when `ApprovalExplained` events arrive.
  - Optional `why`, `relayed`, `owner`, `resolved` / `outcome`, `reason`.
  - For grouped approvals (`approval_group_card::view`): `PendingApproval.group_id == Some(group_id)`, optional `collecting_until_ms` / `group_until_ms`, `sealed: bool`, `collapse_after: usize` (defaults to `5`), `group_explanation` / `group_summary`, `flagged` / `outlier` / `caution`, and `agent` / `from` / `subagent`.
  - For secret batches (`batch_approval_card::view`): approvals with `group_id == Some(batch_id)` or `detail["batch_id"] == batch_id` or `detail["secret_batch"]["batch_id"] == batch_id`, carrying `secret_refs: [{ id, label, source_kind }]`, optional `collecting_until_ms` / `seal_at_ms`, `sealed`, `allow_session_remember`, `root_session`, `double_confirm`. Fallback also checks `s.session.secrets` where `batch_id == Some(batch_id)`.
- **`PendingAsk`**:
  - `questions: Vec<Value>` entries with `id`, `prompt` (or `question`/`text`), `options` (strings or `{ label, description, recommended }`), optional `multi_select` / `is_multi_select` / `multiple`, `allow_other`, `placeholder`.
  - `draft_answers: BTreeMap<String, Value>` is preserved across unrelated transcript streaming updates (i.e. `session-store` should not overwrite `draft_answers` on unrelated `Event`s).
- **`PendingElementForm`**:
  - `schema: Value` with `fields: [...]` (matching `ElementFormField`: `index`, `kind`/`type`, `label`, `required`, `placeholder`, `options`) OR JSON-Schema `properties` + `required`, plus optional `origin`, `action_origin`, `source`.
  - `values: BTreeMap<String, Value>` is preserved across unrelated streaming updates.
  - Note: `ElementFormShown` RPC is best emitted by `session-store` when an `ElementFormRequested` event is mounted/received for the active session, since `view` only receives `&State` (immutable) and cannot fire RPCs during render.
- **`PendingSecret`**:
  - `is_unlock: true` triggers vault/connection unlock password mode (`AnswerUnlock`); `is_unlock: false` renders secret request mode (`AnswerSecret` + optional `ConnectionUnlock`).
- **`SecretShowCard` (`secret_cards::view_show`)**:
  - Expects an `EntryKind::Tool` entry where `meta` or `output` either contains a serialized `SecretShowCardView` or carries `card_id` / `id` (or receipt text `card_id: <uuid>`). When only `card_id` is present and not yet hydrated, the card renders a one-press `"Load secret"` button calling `methods::SecretShowCard` (since `view_show` takes `&State` and cannot fire an RPC during render without an event hook). If `session-store` pre-fetches `SecretShowCard` on `ToolEnd` for `secret_show` and stores the JSON in `entry.meta`, the card renders active immediately with zero extra click.
- **`TodoCard` (`todo_card::view`)**:
  - Parses `todos` / `items` / `tasks` from `EntryKind::Tool { input, output }` and falls back to `s.session.slices[ctx.session_id].todos`. Also exports `todo_card::view_background(s, cx, session_id)` for pinning above the composer if `live_session` / `banners` wants it.

## State Storage & Input Editing Strategy
- **Drafts that must survive streaming**: `AskCard` drafts are written directly to `s.session.asks[id].draft_answers`; `ElementFormCard` field values are written directly to `s.session.forms[form_id].values`; `TodoCard` collapse state is written to `s.session.slices[sid].expanded_keys`.
- **Ephemeral card UI & security-sensitive buffers**: Because `SessionState` is frozen and does not expose `TextEdit` fields for approval deny-reasons, secret request values, or revealed `SecretShowCard` plaintexts (and revealed secrets must never be persisted), those live in `thread_local! RefCell<BTreeMap<...>>` stores (matching the established pattern in `rune-ui/src/session/media_annotations.rs`).
- Editable inputs use focusable Rune containers with `.focus_border`, `.focus_ring`, `.on_press` (`tx.focus`), `.on_paste`, and `.on_key` (`Key::Text`, `Key::Backspace`, `Cmd+Backspace`, `Key::Enter`, `Key::Escape`) and call `tx.instant()` on mutation. If the integrator later adds `TextEdit` slots to `SessionState`, these can be swapped to `ui::input` with minimal diff.
- Revealed plaintexts in `SecretShowCard` auto-re-mask when `now_ms() >= hide_at_ms` (scheduled via `tx.wake_at_unix(hide_at as i64)`) and clipboard copies use Rune's native `tx.copy_secret(val, Duration::from_secs(clear_secs))`.

## Colour Token Parity Notes
No raw hex or RGB colour literals appear anywhere in our 7 files — every colour comes from `crate::theme::tok(cx)`:
- Environment ask-all orange banner (`ApprovalCard`) and AWS source accent (`BatchApprovalCard`, `SecretShowCard`) use `t.share_amber`.
- Local Vault source accent uses `t.project_plum`; Bitwarden source accent uses `t.project_lapis`; 1Password uses `t.project_faience`.

## Open Items / Follow-ups for Integrator
1. **Live 1 s countdown ticking**: `SecretShowCard` expiry bar/TOTP ring and `BatchApprovalCard` / `ApprovalGroupCard` collecting countdowns schedule wakeups via `tx.wake_at_unix` on user actions; hooking a 1 s poll tick in `approvals_store::poll` while any collecting/timed card is visible will keep countdowns smoothly ticking every second without user interaction.
2. **Auto-hydration of `SecretShowCard` & `ElementFormShown`**: Because `view` functions take `&State`, firing `SecretShowCard(card_id)` on `secret_show` `ToolEnd` (caching into `entry.meta`) and `ElementFormShown(id, session)` on `ElementFormRequested` inside `approvals_store::on_event` will eliminate the initial `"Load secret"` click and report form visibility automatically.
3. **Multi-field `SecretRequestCard` & `DestinationView` picker**: `PendingSecret` in frozen `SessionState` carries a single `name: String` and `reason: String` without `fields: Vec<...>` or `destinations: Vec<DestinationView>`. Single-secret + local/external connection + inline connection unlock are fully wired; if `PendingSecret` is later extended with multi-field schema or server-supplied destinations, `secret_cards::view_request` can iterate over them directly.
4. **ElementFormCard iframe vs native form**: The React version renders a sandboxed iframe snapshot (`srcDoc`) in a webview; in native Rune, `element_form_card.rs` renders native Rune controls from `form.schema` (`text`, `password`, `textarea`, `number`, `select`, `checkbox`, `radio`, `date`) with full validation, cross-origin warning, and `AnswerElementForm` submission.
