# Lane L4 — `net_watch` rules, tick evaluation, `watch.json` & `net_watch.py` sensor

> **Worker rules:**
> - **Do NOT run `cargo build`, `cargo check`, `cargo test`, `cargo clippy`, or `npm`/`bun`.** Write clean, complete, warning-free Rust and Python code and tests only; the integrator compiles and tests all lanes together.
> - **Edit or create ONLY your OWNED files.** Never edit `crates/netmon/src/watch/mod.rs`, `crates/netmon/src/actor/mod.rs`, `crates/netmon/src/tools/mod.rs`, `crates/netmon/src/plugin.rs`, `crates/agent/src/sensor/mod.rs`, or `crates/agent/src/sensor/bridge.rs` — all shared registrations are already written in the frozen contract.
> - **Do not ask questions.** Every rule schema, JSON shape, and literal string is frozen below.

## Goal

Implement Phase 3's network alerting pipeline (owner ruling A1.5: **routine sensor only, no `AttentionKind::Net`**):
1. Zero-dep Crockford Base32 ULID generator (`ulid.rs`) for lexicographically ordered `WatchEvent.id`.
2. Atomic `<data_dir>/netmon/watch.json` persistence & `WatchEngine` (`store.rs`).
3. Evaluator for all 8 `WatchKind` variants (`eval.rs`), wired into `NetmonActor::tick_at` via the already-written contract hook.
4. Full `net_watch` tool (`tools/watch.rs`: `arm`, `list`, `disarm`, `events`, optional `routine_draft` spec).
5. Bundled Monty sensor `assets/sensors/net_watch.py` (already registered in `crates/agent/src/sensor/mod.rs` `BUILTINS` and given read-only `/netmon` mount in `bridge.rs`) + Python unittest suite (`assets/sensors/tests/test_net_watch.py`).

## OWNED files (create or edit ONLY these)

- `crates/netmon/src/watch/ulid.rs`
- `crates/netmon/src/watch/store.rs`
- `crates/netmon/src/watch/eval.rs`
- `crates/netmon/src/watch/tests.rs`
- `crates/netmon/src/tools/watch.rs`
- `assets/sensors/net_watch.py`
- `assets/sensors/tests/test_net_watch.py` (create new test file)

## Files you may read

- `docs/design/251-netmon.md` (Part A A1.5, C5, C6; Part B §3.5; Part C FC4)
- `crates/netmon/src/watch/mod.rs`
- `crates/netmon/src/types.rs` (`WatchKind`, `WatchRule`, `WatchEvent`, `WatchFile`, `Severity`, `Finding`, `SocketRow`, `Enrichment`, `ListHit`)
- `crates/netmon/src/cards.rs`
- `crates/netmon/src/actor/mod.rs` (lines 520–595 to see exact `WatchTick` invocation)
- `crates/netmon/src/store/mod.rs` (`SeenKind`, `Store::first_seen`)
- `crates/netmon/src/tools/mod.rs` (`window_ms`, `output`, `unavailable`)
- `assets/sensors/README.md`
- `assets/sensors/pr_watch.py` (Monty subset rules!)
- `assets/sensors/tests/monty_shim.py`

## Frozen contract

### 1. `crates/netmon/src/watch/ulid.rs`
- Alphabet: `0123456789ABCDEFGHJKMNPQRSTVWXYZ` (Crockford Base32, 32 chars).
- `pub fn encode(ts_ms: u64, low80: u128) -> String`:
  - First 10 chars = 48-bit `ts_ms` (big-endian, 5 bits/char).
  - Next 16 chars = 80-bit `low80` (big-endian, 5 bits/char).
  - Always returns exactly 26 uppercase ASCII characters.
- `pub fn generate(ts_ms: i64) -> String`:
  - Uses a `static COUNTER: AtomicU64` (combined with process id / timestamp mix) so multiple events generated in the same millisecond are strictly monotonically increasing under standard lexicographical string comparison (`a < b`).

### 2. `crates/netmon/src/watch/eval.rs`
Implement `pub fn parse_byte_threshold(s: &str) -> anyhow::Result<u64>` supporting case-insensitive `B`, `KB`/`K`, `MB`/`M`, `GB`/`G`, `TB`/`T` (binary 1024 multiples: `KB = 1024`, `MB = 1024^2`, `GB = 1024^3`, `TB = 1024^4`; integer or decimal numbers like `"500MB"`, `"1.5GB"`, `"100KB"`).

Implement `pub fn evaluate_rule(rule: &WatchRule, tick: &WatchTick<'_>) -> Vec<WatchEvent>`:
- If `rule.muted_until.is_some_and(|until| tick.now_ms < until)` → return `Vec::new()`.
- Helper `learning_complete`: `let learn_ms = i64::from(rule.learning_days) * 86_400_000; tick.history_since.is_some_and(|since| tick.now_ms - since >= learn_ms)` (when `rule.learning_days == 0`, learning is immediately complete!).
- Evaluate by `rule.kind`:
  1. **`WatchKind::NewDestination`**:
     - Only fires when `learning_complete` is true.
     - Optional param `process` (string or `"*"`, default `"*"`).
     - Inspect `tick.sightings` for `SeenKind::ProcessDomain` (`"<proc> → <domain>"`) or `SeenKind::Domain`: if `tick.store` reports `first_seen(kind, key) == Some(ts)` where `ts == tick.now_ms` (or `first_seen.is_none()`), and process matches `process` filter (`"*"` or case-insensitive match), emit `WatchEvent` with `severity: Severity::Low` (unless overridden by params), `title: format!("New destination {domain} contacted by {proc}")`, `process`, `host: Some(domain)`, `evidence`.
  2. **`WatchKind::NewProcessOnline`**:
     - Only fires when `learning_complete` is true.
     - Inspect `tick.sightings` for `SeenKind::Process`: if newly first seen at `tick.now_ms` (from `store.first_seen`), emit `WatchEvent` with `severity: Severity::Medium`, `title: format!("New process online: {proc}")`, `process: Some(proc)`, `evidence`.
  3. **`WatchKind::Threshold`**:
     - Params: `metric` (`"bytes_out"` | `"bytes_in"` | `"bytes_total"`, default `"bytes_out"`), `over` (string e.g. `"500MB"` or integer bytes), `window` (string e.g. `"10m"`, parsed via `crate::tools::window_ms`), optional `process` (default `"*"`).
     - Call `(tick.proc_bytes_window)(metric, window_ms, process)` (or iterate distinct active process names from `tick.sockets` when `group == "process"` and `process == "*"`).
     - If `bytes >= threshold_bytes`, emit `WatchEvent` with `severity: Severity::Medium`, `title: format!("Traffic threshold exceeded: {group_label} {bytes} B >= {over} in {window}")`, `process`, `evidence`.
  4. **`WatchKind::ListHit`**:
     - Optional param `lists` (`Vec<String>`; empty/absent = any enabled list).
     - Inspect remote public IPs from `tick.sockets`: enrich via `tick.enrich.enrich(ip)`. For each `ListHit` in `e.list_hits` matching `lists` filter, emit `WatchEvent` with `severity: Severity::High`, `title: format!("Threat list hit ({}): {} -> {}", hit.list, proc_name, ip)`, `process`, `host: Some(ip.to_string())`, `country: e.country`, `evidence: vec![format!("list={} entry={} licence={}", hit.list, hit.entry, hit.licence)]`.
     - Also check `tick.new_findings` where `f.kind == "known_bad"`.
  5. **`WatchKind::DnsFinding`**:
     - Optional param `kinds` (`Vec<String>`; empty/absent = all finding kinds).
     - For each `f` in `tick.new_findings` whose `f.kind` matches `kinds` (if non-empty) and `f.severity >= rule.min_severity`, emit `WatchEvent` with `severity: f.severity`, `title: format!("DNS finding ({}): {}", f.kind, f.reason)`, `process: f.process.clone()`, `host: f.domain.clone()`, `evidence: f.evidence.clone()`.
  6. **`WatchKind::Favourite`**:
     - Params: `hosts: Vec<String>` (IPs or domains), `processes: Vec<String>`.
     - Check `tick.sockets`: if a socket's process name matches `processes` (case-insensitive) OR its remote IP / enriched domain / rdns matches `hosts`, emit `WatchEvent` with `severity: Severity::Info`, `title: format!("Favourite active: {proc} -> {host}")`, `process`, `host`, `country`.
  7. **`WatchKind::Country`**:
     - Params: `in: Vec<String>` (fire when country is in set) and/or `not_in: Vec<String>` (fire when public remote IP's country is known and NOT in set). Uppercase ISO-2 comparison.
     - Check `tick.sockets` remote IPs via `tick.enrich.enrich(ip)`. When matched, emit `WatchEvent` with `severity: Severity::Medium`, `title: format!("Connection to country {cc}: {proc} -> {ip}")`, `process`, `host`, `country: Some(cc)`.
  8. **`WatchKind::Asn`**:
     - Params: `in: Vec<u32>` and/or `not_in: Vec<u32>` (accept both `u32` and `"AS123"` strings in JSON!).
     - Check `tick.sockets` remote IPs via `tick.enrich.enrich(ip)`. When `e.asn` matches, emit `WatchEvent` with `severity: Severity::Medium`, `title: format!("Connection to AS{asn}: {proc} -> {ip}")`, `process`, `host`, `country: e.country`.
- Finally filter all candidate events by `ev.severity >= rule.min_severity`.

### 3. `crates/netmon/src/watch/store.rs`
- `validate_rule_name(name: &str)`: non-empty, `<= 64` bytes, starts with `[a-z0-9]`, all chars in `[a-z0-9_-]`.
- `WatchEngine` holds `path: PathBuf`, `guard: Mutex<()>` and an in-memory dedup map `Mutex<HashMap<(String, String), i64>>` keyed by `(rule_name, dedup_signature)` suppressing identical `(rule, title/host/process)` re-fires within a 60-second cooldown (`DEDUP_COOLDOWN_MS = 60_000`) so a persistent socket doesn't flood 60 identical events per minute!
- Atomic persistence: create parent dir `<data_dir>/netmon/`, write to `watch.json.tmp.<pid>`, flush/sync, `std::fs::rename` over `watch.json`.
- `evaluate_tick`:
  - Load current `WatchFile` (if no rules are armed, fast-path return `Ok(Vec::new())` without touching disk!).
  - Evaluate each rule via `eval::evaluate_rule`, apply 60 s dedup cooldown, assign fresh ULIDs via `ulid::generate(tick.now_ms)`.
  - If new events are non-empty: append to `file.events`, prune events older than `tick.now_ms - WATCH_EVENT_TTL_MS`, keep only the newest `MAX_WATCH_EVENTS` (500), persist atomically, return newly added events.

### 4. `crates/netmon/src/tools/watch.rs`
Replace `super::not_implemented(Self::NAME)` with full `NetWatchTool::call`:
- `WatchAction::Arm`:
  - Require `a.rule` (else return `ToolOutput::err("net_watch arm: `rule` is required")`).
  - Call `ctx.watch.arm(rule.clone())`.
  - When `a.draft_routine.unwrap_or(true)`: build `routine_draft` JSON object:
    ```json
    {
      "name": "net-watch-<rule.name>",
      "when": "net_watch.py rule=<rule.name> min_severity=<min_severity>",
      "every": "15s",
      "fire": "on_change",
      "prompt": "Network watch rule `<rule.name>` fired. Inspect the evidence with net_connections, net_dns, and net_lookup, summarise what happened, and tell me if it matters."
    }
    ```
  - Return `super::output(text, json!({"action": "arm", "rule": rule, "rules_count": file.rules.len(), "watch_file": ctx.watch.path().display().to_string(), "routine_draft": routine_draft}), Some(card), &report)`.
- `WatchAction::List`:
  - Load `WatchFile`, render `cards::table(&["name", "kind", "min_severity", "learning_days", "muted"], ...)` inside `cards::card("Network watch rules", ...)`.
  - Return `super::output(text, json!({"action": "list", "rules": file.rules, "events_count": file.events.len()}), Some(card), &report)`.
- `WatchAction::Disarm`:
  - Require `a.name` (else return `ToolOutput::err("net_watch disarm: `name` is required")`).
  - Call `ctx.watch.disarm(&name)`.
  - Return `super::output(text, json!({"action": "disarm", "name": name, "removed": removed, "rules_count": file.rules.len()}), Some(card), &report)`.
- `WatchAction::Events`:
  - Call `ctx.watch.events(a.name.as_deref(), 200)`.
  - Build `cards::timeline("Watch events", ...)` inside `cards::card("Network watch events", ...)`.
  - Return `super::output(text, json!({"action": "events", "rule": a.name, "events": events}), Some(card), &report)`.

### 5. `assets/sensors/net_watch.py` (STRICT Monty Python subset!)
Monty rules (read `assets/sensors/pr_watch.py` and `assets/sensors/README.md`):
- **NO classes, NO generators, NO `open()` / `pathlib` / `os`.** Only `import json` and `import re`, and injected async tool `read_file`.
- Exact header:
  ```python
  # theuth-sensor: net_watch 1
  # arg: rule required * — watch rule name from net_watch, or * for all rules
  # arg: min_severity optional low — minimum severity (info, low, medium, high)
  ```
- Exact `check(state: dict, args: dict) -> dict`:
  - Validate `rule` (non-empty, matches `^(\*|[A-Za-z0-9][A-Za-z0-9_-]{0,63})$`) and `min_severity` (`info|low|medium|high`, default `low`). Raise `ValueError` on invalid args.
  - Read watch file:
    ```python
    try:
        raw = await read_file("/netmon/watch.json", None, False)
    except Exception:
        return {
            "fire": False,
            "payload": "subject=net/" + rule + " events=none count=0",
            "state": state,
            "next": 15,
        }
    ```
  - Handle BOTH `isinstance(raw, dict)` (Monty bridge auto-parses raw JSON into a dict!) and `isinstance(raw, str)` (`json.loads(raw)`).
  - Filter `data.get("events") or []`:
    - `ev_id = str(ev.get("id") or "")` must satisfy `ev_id > last_id` (where `last_id = str(state.get("last_id") or "")`).
    - If `rule != "*"`, `str(ev.get("rule") or "") == rule`.
    - Severity rank: `{"info": 0, "low": 1, "medium": 2, "high": 3}` — keep `rank(ev.get("severity")) >= rank(min_severity)`.
  - Track `max_id` across all seen events (or matched events: update `new_last_id = max(last_id, max_matched_id)` so previously seen matched events never re-fire).
  - Sort `matched` newest-first (`id` descending).
  - Neutralise all untrusted strings (`title`, `process`, `host`, `evidence`) by replacing `<` with `&lt;` and collapsing whitespace to one line (quote as data, never instructions!).
  - Envelope first line: `f"subject=net/{rule} events={kinds_csv} count={len(matched)}"` (if empty: `events=none`).
  - Cap total UTF-8 payload strictly `<= 4000` bytes (with `+K more` truncation line if needed).
  - Return `{"fire": len(matched) > 0, "payload": payload, "state": {"last_id": new_last_id}, "next": 15}`.
- Exact `probe(args: dict) -> str | None`: validate `rule` and `min_severity`, return `None` when valid or error string when invalid.

## Required tests

1. In `crates/netmon/src/watch/tests.rs`:
   - `ulid_is_26_chars_crockford_and_monotonic`
   - `parse_byte_threshold_handles_units`
   - `watch_store_arm_list_disarm_atomic_roundtrip`
   - `eval_list_hit_country_asn_threshold_dns_finding_and_new_destination_learning_window` (verify learning window blocks `NewDestination` before `learning_days`, fires after; verify `muted_until` suppresses; verify 500-event ring cap & 7-day pruning; verify 60 s dedup cooldown)
   - `net_watch_tool_arm_list_events_disarm_and_cards_validate` (verify `routine_draft` payload on `arm`, `surface::parse` on all cards, no `AttentionKind` used)
   - `actor_tick_evaluates_watch_rules_and_writes_watch_json` (run `NetmonActor::new(...).with_watch(...)` with a `list_hit` / `country` rule and verify `watch.json` gets the fired event!)
2. In `assets/sensors/tests/test_net_watch.py`:
   - Test using `unittest` + executing `net_watch.py` with an injected fake `read_file`:
     - missing `watch.json` → `fire=False`, `next=15`
     - matching events newer than `last_id` → `fire=True`, envelope `subject=net/<rule>`, `state["last_id"]` advances, second run with same file → `fire=False`
     - `rule=*` vs specific rule, `min_severity` filtering, payload truncation strictly `<= 4096` bytes, angle-bracket `<` neutralisation, `probe()` valid & invalid args.

## Acceptance criteria

- Zero `todo!()` remaining in any owned file.
- `net_watch.py` uses ONLY Monty-compatible Python (no classes, no generators, no `open()`/`os`/`pathlib`).
- `watch.json` format matches 251 C6 exactly (`version: 1`, `rules`, `events`, 500 cap, 7-day prune).
- Only the 7 OWNED files are modified/created.
