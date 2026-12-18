# 254 — Startup under one second: listen first, paint from a snapshot, finish in the background

Status: **draft for owner sign-off · 2026-12-18.** Design only: nothing in the engine, the desktop shell or the UI
changes until the owner rules on §8. Written against `bd/main` `9ce0d029b`. Task: T-860.

The owner's ask (2026-12-18 09:16): *"I want sub second startup if possible."* T-860's bar: engine cold start to
accepting connections under 1 s; desktop launch to the first interactive frame with the last session visible under 1 s
(median of 10 warm launches on the owner's Mac); nothing that was available at startup before goes missing later. For
comparison, [diri](https://github.com/cristicretu/diri) describes itself as "one native app that opens in 80 ms" (Odin +
Metal).

## 1. Summary

Startup is not one number. There are three paths, and today none of them is under a second on the owner's Mac:

| Path | Today, measured | What the time is |
|---|---|---|
| **A. Engine cold start → accepting connections**, the owner's data | **20.9 s** median of the last 19 boots (15.3–65.0 s) | waiting for two plugins (`tasks`, `roster`) that wait for replica reconciliation |
| A. Same, empty data dir | **450 ms** warm restart, **804 ms** first run | V8 set-up 225 ms + plugins 199 ms |
| **B. App launch, engine already running** | **764 ms** until the UI *opens its socket* (746–838 ms); the last session is painted some round trips later (not measured, §2.6) | webview boot ≈ 340 ms, then 181 JS files (2.84 MB) before the first render |
| **C. App launch that has to start the engine** | **7.0 s** to accepting connections on an *empty* data dir (4.1–8.3 s); with the owner's data add path A | a login + interactive shell wraps the engine: 3–7 s before `t` even starts |

The five findings that matter, each with its evidence in §2–§3:

1. **The RPC port opens last, behind every plugin, and two plugins are data-proportional.** On the owner's Mac every
   plugin except `tasks` and `roster` is up at 2.4 s (median); those two finish 13–65 s after start, waiting for
   `replica::Engine::attach`,
   which read all 1,114,732 `col_clock` rows at least twice in the last boot. The port waits for them.
2. **The app starts the engine through `$SHELL -l -i -c 'exec t …'`.** The owner's `zsh -l -i -c true` takes 2.4 s
   (2.1–4.5 s) on its own and 3–7 s inside the launch. The engine itself then needs 0.5 s.
3. **The engine is not asked to start until the webview has loaded JavaScript.** The spawn sits behind the UI's
   `connection()` IPC call, and readiness is polled every 250 ms.
4. **Nothing is painted before the engine answers.** The desktop shows the start screen until the connection is up;
   the phone already mounts the last route first (`canMountBeforeInfo`), the desktop is excluded from that on purpose.
5. **The 1.74 GB engine binary is not the problem when warm.** `t --version` runs in 19 ms. V8 set-up is: 225 ms of
   every start, done synchronously before the first plugin.

**Recommendation.** Three structural changes, in this order of value: **listen first** (bind the RPC port before the
plugins, answer per area as each becomes ready), **paint from a local snapshot** (the last session and the sidebar are
on screen before the engine is asked anything), and **stop paying for a shell** (start `t` directly, at process start,
with an event instead of a poll). Then take the data-proportional work out of the plugin start (replica attach), and
trim the first-frame bundle.

**Is sub-second reachable?** Stated plainly (§5.4): first interactive frame with the last session visible — **yes, on
all three paths**, because it stops depending on the engine. Engine accepting connections — **yes** on a warm machine,
at about 0.3–0.5 s, once "accepting connections" no longer means "every plugin has started". Engine *fully* started,
with the owner's 20.8 GB `sessions.sqlite` — **not shown reachable by this research**: after the replica fix the
remaining chain (`agent` → `sessions`, `schedule`) is at about 2 s and has to be profiled before anyone promises a
number. The first start after a reboot (cold page cache, vault unseal) was not measured and is not promised either;
what is promised there is the snapshot frame plus honest per-area progress.

## 2. What we measured

Machine: the owner's Mac "333", Apple M4 Max, 16 cores, 128 GB, macOS 26.7.3, installed `theuth.app` 2.49.2.
**Caveat that applies to every number below: another release build was running; the load average was 8–22 on 16 cores
throughout.** The numbers are therefore pessimistic and noisier than a quiet machine would give. Nothing in
`~/.theuth` was written; the owner's engine was not touched. Every measured engine and app ran on a private data dir
under `/tmp` with its own port.

### 2.1 Engine, the owner's real data (from the logs, read-only)

Source: 149 engine starts parsed out of `~/.theuth/logs/theuth.log.2026-11-*` and `2026-12-*`, start = `browser warmup
done`, ready = `rpc listening addr=`, per-plugin offsets from `t::startup_dag: started plugin=`.

| Period | Boots | Median to `rpc listening` | Range |
|---|---|---|---|
| 2 – 5 Nov | 13 | 0.46 – 0.65 s (daily medians) | 0.35 – 0.85 s |
| 18 – 29 Nov (before the 29 Nov fixes) | 70 | 3.2 – 7.1 s (daily medians) | 1.6 – 16.0 s |
| 30 Nov – 4 Dec (after them) | 16 | **1.06 s** | 0.57 – 3.05 s |
| 7 – 17 Dec | 19 | **20.9 s** | 15.3 – 65.0 s |

When each plugin finished, 7–17 Dec (ms after start, median · min–max, 19 boots):

| Plugin | Done at | | Plugin | Done at |
|---|---|---|---|---|
| `replica`, `knowledge`, `mesh` | 250–270 · 200–680 | | `agent` | 1,829 · 564–7,284 |
| `secrets` | 311 · 247–401 | | `sessions` | 2,071 · 695–7,575 |
| `share` | 328 · 269–4,122 | | `schedule` | 2,104 · 728–7,637 |
| `document` | 408 · 262–630 | | **`tasks`** | **16,163 · 2,602–64,971** |
| `decks` | 497 · 279–2,711 | | **`roster`** | **20,913 · 13,390–53,951** |

Everything except `tasks` and `roster` was up at **2,427 ms** (median; max 7,637). The 30-odd plugins with no
dependency were up at **429 ms**.

The last boot (2.49.2, 2026-12-17 23:26:10, from `~/.theuth/startup.json`): ready after **55.4 s**. `plugin:tasks`
55,048 ms, `plugin:roster` 39,693, `plugin:share` 2,583, `plugin:decks` 2,079, `plugin:agent` 1,633, `plugin:schedule`
435, `plugin:sessions` 411, `runtime-init` 289, `plugin:document` 228, everything else under 200. In that boot's log:

- `slow handler actor=Replica message=replica::Attach took=36945ms`, and two more at 13,843 ms and 2,550 ms;
- `SELECT table_name, pk, column_name, hlc FROM col_clock` returning **1,114,732 rows**, twice, 3.5 s and 1.8 s;
- `DELETE FROM peer_vv WHERE …` three times at 5.3 s, `INSERT INTO peer_proto …` three times at 4.1–4.8 s;
- `document::share::Reseal` 1,839 ms and `decks::owner::RecoverEnabledDecksMsg` 1,808 ms holding their mailboxes;
- the opening `PRAGMA auto_vacuum …; PRAGMA journal_mode = WAL; …` batch of one database took 1.06 s.

`replica::Attach` handler times per day rose with the data: 1.0–4.4 s on 5–6 Dec, 2.9–16.3 s on 7–9 Dec, up to 27.5 s
on 10 Dec and 36.9 s on 17 Dec.

Data sizes at the time (`ls -la`, not opened): `sessions.sqlite` 20.8 GB (+272 MB WAL), `log.sqlite` 12.4 GB with a
**4.1 GB WAL**, `replica.sqlite` 253 MB, `knowledge.sqlite` 58 MB, `tasks.sqlite` 36 MB; 12 MCP server files.

### 2.2 Engine, isolated, empty data dir

`/Applications/theuth.app/Contents/MacOS/t --headless` with `THEUTH_DATA_DIR=/tmp/startup-research-*`, its own
`THEUTH_RPC__LISTEN`, `secrets.key_store: file`. Time from `spawn` to the first successful TCP connect, polled every
2 ms; phases from that data dir's `startup.json`.

| Run | n | Median | Min – max | Largest phases (median ms) |
|---|---|---|---|---|
| First run (fresh dir, every migration) | 10 | **804 ms** | 702 – 849 | `plugins` 538 (of which `plugin:agent` 371 with `migrate:agent` 314, `plugin:tasks` 123), `runtime-init` 232 |
| Warm restart of the same dir | 10 | **450 ms** | 426 – 517 | `runtime-init` 225, `plugins` 199 (`plugin:tasks` 160, `plugin:roster` 73, `plugin:agent` 44, the rest ≤ 32 each) |

At ready the empty engine had 428 MB resident and about 118 threads. `runtime-init` is `browser::warmup` (7 ms in the
owner's log) plus `js_runtime::init_platform`, which builds and drops a first `deno_core` isolate on the main thread
(`crates/js-runtime/src/runtime.rs`, `first_isolate`) before any plugin may start.

No realistic data dir was synthesised: the owner's own logs (§2.1) are the realistic case, and copying their shape
would have meant reading the databases. §7 specifies the seeded fixture the committed benchmark needs.

### 2.3 Binary load

| Fact | Value |
|---|---|
| `t` size (release, installed) | 1,744,034,816 bytes: `__TEXT` 1.31 GB (`__text` 931 MB, `__const` 181 MB, `__eh_frame` 108 MB, `__gcc_except_tab` 68 MB), `__LINKEDIT` 411 MB, code signature 13.5 MB |
| Linked dylibs and frameworks | 63 (`otool -L`), all system or Swift runtime |
| Static initialisers | `__mod_init_func` 4,576 bytes = 572 pointers |
| Fixup format | `LC_DYLD_INFO_ONLY` (rebase 617 KB), not chained fixups; `minos 11.0` |
| `t --version`, 10 runs | **18.8 ms** median (18.5–19.6); `/usr/bin/true` 1.8 ms; 42 MB peak RSS, 222 M instructions |
| `theuth-desktop` | 42 MB, 51 dylibs |

Exec, dyld and all static initialisers of the 1.74 GB binary cost 19 ms when its pages are in the page cache (they
were: the owner's engine runs the same file). The cold case (after a reboot or an update) was **not measured**: it
needs `sudo purge` or a reboot. `DYLD_PRINT_STATISTICS=1` prints nothing on this macOS. The debug binary (about 3 GB
per design 253's baseline) was not run.

### 2.4 The shell wrapper

`crates/desktop/src/launch.rs` `daemon_command` starts the engine on Unix as `$SHELL -l -i -c 'exec t --headless
--data-dir …'` on a pty, "so the daemon inherits a terminal tab's environment". On this Mac:

| Command, 10 runs | Median | Min – max |
|---|---|---|
| `zsh -l -i -c true` (no tty) | **2,378 ms** | 2,078 – 4,461 |
| `zsh -c true` | 19 ms | |

This cost is the user's own shell start-up files, so it differs on every machine; it is never zero and never ours.

### 2.5 App launch (the installed app, isolated, hidden)

`/Applications/theuth.app/Contents/MacOS/theuth-desktop --autostart` with `THEUTH_DATA_DIR=/tmp/startup-research-app`
and `THEUTH_NO_COMPANION=1`. `--autostart` keeps the window hidden (`dock::show_at_launch`), so the owner's screen and
focus were left alone; the webview still loads and runs. Signals read from the isolated engine's log
(`rpc::wslog: rpc: ws open … client=…`), offsets from the app's `spawn`.

| Path | n | Signal | Median | Min – max |
|---|---|---|---|---|
| **B. Attach** (isolated engine already running) | 10 | first socket from the app (client unnamed; not traced to its caller) | 341 ms | 320 – 376 |
| | | `client=desktop-main` socket opens (the UI has loaded, mounted and connected) | **764 ms** | 746 – 838 |
| **C. Spawn** (no engine; the app starts it) | 6 | engine's first log line (the shell has finally exec'd `t`) | 6,537 ms | 3,566 – 7,874 |
| | | `rpc listening` | **7,024 ms** | 4,073 – 8,305 |
| | | engine's own share (first line → listening) | 498 ms | 431 – 575 |
| | | `client=desktop-main` socket opens | 7,167 ms | 4,183 – 8,427 |

### 2.6 UI bundle

From a `crates/desktop/ui/dist` built on 2026-12-15 (read-only):

| Fact | Value |
|---|---|
| Files in `dist/assets` | 3,021 (2,995 JS, 39.2 MB; 18 CSS, 0.89 MB) |
| Entry `index-*.js` and its static imports (everything `main.tsx` pulls in before it can even call `connection()`) | 25 files, 1.41 MB raw, 0.37 MB gzip; the largest is the `engine-scope` chunk, 862 kB |
| Plus the `App` chunk's static closure (needed for the first React render) | 156 more files, 1.43 MB raw |
| **Total JS before the first render** | **181 files, 2.84 MB raw, 0.96 MB gzip**, plus a 395 kB stylesheet |
| Headless Chrome, served from localhost, no cache, the unpaired screen, 4 warm runs | HTML received → React mounted: 155–175 ms; first contentful paint 228–260 ms; 245 JS requests, 6.25 MB decoded |

Chrome is not WKWebView, and the unpaired screen is not a chat: this is a lower bound for parse-and-mount, not a
measurement of the app's first frame.

### 2.7 What was not measured

- The first *painted* frame and "last session visible" inside the real WKWebView. The closest signal is the UI's
  socket opening at 764 ms; the session list and transcript are fetched after that.
- A visible-window launch (hidden was used so the owner's focus was not taken), Windows, Linux and iOS.
- Cold page cache: first start after a reboot or an update, Gatekeeper's first-launch check of a new 1.74 GB binary.
- CPU profiles (`sample`, Instruments). Phase files and logs were enough to rank; they do not say *why* `agent` takes
  1.6 s on the owner's data.

### 2.8 Evidence commands

```sh
# historical boots (read-only): start = "browser warmup done", ready = "rpc listening addr="
grep -v 'registered tool\|registered prompt' ~/.theuth/logs/theuth.log.2026-12-17 | grep 'startup_dag: started\|rpc listening\|slow '
python3 -c "import json,os;[print(d['phase'],d['ms']) for d in sorted(json.load(open(os.path.expanduser('~/.theuth/startup.json')))['done'],key=lambda d:-d['ms'])[:12]]"
# isolated engine, first run and warm restarts (committed with this doc)
scripts/startup-bench.py /Applications/theuth.app/Contents/MacOS/t 10
# binary
otool -L t | tail -n +2 | wc -l; size -m t; otool -l t | grep -A6 'LC_DYLD_INFO\|LC_DYLD_CHAINED'
# the shell wrapper
time "$SHELL" -l -i -c true </dev/null
# hidden isolated app, then read `ws open` offsets in <data dir>/logs/theuth.log.<date>
THEUTH_DATA_DIR=/tmp/x THEUTH_NO_COMPANION=1 /Applications/theuth.app/Contents/MacOS/theuth-desktop --autostart
```

## 3. Where the time goes

### 3.1 Ranked

Ranked by what the owner waits for on this Mac, largest first. "Path" says which of A, B, C pays it.

| # | Sink | Cost today | Path | Where |
|---|---|---|---|---|
| 1 | The RPC listener starts after every plugin; `tasks` and `roster` wait for `replica::Engine::attach`, which reconciles under the engine-wide `write_lock` (parked retries, stash replay, orphan-clock prune, clock backfill, a full `col_clock` read per resync) | done **13 – 65 s** after start | A, C | `crates/theuth/src/startup_dag.rs` `build_graph` and `DEPS`; `crates/replica/src/engine.rs` `Engine::attach`; `crates/replica/src/store.rs` `all_col_clocks`; callers `crates/tasks/src/lib.rs`, `crates/roster/src/lib.rs`, `crates/share/src/lib.rs` |
| 2 | Engine wrapped in a login + interactive shell on a pty | **3 – 7 s** in the launch (2.4 s alone) | C | `crates/desktop/src/launch.rs` `daemon_command`, `shell`, `spawn` |
| 3 | `agent` → `sessions`, `schedule` on real data | **≈ 1.8 – 2.1 s** (0.6 – 7.6 s) | A, C | `AgentPlugin`, `SessionSyncPlugin`, `SchedulePlugin`; cause not profiled |
| 4 | Webview boot, then 181 JS files and a 395 kB stylesheet before the first render; nothing painted until the engine answers | **≈ 760 ms** to the UI's socket, more to content | B, C | `crates/desktop/ui/src/main.tsx`, `App.tsx` `Shell`, `vite.config.ts` |
| 5 | V8 set-up before the first plugin | **225 ms** (289 on the owner's data) | A, C | `crates/theuth/src/main.rs` `runtime-init`; `js_runtime::init_platform` |
| 6 | Engine spawn waits for the UI's `connection()` IPC | ≈ 300 – 450 ms of dead time | C | `main.tsx`; `crates/desktop/src/commands.rs` `connection` |
| 7 | Readiness polled every 250 ms (`TICK`), 200 ms connect timeout (`POLL`) | 0 – 250 ms, 125 on average | C | `launch.rs` `watch` |
| 8 | Slow mailboxes at boot: `document::share::Reseal`, `RecoverEnabledDecksMsg` | 1.8 s each, off the critical path once #1 is fixed | A | `crates/document`, `crates/decks` |
| 9 | Opening very large databases; a 4.1 GB WAL on `log.sqlite` | 1.06 s seen once | A | store open paths; WAL maintenance |
| – | Binary size, dylib count, static initialisers | 19 ms warm; cold unknown | A, C | not a sink when warm |
| – | MCP servers, local models, indexes | already off the critical path: `plugin:voice` 19 ms, `plugin:decision` < 20 ms, MCP servers connect after their plugin has started | – | keep it that way (§7 guards it) |

### 3.2 Today and proposed

Path C on the owner's Mac with an **empty** data dir (the measured 7.0 s; with the owner's data, add 15–55 s where the
bar says "plugins"):

```mermaid
gantt
    title Today - app launch that starts the engine (empty data dir, measured medians, splits inside a bar estimated)
    dateFormat x
    axisFormat %S.%L s
    section App
    Process, Tauri set-up, webview boot       :a1, 0, 340ms
    Entry bundle, main.tsx calls connection   :a2, after a1, 150ms
    Start screen, nothing else painted        :a3, after a2, 6680ms
    App chunk, mount, socket opens            :a4, after a3, 140ms
    section Engine
    Login + interactive shell runs rc files   :crit, e1, 490, 6040ms
    exec t, lock, config, logging             :e2, after e1, 45ms
    V8 set-up (runtime-init)                  :e3, after e2, 225ms
    Plugins, RPC port bound last              :e4, after e3, 200ms
    Shell polls the port every 250 ms         :e5, after e4, 125ms
```

Proposed, same path. Milliseconds are targets derived in §4, not measurements:

```mermaid
gantt
    title Proposed - app launch that starts the engine (targets, not measurements)
    dateFormat x
    axisFormat %S.%L s
    section App
    Process, Tauri set-up, webview boot       :a1, 0, 340ms
    First-frame chunk, paint the snapshot     :crit, a2, after a1, 120ms
    Interactive - last session visible (stale) :milestone, after a2, 0ms
    Socket opens, live data replaces snapshot :a3, after a2, 250ms
    Rest of the app loads in the background   :a4, after a2, 600ms
    section Engine
    Spawned directly from set-up              :e1, 30, 20ms
    Lock, config, logging, bind the RPC port  :crit, e2, after e1, 50ms
    Accepting connections                     :milestone, after e2, 0ms
    V8 set-up beside the plugins              :e3, after e2, 225ms
    Plugins start, each area answers when up  :e4, after e2, 450ms
    Replica reconcile, login env, indexes     :e5, after e4, 1500ms
```

## 4. Options

Savings are for the owner's Mac. "Measured" means the number is one of §2's; "estimate" means derived from them.

| # | Option | Saves | Effort | Risk |
|---|---|---|---|---|
| O1 | **Listen first.** Bind the RPC listener right after lock, config and logging; register methods as plugins start; a call into an area that is not up yet waits for it (bounded) or returns a typed `starting` error naming the phase. `startup.json` gains `state: "serving"` between `running` and `ready` | Path A/C "accepting connections": 20.9 s → about **0.1–0.3 s** (estimate: the 26 ms the warm run spends outside `runtime-init` and `plugins`, plus O6). Everything a client needs first (`info`, events, sessions) answers when `agent` is up | M–L | Medium. Changes 222's meaning of ready and 63 §6.4's "every engine serves"; every client must tolerate `starting`. Mitigation: the method table is built from the same plugin list, and one test asserts that every method registered before is registered at `ready` |
| O2 | **Split replica attach.** `attach` = inspect, triggers, register (cheap, per table). Reconciliation (parked retry, stash replay, skew retry, orphan prune, backfill, post-attach repair push) runs as a background task per attach, in bounded chunks; `all_col_clocks` stops being a whole-table read per resync | `tasks`/`roster`/`share` start: done at 13–65 s → their empty-data **30–160 ms** (measured for empty) | M | **High.** Design 182's ordering (no batch may apply to a table between its insert into the map and the retry of its parked changes) must hold: gate *apply* for those tables until their deferred step finishes, not the plugin start. The replica lane has owner-set safety limits (knowledge: `decision/theuth-replica-backfill-limits-orphan-clock-pruning-only`) |
| O3 | **Start `t` directly, not through a shell.** The login environment is captured in the background (once per engine start, cached by the start-up files' mtimes) and handed to the things that need it: MCP server spawns, `shell()`, cells, `$(cmd)` expansion. They wait for it; nothing else does. Windows already starts `t.exe` directly (58 §0.3) | Path C: **3–7 s** (measured: the engine's first log line comes 6.5 s after the app starts; its own start is 0.5 s) | M | Medium. Anything that read the environment at start now reads it late: a first MCP server spawn waits up to the shell's own time. Must not regress design 18 §4's "inherits a terminal tab's environment" |
| O4 | **Start the engine at process start**, in `desktop::setup`, not on the UI's first IPC | Path C: ≈ **300–450 ms** (estimate: the UI calls `connection()` only after the entry bundle; shell-side socket at 341 ms, UI at 764 ms) | S | Low. `Launch::connection` already joins a start in flight (222) |
| O5 | **Event instead of poll.** The engine tells the shell it is listening (a line on the pty the shell already drains, or the `startup.json` rename observed with kqueue / inotify / `ReadDirectoryChangesW`) | 0–250 ms, **125 ms** on average (from `TICK`) | S | Low; keep the poll as fallback at a longer period |
| O6 | **V8 set-up beside the plugins.** Keep the environment exports first and single-threaded, then start the plugins that never touch JS while the main thread builds the first isolate; JS users (`document`, `app`, `browser`) wait on a latch | Path A: **≈ 200 ms** of 450 (measured `runtime-init` 225) | S–M | Medium: the order exists for a reason (obscura's snapshot must fix V8's read-only heap first; knowledge: `warning/v8-platform-init-with-a-throwaway-tokio-runtime-panics-in-async-context`). The latch keeps "main thread, before any isolate" true |
| O7 | **Paint from a local snapshot.** The shell keeps, per engine, the last route (exists: `lib/last-route.ts`), the sidebar's top sessions and the tail of the last open session as data. The UI renders it at once, marked as not yet live; typing works, sending waits for the connection; live data replaces it without a flash. Desktop joins `canMountBeforeInfo` | First frame with the last session: engine-independent. Path B: > 764 ms → about **0.7 s** alone (the frame stops waiting for round trips but still waits for today's bundle), about **0.45 s** with O8 (estimate: 341 ms shell ready + a ≤ 300 kB first-frame chunk at the measured parse rate). Paths A/C: the same frame while the engine starts | M | Medium: stale content shown as current, and a transcript copy outside `sessions.sqlite`. Mitigation: the snapshot lives in the data dir with the token's permissions (not in WebKit's storage), carries the engine id and a sequence number, and is dropped on a mismatch, on seal and on sign-out. Precedent: `decision/theuth-phone-open-never-shows-connecting-splash-when-paired` |
| O8 | **A first-frame chunk.** Shell layout, sidebar, plain transcript, composer: one chunk, no `engine-scope` (862 kB today in the entry), no `panes`, `dictation`, `routeTree`; critical CSS split from the 395 kB sheet; the rest loads after the first paint, without user action | Path B: about **200–300 ms** (estimate: 181 requests and 2.84 MB → fewer than 10 and ≤ 300 kB; Chrome mounts 6.25 MB in ≈ 160 ms, WKWebView takes ≈ 420 ms between shell-ready and socket) | M | Medium: chunk initialisation order has bitten before (`vite.config.ts` strict order note; knowledge: `procedure/theuth-release-chunk-init-check`) |
| O9 | **Resident engine.** The engine survives the app quitting (a per-user service: `platform::service` already writes a LaunchAgent, a systemd user unit and a Task Scheduler task), and starts at login or on first connect | Turns path C into path B for every launch but the first after login | S–M | Product decision (§8): ≥ 430 MB stays resident; updates must restart the service; "Quit" no longer stops everything |
| O10 | **Database hygiene at open.** Cap and truncate WALs for every store (`log.sqlite` has 4.1 GB), open stores in parallel, keep migrations a version check when nothing is pending (already true: the warm run reports no `migrate:*` phase) | Up to ≈ 1 s on the owner's data (one 1.06 s `PRAGMA` batch seen) | S | Low |
| O11 | **Profile and trim `agent` → `sessions` / `schedule` on real data** | Up to ≈ 1.5 s of the 2.4 s "all but replica" figure; unknown until profiled | M | Low to measure, unknown to fix |
| O12 | **Webview prewarm.** Create the webview before anything else in set-up; evaluate WebKit's private `-[WKProcessPool _warmInitialProcess]` (the app already sets `macOSPrivateApi`) | Unknown; part of the 341 ms | S (experiment) | Private API; measure before adopting |
| O13 | **Binary.** Chained fixups (a link option; our link does not use them), stripping `__LINKEDIT`, an order file | Warm: nothing (19 ms). Cold: unknown | S–M | Do not start before a cold measurement exists |

### 4.1 What the sources say

- **A launch should show its first frame within 400 ms.** Apple, [Optimizing App Launch (WWDC 2019)](https://developer.apple.com/videos/play/wwdc2019/423/):
  "we need to hit the goal of rendering our first frame within 400 milliseconds", and it separates cold launches
  ("after reboot, or when your app has not been launched for [a] very long time") from warm ones and from resumes.
  That is the honest bar for O7, and the reason §5 treats the first start after a reboot separately.
- **Do less up front, prepare in the background.** Slack, [Making Slack Faster By Being Lazy](https://slack.engineering/making-slack-faster-by-being-lazy/):
  "Do less up front. Be really lazy. Prepare in the background. Be one step ahead of the user." Electron's own
  [performance guide](https://www.electronjs.org/docs/latest/tutorial/performance) lists "Loading and running code too
  soon" as the second mistake: "consider staggering them in a sequence more closely aligned with the user's journey",
  and "Bundle your code" as the seventh. VS Code ships its own start-up timers and `code --prof-startup` for the same
  reason ([Performance Issues wiki](https://github.com/microsoft/vscode/wiki/Performance-Issues)): O1, O7 and O8, and
  §7's benchmark.
- **Native renderers are the 80 ms class.** [diri](https://github.com/cristicretu/diri) (Odin + Metal) claims 80 ms;
  Warp chose "Rust and rendering directly on the GPU using Metal" after "a very brief experiment with Electron"
  ([How Warp Works](https://www.warp.dev/blog/how-warp-works)); [Ghostty](https://ghostty.org/docs/about) calls itself
  "fast, feature-rich, and native". No primary source with a measured start-up time for Zed, Ghostty or Warp was found, so none is
  quoted. A webview app does not reach 80 ms: our own floor is the 341 ms before the shell can talk (§2.5). Between
  Tauri and Electron the difference is small: Hopp's comparison found start-up "negligible" between the two
  ([Tauri vs. Electron](https://www.gethopp.app/blog/tauri-vs-electron)).
- **Tauri's own pattern is hidden window, show when ready** ([Splashscreen](https://v2.tauri.app/learn/splashscreen/)):
  `"visible": false`, then `show()`. We already do the first half; O7 decides what is on screen at `show()`.
- **WebKit can prewarm its web process**: `_warmInitialProcess` on `WKProcessPool`, private since macOS 10.12
  ([WKProcessPoolPrivate.h](https://github.com/WebKit/WebKit/blob/main/Source/WebKit/UIProcess/API/Cocoa/WKProcessPoolPrivate.h)). O12.
- **dyld.** Apple, [Link fast (WWDC 2022)](https://developer.apple.com/videos/play/wwdc2022/110362/): chained fixups
  make `__LINKEDIT` smaller, and with page-in linking "the kernel can now apply fixups to your DATA pages lazily, on
  page-in". The talk adds that "runtime support for chained fixups already exists in iOS 13.4 and later"; our binary still
  carries the older `LC_DYLD_INFO_ONLY` format. O13, low priority: warm exec is 19 ms.
- **SQLite.** [Write-Ahead Logging](https://www.sqlite.org/wal.html): "read performance deteriorates as the WAL file
  grows in size since each reader must check the WAL file for the content", and after a crash "the first new
  connection to open the database will start a recovery process" under an exclusive lock. A 4.1 GB WAL is start-up
  debt. [Memory-mapped I/O](https://www.sqlite.org/mmap.html) saves copies but an I/O error becomes a signal, so it is
  not proposed beyond today's 256 MB `mmap_size`. O10.
- **Rust.** Concurrent start with a [`JoinSet`](https://docs.rs/tokio/latest/tokio/task/struct.JoinSet.html) is what
  `startup_dag.rs` already does; lazy state belongs in [`LazyLock`](https://doc.rust-lang.org/std/sync/struct.LazyLock.html)
  or a `lookup_when` latch rather than in `Plugin::start`. O1, O2, O6.
- **Models.** ONNX Runtime can use a model's bytes in place (`session.use_ort_model_bytes_directly`,
  [ORT format](https://onnxruntime.ai/docs/performance/model-optimizations/ort-format-models.html)). Not needed now:
  models are not on the start path (§3.1); §7 keeps it that way.
- **launchd.** `man launchd.plist`: `KeepAlive` "to unconditionally keep the job alive" or by condition (our plist uses
  `SuccessfulExit`); `RunAtLoad` "should be avoided, as speculative job launches have an adverse effect on system-boot
  and user-login scenarios"; `Sockets` gives "launch on demand sockets", so launchd can hold the port and start the
  engine on the first connect. O9.
- **Show stale, then live.** TanStack Query's [persistQueryClient](https://tanstack.com/query/latest/docs/framework/react/plugins/persistQueryClient)
  restores a cache at start and refetches; its documented trap is expiry ("the stored cache will be discarded after 5
  minutes of inactivity" unless `gcTime` is raised). O7 uses the idea with an explicit snapshot instead of a whole
  query cache, so what is persisted is chosen, small and versioned.

## 5. Recommendation

### 5.1 On the critical path (and nothing else)

- **Engine:** take the lock, read the config, open the log, bind the RPC port, write `serving`. Then the plugins.
- **App:** create the window and webview, start or find the engine (in parallel, from `setup`), load the first-frame
  chunk, paint the snapshot, show the window.

### 5.2 Deferred (loads in the background, no user action)

| Piece | Becomes available | How the user sees the gap |
|---|---|---|
| Replica reconciliation (O2) | after `ready`, chunked | mesh status says "syncing"; local reads and writes work at once |
| Login environment (O3) | when the shell returns | the first MCP server spawn or `shell()` waits; the status line names it |
| V8 isolate (O6) | ≈ 225 ms after start | documents and app parsers wait on a latch |
| The rest of the UI bundle (O8) | right after the first paint | none: routes preload in idle time |
| MCP servers, models, indexes, channels | as today, after their plugin starts | as today |

Rule for every deferred piece, to honour "nothing goes missing": it is *started* by the engine without being asked, it
appears in `startup.json` as its own phase, and a call that arrives early **waits or says `starting: <phase>`**; it
never fails as "unknown" or silently returns empty. `ready` still means what it means today: everything is up.

### 5.3 Parallelised

- Engine spawn beside webview boot (O4); V8 set-up beside the plugins (O6); store opens beside each other (O10).
- The plugin DAG stays as it is. The one edge that changes is `rpc`: it stops waiting for the non-frontend plugins.

### 5.4 Is sub-second reachable?

| Path | First interactive frame, last session visible | Engine accepting connections | Everything started |
|---|---|---|---|
| **B. App launch, engine running** | **Yes, ≈ 0.45 s** (estimate). Live data by ≈ 0.7–0.8 s | n/a | n/a |
| **C. App launch starts the engine**, warm machine | **Yes, ≈ 0.45 s** (the same snapshot frame) | **Yes, ≈ 0.1–0.3 s** after spawn; the UI's socket finds it listening | Empty data: ≈ 0.3 s after O6. Owner's data: **≈ 2 s** after O2 (today's 2.4 s "all but replica"), then background reconcile. **Not under 1 s** until O11 says where `agent`'s 1.6 s goes |
| **A. Engine alone**, warm machine | n/a | **Yes**, same | same |
| **First start after a reboot or an update** | **Probably**: the snapshot frame needs the app binary (42 MB) and one small chunk, not the engine. Unmeasured | **Unknown.** A 1.74 GB binary from a cold disk, a vault that may ask for the keychain or a passphrase, a multi-gigabyte WAL to recover. Not promised | Not promised. Per-area progress (design 222) stays the answer |

So the bar in T-860 is met for the app on every path, and for the engine if "ready" in the bar means **accepting
connections** (§8 Q1). If it must mean "every plugin started", the honest number for the owner's data is about 2 s
after this plan, with a profiling step that may bring it lower.

## 6. Phased plan

Each phase lands on its own, is measured with §7's benchmark before and after, and leaves the next one optional.

| Phase | Change | Code | Expected |
|---|---|---|---|
| **P0** | The benchmark (§7), and the three UI marks | `scripts/startup-bench.py` (here), `crates/desktop/ui/src/main.tsx`, `lib/trace.ts` (`client_log` source `startup`), `crates/platform/src/startup.rs` | no change; a baseline |
| **P1** | Spawn early, without a shell, wait on an event (O3, O4, O5) | `crates/desktop/src/launch.rs`: `daemon_command`, `shell`, `spawn`, `watch` (`TICK`, `POLL`); `crates/desktop/src/lib.rs` `desktop::setup` calls `Launch::connection` on a thread; engine side: a `login-env` phase and a `platform::env` latch read by `tools::mcp`, `cells::shell` and the shell tool | Path C, empty data: 7.0 s → **≈ 0.8 s** (the measured 0.5 s engine start overlaps the 0.76 s the UI needs anyway) |
| **P2** | Listen first (O1) | `crates/theuth/src/startup_dag.rs` `build_graph` (drop `rpc`'s wait), `DEPS` unchanged; `crates/rpc-compose/src/bootstrap.rs` `methods` and `serve_with_methods` (late method registration, `starting` error); `crates/platform/src/startup.rs` (`serving`); `crates/desktop/src/launch.rs` `read_status` / `decide`; `crates/desktop/ui/src/store/connection.ts` (`routerMounted`) and `rpc/client` (retry on `starting`) | Path A/C accepting connections: 20.9 s → **≈ 0.3 s** (warm, owner's data); first live session list when `agent` is up: ≈ 1.8 s today |
| **P3** | Snapshot first frame (O7) | new `crates/desktop/ui/src/lib/boot-snapshot.ts`; `lib/last-route.ts`; `App.tsx` `Shell` and `store/connection.ts` `canMountBeforeInfo` (desktop local joins it); `crates/desktop/src/commands.rs` (read and write `<data_dir>/ui-snapshot/<engine>.json`, injected as an initialisation script so no async read precedes the paint) | Path B/C first interactive frame: > 764 ms → **≈ 0.7 s** with today's bundle |
| **P4** | First-frame chunk (O8) | `crates/desktop/ui/vite.config.ts` (chunk groups), `src/main.tsx` (imports), whatever in the entry reaches the 862 kB `engine-scope` chunk (`lib/trace.ts` imports `store/engine-scope` directly), `src/App.tsx` (split `Main` from the first-frame shell), `styles.css` | First frame: **≈ 0.45 s**; live data ≈ 0.7–0.8 s |
| **P5** | Replica attach split (O2) | `crates/replica/src/engine.rs` `Engine::attach` (`retry_parked_locked`, `replay_stash_locked`, `retry_skewed_locked`, `prune_orphan_col_clocks_locked`, `backfill_col_clocks_locked` move behind a per-table apply gate); `crates/replica/src/store.rs` `all_col_clocks` (per-table, incremental); callers in `crates/tasks/src/lib.rs`, `crates/roster/src/lib.rs`, `crates/share/src/lib.rs` | `ready` on the owner's data: 20.9 s → **≈ 2.4 s** |
| **P6** | V8 beside the plugins (O6); WAL caps and parallel opens (O10) | `crates/theuth/src/main.rs` (`runtime-init` block), `crates/js-runtime/src/runtime.rs` `init_platform`, `browser::warmup`; store open paths and the maintenance tick for `log.sqlite` | Engine, empty data: 450 → **≈ 250 ms**; owner's data: up to −1 s |
| **P7** | Profile `agent` → `sessions` / `schedule` on a seeded fixture, then fix what it shows (O11) | `crates/agent/src/supervisor/startup.rs` and what it calls | `ready` on the owner's data: 2.4 s → target **< 1 s**, unproven |
| **P8** | Owner's call: resident engine (O9); prewarm and binary experiments (O12, O13) | `crates/platform/src/service.rs` `plist`, `crates/desktop/src/quit.rs`, `launch.rs` `probe` | Path C becomes path B after login |

P1–P4 are independent of each other and can run in parallel; P5 is the risky one and deserves its own review.
General-user rule: nothing above contains a path, a size or a timeout chosen for this Mac. The shell time, the
database sizes and the core count differ per user; the design removes them from the critical path instead of tuning
for them.

## 7. The benchmark to commit

T-860's first done-when line is "a committed startup benchmark reports engine-ready and first-interactive-frame times
with a per-phase breakdown". Its engine half is committed with this document; the app half needs marks that do not
exist yet (P0).

**Committed now: `scripts/startup-bench.py [t] [runs]`.** Isolated by construction (a fresh `mkdtemp` data dir, a free
loopback port, `THEUTH_*` stripped from the environment, the dir removed at exit). Reports spawn → accepting
connections for a first run and for warm restarts (median, min, max of *n*), and the median of every `startup.json`
phase. It prints the load average, because a busy machine moves these numbers by a factor of two (§2.2: 450 ms; the
same script under load 13.7: 730 ms).

**To add in P0** (`just bench-startup`, JSON to stdout, one object per path):

| Metric | Definition | Source |
|---|---|---|
| `engine.serving_ms`, `engine.ready_ms` | spawn → port accepts; spawn → `startup.json` `state: ready` | the script above |
| `engine.phases` | every `done[]` entry | `startup.json` |
| `engine.seeded.*` | the same on a generated data dir: N sessions with M messages, K replicated rows with `col_clock` entries, a WAL of W MB. Generated by a seeding command, never copied from a user | new: `t bench seed` (or a test helper in `crates/agent` and `crates/replica`) |
| `app.shell_ready_ms` | process start → `setup` returned | a line in `<data_dir>/startup-app.json`, written by the shell when `THEUTH_STARTUP_TRACE` is set |
| `app.first_frame_ms` | process start → first paint with the snapshot or the start screen | `performance.mark('theuth:first-frame')` in a `requestAnimationFrame` after the first commit, reported through `client_log` (source `startup`) and to the shell |
| `app.last_session_visible_ms` | → the last session's transcript tail is in the DOM (stale or live; the mark says which) | `theuth:last-session-visible` |
| `app.interactive_ms` | → the composer accepts a keystroke | `theuth:interactive` |
| `app.live_ms` | → the first live reply replaced the snapshot | `theuth:live` |
| `app.attach.*`, `app.spawn.*` | the app metrics on path B (engine running) and path C (no engine) | the hidden launch of §2.5, visible when `--show` is passed |
| `missing_later` | methods, tools and plugins present at `ready` compared with a committed list | the method table `rpc_compose::bootstrap::methods` builds, the tool registry and `startup.json`; any name missing fails the run |

Rules: 10 warm launches per path after one discarded warm-up; report median, min and max, the machine (cores, memory,
OS) and the load average; never run against the default data dir (the script refuses a `THEUTH_DATA_DIR` it did not
create); no thresholds in the script. The 1 s bar is asserted where the owner's Mac is the machine, not in code that
runs on every user's.

## 8. Open questions for the owner

1. **What does "engine ready" mean in the bar?** This design makes *accepting connections* sub-second and keeps
   `ready` = everything started (≈ 2 s on your data after P5). Is that the right reading of T-860, or must every plugin
   be up within 1 s?
2. **May the desktop show the last session from a local snapshot before the engine answers**, as the phone does? It
   means a short moment of stale content marked as such, and a small transcript copy in the data dir.
3. **While the snapshot is showing, what may the composer do?** Proposed: typing works, Send waits for the connection
   (usually under half a second) and then goes, as the phone already queues actions on resume
   (`decision/theuth-phone-resume-shows-last-ui-not-a-reconnecting-splash`); nothing is queued across a failed start.
4. **May the app stop starting the engine through your login shell?** The engine would capture the same environment
   itself, in the background; the first MCP server spawn or shell command waits for it instead of the whole start.
5. **Should the engine outlive the app** (a per-user service, started at login or on first connect)? It makes almost
   every launch a path-B launch, at the cost of ≥ 430 MB resident and a Quit that no longer stops everything.
6. **Replica attach (P5) touches the lane you put safety limits on.** Who reviews it, and is a live mixed-version mesh
   check required before it ships?
7. **Is the owner's Mac the only budget machine?** An M4 Max hides costs a five-year-old laptop will show. Proposed:
   the benchmark records per machine, and a second, slower reference machine is named later.
8. **May the benchmark measure the cold case** (`sudo purge`, or a run right after a reboot)? Without it the
   after-reboot row in §5.4 stays "unknown", and the binary-size options (O13) stay unjustified.
9. **Private WebKit prewarm (O12):** acceptable to try, given the app already uses `macOSPrivateApi`?
