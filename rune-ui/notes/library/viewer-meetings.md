# Integrator Notes — Lane `viewer-meetings`

## 1. Optional Edits Outside Owned Files

### 1.1 Mount global `MeetingBar` in `rune-ui/src/app.rs` (matches `routes/__root.tsx`)
In the React app, `<MeetingBar />` is mounted globally inside `routes/__root.tsx` so a live/recording/paused/post-processing meeting stays visible with elapsed timer, mute/pause/stop controls, and click-to-return navigation even while the user navigates to Chat, Library, or Notes.

**File**: `rune-ui/src/app.rs` (lines 333–347, inside `pub fn view`)
```rust
    let mut shell = col()
        .key("app/shell")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(shell_bg)
        .child(
            col()
                .key("app/route")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(route_content),
        );
    if let Some(meeting_bar) = crate::viewers::meetings::bar::view_global(s, cx) {
        shell = shell.child(meeting_bar);
    }
```
(`bar::view_global` automatically hides itself when no live/active meeting is running or when the user is already viewing that meeting's `/meetings/:id` control center.)

### 1.2 Split `LibraryRoute::MeetingNew` loader in `rune-ui/src/library/router.rs` (Trellis pane support)
Currently `router.rs:453` calls `ensure_list_loaded(s)` for all three of `MeetingsList`, `MeetingNew`, and `MeetingBriefs`. In full-window mode `ensure_list_loaded` inspects `s.route` and triggers `ensure_start_form_loaded(s)` automatically, but if `/meetings/new` is opened inside a Trellis pane tile (where `s.route` is `Route::Session`), calling `ensure_start_form_loaded(s)` directly from `router.rs` guarantees start-form hydration (`MeetingProcesses`, `MeetingPermissions`, `MeetingTemplates`, `MeetingSettings`, `CalendarEvents`):

**File**: `rune-ui/src/library/router.rs` (lines 453–455)
```rust
        LibraryRoute::MeetingsList | LibraryRoute::MeetingBriefs => {
            crate::viewers::meetings::ensure_list_loaded(s)
        }
        LibraryRoute::MeetingNew => {
            crate::viewers::meetings::ensure_list_loaded(s);
            crate::viewers::meetings::ensure_start_form_loaded(s);
        }
```

## 2. Frozen Seam Compliance & Decisions
- All frozen signatures in `rune-ui/CONTRACT.md` and the skeleton files were preserved verbatim, including all 11 `pub` fields on `MeetingsState` and all `view` / `start` / `ensure_list_loaded` / `ensure_loaded` / `on_event` / `poll` / `on_key` signatures.
- `brief_card::view(s, cx, brief: &Brief)` was kept verbatim for per-meeting `Brief` cards; `brief_card::view_cached(s, cx, brief: &CachedBrief, highlighted: bool)` was added for `/meetings/briefs` cached briefs.
- `control_center.rs` embeds `crate::session::view_live_session(s, cx, &manifest.session, "meeting-session", true, false)` for the bottom chat session pane and `crate::viewers::notes::note_page::view(s, cx, note_doc_id, false, None, host)` for the right meeting note column when `manifest.note` is present and viewport width `>= 1020 px`.
- `WakeKey::MEETING_TICK` is armed **strictly** while `live_state == MeetingState::Recording` (via `sync_timer` in `mod.rs`) and cancelled immediately via `tx.cancel_wake(wake_keys::MEETING_TICK)` on Pause, Stop, Idle, or any non-recording transition. `poll()` returns `true` only when the visible elapsed second (`current_elapsed_ms() / 1000`) advances.
- Transcript segment rows (`review.rs`) and live utterance rows (`control_center.rs`) use `.items_start()` so checkbox, playable timestamp, and speaker badge pin to line 1.

## 3. Native Audio Playback Sink (Segment Audio Preview)
In `crates/desktop/ui/src/components/meeting/Review.tsx`, clicking a segment timestamp calls `MeetingSegmentAudio` (returning base64-encoded audio + `mime`) and plays it via the browser `<audio>` element. `rune-ui` does not currently have a native audio playback dependency (`rodio` / `cpal` / CoreAudio) in `Cargo.toml`.

In `rune-ui/src/viewers/meetings/store.rs`:
- `request_segment_audio` performs the real `methods::MeetingSegmentAudio` RPC (with the segment's `[t0_ms, t1_ms]` clip window and 400 ms padding matching `Review.tsx`), manages `review_playing_loading` and `review_playing_seg` toggle state, and surfaces errors via `review_error`.
- Once a shared audio output sink is added to `rune-ui` (e.g. `rodio` in `Cargo.toml`), decode `res.audio_base64` inside `request_segment_audio`'s RPC completion callback and play it through the sink, clearing `review_playing_seg` on playback end.

## Orchestrator review (parity)
- Not optional: mount `bar::view_global` in the app shell (React shows the recording bar on every route), and hydrate the start form for `LibraryRoute::MeetingNew` inside pane tiles.
- Segment audio must actually play, as it does in React. Add a small audio sink (`rodio`, or CoreAudio through an existing dependency), decode `audio_base64` and play it with the existing play/stop toggle state. If that can't be done, record the exact blocker. Don't ship a silent play button.
