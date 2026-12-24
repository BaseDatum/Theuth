# Lane L5 — Built-in `network` Deck template, Natural Earth 110m World Map & Deck mesh sources

> **Worker rules:**
> - **Do NOT run `cargo build`, `cargo check`, `cargo test`, `cargo clippy`, or `npm`/`bun`.** Write clean, complete, warning-free Rust, HTML/JS, and Monty Python code and tests only; the integrator compiles and tests all lanes together.
> - **Edit or create ONLY your OWNED files.** Never edit `crates/decks/src/{lib,owner,tools,rpc}.rs`, `crates/desktop/ui/src/components/decks/DecksList.tsx`, or `assets/netmon/world-110m.topo.json` — all shared registrations and the 107 KB Natural Earth 110m TopoJSON asset are already committed in the frozen contract.
> - **Do not ask questions.** Every section, action, data key, CSP rule, and mesh-source helper is frozen below.

## Goal

Implement Phase 3's built-in `network` collaborative Deck template (`deck_create(template="network")`):
1. All 7 sections specified in `docs/design/251-netmon.md` §3.4 & Part C FC5 (`MetricGrid`, `AreaChart`, strict-CSP `html` World Map, `Sankey`, Connections `Table`, DNS & Findings `Table`+`Timeline`, Controls & Mesh Sources `Openui`).
2. Strict-CSP, zero-CDN, offline **World Map** (`assets/netmon/world-map.html`) embedding the real Natural Earth 110m TopoJSON (`assets/netmon/world-110m.topo.json`, already on disk, 107,761 bytes, public domain) with an inline vanilla-JS TopoJSON → SVG renderer, ISO-3166 alpha-2 ↔ numeric + centroid table, curved arcs from `"here"` to destination countries sized by bytes, live updates via `window.theuthDeck.onData(...)`, theme CSS variables (`--background`, `--foreground`, `--card`, `--border`, `--chart-1`, etc.), and mandatory DB-IP attribution (`IP geolocation by DB-IP.com`).
3. Portable Monty Deck script (`network_script`) polling `net_status`, `net_usage`, `net_connections`, `net_dns` (and `net_capture` for interactive declared actions) at 5 s hybrid cadence across local + configured mesh engines (`engine=` arg) AND merging ingested `DeckSourceEvent` mesh source snapshots (`network_mesh_source_event`).
4. Comprehensive unit tests (`crates/decks/src/network_tests.rs`).

## OWNED files (create or edit ONLY these)

- `crates/decks/src/network_template.rs`
- `crates/decks/src/network_tests.rs`
- `assets/netmon/world-map.html`
- `assets/netmon/SOURCES.md`

## Files you may read

- `docs/design/251-netmon.md` (Part A A1.3, C8; Part B §3.4; Part C D2-7, FC5)
- `crates/decks/src/frontpage_template.rs` (reference pattern for `create_*_deck`, `propose_script_with_limits`, `UpdateScriptRef`, `DeckChanged`, `DeclaredAction`, `SectionKind`)
- `crates/decks/src/owner.rs` (lines 3040–3080, `DeckSupervisor` methods used by `frontpage_template.rs`)
- `crates/decks/src/mesh.rs` (`DeckSourceEvent`, `SourceEventKind`, `DeckSourceRegistration`)
- `crates/decks/src/model.rs` (`DeckDetail`, `DeclaredAction`, `ScriptMode`, `DeckInvokeLimits`)
- `crates/desktop/ui/src/components/decks/deck-html-bridge.ts` (exact strict CSP & `window.theuthDeck` API + `:root` CSS vars!)
- `assets/netmon/world-110m.topo.json` (read first 1 KB to confirm TopoJSON structure: `objects.countries.geometries` with `id` = 3-digit ISO-3166 numeric string e.g. `"840"` and `properties.name`)

## Frozen contract (DO NOT change public item names or signatures)

In `crates/decks/src/network_template.rs`:
- `pub const NETWORK_TEMPLATE_ID: &str = "network";`
- `pub const DBIP_ATTRIBUTION: &str = "IP geolocation by DB-IP.com";`
- `pub const WORLD_TOPOJSON: &str = include_str!("../../../assets/netmon/world-110m.topo.json");`
- `pub const WORLD_MAP_HTML_TEMPLATE: &str = include_str!("../../../assets/netmon/world-map.html");`
- `pub fn network_world_map_html() -> String`
- `pub fn network_declared_actions() -> Vec<DeclaredAction>`
- `pub fn network_script(deck_id: &str, deck_title: &str) -> String`
- `pub async fn create_network_deck(sup: &mut DeckSupervisor, title: Option<String>, description: Option<String>, by: Principal) -> Result<DeckDetail, String>`
- `pub fn network_mesh_source_event(deck_id: &str, source_id: &str, epoch: &str, seq: u64, engine_label: &str, snapshot: serde_json::Value) -> crate::mesh::DeckSourceEvent`

## Step-by-step work

### 1. Build `assets/netmon/world-map.html` (strict CSP, zero CDN, embedded Natural Earth 110m TopoJSON)
Strict CSP rules (verified from `crates/desktop/ui/src/components/decks/deck-html-bridge.ts`):
- `default-src 'none'; connect-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'`
- **ZERO** `<script src=...>`, **ZERO** `<link rel="stylesheet" href=...>`, **ZERO** `fetch(...)`, **ZERO** `http://` or `https://` URLs anywhere in the HTML or JS!
- Embed the TopoJSON via the exact placeholder: `const WORLD_TOPOLOGY = /*__WORLD_TOPOJSON__*/null;` (replaced verbatim by `network_world_map_html()`).
- Write a clean, self-contained inline `<script>` (~180–250 lines) that:
  1. Decodes TopoJSON `objects.countries.geometries`:
     - Applies `transform.scale` and `transform.translate` to delta-encoded `topology.arcs` (`x += dx; y += dy; lon = x * sx + tx; lat = y * sy + ty`).
     - Handles reversed arc indices (`i < 0` → `~i`, reversed).
     - Projects `(lon, lat)` onto SVG `viewBox="0 0 960 480"` using equirectangular (`px = (lon + 180) / 360 * 960`, `py = (90 - lat) / 180 * 480`, splitting/clamping antimeridian jumps `|lon2 - lon1| > 180` cleanly so Fiji/Russia never draw horizontal streaks across the map!).
     - Renders `<path class="country" data-num="<id>" d="...">` for every country polygon.
  2. Includes a compact lookup map `ISO2_TO_NUM_CENTROID` covering all major ISO 3166-1 alpha-2 codes (`US`, `CA`, `MX`, `BR`, `AR`, `GB`, `IE`, `FR`, `DE`, `NL`, `BE`, `CH`, `AT`, `IT`, `ES`, `PT`, `SE`, `NO`, `DK`, `FI`, `PL`, `CZ`, `RO`, `UA`, `RU`, `TR`, `IL`, `AE`, `SA`, `ZA`, `EG`, `NG`, `KE`, `IN`, `PK`, `CN`, `HK`, `TW`, `JP`, `KR`, `SG`, `MY`, `TH`, `VN`, `ID`, `PH`, `AU`, `NZ`, etc. — at least 60 countries) mapping `alpha2 -> [numeric_id_str, lon, lat]`.
  3. Subscribes to live deck data via `window.theuthDeck`:
     ```js
     function renderData(d) { ... }
     if (window.theuthDeck) {
       if (window.theuthDeck.data) renderData(window.theuthDeck.data);
       window.theuthDeck.onData(renderData);
     }
     ```
     Expected `geo` slice shape (emitted by `network_script` under key `"geo"`):
     ```json
     {
       "origin": { "country": "US", "lon": -98.5, "lat": 39.8, "label": "This machine" },
       "destinations": [
         { "country": "DE", "bytes": 1240000, "flows": 14, "threat": false, "engine": "local" }
       ],
       "engines": ["local"],
       "attribution": "IP geolocation by DB-IP.com"
     }
     ```
  4. On `renderData(d)`:
     - Shades active destination country polygons by log-scaled byte volume using `--chart-1` / `--primary` (or red highlight if `threat === true`).
     - Draws smooth quadratic Bezier `<path class="arc">` from origin centroid to each destination centroid with `stroke-width` proportional to `Math.log10(bytes + 1)` (clamped `1.2..6.0`), animated subtle dash or glow, and hover `<title>` tooltips (`"DE · 1.2 MB · 14 flows"`).
     - Displays a compact legend overlay (origin dot, top destinations count, active engines pill) and the mandatory attribution footer: **`IP geolocation by DB-IP.com`**.
  5. Uses `:root` theme CSS variables (`var(--background, #0f1115)`, `var(--foreground, #e5e7eb)`, `var(--card, #161922)`, `var(--border, #2a2f3d)`, `var(--muted-foreground, #9ca3af)`, `var(--chart-1, #38bdf8)`, `var(--chart-2, #818cf8)`).

### 2. Implement `crates/decks/src/network_template.rs`
Follow `frontpage_template.rs` closely for exact `DeckSupervisor` / `DeckOp` / `DeckStore` / `DeckScriptRef` / `DeckChanged` calls:
- `network_world_map_html()`:
  `WORLD_MAP_HTML_TEMPLATE.replace("/*__WORLD_TOPOJSON__*/null", WORLD_TOPOJSON)` (also handle bare `/*__WORLD_TOPOJSON__*/` just in case).
- `network_declared_actions()` — exact 6 actions:
  1. `start_capture`: `{ iface?: string, filter?: string, duration?: string, want_pid?: boolean, engine?: string }`, `mutates_state: true, allow_while_paused: true`
  2. `stop_capture`: `{ capture_id?: integer, engine?: string }`, `mutates_state: true, allow_while_paused: true`
  3. `set_window`: `{ window: string ("1m"|"5m"|"15m"|"1h"|"6h"|"24h") }`, `mutates_state: true, allow_while_paused: true`
  4. `set_group_by`: `{ group_by: string ("process"|"host"|"domain"|"country"|"asn"|"service"|"interface") }`, `mutates_state: true, allow_while_paused: true`
  5. `set_engines`: `{ engines: string[] (1..=16 mesh engine names/ids, e.g. ["local", "p50"]) }`, `mutates_state: true, allow_while_paused: true`
  6. `pause_refresh`: `{ paused: boolean }`, `mutates_state: true, allow_while_paused: true`
- `create_network_deck(sup, title, description, by)`:
  - Default title: `"Network monitor"`; default description: `"Live network traffic, world map, DNS findings, and multi-engine mesh overview."`.
  - Create Deck via `CreateDeck`, `ensure_deck`, `set_home_if_unset`, `register_session` (identical to `create_front_page_deck`).
  - Add the 7 sections in order:
    1. `"Overview"` (`SectionKind::JsonRender`, `col_span: Some(12)`, `height: None`, `data_key: Some("overview".into())`) — valid json-render `Card` with `MetricGrid` (6 metrics: Down, Up, Connections, Processes, Findings today, Capture) + `Text` showing engines.
    2. `"Bandwidth"` (`SectionKind::JsonRender`, `col_span: Some(12)`, `height: Some(320)`, `data_key: Some("bandwidth".into())`) — valid json-render `Card` with `LineChart` (`variant: "area"`, stacked/multi-series by top 5 processes).
    3. `"World Map"` (`SectionKind::Html`, `col_span: Some(7)`, `height: Some(420)`, `data_key: Some("geo".into())`) — `network_world_map_html()`.
    4. `"Traffic Flows"` (`SectionKind::JsonRender`, `col_span: Some(5)`, `height: Some(420)`, `data_key: Some("flows".into())`) — valid json-render `Card` with `Sankey` (`app → host → country`) + `Text` `"IP geolocation by DB-IP.com"`.
    5. `"Active Connections"` (`SectionKind::JsonRender`, `col_span: Some(12)`, `height: None`, `data_key: Some("connections".into())`) — valid json-render `Card` with `Table` (`["engine", "process", "remote", "country", "asn", "service", "state", "threats"]`) + `Text` `"IP geolocation by DB-IP.com"`.
    6. `"DNS & Findings"` (`SectionKind::JsonRender`, `col_span: Some(12)`, `height: None`, `data_key: Some("dns".into())`) — valid json-render `Card` with `Table` (`["engine", "time", "process", "query", "type", "rcode", "transport"]`) + `Timeline` (`"DNS Findings"`).
    7. `"Controls & Mesh Sources"` (`SectionKind::Openui`, `col_span: Some(12)`, `height: None`, `data_key: Some("controls".into())`) — concise static-valid OpenUI Lang using `Query("deck_data", {}, {})` and `Query("deck_status", {}, {})`.
  - Propose the `pending_review` script via `propose_script_with_limits` with `ScriptMode::Hybrid`, `interval_secs: Some(5)`, `declared_actions: network_declared_actions()`, `proposed_by: "network_template"`.
  - Mirror `DeckOp::UpdateScriptRef` (`pending_rev: Some(1)`, `mode: Some("hybrid")`, `schedule: Some("every 5s")`), publish `DeckChanged`, return `sup.build_detail(&deck_id, by).await`.
- `network_script(deck_id, deck_title)`:
  - Portable Monty Python (no classes, no generators) defining `on_start(last_state)`, `on_step()`, `collect()`, and `on_action(action, args, ctx)`.
  - Calls `net_status`, `net_usage`, `net_connections`, `net_dns` for each engine in `config["engines"]` (default `["local"]`, passing `engine=eng` when `eng != "local"`).
  - Handles errors per-engine gracefully (if a remote mesh engine is offline, marks it offline in `controls` and keeps rendering local + healthy engines!).
  - Aggregates rates, top-5 process area-chart series, country byte totals for `"geo"` (with `"attribution": "IP geolocation by DB-IP.com"`), app→host→country Sankey triples (clamped to <= 24 nodes, <= 48 flows), connection rows (<= 200), DNS rows & findings timeline.
  - Emits full structured payload via `deck_emit(frame, durable=True)` and sleeps `5.0` via `deck_sleep(5.0)` in `on_step()`.
  - `on_action` handles all 6 declared actions (`start_capture` / `stop_capture` call `net_capture`, `set_window`, `set_group_by`, `set_engines`, `pause_refresh` update checkpoint via `deck_checkpoint(config)`).
- `network_mesh_source_event(deck_id, source_id, epoch, seq, engine_label, snapshot)`:
  - Builds a valid `crate::mesh::DeckSourceEvent` (`deck_id`, `source_id`, `source_epoch`, `seq`, `kind: SourceEventKind::Data`, `emitted_at: chrono::Utc::now()`, `payload: json!({ "schema": "netmon.engine_snapshot.v1", "engine": engine_label, "snapshot": snapshot })`). Inspect `crates/decks/src/mesh.rs` lines 210–260 for exact `DeckSourceEvent` fields so it compiles on the first try!

### 3. Write tests in `crates/decks/src/network_tests.rs`
1. `network_world_map_embeds_natural_earth_topojson_with_no_cdn`:
   - Call `network_world_map_html()`.
   - Assert it does NOT contain `/*__WORLD_TOPOJSON__*/`, contains `"Topology"` and `"countries"` (embedded Natural Earth 110m TopoJSON), contains `"IP geolocation by DB-IP.com"`, contains `"window.theuthDeck"`, and contains ZERO `http://` or `https://` URLs (strict CSP, no CDN!).
2. `network_declared_actions_cover_all_six_controls`:
   - Assert exact 6 action names (`start_capture`, `stop_capture`, `set_window`, `set_group_by`, `set_engines`, `pause_refresh`) and valid JSON schemas.
3. `network_mesh_source_event_builds_valid_ingestable_event`:
   - Call `network_mesh_source_event(...)`, assert `event.validate().is_ok()` (or check `validate_source_id` / payload fields `schema == "netmon.engine_snapshot.v1"`).
4. `create_network_deck_scaffolds_all_seven_sections_and_pending_script`:
   - Using `DeckSupervisor` test harness (same pattern as `crates/decks/src/frontpage_tests.rs` — read it to reuse the exact setup!), call `CreateDeckMsg { template: Some("network".into()), ... }` and assert:
     - 7 sections created with exact titles & kinds (`Overview` JsonRender, `Bandwidth` JsonRender, `World Map` Html, `Traffic Flows` JsonRender, `Active Connections` JsonRender, `DNS & Findings` JsonRender, `Controls & Mesh Sources` Openui)
     - Every `JsonRender` section content validates cleanly
     - `World Map` section contains embedded TopoJSON and `"IP geolocation by DB-IP.com"`
     - Pending script rev 1 exists (`ScriptMode::Hybrid`, 6 declared actions).

## Acceptance criteria

- Zero `todo!()` remaining in `network_template.rs`.
- `assets/netmon/world-map.html` has ZERO external CDN/network references and adheres strictly to `DECK_HTML_CSP`.
- `network_script` is valid Monty Python (no classes, no generators).
- Only the 4 OWNED files are modified/created.
