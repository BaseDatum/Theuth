---
name: decks
description: Design, build, and onboard collaborative live Decks (native json_render + restricted OpenUI + strict HTML + live Markdown note sections powered by Monty Python scripts with live data binding, dry-run script checking, full session/MCP tools, sustained triggers, native mesh sources, and optional owner-granted per-Deck trust).
---

# Decks — Onboarding & Authoring Guide

Installed at `<data_dir>/skills/decks.md` by engine startup (`first_run`) and discoverable in `list_skills` / `load_skill("decks")` and the Skills UI.

A **Deck** is a native collaborative live document combining:
- **Visual sections** (`json_render`, `openui` [64 KiB cap], `note`, strict-CSP `html`) stored as stable-ID `Y.Map` entries in a `DocKind::Deck` CRDT document.
- **Executable data & actions** powered by a portable Monty Python script running inside an isolated Deck `SessionId` (`<data_dir>/deck-work/<deck_id>`) with the exact same live `ToolRegistry`, `session_repl_config` type checker, and configured MCP namespace as a normal agent session.

## Happy Path (Always Follow This Order)

1. `deck_create(title=...)` — creates the Deck and its isolated `SessionId`.
2. `deck_section_add(...)` — add sections with live bindings (`data_key`, element `bind`, `$deck_data`, `{{path}}`, or `window.theuthDeck`) and optional `height` (`80..=2000` px).
3. `deck_script_check(deck_id, code)` — **dry-run before proposing**: runs the exact approval-time Monty/ty type check, executes `on_start` + one `on_step`/`collect` step (stubbing billed model tools like `invoke`, `spawn_subagent`, `consult`, and `advise`), writes **nothing**, touches no runtime or backoff state, requires **no approval**, and returns `{ok, type_errors, exception, frame, bind_report}`. Fix any type errors, exceptions, or `missing_key`/`unsupported` entries here until `ok == true` and every live section reports `status: "bound"`.
4. `deck_script_propose(deck_id, code, ...)` — submits the verified script revision (`pending_review` until the owner approves in the Deck UI, or auto-approved if the owner granted machine-local Deck trust). Open the Deck with `show_deck(deck_id)`.
5. `deck_read(deck_id)` & `deck_render(deck_id, section_id=None, width=None, appearance=None)` — inspect `runtime_summary` (`state`, `interval_secs`, `cron`, `next_run_at`, `last_frame_at`, `last_error`), `bind_report`, and render sections offscreen to PNG images + console/render errors (json-render validation, OpenUI parse/runtime, HTML `kind:"error"`), bind status, and rendered height without borrowing the user's screen (up to 12 sections per call; `width` 240–1600, default 960; fails fast with `"no renderer connected"` if no desktop/web app is open).

## Live Data Binding Contract

### Frame & Bind Paths
- A Deck's **frame** is the JSON object passed to `deck_emit(payload, durable=...)`.
- Section-scoped emits — `deck_emit(payload, durable=True, section="kpis")` — merge `payload` into the Deck's last-good snapshot under that section key/dot-path **without clobbering other sections' last-good data**.
- A **bind path** is a dot path into the frame (`kpis`, `raw.daily`, `rows.0.name`); an empty path selects the whole frame.
- `deck_read` and `deck_script_check` compute `bind_report` per section: `{section_id, title, kind, bind, status, last_frame_at, detail, binds?}` where `status` is `"bound" | "missing_key" | "unsupported" | "no_frame" | "static"` (`unsupported` means the frame has the key but that section/component cannot bind to its shape).

### 1. `json_render`
- Section `data_key` (optional dot path): if the value at `data_key` is a full `json-render` spec (`{root, elements}`), it **replaces** the authored spec; otherwise `data_key` selects the slice against which element `"bind"` paths (and `{{path}}` templates) resolve. When `data_key` is omitted, element `"bind"` paths resolve against the whole frame.
- Any element may carry `"bind": "<path>"` alongside `type`/`props`:
  - **Object** → shallow-merged over `props`.
  - **Array** → assigned to the component's primary list prop:
    - `MetricGrid`, `Bars`, `Checklist`, `KeyValueList`, `Timeline`, `Steps`, `Tags`, `LinkList`, `FileList` → `items`
    - `Table` → `rows`
    - `BarChart`, `LineChart` → `series` if items look like series, otherwise derives `{labels, series}` from `[{label, value}, ...]`
    - `Sparkline` → `values`
  - **Scalar** → `value` (`Metric`, `Gauge`, `Progress`) or `text` (`Text`, `Heading`).
  - **Missing path** → authored `props` are kept and `bind_report` reports `missing_key`.

**Worked example — `MetricGrid` bound to `kpis`:**
```json
{
  "root": "kpis",
  "elements": {
    "kpis": {
      "type": "MetricGrid",
      "bind": "kpis",
      "props": {
        "items": [
          { "label": "Revenue", "value": "—" },
          { "label": "Active Users", "value": "—" }
        ]
      }
    }
  }
}
```
Emitted frame slice: `{"kpis": [{"label": "Revenue", "value": "$48.2k", "trend": "up"}, {"label": "Active Users", "value": "1,204"}]}`.

**Worked example — `BarChart` bound to `daily`:**
```json
{
  "root": "chart",
  "elements": {
    "chart": {
      "type": "BarChart",
      "bind": "daily",
      "props": {
        "title": "Daily Signups",
        "labels": [],
        "series": []
      }
    }
  }
}
```
Emitted frame slice: `{"daily": [{"label": "Mon", "value": 18}, {"label": "Tue", "value": 24}, {"label": "Wed", "value": 31}]}`.

### 2. `openui` (64 KiB cap)
- Full frame is exposed as live state `$deck_data` and runtime status as `$deck_status` (`{state, last_frame_at, error}`).
- Declaring `$deck_data = {}` at the top of OpenUI source validates cleanly and is overwritten by live data.
- If `data_key` is set on the section, `$deck_data` holds that resolved slice instead of the whole frame.

**Worked example — `openui` using `$deck_data`:**
```openui
$deck_data = {}
root = Card([
  Header("Pipeline Health", $deck_data.updated),
  Metric("Open Deals", $deck_data.open_deals),
  TextContent($deck_data.summary)
])
```

### 3. `note` (Live Markdown)
- `{{path}}` (and `{{path|fallback}}`) interpolates dot paths into the frame (`{{total}}`, `{{raw.daily.0.value}}`).
- Fenced ```` ```json-render ```` and ```` ```mermaid ```` blocks inside a `note` render as diagrams, with `{{path}}` interpolation applied **first**.
- Do **not** set a bare `data_key` on a `note` without `{{path}}` placeholders — `bind_report` flags that as `unsupported`.

**Worked example — `note` with `{{total}}` and a fenced `json-render` block:**
````markdown
### Weekly Digest

Total processed this week: **{{total|0}}** events (status: {{status|unknown}}).

```json-render
{
  "root": "g",
  "elements": {
    "g": {
      "type": "Gauge",
      "props": { "label": "Completion", "value": "{{completion_pct|0}}", "max": 100 }
    }
  }
}
```
````

### 4. `html` (Strict-CSP Sandboxed Custom Visualization)
- Keeps `postMessage({channel: "theuth-deck", kind: "data", payload})` and additionally injects `window.theuthDeck` before author scripts:
  - `window.theuthDeck = { data, status, onData(fn) -> unsubscribe, onStatus(fn), action(name, args) }`
  - `onData(fn)` fires immediately with last-good data if present, then on every frame.
- Host injects theme CSS custom properties onto `:root` and updates them live on theme change:
  `--background`, `--foreground`, `--muted`, `--muted-foreground`, `--card`, `--border`, `--primary`, `--accent`, `--chart-1`..`--chart-6`, `--radius`, `--font-sans`, `--font-mono`.
- **Auto-sizing & `height` rules**: The sandboxed frame auto-sizes to content via `ResizeObserver` (`postMessage({channel: "theuth-deck", kind: "height", px})`) up to the section's optional `height` (`80..=2000` px; default cap `2000` px), then scrolls.
- **Exact CSP**: Served inside `<iframe sandbox="allow-scripts">` (no `allow-same-origin`, no `allow-forms`) with:
  `Content-Security-Policy: sandbox allow-scripts; default-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none'; object-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; media-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'` and `X-DNS-Prefetch-Control: off`. No external network fetches, fonts, CDNs, or form submits — inline all CSS/SVG/JS.

**Worked example — `html` using `window.theuthDeck.onData` and `var(--primary)`:**
```html
<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<style>
  body { margin: 0; padding: 12px; font-family: var(--font-sans); color: var(--foreground); background: transparent; }
  .pill { display: inline-block; padding: 4px 10px; border-radius: var(--radius); background: var(--primary); color: var(--background); font-weight: 600; }
</style>
</head>
<body>
  <div class="pill" id="val">Waiting…</div>
  <script>
    const el = document.getElementById('val');
    window.theuthDeck.onData((frame) => {
      const data = frame && frame.data ? frame.data : frame;
      el.textContent = data && data.total != null ? `Total: ${data.total}` : 'No data';
    });
  </script>
</body>
</html>
```

## Available Agent Tools

- `deck_list`, `deck_create`, `deck_read` — discover, create (`template="front-page"` for the RSS front page, or `example=true` for Workspace Pulse), and inspect sections, `runtime_summary`, `bind_report`, scripts, and latest snapshot/frame.
- `deck_render` — render a Deck's sections (or one `section_id`) offscreen in the connected desktop/web app without borrowing the user's screen; attaches each section's PNG screenshot as an image and returns render/console errors, `bind_status`, rendered `height`, and `runtime_summary` (capped at 12 sections; `width` 240–1600, default 960; fails fast with `"no renderer connected"` when no app is open). For `html` sections, the injected bridge captures an in-frame self-snapshot (including `<canvas>` charts and inline SVG) inside the opaque `sandbox="allow-scripts"` iframe and posts the PNG back to the host without relaxing CSP or sandbox isolation.
- `deck_section_add`, `deck_section_patch`, `deck_section_move`, `deck_section_archive`, `deck_section_delete` (archived sections only), `deck_archived_purge`, `deck_section_history`, `deck_focus` — collaborative section authoring with optimistic CAS (`expected_rev`) and optional `height` (`80..=2000` px).
- `deck_script_check` — dry-run type check + 1 collection step with stubbed model calls (no billed `invoke` calls, no writes, no backoff changes), no approval needed; returns `{ok, type_errors, exception, frame, bind_report}`.
- `deck_script_propose`, `deck_script_read`, `deck_script_run` — propose Monty script revisions (with optional `declared_actions` and `triggers`; omitting `interval_secs`/`schedule_cron` preserves existing cadence), read revisions, or run one step on an **approved** revision (returns `{status..., frame, bind_report, error}`).
- `deck_runtime` — `pause`, `stop`, or `run_once` (`run_once` returns `{frame, bind_report, error}`; `start`/`resume` and `deck_schedule_set` are owner-only in the UI).
- `deck_interact` — invoke a declared interactive action (`on_action`) with JSON Schema validation and caller-scoped idempotency.
- `show_deck` — open `/decks/<id>` in the desktop workspace UI.

*(There is intentionally NO agent tool to approve scripts, change approved cadence via `deck_schedule_set`, move mesh home ownership, or enable/revoke Deck trust.)*

## Portable Monty Deck Script Contract

Write bounded cooperative entrypoints — **never** write an infinite `while True:` loop inside one function:

```python
state: dict = {"count": 0}

async def on_start(last_state):
    global state
    if isinstance(last_state, dict):
        state = dict(last_state)

async def on_step():
    global state
    state["count"] = int(state.get("count", 0)) + 1
    # Call real session/MCP tools as async functions: await my_mcp_tool(...)
    deck_emit({"count": state["count"]}, durable=True, section="summary")
    deck_checkpoint(state)
    deck_sleep(5.0)

async def on_action(action, args, ctx):
    global state
    if action == "reset":
        state["count"] = 0
        deck_checkpoint(state)
        deck_emit({"count": 0}, durable=True, section="summary")
        return {"ok": True}
    raise ValueError(f"unknown action: {action}")
```

### Cooperative Builtins Available in Every Deck
- `deck_emit(data, durable=False, section=None)` — push transient live frame (`durable=False`) or persist durable last-good snapshot (`durable=True`). When `section="key"` is passed, merges into the Deck snapshot under that key without clobbering other sections' last-good data. Secrets are automatically redacted.
- `deck_metric(name, value, meta=None)` — emit a typed metric sample evaluated by host-side sustained triggers on the approved script revision.
- `deck_checkpoint(state)` — persist compact JSON state for cold `on_start(last_state)` recovery across upgrades/restarts.
- `deck_sleep(seconds)` — request cooperative pause before the next `on_step()` (clamped `0.1..=3600`s; overridden if the owner sets an explicit cadence via `deck_schedule_set`).
- `deck_state()` / `deck_last_snapshot()` — read the pre-turn persisted state / last-good snapshot.
- `tools(query=None)` / `help(name)` — inspect live session & MCP tools exposed to this Deck's `SessionId`.

## Onboarding, Trust, Triggers & Mesh Notes

- **Never fake connected data**: Call `tools()` first to see what MCP/session tools exist; label any synthetic demo data explicitly as Example Data.
- **Owner review vs. machine-local trust**: By default `deck_script_propose` enters `pending_review`; owners can also toggle machine-local permanent trust in the full-page Deck UI (`deck_trust_set`), adjust cadence anytime without re-review (`deck_schedule_set`, 5 s–24 h or 5-field cron), and pause/resume/stop/run_once from the UI.
- **Sidebar pins**: Owners can pin any Deck directly under **Decks** in the left sidebar and collapsed icon rail (**Pin to sidebar** in the Deck header overflow menu, Decks list card menu, or sidebar Decks popover) with a searchable Lucide icon (`layout-dashboard` default), mineral accent colour, optional label override, and reorderable position. Pins are persisted on `deck_meta` via the owner-only `deck_pin_set` RPC (exposed on `deck_list` as `pin`), survive restarts, follow the owner across connected clients, show the Deck's live/error dot, and stay draggable into workspace panes.
- **Sustained triggers & Mesh**: Pass `triggers` on `deck_script_propose` to fire existing owner-approved routines from `deck_metric(...)` or authenticated per-source mesh events (`deck_source_register` / `deck_source_ingest`).
- **Collaborative editing discipline**: Always patch individual sections with `deck_section_patch(..., expected_rev=...)`; archive before deleting permanently (`deck_section_archive` → `deck_section_delete` / `deck_archived_purge`).

## Onboarding Interview (When Building a New Deck)

Before writing a Deck script, interview the user briefly and inspect real capabilities:
1. **Goal & Audience**: What decisions, metrics, or workflows should this Deck track? Which sections should be native `json_render` (KPIs, tables, charts, buttons), restricted `openui` (stateful OpenUI Lang controls bound to `deck_data`/`deck_status` and declared actions), collaborative `note` (safe live Markdown), or custom strict-CSP `html` visualization?
2. **Real Data Sources (Never Fake Connected Access)**:
   - Call `tools()` or inspect configured MCP servers / existing session tools to see what is actually connected.
   - If a desired source (Linear, Jira, GitHub, Slack, Google, database, etc.) is NOT configured yet, guide the user through the existing MCP/OAuth/secret setup flows rather than fabricating fake live numbers.
   - If the user wants a prototype/demo first, clearly label every synthetic number as **Example Data** (or scaffold with `deck_create(example=true)`).
3. **Cadence & Interactivity**:
   - Scheduled one-shot (`mode="oneshot"` with `schedule_cron` or `interval_secs`) vs. persistent streaming (`mode="streaming"` or `mode="hybrid"` with cooperative `deck_sleep(seconds)`).
   - Which interactive buttons/actions should be declared (`declared_actions` with strict JSON Schema `schema`)?
4. **Owner Review vs. Permanent Per-Deck Trust**:
   - **Default (Reviewed Mode)**: `deck_script_propose(...)` enters `pending_review`. Open the Deck with `show_deck(deck_id)` and ask the owner to inspect the diff/digest and click **Approve** or **Approve & Start**. Tool calls follow standard session approval prompts (`approvals=true`).
   - **Optional Permanent Trust ("Trust this Deck")**: If the owner does not want repeated script/tool approval cards for a specific Deck, the owner can enable **Trust this Deck** inside the full-page Deck UI (`/decks/<id>`) on the Deck's authoritative home engine.

## Permanent Per-Deck Trust (Autonomous Execution Mode)

- **Owner-only, home-only, machine-local**: Trust can ONLY be enabled by the actual owner via `human_press` in the full-page Deck UI on the Deck's authoritative home engine (`deck_trust_set` RPC — never from non-home viewers, embedded whiteboard cards, agent tools, guest/internal/closed/forwarded RPC, raw Yjs CRDT edits, or HTML sections). Grants are stored in local SQLite (`deck_trust_grants` + immutable `deck_trust_audit`), never replicated in CRDT, and never transferred on `deck_move_home`. Each mesh source node runs locally and requires its own separate local grant if autonomous execution is desired there.
- **What Trust enables**:
  - Future script revisions proposed via `deck_script_propose` auto-approve immediately and are logged in `deck_trust_audit` with their canonical `revision_sha256` and `code_sha256` hashes.
  - Enabling trust **preserves current activity** — it never silently starts a paused or stopped Deck. Future auto-approved revisions follow the Deck's previous enabled stream/schedule state (a paused/stopped Deck stays stopped until the owner starts it; an active streaming/scheduled Deck transitions seamlessly to the new revision).
  - The Deck session switches to `approvals=false` so normal read/mutating/MCP tool calls execute without repeated approval cards.
- **Exact Non-Bypassable Safeguard Boundary**:
  - Trust uses `ToolRegistry`'s existing session `approvals=false` semantics — it is **not** blanket root privilege.
  - Non-bypassable safeguards remain enforced: `human_only` tools, `always_ask` policy rules (global/session `always_ask`, secret-bearing/protected-config/`add_mcp_server` writes), hard risk-cap denials (`Deny`), isolated per-Deck working directory / write root (`deck-work/<deck_id>`), blocked re-entrant `deck_*` & `DIRECT_ONLY` tools, automatic secret redaction, and OS-level permissions.
  - Routine approvals remain governed separately by routines (`skills/routines.md`).
- **Immediate Revocation**:
  - Clicking **Revoke trust** immediately cancels any in-flight tool calls and active Monty execution, restores `approvals=true`, stops the runtime, returns future script revisions to `pending_review`, logs a `revoked` audit event, and leaves the last-good durable snapshot visible.
- **Agent runtime restrictions stay intact**: Agents still cannot call `start` or `resume` on a Deck runtime (`deck_runtime` accepts only `pause`, `stop`, `run_once`).

### Sustained Triggers Firing Existing Routines
- Pass `triggers` on `deck_script_propose(...)` to wire `deck_metric(...)` conditions (`op`, `threshold`, optional `reset_threshold`, `min_samples`, `sustain_secs`, `cooldown_secs`, `reset_mode`) to an **existing** owner-approved routine (`routine`).
- Routine creation still goes through `routine_draft`; triggers never create routines or bypass routine approvals/caps, and HTML sections cannot fire triggers.
- Triggers are included in the canonical revision digest and displayed in the Deck script approval UI for owner review.

### Native Mesh Decks & Per-Source Triggers
- Every Deck has a single authoritative **home engine** (`home_engine_id`, `home_epoch`); non-home viewers can read/render the live Deck and last-good snapshot but cannot start execution, enable trust, or dispatch routines.
- Registered mesh source nodes (`deck_source_register` / `deck_source_ingest`) run locally with their own local tools/MCP servers, spool offline events in bounded SQLite, and send authenticated epoch-fenced samples to the home engine.
- Fresh, authenticated **per-source** metric samples (`source_id`) evaluate the active approved revision's sustained `triggers` on the home engine and dispatch existing routines with persistent deduplicated dispatch keys; replay, heartbeat, non-home, and stale/offline evidence never open, advance, or fire sustained thresholds.
- Explicit cold-start home transfer (`deck_move_home`) stops prior execution, clears `.monty` dumps, revokes local trust (never transferring grants), and requires owner start on the new home.
- **Deferred follow-up**: Multi-source aggregation/quorum trigger scopes (`any`, `all`, `quorum`, `aggregate`) are not yet implemented; triggers currently evaluate on a per-source (and local home) scope only.

### Collaborative Editing Discipline
- Always edit individual sections with `deck_section_patch(deck_id, section_id, expected_rev=...)` — never rewrite unrelated sections.
- On `section_conflict`, re-read the section (`deck_read`), merge changes cleanly, and retry with the latest `rev`.
- To place a live Deck on a whiteboard, add a `deck` card referencing `deck` (the deck ID, plus optional `section` or `snapshot_id`). Embedded whiteboard cards are view/pin surfaces and never expose trust or script-approval controls.
