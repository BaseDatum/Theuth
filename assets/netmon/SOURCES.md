# Netmon Embedded Assets — Provenance & Licences

## `world-110m.topo.json`

- **Upstream data**: Natural Earth 1:110m Cultural Vectors (`ne_110m_admin_0_countries`), public domain (`https://www.naturalearthdata.com/about/terms-of-use/`).
- **TopoJSON distribution**: `world-atlas@2/countries-110m.json` (ISC licence for build scripts; geometry is Natural Earth public domain).
- **Size**: 107,761 bytes.
- **SHA-256**: `2516c915867c7baf18ddec727aec46c315541a07cfb3d79a6559b05d5e94eee8`
- **Usage**: Embedded at compile time into the `network` Deck template's strict-CSP `html` world-map section (`crates/decks/src/network_template.rs`). Zero CDN requests at runtime.

## `world-map.html`

- **Licence**: AGPL-3.0-or-later (authored as part of theuth, design doc 251 §3.4 & Part C FC5).
- **CSP compliance**: Strict offline HTML/CSS/vanilla-JS template conforming to `DECK_HTML_CSP` (`default-src 'none'; connect-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'`). Contains zero external `<script>`, `<link>`, `fetch`, or `http(s)://` URLs.
- **Runtime data**: Subscribes to `window.theuthDeck.onData(...)` for live `geo` slices emitted by the `network` Deck script, renders Natural Earth 110m country polygons from the compile-time embedded `/*__WORLD_TOPOJSON__*/` payload, draws log-scaled traffic arcs from the local origin centroid to destination country centroids, and styles itself via `:root` host theme CSS variables.
- **Geolocation attribution**: Displays `IP geolocation by DB-IP.com` in the map footer per DB-IP Lite CC BY 4.0 attribution terms (design doc 251 A1.3).
