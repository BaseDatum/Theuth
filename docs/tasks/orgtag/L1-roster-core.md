# Lane L1: Roster Core (`org` Normalization, Front-Matter Parse/Render, Actor & Swift Model)

**Feature:** Optional `org` tag on roster agents (design `docs/design/255-orgtag-plan.md`, board T-876).
**Worker rules:**
- Write code and unit tests **only**. Do **NOT** run `cargo build`, `cargo check`, `cargo test`, `swift test`, or `npm`/`bun`. One integrator compiles and tests all lanes together.
- Edit **ONLY** your OWNED files listed below. Never modify another lane's files.
- Do not hardcode any machine hostname, path, or username.
- Follow the frozen contract verbatim — every public name, type, and error string is fixed.

---

## 1. Goal

Implement the core roster data-model support for the optional, presentation-only `org` tag on `agents/<name>.md`:
1. Implement `normalize_org` in `crates/roster/src/org.rs`.
2. Accept, validate, and round-trip `org:` in `crates/roster/src/file.rs` (`FrontMatter` with `#[serde(deny_unknown_fields)]`, `parse`, `render`, `default_agent`).
3. Wire `org` through `Roster` actor handlers in `crates/roster/src/lib.rs` (`PutAgent` normalization, `put_theuth` refusal, `ListAgents` invalid-file fallback).
4. Update exhaustive `AgentFile` struct literals and tests in `crates/roster/src/types.rs` and `crates/roster/src/attention.rs`.
5. Add optional `public var org: String? = nil` to Swift `TheuthKit`'s `AgentFile` model.

---

## 2. Owned Files (Create or Edit ONLY These)

1. `crates/roster/src/org.rs`
2. `crates/roster/src/file.rs`
3. `crates/roster/src/lib.rs`
4. `crates/roster/src/types.rs`
5. `crates/roster/src/attention.rs`
6. `crates/desktop/companion/Sources/TheuthKit/Models.swift`

## 3. Files You May Read (Do NOT Edit)

- `docs/design/255-orgtag-plan.md`
- `crates/roster/src/rpc.rs`
- `crates/roster/src/store.rs`
- `crates/roster/src/config.rs`

---

## 4. Frozen Contract (Already Committed on `plan-orgtag`)

- `crates/roster/src/lib.rs` already exports `pub mod org;` and `pub use org::{ERR_ORG_CONTROL_CHARS, ERR_ORG_TOO_LONG, ERR_THEUTH_ORG_IMMUTABLE, ORG_MAX_CHARS, normalize_org};`.
- `crates/roster/src/org.rs` defines:
  - `pub const ORG_MAX_CHARS: usize = 64;`
  - `pub const ERR_ORG_CONTROL_CHARS: &str = "org: control characters are not allowed";`
  - `pub const ERR_ORG_TOO_LONG: &str = "org: expected at most 64 characters";`
  - `pub const ERR_THEUTH_ORG_IMMUTABLE: &str = "theuth is the built-in default agent: org cannot be changed";`
  - `pub fn normalize_org(raw: Option<String>) -> Result<Option<String>, String>`
- `crates/roster/src/types.rs` already has `pub org: Option<String>` on `AgentFile` (with `#[serde(default, skip_serializing_if = "Option::is_none")]` and `#[cfg_attr(feature = "ts", ts(optional))]`) and `#[serde(default)] org: Option<String>` on `AgentFileDe`.

Do NOT rename any exported symbol or change any error constant string.

---

## 5. Step-by-Step Work

### Step 1: `crates/roster/src/org.rs`
Replace the `todo!()` body of `normalize_org` with:
- `None` → `Ok(None)`
- `Some(s)`:
  1. `let trimmed = s.trim();`
  2. If `trimmed.is_empty()` → `return Ok(None);`
  3. If `trimmed.chars().any(char::is_control)` → `return Err(ERR_ORG_CONTROL_CHARS.to_owned());`
  4. If `trimmed.chars().count() > ORG_MAX_CHARS` → `return Err(ERR_ORG_TOO_LONG.to_owned());`
  5. Otherwise `Ok(Some(trimmed.to_owned()))` (preserving original casing).
- Add a `#[cfg(test)] mod tests` block in `crates/roster/src/org.rs` testing all cases.

### Step 2: `crates/roster/src/file.rs`
1. In `FrontMatter` (which has `#[serde(deny_unknown_fields)]`), add `org: Option<String>,` right after `reports_to: Option<String>,`.
2. In `parse(name: &str, text: &str)`:
   - Validate and normalize `let org = crate::org::normalize_org(fm.org)?;`
   - Populate `org,` in the returned `AgentFile { ... }` right after `reports_to: ...`.
3. In `render(f: &AgentFile)`:
   - Immediately after the `if f.reports_to != AgentName::DEFAULT { ... }` block, add:
     ```rust
     if let Some(o) = f.org.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
         s.push_str(&format!("org: {}\n", yaml_str(o)));
     }
     ```
   - When `f.org` is `None` or blank, emit nothing.
4. In `default_agent(...)`: set `org: None,` right after `reports_to: "user".to_owned(),`.
5. In existing `crates/roster/src/file.rs` unit tests (`render_parse_round_trip`, `agent_file_json_round_trip`):
   - Populate `org: Some("4aDay: core".into())` (tests quoting/colon round-trip too!) in `render_parse_round_trip` and assert `render(&f).contains("org: \"4aDay: core\"\n")`.
   - Populate `org: Some("GSC".into())` in `hired` in `agent_file_json_round_trip`, and `org: None` in `theuth` (or override in `..hired`).
   - Add dedicated tests in `file::tests` for unquoted `org: gsc`, whitespace trimming, blank `org: ""` → `None`, control chars rejection, >64 char rejection, and omitting `org:` when `None`.

### Step 3: `crates/roster/src/lib.rs`
1. In `Roster::put_theuth(&mut self, mut f: AgentFile)`:
   - Right after the `if f.reports_to.trim() != current.reports_to { ... }` check, add:
     ```rust
     if norm(&f.org) != current.org {
         return Err(ERR_THEUTH_ORG_IMMUTABLE.into());
     }
     ```
2. In `Roster::handle(ListAgents)` invalid-file fallback `AgentFile { ... }` (around L6032):
   - Add `org: None,` right after `reports_to: AgentName::DEFAULT.to_owned(),`.
3. In `Roster::handle(PutAgent)` (around L6229):
   - Normalize and validate `m.0.org = crate::org::normalize_org(m.0.org)?;` before `file::parse(m.0.name.as_str(), &file::render(&m.0))?;`.
   - Note: `PutAgent` must NOT restrict `org` changes to owner-press; `org` is presentation-only.
   - Note: `self.write_file(&m.0)` already updates `store.upsert_agent` and `store.put_engine_agents` with the serialized `AgentFile`, so `agents_list`, `agent_get`, and `engine_agents_list` RPCs automatically return `org`.
4. Add unit tests in `crates/roster/src/lib.rs` `mod tests` verifying:
   - Loading an `agents/<name>.md` file with `org: gsc` succeeds (not `AgentStatus::Invalid`) and `ListAgents` + `GetAgent` + `ListEngineAgents` return `org == Some("gsc")`.
   - `PutAgent` trims/persists `org`, clears `org` when `Some("  ")` or `None`, and rejects >64 chars / control chars.
   - `PutAgent` on built-in `theuth` refuses setting `org: Some("GSC".into())` with `ERR_THEUTH_ORG_IMMUTABLE`.

### Step 4: `crates/roster/src/types.rs`
1. In `types::tests::agent_file_json_round_trip_every_field`:
   - Add `org: Some("4aDay".into()),` to `full`.
   - Add `org: _,` to the exhaustive `let AgentFile { ... } = &full;` destructure.
   - Add assertions verifying:
     - JSON serialized from `AgentFile` with `org: Some("4aDay".into())` contains `"org":"4aDay"` and round-trips.
     - JSON serialized from `AgentFile` with `org: None` does **not** contain the `"org"` key (`!val.as_object().unwrap().contains_key("org")`).
     - JSON with `"org": "  "` deserializes to `org: None`, and JSON omitting `"org"` deserializes to `org: None`.

### Step 5: `crates/roster/src/attention.rs`
1. In the test helper around L4954 (`file: AgentFile { ... }`): add `org: None,` right after `reports_to: "theuth".into(),`.

### Step 6: `crates/desktop/companion/Sources/TheuthKit/Models.swift`
1. Update `public struct AgentFile` (around L167):
   ```swift
   public struct AgentFile: Codable, Equatable, Sendable {
       public var name: String
       public var title: String
       public var org: String?
       public var model: String?
       public var paused: Bool
       public init(name: String, title: String, org: String? = nil, model: String? = nil, paused: Bool = false) {
           self.name = name; self.title = title; self.org = org; self.model = model; self.paused = paused
       }
   }
   ```
   Keeping `org: String? = nil` as a defaulted parameter preserves source compatibility with every existing Swift call site.

---

## 6. Required Tests

- `crates/roster/src/org.rs`: `normalize_org` handles `None`, `Some("")`, `Some("   ")`, `Some("  4aDay  ")`, Unicode (`"日本語"`), exact 64 chars (ok), 65 chars (`ERR_ORG_TOO_LONG`), `\n` / `\t` / `\0` (`ERR_ORG_CONTROL_CHARS`).
- `crates/roster/src/file.rs`: unquoted `org: gsc`, quoted `org: "4aDay: core"`, blank `org: ""` → `None`, invalid `org` fails `parse`, `render_parse_round_trip` includes `org`, minimal file without `org` renders without `org:`.
- `crates/roster/src/types.rs`: `agent_file_json_round_trip_every_field` covers `org: Some(...)`, `org: None` omission, omitted JSON key, blank JSON string.
- `crates/roster/src/lib.rs`: actor-level `ListAgents`, `GetAgent`, `ListEngineAgents`, `PutAgent` set/clear/reject, and `put_theuth` refusal with `ERR_THEUTH_ORG_IMMUTABLE`.

---

## 7. Acceptance Criteria

- [ ] No `todo!()` remains in `crates/roster/src/org.rs`.
- [ ] Every `AgentFile { ... }` literal across all owned files populates `org`.
- [ ] `FrontMatter` accepts `org:` while keeping `#[serde(deny_unknown_fields)]` intact for truly unknown fields.
- [ ] `AgentFile.org` is omitted in JSON and YAML when `None`.
- [ ] No changes to routing, desks, budgets, limits, environments, profiles, or knowledge scoping.
- [ ] Only the 6 owned files were modified.
