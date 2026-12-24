# Lane L2: Agent Tools (`agent_put`, `agent_propose`, `agents_list`, `agent_draft`)

**Feature:** Optional `org` tag on roster agents (design `docs/design/255-orgtag-plan.md`, board T-876).
**Worker rules:**
- Write code and unit tests **only**. Do **NOT** run `cargo build`, `cargo check`, `cargo test`, or `npm`/`bun`. One integrator compiles and tests all lanes together.
- Edit **ONLY** your OWNED files listed below. Never modify another lane's files.
- Do not hardcode any machine hostname, path, or username.
- Follow the frozen contract verbatim — every public name, type, and literal string is fixed.

---

## 1. Goal

Wire the optional `org` tag through every LLM-facing agent management tool:
1. `agent_propose` and `agent_put` (`crates/roster/src/tools.rs`): accept `org: Option<String>`, normalize/validate via `crate::org::normalize_org`, preserve on omitted edit, clear with `""`, update tool descriptions, `PROMPT`, and `agents_list` tool output (both text and structured JSON).
2. `agent_draft` (`crates/app/src/agent_draft.rs`): accept `org: Option<String>`, validate via `roster::org::normalize_org`, render `org \`...\`` in the draft card metadata when present, and document `org` in the description and Replace clear-value receipt.
3. Update existing `AgentProposeArgs { ... }` test helpers in `crates/roster/src/tests/` and add comprehensive tests.

---

## 2. Owned Files (Create or Edit ONLY These)

1. `crates/roster/src/tools.rs`
2. `crates/roster/src/tests/desk_roster_edits.rs`
3. `crates/roster/src/tests/agent_environments.rs`
4. `crates/roster/src/tests/agent_limits.rs`
5. `crates/app/src/agent_draft.rs`

## 3. Files You May Read (Do NOT Edit)

- `docs/design/255-orgtag-plan.md`
- `crates/roster/src/org.rs`
- `crates/roster/src/types.rs`
- `crates/roster/src/file.rs`
- `crates/roster/src/lib.rs`

---

## 4. Frozen Contract (Already Committed on `plan-orgtag`)

- `AgentFile.org: Option<String>` exists in `crates/roster/src/types.rs`.
- `crate::org::normalize_org(raw: Option<String>) -> Result<Option<String>, String>` (re-exported as `roster::normalize_org` and `roster::org::normalize_org`) validates and trims `org`:
  - `None` or whitespace-only → `Ok(None)`
  - Control characters → `Err("org: control characters are not allowed")` (`ERR_ORG_CONTROL_CHARS`)
  - `> 64` Unicode scalar values → `Err("org: expected at most 64 characters")` (`ERR_ORG_TOO_LONG`)
- Do NOT edit `crates/roster/src/org.rs` or `crates/roster/src/types.rs` (owned by L1).

---

## 5. Step-by-Step Work

### Step 1: `crates/roster/src/tools.rs`
1. **`PROMPT` constant** (around L19–30):
   - Include `org` in the optional fields list:
     `plus org / model / effort / tools / mcp / budget / capabilities as needed`
2. **`AgentProposeArgs`** (around L44; flattened into `AgentPutArgs`):
   - Add right after `pub reports_to: Option<String>,`:
     ```rust
     /// Optional organisation tag for grouping in the Agents view (free text, up to 64 chars). On edit: omit to keep stored, pass `""` to clear.
     #[serde(default)]
     pub org: Option<String>,
     ```
3. **`file_of(...)`** (around L196):
   - Compute `let org = crate::org::normalize_org(merge_clearable_str(a.org, None))?;`
   - Populate `org,` on the returned `AgentFile { ... }` right after `reports_to,`.
4. **`merge_onto(...)`** (around L275):
   - Exhaustively destructure `org: prev_org,` from `AgentFile` and `org,` from `AgentProposeArgs`.
   - Compute `let org = crate::org::normalize_org(merge_clearable_str(org, prev_org))?;`
   - Populate `org,` on the returned `AgentFile { ... }` right after `reports_to,`.
   - Note: `org` is presentation-only, so `AgentPutTool::call` does **not** restrict editing `org` from the root `theuth` desk (unlike `budget`, `limits`, `environments`, or `subagents_exceed_parent`).
5. **`AgentPutTool::description()`** (around L526):
   - Update the clear-with-`""` sentence to include `` `org` ``:
     `pass `\"\"` to clear `org`, `model`, `effort`, `tools`, `capabilities`, `memory_model`, or `memory_effort` to default`
6. **`AgentsListTool`** (around L732–805):
   - Update `description()` to mention optional `org`: `name, title, who it reports to, optional org, its graph \`roles\`, ...`.
   - In `call()`:
     - In the text summary line (right after the `budget` block and before `if !f.roles.is_empty()`):
       ```rust
       if let Some(org) = &f.org {
           s.push_str(&format!(" org: {org}"));
       }
       ```
     - In the structured JSON object (`rows.push(serde_json::json!({ ... }))`):
       Add `"org": f.org,` right after `"reports_to": f.reports_to,`.
7. **Unit tests in `crates/roster/src/tools.rs`**:
   - Add `org: None,` to `args(...)` helper (around L888).
   - Add `"org"` to the `for field in [...]` loop in `agent_put_schema_documents_clear_values` (around L1045) so JSON Schema pins `""` clearing documentation.
   - Add test `org_round_trip_through_file_of_and_merge_onto`:
     - `file_of` trims `Some("  4aDay  ")` → `Some("4aDay")`, treats `Some("")` / `None` → `None`, rejects control chars (`"a\nb"`) and >64 chars.
     - `merge_onto` with `org: None` preserves stored `"4aDay"`.
     - `merge_onto` with `org: Some("GSC".into())` replaces `"4aDay"` with `"GSC"`.
     - `merge_onto` with `org: Some("".into())` or `Some("   ".into())` clears back to `None`.
     - `merge_onto` rejects invalid `org` (control chars / >64 chars).

### Step 2: Update Existing Test Helpers & Add Tool Integration Tests in `crates/roster/src/tests/`
1. `crates/roster/src/tests/agent_environments.rs`: add `org: None,` to `propose_with_envs` (around L216).
2. `crates/roster/src/tests/agent_limits.rs`: add `org: None,` to the `AgentProposeArgs { ... }` literal (around L1233).
3. `crates/roster/src/tests/desk_roster_edits.rs`:
   - Add `org: None,` to `propose_args(...)` helper (around L145).
   - Add integration tests covering:
     - Owner chat `agent_put` creating an agent with `org: Some("4aDay".into())`, writing `org: "4aDay"` to `agents/<name>.md`, editing it without `org` (preserves `"4aDay"`), changing it to `"GSC"`, and clearing it with `Some("".into())`.
     - Root `theuth` desk `agent_put` editing an existing agent's `org` without requiring an approval.
     - `agent_propose` with `org: Some("GSC".into())` landing paused with `org: "GSC"` persisted on disk.
     - `agents_list` tool returning `org: 4aDay` in text output and `"org": "4aDay"` (or `null` when absent) in structured JSON.

### Step 3: `crates/app/src/agent_draft.rs`
1. **`AgentDraft`** (around L30):
   - Add right after `pub reports_to: String,`:
     ```rust
     /// Optional organisation tag for grouping in the Agents view (free text, up to 64 chars).
     #[serde(default)]
     pub org: Option<String>,
     ```
2. **`then(...)`** (around L136 and L152):
   - Add `` `org` `` to the `""` clear list in BOTH the `theuth` desk replace receipt and the owner (`None`) replace receipt:
     `\"\"` for `org`, `model`, `effort`, `tools`, `capabilities`, `memory_model`, `memory_effort`
3. **`AgentDraftTool::description()`** (around L170):
   - Include `org?` in the documented draft object: `{name, title, reports_to, org?, model?, ...}`.
4. **`validate(...)`** (around L276):
   - Call `roster::org::normalize_org(d.org.clone())?;` so invalid `org` (control chars or >64 chars) is refused before drawing a card.
5. **`source(...)`** (around L366):
   - Right after `reports to \`{}\`` is added to `meta`, if `let Some(org) = d.org.as_deref().map(str::trim).filter(|o| !o.is_empty())`, insert/push `format!("org `{org}`")` into `meta`:
     ```rust
     let mut meta = vec![format!("reports to `{}`", d.reports_to.trim())];
     if let Some(org) = d.org.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
         meta.push(format!("org `{org}`"));
     }
     meta.extend([
         format!("model `{}`", d.model.as_deref().unwrap_or("default")),
         format!("effort `{}`", d.effort.as_deref().unwrap_or("default")),
         format!("tools `{}`", d.tools.as_deref().unwrap_or("destructive")),
         format!("budget `{}`", d.budget.as_deref().unwrap_or("none")),
     ]);
     ```
   - Notice: when `d.org` is `None` or empty, `meta` stays byte-for-byte identical to today, so existing assertions in `card_buttons_carry_the_draft_id_and_choice_and_replace_when_the_name_exists` continue to pass!
6. **Unit tests in `crates/app/src/agent_draft.rs`**:
   - Add `org: None,` to `draft(...)` helper (around L485).
   - Add `"org"` (``"`org`"``) to the needle checks in `theuth_desk_gets_desk_hire_receipt_and_replace_clear_values`.
   - Add a dedicated test verifying:
     - `AgentDraft` with `org: Some("4aDay".into())` validates, serializes/deserializes, and renders `reports to \`theuth\` · org \`4aDay\` · model \`default\`` in `source(...)`.
     - `AgentDraft` with `org: Some("   ".into())` omits `org` from card meta.
     - `validate` rejects `org` with control chars (`"4a\nDay"`) and >64 chars (`"x".repeat(65)`).

---

## 6. Acceptance Criteria

- [ ] `agent_propose`, `agent_put`, and `agent_draft` all accept optional `org: Option<String>`.
- [ ] `agent_put` preserves `org` when omitted, updates on non-empty string, clears to `None` on `""`, and allows root `theuth` desk edits to `org` on existing agents.
- [ ] `agents_list` tool includes `org` in both text and structured JSON output.
- [ ] `agent_draft` validates `org`, displays `org \`...\`` on draft cards when set, and documents `org` in clear-value replace instructions.
- [ ] All existing `AgentProposeArgs` and `AgentDraft` struct literals in owned files compile with the new field.
- [ ] Only the 5 owned files were modified.
