# Lane `library-skills` — Integrator Notes

## Owned Files Changed
- `rune-ui/src/library/skills.rs`

## React Sources Ported
- `crates/desktop/ui/src/routes/skills.index.tsx` (note: brief referenced `routes/skills.tsx`, actual file is `routes/skills.index.tsx`)
- `crates/desktop/ui/src/routes/skills.$name.tsx`
- `crates/desktop/ui/src/components/library/Skills.tsx`

## Frozen Seams & Extensions
- All 17 frozen `pub` fields on `SkillsState` (`loaded`, `loading`, `error`, `skills`, `selected_name`, `selected_content`, `content_loading`, `query`, `syncing`, `add_skill_open`, `add_repo_open`, `edit_mode`, `draft_name`, `draft_description`, `draft_body`, `draft_always`, `draft_repo_url`) are preserved verbatim.
- Additional internal state fields on `SkillsState` are `pub(crate)` and implement `Default`, so `src/library/scenes.rs` can construct `SkillsState { ..., ..Default::default() }` without error.
- All frozen entry points (`start`, `ensure_loaded`, `on_event`, `poll`, `on_key`, `view`) are preserved verbatim.
- Added two additional `pub` helpers matching the lane brief and React exports:
  - `pub fn select_skill(s: &mut State, name: Option<&str>)`
  - `pub fn view_skill_body(s: &State, cx: &mut Cx<State>, name: &str) -> El` (ports React's exported `<SkillBody name={name} />` for transcript cards or other viewers)

## Design Decisions & Platform Differences
1. **Browser `confirm()` replaced with portaled shadcn `Dialog`**:
   - React uses `window.confirm(...)` before removing a skill or skill repo (`Skills.tsx:248,433`).
   - Replaced with `view_confirm_remove_dialog` using `crate::ui::dialog_with` (destructive confirmation button, Cancel button, Escape/backdrop dismiss, exact confirmation strings from `Skills.tsx`).
2. **Cold `?session=` ACP harness commands**:
   - `crate::session::store::SessionMeta` does not store `harness_commands`, and `library::router::on_route_enter` only passes `name` (not `session`) to `skills::ensure_loaded`.
   - `SkillsState` caches per-session `SessionHarnessCache` (`agent`, `skills`, `harness_commands`) populated lazily in `skills::poll` via `LoadSession((sid, None, Some(1), None))` when `ConnState::Open`, and updates `skills` live on `Event::AgentEvents(AgentEvent::SkillsChanged { session, skills })`.
   - **Optional integrator improvement**: If `crate::session::store::SessionMeta` gains `pub harness_commands: Vec<HarnessCommand>`, `session_agent_and_harness` in `skills.rs` can read directly from `session_meta(sid)` before falling back to `session_harness`.
3. **`TileKind::Skill` lazy loading**:
   - `rune-ui/src/panes/tiles/kinds/skill.rs` calls `crate::library::skills::view(s, cx, skill_name.as_deref(), session, &view_host)` directly without calling `skills::ensure_loaded` on tile mount.
   - `skills::poll` inspects open `TileKind::Skill` and `/skills*` `TileKind::View` tiles and automatically triggers `ListSkills` / `LoadSkill` when `ConnState::Open`, so tiles load without requiring edits to `panes/tiles/kinds/skill.rs`.
   - **Optional integrator improvement**: In `rune-ui/src/panes/tiles/open.rs`, when opening a `TileKind::Skill` tile, calling `crate::library::skills::ensure_loaded(s, skill_name.as_deref())` immediately avoids waiting one poll tick.
4. **Origin back band (`?from=`)**:
   - Full-window and `TileKind::View` `/skills` and `/skills/:name` views are wrapped in `crate::library::page::page_shell(s, cx, host, "Skills", actions, split)`, which renders `library::origin::origin_back_band`. Navigating between `/skills` and `/skills/:name` does not clear `s.library.origin`, preserving `?from=` return-to-Library navigation.
5. **No edits required outside owned files**:
   - Zero new icons, theme tokens, Cargo dependencies, `State` fields, or `mod.rs` changes are required.

## Orchestrator review (parity — must fix)
`SkillDetail` header in `Skills.tsx` (~lines 228–253) is exactly: the title, then `Use` (drafts the skill into the chat, a new chat when none is open), `Reveal file`, `Open repo` (repo skills only), and the trash icon (`Remove skill` / `Remove repo …`, with the original confirm text). Remove what the port added that the original doesn't have: the `/skill-name` copy pill, `Open in New Chat`, `Copy prompt`, the `Raw` / `Rendered` toggle, the header `Edit` button and the `Edit skill` dialog mode. The metadata list stays as the original: name, description, the `always` switch (via `add_skill`), source, path. Then the body.
