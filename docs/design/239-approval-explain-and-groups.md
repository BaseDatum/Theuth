# 239 — Explained and Grouped Approvals

**Status:** As-built (2026-12-04)  
**Visual specs:** [239-approval-explain-mock.html](../mocks/239-approval-explain-mock.html), [239-approval-group-mock.html](../mocks/239-approval-group-mock.html)

## Goal

Make tool approval prompts faster and safer to review without blocking human decisions:

1. **Plain-language explanations on single cards:** non-obvious tool calls get a one-sentence explanation (plus an optional caution prefix) generated asynchronously by the cheap title model (`ModelRole::Title`, `CallKind::Title`).
2. **Same-tool grouped approvals:** bursts of pending `read_only` or `mutating` approvals for the same tool across a chat and its subagents collapse into one reviewable group card, explained in a single title-model call that flags outlier calls.
3. **Double framing:** expose group identity, eligible members, and per-member choices to `crates/double` while preserving all human-only and always-ask invariants.

---

## Single-Card Explanations

- Cards render immediately; Allow/Deny buttons are never blocked by explanation calls.
- Side call uses `ModelRole::Title` (`short(true)`, `CallKind::Title`, 6 s timeout, 180 token cap), with fallback target resolution (`session` → `root_session` → `"theuth"` desk session) so ACP/subagent approvals are also explained.
- Inputs: `tool`, `risk`, redacted argument lines (`tools::describe_approval_args`, which preserves `{{secret:NAME}}` placeholders and scrubs registered secret values via `tools::secrets::redact`), `cwd`, session title, and scrubbed/truncated last user message.
- **States (1–6):**
  1. `explaining` — shimmer placeholder line while in flight; buttons stay live.
  2. `ready` — one plain-language sentence describing what the call does (never a safety verdict) with muted `"title model"` source label.
  3. `ready` with `caution` — danger-tinted warning with bold caution prefix (e.g. `Public`, `Production`, `Outside this repo`, `Deletes`, `Network`).
  4. `obvious` — no model call and no line when `skip_obvious` is on and `tools::is_obvious_approval` matches (read-only inspection tools, single-path non-sensitive file edits, unpiped simple read-only shell commands such as `ls`, `pwd`, `git status`/`diff`/`log`; never matches `Destructive` or secret placeholders).
  5. `failed` — muted error line (e.g. `"No explanation — model timed out. Retry"`); Retry calls `explain_approvals` with `force: true`.
  6. `cancelled` — resolving an approval while an explanation is in flight immediately fires its `CancellationToken`, aborting the provider stream in `Side::call_cancellable` and suppressing stale `ready`/`failed` events.

---

## Grouped Approvals

Generalises the existing secret-read batch pattern (`BatchApprovalCard` / `secret-batch-core.ts`) with strict disjoint partitioning:

- **Secret-read batches** continue to own every approval with `secret_reads.length > 0`.
- **Same-tool groups** own only approvals matching all of:
  - `group_similar == true`
  - `secret_reads` empty
  - `risk` is `read_only` or `mutating`
  - `!always_ask`, `!human_only`, and `tool != "share_publish"`
  - **Destructive and always-ask calls are NEVER grouped** (hardcoded invariant, not configurable).
- **Bucket key:** `(root_session, tool, risk)` — strictly one tool and one risk tier per group across the root chat and its subagents.
- **Collect window & sealing:** shares `tools.approval_ux.collect_window_ms` (default `1500` ms) with secret-read batching. Minimum group size defaults to `3` (fewer stay separate cards). Action buttons remain **disabled** until the collect window seals.
- **Group explanation:** default mode runs ONE title-model call (`GROUP_MAX_TOKENS = 450`, source `"title model · 1 call"`) returning a summary sentence plus 0-based outlier indices mapped to exact `ApprovalId`s (`ApprovalOutlier`). Outliers are pinned outside the fold, red-tinted, with per-row Allow/Deny and a header `N flagged` chip.
- **Collapse & expansion:** groups larger than `collapse_after` (default `5`) show all pending flagged rows + first 3 others + `"N more like these"` with per-pattern chips. Expanded mode offers checkboxes, select helpers (all / none / by pattern / by agent), and on-demand per-row `Explain`.
- **Partial decisions:** decided calls execute immediately via `resolve_approval_batch(decisions, null)`; the group card stays open with a 3-segment progress bar (`allowed` / `denied` / `waiting`) and `"show N decided"` until the last waiting call resolves.

---

## Double Framing Hooks

- `crates/double/src/class.rs`: `CardKind::ApprovalGroup` (`"approval_group"`) and `Card::ApprovalGroup` keyed as `approval_group:<tool>:<risk>:<requester>`.
- `crates/double/src/ladder.rs`: `hard_cap` enforces the same `destructive` (≤ L1) and `mutating` opt-in caps on `approval_group:*` keys.
- `crates/double/src/events.rs`: additive optional fields `group_id`, `member_ids`, `member_choices` (`GroupMemberChoice`) on `DoublePredicted`, and `group_id`, `member_ids` on `DoubleAnswered`.
- `crates/double/src/actor.rs`: `ApprovalGroupDescriptor` and `EvaluateApprovalGroup` discover the group class at L0, strip any `always_ask`, `human_only`, `secret_reads`, or `destructive` member before prediction or acting, publish an L0 `none` prediction, and wire `Republish`, `TakeOver`, `ApprovalResolved` group cleanup, and future L2/L3 `act()` (including `"Allow routine"` skipping flagged members).
- `crates/dreaming/src/rpc_api.rs`: `double_evaluate_group` RPC (returns `Ok(None)` when the double actor is disabled/stopped).

---

## Wire Contract Changes

- **New wire event:** `tools.approval-explained@1` (`ApprovalExplained`, `ApprovalExplainState`, `ApprovalOutlier`), registered in `tools::declare_wire`, mirrored in `rpc-compose::client_mirror`, and relayed across mesh sessions in `sessionsync`.
- **New RPC methods:**
  - `explain_approvals(req: ExplainApprovalsRequest) -> bool` on `AgentHubApi` (supports `mode: group | each`, `force`, and mesh owner forwarding).
  - `get_approval_ux_settings() -> ApprovalUxSettings` and `set_approval_ux_settings(settings) -> ApprovalUxSettings` on `ToolsSettingsApi` (added to `rpc_machines::FORWARDABLE` for multi-machine Settings).
  - `double_evaluate_group(group: ApprovalGroupDescriptor) -> Option<DoublePredicted>` on `DreamsApi`.
- **Additive double wire fields:** `group_id`, `member_ids`, `member_choices` on `DoublePredicted`; `group_id`, `member_ids` on `DoubleAnswered`; `approval_group` variant on `CardKind`.

---

## Settings (`tools.approval_ux`)

Configured in `config.yaml` under `tools.approval_ux` (sibling of `tools.approvals: bool`) and exposed in **Settings → Agent → Approvals**:

| Setting | Config key | Default | Bounds |
| --- | --- | --- | --- |
| Group similar approvals | `group_similar` | `true` | bool |
| Smallest group | `min_group_size` | `3` | `2..=20` |
| Collect window | `collect_window_ms` | `1500` | `0..=30000` (shared with secret-read batching) |
| Collapse groups larger than | `collapse_after` | `5` | `2..=50` |
| Explain approvals | `explain_mode` | `group` | `group \| each \| off` |
| Explain flagged calls on their own | `explain_flagged` | `true` | bool |
| Skip obvious calls | `skip_obvious` | `true` | bool |
| Destructive calls get their own card | *(read-only)* | `always` | Hardcoded invariant |

---

## Deferred

- **Per-chat override menu (`⋯` on card):** persisting per-chat overrides for grouping/explanation mode in `sessions` SQLite rows is deferred to a follow-up so the initial schema stays minimal.
- **Chat channels (Slack / Telegram / Signal):** single-card explanations and grouped approval cards are desktop/web UI only for now; chat channels continue rendering individual approvals as before.
- **Double group training & L1–L3 promotion:** v1 puts all wire, class-key, exclusion, and `act()` framing in place and emits L0 `none`; training group-level heads and prequential scoring on group decisions are deferred to a follow-up.

---

## Follow-up: Dedicated Approval Explainer Helper Model (2026-12-04)

Per owner request, approval explanations use their own helper model slot in **Settings → Models → Helpers** instead of reusing the title model role and cost bucket:

- **Role & cost attribution (`crates/runtime/src/side_call.rs`):**
  - `ModelRole::Approval` resolves `agent.approval_model` → `agent.title_model` → the session's model (mirroring `ModelRole::Escalate`).
  - `CallKind::ApprovalExplain` (`"approval_explain"`) attributes single and grouped explanation calls separately from `title` on the Costs page.
  - `Session::handle(ExplainSideCall)` uses `ModelRole::Approval` and `CallKind::ApprovalExplain`.
- **Config keys (`agent.*` in `config.yaml`):**
  - `agent.approval_model`: unset default (inherits `agent.title_model`, then the session's model).
  - `agent.approval_effort`: default `"low"` (sent when `agent.approval_model` answers; `~` / `null` clears it to the model's default). Disabling explanations entirely continues to be controlled via `tools.approval_ux.explain_mode: off` (Settings → Agent → Approvals).
- **RPCs (`AgentSettingsApi` in `crates/agent/src/rpc_settings.rs`, forwardable in `rpc_machines::SETTINGS_FORWARDABLE`):**
  - `approval_model() -> ApprovalModel { model, effective }`
  - `set_approval_model(model: Option<String>) -> Option<ModelInfo>`
  - `approval_effort() -> Option<String>`
  - `set_approval_effort(effort: Option<String>) -> Option<String>`
- **Settings UI (`crates/desktop/ui/src/components/settings/Helpers.tsx`):**
  - Adds the **Approval explainer** row with `ModelCombobox`, effort chips, fallback label `"Same as titles"`, capability gating (`useQuerySupport`), and 227 copy-to-other-machines support.
- **UI wire bindings (`crates/desktop/ui/src/lib/approval-ux-wire.ts`, `sessions.ts`):**
  - `approval-ux-wire.ts` re-exports all 239 wire types from generated `src/rpc/bindings/**` and calls `get_approval_ux_settings`, `set_approval_ux_settings`, `explain_approvals`, and `double_evaluate_group` through the generated `Api` client.
  - `sessions.ts` handles `tools.approval-explained@1` directly in the typed `switch (item.key)` receive path.
