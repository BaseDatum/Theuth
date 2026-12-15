# Whiteboard Performance

Stress fixture: `crates/desktop/ui/src/dev/whiteboard-stress-fixture.html` (520 mixed cards — stickies, notes, diagrams, mock pages, images, excerpts, terminals, sessions — 120 links, 12 frames with Frame 0 holding 30 members, 240 ink marks with 20 fresh + 220 sent/pinned/answered, and live agent updates mutating one card's source every 200 ms).

How to open the fixture interactively:

```bash
cd crates/desktop/ui && bun run dev
# Open http://localhost:1420/src/dev/whiteboard-stress-fixture.html?live=1
# Optional query params: ?live=0 (disable 200ms updates), ?strict=1 (React StrictMode)
```

How to run the automated CDP benchmark:

```bash
cd crates/desktop/ui && bun scripts/wb-perf-bench.ts --json /tmp/wb-perf.json
```

Harness: `crates/desktop/ui/scripts/wb-perf-bench.ts` (headless Chrome via CDP, 1440×900 @2x, warm Vite dev server, React `<Profiler>` + `PerformanceObserver('longtask')` + rAF frame deltas + CDP `Performance.getMetrics`, live updates ON).

## Before vs After (520 cards, 120 links, 12 frames, 240 ink marks, live updates ON)

- **Mount to interactive (Vite dev, unbundled ESM)**: `1395.8 ms → 1133.1 ms` (`-18.8%`; wall `1879.5 ms → 1592.8 ms`, `-15.3%`)
- **Mount to interactive (production Vite bundle, `vite build` + `vite preview`)**: `454.7–465.7 ms` (< 1 s target; ~194 ms React mount + CSS/chunk init)
- **Live updates**: ON (1 card source mutated every 200 ms; 129 ticks baseline, 113 ticks after)

| Scenario | Metric | Before (`0c1a3a010`) | After (`91c9756ad`) | Delta |
|---|---|---:|---:|---:|
| **Pan (drag across)** | Median FPS / p95 / Max frame | 59.9 / 16.8 ms / 50.0 ms | **59.9 / 16.7 ms / 16.8 ms** | Max -66.4% (0 dropped) |
| | Longest task / Long tasks (>50 ms) | 50.0 ms / 0 | **0 ms / 0** | — |
| | React commits / React total | 137 (0.70/f) / 275.4 ms | **97 (0.52/f) / 18.9 ms** | React -93.1% |
| | Script / Layout / Style | 427.0 / 5.3 / 190.0 ms | **63.9 / 0.1 / 8.9 ms** | Script -85.0%, Style -95.3% |
| **Zoom (wheel in/out)** | Median FPS / p95 / Max frame | 59.9 / 66.6 ms / 133.4 ms | **59.9 / 16.8 ms / 16.8 ms** | p95 -74.8%, Max -87.4% |
| | Longest task / Long tasks (>50 ms) | 117.0 ms / 6 | **0 ms / 0** | **6 → 0 long tasks** |
| | React commits / React total | 136 (0.76/f) / 455.3 ms | **64 (0.35/f) / 10.8 ms** | React -97.6% |
| | Script / Layout / Style | 692.6 / 45.0 / 1395.5 ms | **41.6 / 0.9 / 6.0 ms** | Script -94.0%, Style -99.6% |
| **Drag a card** | Median FPS / p95 / Max frame | 59.9 / 16.7 ms / 33.4 ms | **59.9 / 16.7 ms / 16.8 ms** | Max -49.7% (0 dropped) |
| | Longest task / Long tasks (>50 ms) | 0 ms / 0 | **0 ms / 0** | — |
| | React commits / React total | 129 (1.12/f) / 159.9 ms | **125 (1.04/f) / 97.7 ms** | React -38.9% |
| | Script / Layout / Style | 285.0 / 14.8 / 50.3 ms | **204.6 / 14.2 / 17.0 ms** | Script -28.2%, Style -66.2% |
| **Drag frame (30 members)** | Median FPS / p95 / Max frame | 59.9 / 16.7 ms / 66.6 ms | **59.9 / 16.7 ms / 16.8 ms** | Max -74.8% (0 dropped) |
| | Longest task / Long tasks (>50 ms) | 62.0 ms / 1 | **0 ms / 0** | **1 → 0 long tasks** |
| | React commits / React total | 127 (1.13/f) / 292.4 ms | **128 (1.09/f) / 266.5 ms** | React -8.9% |
| | Script / Layout / Style | 529.7 / 15.7 / 82.8 ms | **447.1 / 13.6 / 30.6 ms** | Script -15.6%, Style -63.0% |
| **Type into a note** | Median FPS / p95 / Max frame | 59.9 / 33.3 ms / 50.0 ms | **59.9 / 16.7 ms / 16.8 ms** | p95 -49.8%, Max -66.4% |
| | Keystroke latency (med / p95 / max) | 26.7 / 33.5 / 35.1 ms | **11.1 / 15.0 / 16.7 ms** | **Med -58.4%, p95 -55.2%** |
| | Longest task / Long tasks (>50 ms) | 0 ms / 0 | **0 ms / 0** | — |
| | React commits / React total | 154 (1.11/f) / 296.4 ms | **135 (1.61/f) / 27.5 ms** | React -90.7% |
| | Script / Layout / Style | 490.5 / 50.5 / 1379.8 ms | **127.0 / 36.9 / 6.3 ms** | Script -74.1%, Style -99.5% |
| **Draw an ink stroke** | Median FPS / p95 / Max frame | 59.9 / 16.8 ms / 16.8 ms | **59.9 / 16.7 ms / 16.8 ms** | 0 dropped frames |
| | Longest task / Long tasks (>50 ms) | 0 ms / 0 | **0 ms / 0** | — |
| | React commits / React total | 42 (0.26/f) / 132.2 ms | **15 (0.09/f) / 9.8 ms** | Commits -64%, React -92.6% |
| | Script / Layout / Style | 200.5 / 0.5 / 40.7 ms | **58.6 / 0.5 / 5.1 ms** | Script -70.8%, Style -87.5% |

## Optimization Log

1. **`0c1a3a010`** — `perf(whiteboard): add 520-card stress fixture, CDP benchmark, and baseline`
   - Added deterministic 520-card stress fixture, headless Chrome CDP benchmark harness, and baseline measurements.
2. **`d69d892b6`** — `perf(whiteboard): isolate single-card content updates from Canvas, ReactFlow, and WhiteboardShell`
   - Preserved `FlowNode` identity in `binding.ts` on content-only edits, narrowed `Canvas` live-store subscriptions, added `useBoardSelector` in `WhiteboardView`, and split `StickyEditor`.
   - Effect: Pan script `427.0 → 115.4 ms`, Zoom script `692.6 → 143.9 ms` / long tasks `6 → 2`, Ink script `200.5 → 51.9 ms`, Typing p95 frame `33.3 → 16.8 ms`.
3. **`81f37c755`** — `perf(whiteboard): scope --wb-zoom and data-moving off canvas root and debounce LOD settle`
   - Stopped writing `--wb-zoom` / `data-moving` on the canvas ancestor (which invalidated styles across all 520 card subtrees) and debounced LOD settle after `onMoveEnd`.
   - Effect: Zoom style recalc `838.2 → 144.3 ms` (`-90%` vs baseline), Zoom p95 frame `33.4 → 16.8 ms`, Mount `1451.3 → 1313.3 ms`.
4. **`4cf21c752`** — `perf(whiteboard): add CardChip fast path, hoist lens, isolate per-card ink marks, async image decode`
   - Added lightweight `CardChip` path for `<60 px` chips, hoisted lens context out of per-card subscriptions, structurally shared per-card `indexCardMarks`, decoded images asynchronously, and added `stepCullBatch`.
   - Effect: Mount `1313.3 → 1248.8 ms`, Pan max frame `66.7 → 33.3 ms`, eliminated `ResizeObserver loop` errors.
5. **`b785eca4e`** — `perf(whiteboard): single-pass rider lookup, adaptive Yjs chunking, idle thumbs, move-aware replan`
   - Replaced O(N·M) rider lookup with single-pass `ridersOfMoved`, adaptively chunked large Yjs moves, deferred composer thumbs to idle, and skipped send-tray replan when untouched cards move.
   - Effect: Drag frame (30 members) long tasks `1 (62 ms) → 0`, max frame `66.6 → 33.4 ms`; Drag card max frame `33.4 → 16.8 ms`; Mount `1248.8 → 1202.2 ms`.
6. **`10022c491`** — `perf(whiteboard): skip LOD ticks mid-gesture, isolate note typing & freshInkSignature`
   - Paused 5 s `LOD_TICK_MS` mid-gesture, isolated `NoteStatsBadge`, skipped `useNoteHeadings` when `embedded`, stabilized `freshInkSignature` on already-superseded cards, and fixed structural equality in `ParticipantStrip` and `useAgentPresence`.
   - Effect: Pan script `114.7 → 86.7 ms` / max `33.3 ms`, Zoom style `159.9 → 79.0 ms`, Typing script `360.0 → 137.7 ms` / key med `25.5 → 21.4 ms`, 0 console errors.
7. **`06ec9cf35`** — `perf(whiteboard): scope composer-dock :has() selectors off bare div`
   - Replaced unqualified `div:has(+ [data-composer-dock] ...)` selectors in `styles.css` with `[data-composer-above]:has(+ [data-composer-dock] ...)` (wired in `LiveSession`, `Transcript`, and `glass-fixture`) so DOM mutations inside cards no longer trigger full-document Blink `:has()` style invalidation.
   - Effect: Typing style recalc `1380.4 → 6.3 ms` (`-99.5%`) / key med `21.4 → 13.9 ms` / max frame `50.0 → 16.8 ms`; Pan style `98.4 → 10.7 ms` / max `16.8 ms`; Drag frame max `16.8 ms`; Draw ink style `40.2 → 5.3 ms`.
8. **`11aea3436`** — `perf(whiteboard): defer mid-gesture LOD, snapshots, and content sync during pan/zoom`
   - Wired `onMoveStart`, gated cancelled snapshot `setSnaps`, demotion-capture `.finally` `recomputeLod`, `cullRaf`, and `sync()` `diff.lod` on `!movingRef.current`, coalesced content-only board updates while moving, and capped `stepCullBatch` to 64 cards/frame.
   - Effect: Zoom long tasks `2 (73–95 ms) → 0`, max frame `100.1 → 16.8 ms`, script `185.1 → 41.3 ms` (`-94%` vs baseline), style `19.8 → 5.9 ms`; Pan script `88.1 → 67.1 ms`.
9. **`91c9756ad`** — `perf(whiteboard): isolate whiteboard boot from NotePage, TerminalViewer, Attachments, and modal sheets`
   - Extracted `useFileUrl`, `useTerminals`, and `useNoteTitle` out of heavy feature modules (`Attachments`/`MessageAssistant`, `TerminalViewer`/xterm, `NotePage`/BlockNote) and lazy-loaded `CardSheet`, `ViewPicker`, and `TasksPicker`.
   - Effect: Vite dev mount `1185.0 → 1133.1 ms` (wall `1703.7 → 1592.8 ms`), production bundle mount `455–466 ms`; all 6 interaction scenarios at 59.9 fps median, `<=16.8 ms` max frame, 0 long tasks.

## What Is Still Slow and Why

1. **Dragging a frame with 30 members (`447.1 ms` script across ~1.9 s, `266.5 ms` React total)**: Even though every frame stays under `16.8 ms` with zero dropped frames and zero long tasks on desktop Chrome, React Flow's controlled `onNodesChange` still applies 31 position updates per pointer move and re-renders the 31 moved node wrappers + attached SVG `LinkEdge` paths on every drag frame. Lower-power devices (older iPads / battery-saver mode) will see higher per-frame CPU during large multi-node drags; reducing that further requires either moving child nodes via a single parent CSS transform during drag (which changes React Flow's controlled drag model) or batching edge recalculation in `@xyflow/react`.
2. **Post-gesture heavy card promotion (BlockNote + ELK)**: When a user finishes zooming into a cluster of `note` and `diagram` cards (180 ms after `onMoveEnd`), promoting a live `note` card mounts BlockNote/ProseMirror (~50 ms) and laying out a complex `json-render` diagram runs `elkjs` synchronously on the main thread (~35–40 ms). Moving ELK layout into a Web Worker and deferring BlockNote's `FindBar` / plugin attachment off the initial mount frame would eliminate post-settle hiccups when landing on heavy cards.
3. **Initial mount in Vite dev (`1133 ms`) and `FloatingComposerDock` boot graph**: In a production bundle, mount-to-interactive is `~455 ms` (< 1 s). In unbundled Vite dev, `WhiteboardComposer → FloatingComposerDock → Composer` still pulls the shared chat composer module graph (`Streamdown` / `@openuidev` init ~84 ms + hundreds of unbundled ESM requests), which keeps Vite dev cold/warm reloads just over 1 s.
4. **Initial `fitView` on 520 cards**: `<ReactFlow fitView={hasCards}>` zooms out to fit the entire board on open, so all 520 cards are inside `reach(view)` and mount as `CardChip`s (~140 ms initial React mount, ~10,000 DOM nodes) until the user zooms in. Virtualizing or lowering the DOM footprint of `CardChip` (e.g., rendering `<Handle>` elements only on hover/link-mode instead of 4 handles × 520 cards = 2,080 handle DOM nodes) would cut initial mount work further, though hiding handles until hover/link-mode is a subtle behavior trade-off worth deciding separately.
