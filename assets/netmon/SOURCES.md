# Netmon Embedded Assets — Provenance & Licences

## `world-110m.topo.json`

- **Upstream data**: Natural Earth 1:110m Cultural Vectors (`ne_110m_admin_0_countries`), public domain (`https://www.naturalearthdata.com/about/terms-of-use/`).
- **TopoJSON distribution**: `world-atlas@2/countries-110m.json` (ISC licence for build scripts; geometry is Natural Earth public domain).
- **Size**: 107,761 bytes.
- **SHA-256**: `2516c915867c7baf18ddec727aec46c315541a07cfb3d79a6559b05d5e94eee8`
- **Usage**: Embedded at compile time into the `network` Deck template's strict-CSP `html` world-map section (`crates/decks/src/network_template.rs`). Zero CDN requests at runtime.
