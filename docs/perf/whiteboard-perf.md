# Whiteboard Performance

Stress fixture: `crates/desktop/ui/src/dev/whiteboard-stress-fixture.html` (520 mixed cards — stickies, notes, diagrams, mock pages, images, excerpts, terminals, sessions — 120 links, 12 frames with Frame 0 holding 30 members, 240 ink marks, and live agent updates mutating one card's source every 200 ms).

Harness: `crates/desktop/ui/scripts/wb-perf-bench.ts` (headless Chromium via CDP, 1440×900 @2x, warm Vite dev server, React `<Profiler>` + `PerformanceObserver('longtask')` + rAF frame deltas + CDP `Performance.getMetrics`).

## Baseline (before optimizations)

- **Mount to interactive**: `1395.8 ms` (wall: `1879.5 ms`)
- **Live updates**: ON (1 card source updated every 200 ms; 129 ticks during run)

| Scenario | Median FPS | Median ms | p95 ms | Max ms | Longest Task (ms) | Long Tasks (>50 ms) | React Commits | Commits/Frame | Script ms | Layout ms | Style ms | Notes |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| Pan (drag across) | 59.9 | 16.7 | 16.8 | 50.0 | 50.0 | 0 | 137 | 0.70 | 427.0 | 5.3 | 190.0 | viewport moved |
| Zoom (wheel in/out) | 59.9 | 16.7 | 66.6 | 133.4 | 117.0 | 6 | 136 | 0.76 | 692.6 | 45.0 | 1395.5 | zoomed in/out |
| Drag a card | 59.9 | 16.7 | 16.7 | 33.4 | 0.0 | 0 | 129 | 1.12 | 285.0 | 14.8 | 50.3 | card moved |
| Drag frame (30 members) | 59.9 | 16.7 | 16.8 | 66.6 | 62.0 | 1 | 127 | 1.13 | 529.7 | 15.7 | 82.8 | frame moved |
| Type into a note | 59.9 | 16.7 | 33.3 | 50.0 | 0.0 | 0 | 154 | 1.11 | 490.5 | 50.5 | 1379.8 | key med 26.7 ms, p95 33.5 ms (+39 chars) |
| Draw an ink stroke | 59.9 | 16.7 | 16.8 | 16.8 | 0.0 | 0 | 42 | 0.26 | 200.5 | 0.5 | 40.7 | ink 240→241 |

## Optimization log

_(Updated as each fix lands.)_
