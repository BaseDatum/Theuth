# 232 — As-Built Notes for Lane L2 (`crates/tools` recorder + shared `vt100` renderer)

Branch: `th/l2`

## Blocking mismatches in non-owned files (for Integrator)

Per contract §0.1, Lane L2 edited ONLY its owned files and recorded these required 1-line follow-ups for the Integrator:

1. **`crates/cells/src/shell.rs:690` (unowned by any lane)**
   - Contract §8 / §9 requires L2 to add `MarkKind::PromptEnd` (`OSC 133 ; B`) to `tools::pty::MarkKind` and `Some(b'B') => MarkKind::PromptEnd` to `parse_mark` in `crates/tools/src/jobs.rs`.
   - `crates/cells/src/shell.rs:690` has an exhaustive `match m.kind` over `MarkKind` without a wildcard arm, so `cargo check -p cells` fails ONLY at `crates/cells/src/shell.rs:690` with `E0004: non-exhaustive patterns: MarkKind::PromptEnd not covered` (`crates/cells/src/render.rs` itself compiles with zero errors).
   - **Exact fix**: change line 691 from:
     ```rust
     MarkKind::Ready => {}
     ```
     to:
     ```rust
     MarkKind::Ready | MarkKind::PromptEnd => {}
     ```

2. **`JobView.terminal_id` test struct literals outside L2/L3 owned files**
   - Contract §9 assigns `JobView.terminal_id` to L2 and `crates/agent/src/rpc_jobs/history.rs` to L3.
   - Two test helpers outside L2/L3 construct `tools::JobView` directly and need `terminal_id: None,` added at integration:
     - `crates/artifact/src/tileview.rs` (`fn job(...)`)
     - `crates/rpc-compose/tests/new_chat_elsewhere.rs`

## Integrator wiring checklist (merging L1 + L2 + L4)

All standalone shims are tagged `// 232-MIRROR(L1)` or `// 232-MIRROR(L2)`:

1. **After L1 merges (`terminal_history.rs`, `journal.rs`, workspace `zstd`)**:
   - Delete `crates/tools/src/terminal_history_mirror.rs`.
   - In `crates/tools/src/lib.rs`: replace `pub mod terminal_history_mirror; pub use terminal_history_mirror as terminal_history;` with `pub mod terminal_history;`.
   - In `crates/tools/src/terminal_log.rs`: remove `TerminalJournalMirror` from the `use crate::terminal_history::{...}` import; all `self.journal.terminal_*` calls already match §2 signatures verbatim.
   - In `crates/tools/Cargo.toml`: switch `zstd = "0.13"` to `zstd = { workspace = true }`.
   - In `crates/tools/src/terminal_log.rs` tests: replace `test_spy` with a test `Journal` impl implementing §2's `terminal_*` methods directly.

2. **After L4 merges (`osc_hooks.rs`, `osc_segment.rs`)**:
   - In `crates/tools/src/lib.rs`: add `pub mod osc_hooks; pub mod osc_segment;`.
   - In `crates/tools/src/pty.rs`: call `osc_hooks::wrap_shell` in `Launch<StartPty>` (non-cell PTYs) and `OpenOwnerTerminal` when `self.history_config.shell_integration` is `true`.
   - In `crates/tools/src/terminal_log.rs`: wire `osc_segment::CommandSegmenter` at the three `// 232-INTEGRATE(L4)` markers (`record_input`, `record_mark`, `finalize`) and persist completed commands via `self.journal.terminal_command(cmd).await`.
