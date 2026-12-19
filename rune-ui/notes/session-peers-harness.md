# Lane Notes: `session-peers-harness`

## Owned Files Implemented

| File | Ported React / TS Sources | Frozen Public Entry Points |
| --- | --- | --- |
| `rune-ui/src/session/message_peer.rs` | `chat/peer-identity.ts`, `chat/MessagePeer.tsx`, `chat/PeerGroup.tsx`, `chatshare/GuestMessage.tsx` | `pub fn view(s, cx, ctx, entry) -> El` (+ `pub fn view_peer_group`, `pub fn peer_card`, `pub fn guest_message`, `pub fn guest_badge_pill`) |
| `rune-ui/src/session/send_card.rs` | `chat/SendCard.tsx`, `chat/SentResults.tsx` | `pub fn view(s, cx, ctx, entry) -> El` (+ `pub fn view_sent_results`) |
| `rune-ui/src/session/harness_cards.rs` | `chat/HarnessCards.tsx` (all 14 variants + `AnomalyCard`) | `pub fn view(s, cx, ctx, entry) -> El` (+ per-variant `view_*` helpers) |
| `rune-ui/src/session/share_chat.rs` | `chatshare/ShareChatDialog.tsx`, `chatshare/ChatSharesList.tsx`, `chatshare/SharedBanner.tsx`, `chatshare/chatshare-wire.ts` | `pub fn view_dialog(s, cx, session_id) -> El` (+ `pub fn view_shared_banner`, `pub fn view_shares_list`, event hooks) |
| `rune-ui/src/session/peers.rs` | `chat/Peers.tsx`, `chat/RosterCard.tsx`, `chat/ContactFiles.tsx`, `chatshare/PresenceChip.tsx`, `chat/broadcast.ts` | `pub fn view_roster_card`, `pub fn view_contact_file`, `pub fn view_presence_chip` (+ `pub fn view_peers_panel`, `pub fn view_peer_file_refs`, `pub fn view_phone_presence`, broadcast tree helpers, event hooks) |
| `rune-ui/src/session/misc_cards.rs` | `chat/BoardCard.tsx`, `chat/BoardQuoteCard.tsx`, `lib/board-ask.ts`, `chat/InvokeCard.tsx`, `lib/invoke-record.ts`, `chat/SkillCard.tsx` | `pub fn view_board`, `pub fn view_invoke`, `pub fn view_skill` (+ `pub fn view_board_quote`, `pub fn view_invoke_group`) |

## Crate Dependencies Needed

**None.** All 6 files rely solely on crates already in `rune-ui/Cargo.toml` (`rune`, `rune-kit`, `serde_json`).
- Base64 decoding for `ContactFileThumbnail.data` is implemented inline in `message_peer::decode_base64` (standard RFC 4648).
- Thumbnail rasterization uses `rune::raster_rgba_contain(&bytes, 96, 96, ImageLimits::new())` and `Pixels::from_rgba(w, h, rgba)`.

## Frozen-Seam & Sidecar State Decisions

Because `rune-ui/src/session/mod.rs` (`SessionState`, `SessionSlice`) is frozen across parallel lanes:
- Card disclosures reuse `SessionSlice::expanded_keys` via `message_peer::{is_expanded, toggle_expanded, set_expanded}`.
- Overlay open/closed toggles (`ShareChatDialog`, `PresenceChip` viewer popover, `SkillCard` viewer sheet) use `State::ui` (`UiState`) and `SessionSlice::open_sheet` (`OpenSheet::Share`, `OpenSheet::Messaging`).
- Transient RPC caches, form states, decoded thumbnail `Pixels`, pagination cursors, and inline keyboard-editable drafts (`editable_field` with focus tracked via `El::on_focus_change`) are stored in `OnceLock<Mutex<...>>` sidecar stores inside `message_peer.rs`, `peers.rs`, and `share_chat.rs`. The integrator may hoist these into `SessionState` / `SessionSlice` later if desired, or keep them as-is.
- Every left-accented card uses `message_peer::accent_card` (or equivalent two-layer border in `harness_cards.rs` / `send_card.rs`) because `El::border_sides` replaces `El::border`; wrapping an outer `border(1.0, t.border_subtle)` around an inner `border_sides([0.0, 0.0, 0.0, 2.5], accent)` preserves both the 1px outer hairline and the 2.5px mineral/semantic accent stripe.
- Zero hardcoded hex literals anywhere; all sender identity colours and harness accents resolve from `crate::theme::Tok` mineral/semantic tokens (`jade`, `cobalt`, `terracotta`, `amber`, `malachite`, `ochre`, `verdigris`, `indigo`, `copper`, `amethyst`, `slate`, `info`, `warning`, `danger`, `success`, `fg_accent`).

## Integration Hooks & Assumptions About Other Lanes

1. **`session::reduce::on_event` (live event forwarding)**:
   To keep caches live without polling, forward the corresponding wire events in `session/reduce.rs` to our public hooks:
   - `Event::ChatShareChanged(e)` -> `crate::session::share_chat::on_share_changed(&e.session_id, e.shares.clone())` (or trigger `share_chat::refresh_shares(s, sid)` if the event carries only an id).
   - `Event::ChatSharePresence(e)` -> `crate::session::share_chat::on_presence_event(&e.session_id, ...)`
   - `Event::ContactFileChanged(e)` -> `crate::session::peers::on_contact_file_changed(&e.session_id, ...)`
   - `Event::PeerMessageChanged` -> `crate::session::message_peer::cache_peer_record(sid, record)` / `crate::session::peers::refresh_peer_messages(...)`.
   The exact `Event` variant names should be matched against `wire::Event` during integration.

2. **`session::message` / `session::message_tool` / `session::transcript` dispatch**:
   - `EntryKind::Peer { .. }` -> `message_peer::view(s, cx, ctx, entry)`. Adjacent runs of 2+ non-awaited peer entries can be passed to `message_peer::view_peer_group(s, cx, ctx, &entries)` to match `PeerGroup.tsx`.
   - `EntryKind::Tool { name, .. }` where `name` is `"send_message"` / `"peer_message"` / `"message_peer"` -> `send_card::view(s, cx, ctx, entry)`.
   - `EntryKind::CellResult` / sent-results rows -> `send_card::view_sent_results(s, cx, ctx, entry)` (or call `send_card::view` for outbound tool calls).
   - `EntryKind::{Autoresearch, Lost, Child, ContactInbox, ContactMessage, Desk, Engine, EngineRestart, Moved, ParentView, Resume, StreamStart, Wake}` (plus `EntryKind::User` with `channel == Some("broadcast")`) -> `harness_cards::view(s, cx, ctx, entry)`.
   - `EntryKind::File { .. }` -> `peers::view_contact_file(s, cx, ctx, entry)`.
   - `EntryKind::Tool` for roster tools (`roster`, `agents_list`, `team_health`) -> `peers::view_roster_card(s, cx, ctx, entry)`.
   - `EntryKind::Tool` for `doc_create` with `kind == "board"` or `EntryKind::User` matching `[board ...]` -> `misc_cards::view_board(s, cx, ctx, entry)` (which dispatches `BoardQuoteCard` automatically for `EntryKind::User`).
   - `EntryKind::Tool` for `invoke` -> `misc_cards::view_invoke(s, cx, ctx, entry)` (or `misc_cards::view_invoke_group` for batched adjacent invoke calls).
   - `EntryKind::Tool` for `add_skill` / `load_skill` -> `misc_cards::view_skill(s, cx, ctx, entry)`.

3. **`session::header` / `session::sheets` / `session::banners`**:
   - Header presence pill: `peers::view_presence_chip(s, cx, session_id)` (and `peers::view_phone_presence(s, cx, count)` for narrow layouts).
   - Shared-session top banner: `share_chat::view_shared_banner(s, cx, session_id)`.
   - Share dialog (`OpenSheet::Share`): `share_chat::view_dialog(s, cx, session_id)`.
   - Messaging / Peers sheet (`OpenSheet::Messaging`): `peers::view_peers_panel(s, cx, session_id)` (supports switching between `Directory` and `Requests` tabs and focusing a specific exchange).

4. **`session::scroll::request_jump`**:
   - Called from `send_card.rs` (`"· jump to message ↓"`) and `message_peer.rs` (`"Jump to request ↑"`) using the frozen signature `crate::session::scroll::request_jump(s, session_id, target_entry_id, tx)`.

5. **Decoupling & Native Dialog Gaps (Open Items)**:
   - **`BoardCard` "Open in new window"**: Because `rune-ui/src/session/` must NOT import `trellis` or `panes`, the button calls `tx.open_url(&format!("theuth://board/{board_id}"))`. During integration, wire a `SessionAction` or app-level callback if opening a board pane inside Trellis is preferred over URL dispatch.
   - **`ContactFiles` "Open" & "Save as…"**: No native Finder reveal or OS save-file dialog RPC exists in `wire::methods`. "Open" calls `tx.open_url(&format!("file://{path}"))` and "Save as…" invokes `ContactFileExport` with the local cache/default destination path. Wire `tx.save_file_dialog(...)` (if exposed by Rune) or a desktop file-picker callback during integration.
   - **`AttachFiles` in inline peer answer form**: Uses a path-entry workflow (and displays/removes attached file chips); wire `tx.open_file_dialog(...)` during integration for OS file picking.
   - **`PeerDeliver` RPC**: `wire::methods::PeerDeliver` exists; `SendCard` currently reads delivery receipts from tool output and hydrates via `PeerMessage`, while `AnswerPeerRequest` handles answering incoming requests. If live manual retry/redelivery via `PeerDeliver` is desired in `SendCard`, wire a Retry button handler calling `PeerDeliver`.
   - **`editable_field` vs native `rune::text_input`**: Inline answer/note fields in `message_peer.rs`, `peers.rs`, and `share_chat.rs` use `editable_field` (keyboard-editable with cursor, backspace, Enter/Cmd+Enter submit, Cmd+V paste, focus ring via `on_focus_change`) because `SessionState` is frozen and cannot store `rune::TextEdit` fields. During integration, these can optionally be upgraded to `crate::ui::input` / `crate::ui::textarea` backed by `TextEdit` fields on `SessionState`.
   - **Verified `ChatShare*` / `Contact*` wire types**: All RPC tuple params and return types match `rune-ui/src/wire/methods.rs` and `rune-ui/src/wire/types/{agent,chatshare}.rs` as of this branch (`ShareMode::{Full, Cautious}`, `SessionSummary::{parent, title: String}`, `ChatShareCreate`, `ChatShareList`, `ChatSharePresence`, `ChatShareRevoke`, `ChatShareRotateKey`, `ChatShareLink`, `ContactFileFetch`, `ContactFileExport`, `ContactFileThumbnail`, `ContactAnswer`, `PeerMessage`, `AnswerPeerRequest`, `ListPeers`, `ListPeerMessages`).
