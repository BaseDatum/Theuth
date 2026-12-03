# 236 — Tool armory: describe a small loadout, keep everything callable

Status: design v1 · 2026-12-03 · not built · written against `main` v2.36.0. Changes nothing by default: `tools.armory.enabled` ships `false`, and with it off every visible runtime function is described exactly as today. Builds on 04 (prompt, skills, MCP), 08 (repl), 86 (runtime bridge), 92 (`decide`), 201 §11 (tool pin) and 206 (builtins and `tools.categories`).

## The ask

Owner, 2026-12-03, paraphrased: when an agent starts a session it should do "the Matrix armory scene" — see the most minimal description of its tool sets by category, and choose from the first prompt what gets loaded into its Monty runtime; later it can go back and pull in more. The user keeps control: put tools in by hand, or set a profile. In default mode the model gets the defaults plus the category list and decides whether to pull in non-default categories.

## 0. Decisions in one screen

- **A1. Loading controls what is *described*, not what is *callable*.** Every runtime function the session may see stays awaitable in Monty. The loadout only decides which signatures are in the prompt.
- **A2. A call to an unloaded function faults in.** It never dead-ends in `NameError`: the host loads the function's category, tells the model, and the call proceeds (§4.3).
- **A3. Preselection is the local decision model's job**, from the first prompt, near-free (`decide_many`, 92), not a model turn. The main model then amends with `tools_load`.
- **A4. Menu lines say what a set is for** ("Isolated Linux VMs you can create and drive"), not its name or count.
- **A5. Prefix-cache stability.** The startup loadout is fixed before the first model call and lives in the system prompt. A mid-session load is *appended* (cell footer / `<tools>` note), never rewrites the prompt. Refinement: at a planned cache break (compaction, a new endless generation) loads are folded into the prompt, because the appended text is exactly what the break discards (§6).
- **A6. Five tiers:** Pinned · Default · Available · Loaded-by-model (a transient state of Available) · Off. Off is the existing hide/gate machinery, not a new one (§2.2).
- **A7. Subagents inherit the parent's current loadout** plus sets named in the brief (§8).
- **A8. Every load and fault-in is logged per category** to tune defaults (§9).
- **A9. Direct tools stay fixed.** The armory touches only the `## Runtime` index and the stubs' companion menu (§10).

## 1. Problem and evidence

### 1.1 How the index is built today

- The system prompt's `## Runtime` section is `RUNTIME_BLOCK` (`crates/agent/src/repl.rs:104-138`) whose last line is `Runtime functions (NOT direct tools — …)`, followed by one `async def name(params) -> ret  # first sentence` line per tool (`signature`, `repl.rs:648-662`; the summary is the first sentence cut at 120 chars, `repl.rs:93,611-626`).
- `prompt_block_with_header` appends a line for every spec in `indexed(specs, runtime_only)` — the non-`direct` tools (`repl.rs:683-714`). There is no per-tool or per-category choice: the filter is `direct` and nothing else.
- The turn loop calls it on every `rebase`, with the session's `ListTools` result, and appends the block to the baseline (`crates/agent/src/loop_.rs:7257-7287`). `ListTools(Some(session))` is the one list behind the direct tool array, this index and the live runtime (`repl::specs`, `repl.rs:2361-2376`), already filtered by hides, risk cap and communication (`crates/tools/src/registry.rs:1393-1434, 2036, 2072`).
- The same `indexed` set seeds `runtime_names` (`loop_.rs:7283-7286`), which makes a guessed direct call of a runtime function bridge into python instead of refusing (`loop_.rs:9710`, `repl.rs:719-737`; 86).
- **The index is not what makes a function callable.** Monty's type check uses `managed_stubs(specs)` built from *all* specs (`repl.rs:272-286, 665-681`), and a name is resolved at run time by `find_tool` over `ListTools` (`repl.rs:2055-2069, 2380-2385`). Both are independent of the prompt text. A1 therefore needs no change to the runtime's reach, only to which specs the prompt block iterates.
- `tools(query)` today is a substring filter over the signature lines of *all* specs (`repl.rs:2077-2087`) and `help(name)` prints one tool in full (`repl.rs:2094-2108`, `help` at `repl.rs:758-803`). No-argument `tools()` returns every line — the whole bloat again.

### 1.2 Measured size

Measured 2026-12-03 by calling the runtime's own `tools("")` from a session on this machine, which returns the same `signature()` lines the prompt block is made of, then removing the 23 `direct` names (`todo`, `set_status`, `app`, `show*`, …). This session has no `shell`/`start`/PTY tools (a read-only-style child), so the real parent index is slightly larger. Categories below are my grouping by name family, not the registry's `tcat` ids.

| | Lines | Bytes | Share |
|---|---:|---:|---:|
| All specs `tools("")` | 342 | 74,107 | |
| **Indexed (runtime functions)** | **319** | **68,631** | 100 % |
| mean signature | | 215 | |
| native (builtins, plugins) | 271 | 57,960 | 84.5 % |
| MCP servers enabled here (kubernetes 19, argocd 15, homeassistant 14) | 48 | 10,671 | 15.5 % |

| Name family | Lines | Bytes | Share |
|---|---:|---:|---:|
| tasks / agents / routines / autoresearch | 36 | 10,099 | 14.7 % |
| documents, notes, notebooks, sources | 32 | 6,241 | 9.1 % |
| knowledge, dreaming, briefs, cases | 28 | 5,901 | 8.6 % |
| peers, mesh, jobs, panes, plugins, events, channels | 34 | 5,821 | 8.5 % |
| kubernetes (MCP) | 19 | 4,119 | 6.0 % |
| browser | 20 | 3,865 | 5.6 % |
| computer / desktop | 16 | 3,656 | 5.3 % |
| decks | 17 | 3,534 | 5.1 % |
| argocd (MCP) | 15 | 3,439 | 5.0 % |
| homeassistant (MCP) | 14 | 3,113 | 4.5 % |
| whiteboard | 13 | 2,833 | 4.1 % |
| web, scrape, http | 10 | 2,759 | 4.0 % |
| sandbox VMs | 13 | 2,509 | 3.7 % |
| files and editing | 10 | 2,210 | 3.2 % |
| code index | 8 | 2,071 | 3.0 % |
| secrets | 10 | 2,007 | 2.9 % |
| harness setup, models, decide | 9 | 1,451 | 2.1 % |
| other (artifact, cell, sensors, session, spawn, web_views) | 8 | 1,610 | 2.3 % |
| meetings | 5 | 928 | 1.4 % |
| native apps (applescript, shortcuts) | 2 | 465 | 0.7 % |

Reading it:

1. **68.6 KB ≈ 17–20 k tokens** (at 3.5–4 bytes per token; an estimate) in the system prompt of every session, re-sent on each call and re-read cold after every cache miss.
2. **MikroTik is not in this number.** It is `risk: off` here (`~/.theuth/mcp/config.yaml:35-36`). When on, the server is curated to 351 tools of 983 (knowledge `facts/mikrotik-mcp-server-setup`); at the 215-byte mean that is ≈ 75 KB more — ≈ 670 lines, ≈ 144 KB in total. Per-server means measured here (217 B kubernetes, 229 B argocd, 222 B homeassistant) say the mean is safe. The owner's "~400 lines, mostly MikroTik" is therefore not reproduced on this machine today; it is what a machine with that server on carries.
3. **Today the bulk is native, not MCP** (84.5 %). A coding session needs files, code, web and a few harness tools — about 10–16 KB of the 68.6 KB (estimate from the rows above). Everything else is described for nothing.
4. Attention dilution is not measured here. I do not claim a quality number; §11 proposes measuring it before the default flips.

### 1.3 It is already the shape of skills

`skills::prompt_index` puts one line per skill in the prompt (`crates/agent/src/skills.rs:352-368`) and the body arrives on demand through `load_skill` (`skills.rs:28, 222-232`). The armory is the same pattern for runtime functions: one line per set in the prompt, the signatures on demand. The precedent for appending signatures to a tool result instead of the prompt is also in the repl: after `add_mcp_server` it appends the new server's signatures to the cell result and leaves "the prompt index cache-stable for this turn" (`repl.rs:2241-2253`). MikroTik's own server does the same inside one category: `tool-gateway` keeps `find_tools` / `describe_tool` / `invoke_tool` so a trimmed tool stays reachable.

## 2. The model

### 2.1 Categories — reuse what exists

A category already exists and already has descriptions:

- `crates/tools/src/categories.rs:31-97`: 13 built-in high-level categories (`engineering`, `sandbox`, `autoresearch`, `web`, `computer`, `interface`, `documentation`, `knowledge`, `comms`, `agents`, `meetings`, `secrets`, `harness`), each `{id, label, description}`; native tools map in by `default_category_for_builtin` (`categories.rs:99-123`) through the finer 21 `cat:` groups of 206 (`crates/tools/src/builtins.rs:116, 377`).
- User config: `tools.categories { custom, mcp_assignments, tool_assignments, default_disabled }` (`categories.rs:183-199`, `ToolsConfig.categories` at `tools/src/lib.rs:797`). An MCP server joins a category only if the user assigned it (`registry.rs:1458-1471`; an unassigned server has none).
- `ToolSpec` has no category field (`tools/src/lib.rs:218-234`); the category is derived from `ToolSource` (`lib.rs:243-262`) plus the maps above. Plugin tools carry no tool category in v1 (`registry.rs:1469`).

The armory adds no taxonomy. A set is a `tcat` id, extended in two ways:

| Source | Set id | Menu line from |
|---|---|---|
| Built-in `tcat` | `engineering`, `web`, … | new `menu` (below), default text shipped next to `DefaultCategoryDef` |
| User custom category | its `id` | `CustomCategoryDef.menu`, else `.description` |
| MCP server assigned to a category | that category | the category's line |
| MCP server not assigned | implicit `server.<name>` | `tools.armory.menu.<id>`, else the server's own MCP `instructions` if the loader keeps it (unverified, §12 Q1), else its first tool summary |
| Plugin | implicit `plugin.<name>` | manifest description (216) |

`description` stays what the Settings UI shows ("Files, shell, jobs and code index"). The new `menu` is the prompt line and is written for the model: capability and trigger, one line, ≤ 100 bytes, e.g. `sandbox: "Throwaway Linux desktop VMs: create one, run things inside it, snapshot it"` and `mikrotik: "Router, firewall, DHCP, Wi-Fi and VPN on the MikroTik"`. Defaults ship in code; override per id in `tools.armory.menu`.

The 13 categories are tuned for an on/off switch, and some are coarse for loading (`agents` bundles tasks, routines, peers and autoresearch — 10.1 KB alone; `harness` bundles skills, MCP setup, schedules and dreaming). The armory unit is the `tcat` id, with a `cat:` sub-id loadable as `agents.tasks` (§12 Q5).

### 2.2 Tiers

| Tier | Set by | Described when | Callable | Mechanism |
|---|---|---|---|---|
| **Pinned** | user, profile | always, full signatures, from the first call; never unloaded by a trim | yes | `loadout.pinned` |
| **Default** | profile, plus preselect | at start, full signatures | yes | `loadout.default` ∪ `preselect(prompt)` |
| **Available** | everything else visible | one `menu` line; signatures after a load | **yes** (A1, A2) | the menu block |
| **Off** | user | not listed | **no** | existing hide/gate, below |

Off is not new: a per-session hide `tcat:<id>`, `cat:<id>` or `mcp:<server>` (`registry.rs:1393-1434`, 206), the harness-wide `tools.builtins.disabled` list, or `Gate::Off` in `mcp/config.yaml` (`tools/src/lib.rs:725-740`). Those remove the tool from `ListTools` and so from the stubs and from `find_tool`: not listed, not callable. The loadout never edits those sets and never bumps `hidden_epoch` (that epoch forces a rebase and a baseline rebuild, `loop_.rs:7303-7314`). The loadout has its own epoch, consumed only at planned breaks (§6).

A tool above the session's risk cap is not offered at all (`registry.rs:899-908`), so it never appears in a menu either.

## 3. Where the loadout lives

```
struct Loadout {            // per session, crates/agent
    startup:  BTreeSet<SetId>,   // fixed before call 1: pinned ∪ default ∪ preselect; persisted
    loaded:   Vec<Load>,         // appended later: {set, via, turn, bytes}
    epoch:    u64,               // bumped by a load; read at planned breaks only
}
enum Via { Pinned, Profile, Preselect, Model, FaultIn, User, Inherited }
```

`startup` must be persisted: after a restart the system prompt has to be rebuilt byte-identical or the cache is cold (201 D3; `loop_.rs:9425-9443` already warns on an unexplained miss). The mechanism is the hide set's: a JSON column on `sessions` restored at actor start, like `sessions.hidden_tools` (migration `0061`, see knowledge `facts/theuth-tool-registry-hides-and-settings-tab-code-map`). The `loaded` list is derivable from the transcript (every load leaves an appended note) and kept in the column only to survive compaction. Persistence choice is open (§12 Q2).

## 4. Session lifecycle

```mermaid
flowchart TD
  A[new session, first input] --> B[profile → pinned, default]
  B --> C[preselect: decide_many over non-listed sets, ≤ 2 s]
  C -->|engine unavailable or over budget| D
  C --> D[startup loadout fixed + persisted]
  D --> E[system prompt: index of loaded sets + menu of the rest]
  E --> F[model call 1…n]
  F -->|tools_load sets| G[signatures appended to the result]
  F -->|call to an unloaded fn| H[fault-in: load set, run call, note + signatures appended]
  F -->|tools query| I[search all sets, nothing loaded]
  G --> F
  H --> F
  F -->|compaction / new generation| J[fold loaded sets into the index; menu shrinks]
  J --> F
```

### 4.1 Profile → startup

`profile` resolves, in order: session override (`/tools profile`), the agent's `loadout:` front-matter key (§7), `tools.armory.profile`, then `default`. A profile names `pinned` and `default` sets and may set `all: true` (everything Pinned = today's behaviour).

### 4.2 Preselect

Runs once, in the first `rebase` of the session, before the first model call, over the first user input (for a routine, subagent or desk: the brief or prompt). It is a batch of yes/no questions to the local decision model, one row per set that is neither Pinned nor Default, through the same engine message `decide_many` uses (`crates/decision/src/engine.rs:137` `AskMany`; the tool wrapper at `crates/decision/src/tool.rs:356-375`):

```
question: "Task: {first 1.5 KB of the input}\nWill this task need: {menu line}?"
labels:   ["needed", "not needed"]      family: "tool.armory"   checkpoint: gliner
```

~20 rows at ~0.1 s each, zero model tokens (the figures in 92 §3; GLiNER's 512-subword cut is why the input is truncated). Rows with `needed` and a margin above `preselect_threshold` join `startup`. Failure is open and silent: engine absent, over `budget_ms` (default 2 s), or an input like "hi" → Default tier only; the menu is there anyway. Every row is captured (`capture="armory"`, 92 §6) so the sorter can be fine-tuned later from the labels the session itself produces: a set that was fault-in loaded or called is a retroactive `needed`.

Bias: a false negative costs one fault-in (cheap, §4.3); a false positive costs bytes for the whole session. The threshold starts high and is tuned from telemetry (§9).

### 4.3 Fault-in on miss

The hook is the call dispatch in the repl host: `_ => match find_tool(cx, &function_name)` (`repl.rs:2109-2137`). With the armory on, after `find_tool` returns a spec the host asks `loadout.set_of(spec)`; if it is not loaded:

1. mark it loaded (`Via::FaultIn`), bump `epoch`, emit the telemetry event (§9);
2. run the call exactly as written (`fault_in: run`, default) — type check already passed because the stubs are complete;
3. add a footer to the cell result, not to stdout (stdout is capped at 8,000 chars with head/tail, `repl.rs:62-63,87-89`; a footer is not truncated): `note: sandbox_create belongs to set "sandbox" (not loaded); it is loaded now. Signatures:` followed by the set's `signature()` lines, as the `add_mcp_server` branch does (`repl.rs:2241-2253`).

`fault_in: retry` is the stricter option: do not run, return the footer and the message `loaded; re-run the cell`. It is meant for mutating and destructive tools whose arguments the model guessed blind (§12 Q3); approvals and the risk policy apply to the call either way. A call whose arguments fail schema validation returns the error with `help(name)` text appended.

A name that matches no tool at all stays a type-check error (`repl.rs:1012-1042`); the armory adds the top three `tools(query)` matches across *all* sets to that diagnostic, so the model that does not know what it does not know is shown what is nearby.

The bridge (86): a guessed *direct* call of a runtime function must still bridge. `runtime_names` is built from `indexed(...)` (`loop_.rs:7283-7286`) and has to become the full visible set, not the loaded set, or the bridge refuses exactly the guess that fault-in exists to absorb.

## 5. The runtime API

Host-handled names beside `tools`, `help` and `bindings` (`repl.rs:2055-2108`, stubs `repl.rs:675-677`), not registry tools — they read and write session state. Pinned in every profile (a profile that omits them is rejected at load).

```python
def tools_load(sets: list[str] | str | None = None, why: str | None = None) -> str: ...
def tools(query: str | None = None, set: str | None = None) -> list[str]: ...
def help(name: str) -> str: ...          # unchanged
```

- **`tools_load(sets, why=None) -> str`** — load one or more sets (by id) and return their signature lines, ready to read in the same cell. Already loaded → `already loaded`. Unknown or Off id → `ValueError` listing valid ids. `sets=None` returns the loadout: `{pinned, default, loaded, available}` rendered as text. `why` is free text for telemetry. The `Via` is `Model`. The result is the tool result, so it is appended, not a prompt edit.
- **`tools(query=None, set=None) -> list[str]`** — signatures as today, widened and narrowed:
  - `tools("dhcp")` searches *every* visible set, loaded or not, case-insensitive over name and summary; an unloaded hit ends with ` [set: mikrotik, not loaded]`. Searching never loads.
  - `tools(set="sandbox")` lists one set's signatures without loading it (a peek).
  - `tools()` with no arguments, armory on, returns the menu — one `id: line [loaded|available]` per set — instead of 300+ signatures. With the armory off it returns all lines, as today.
- **`help(name)`** works for any visible tool, loaded or not, and does not load.
- **No `tools_unload`.** An appended description cannot be taken back out of an append-only context (A5); unloading in the UI takes effect at the next planned break (§6). The model that wants fewer tools has nothing to gain mid-session.

The `python` tool description (`repl.rs:95-102`) and `RUNTIME_BLOCK` (`repl.rs:104-138`) gain two sentences: "The index below lists the loaded sets; the rest are in the menu. Call any function and its set loads; `tools_load(...)` loads sets ahead of time."

## 6. Prompt layout and cache stability

The system prompt keeps its shape; only the `## Runtime` tail changes (the block is assembled at `loop_.rs:7274-7282`, after which `LOG_DOC`/`VIEW_DOC` close the prompt at constant bytes, `loop_.rs:7288-7302`):

```
## Runtime
… RUNTIME_BLOCK as today …
Runtime functions (loaded sets: engineering, web, harness — NOT direct tools …):
async def read_file(...) …            # sorted: set display order, then name
…
More sets you can use. Call any of their functions and the set loads, or `tools_load(["sandbox"])`;
`tools("words")` searches all of them:
- sandbox: Throwaway Linux desktop VMs: create one, run things inside it, snapshot it
- documentation: Notes, boards, notebooks and their sources
- mikrotik: Router, firewall, DHCP, Wi-Fi and VPN on the MikroTik
```

Rules:

1. **Order is deterministic** (set display order, then name) and a function of `startup` only, so two sessions with the same loadout share a prefix, and a restart rebuilds the same bytes. The menu is sorted the same way and is ≈ 20 lines × ≤ 100 B ≈ 2 KB.
2. **The `startup` set is frozen** at the first `rebase`; later `rebase`s reuse the persisted value, so `baseline != self.state.baseline` (`loop_.rs:7303-7314`) does not fire for the armory. `pinned_index` already freezes the index inside an endless generation (`loop_.rs:5330-5340`, `crates/agent/src/endless/tool_pin.rs:1-10`); the armory feeds it the loaded-sets block.
3. **A mid-session load is appended** on two channels, both already cache-safe because they sit after the cached prefix: the cell footer of the call that loaded (§4.3, §5) and, when the load came from the UI or a profile change, the `<tools>` note the endless/log frame already adds after the turn's input (`loop_.rs:5194-5248`, "New tools since this conversation's tool list was fixed. Call them from the python runtime now…"). The note text for a set load reuses that wording.
4. **Planned breaks fold loads in.** Compaction (classic) and a new generation or cold cache (endless, 201 §11) already rewrite or re-freeze the prefix. At that point `Loadout.loaded` is merged into `startup`, the menu shrinks, and the signatures are back in the prompt — which is necessary: the footers that carried them are what the trim or the summary just removed, and a model that has forgotten a signature faults in again at full price. This refines A5 (never rewritten mid-generation; rewritten at the break that was happening anyway) and needs the owner's nod (§12 Q4).
5. **The oMLX/local-model case** (2048-token blocks plus end-of-prompt snapshots): only an unchanged earlier prompt is reused, so rule 2 matters most there; a load never changes bytes before the append point.
6. **Do not bump `hidden_epoch` for loads** (§2.2). A load that bumped it would trigger `rebase` and a rebuilt baseline per load.

## 7. Profiles and config keys

`config.yaml` is node-local and read once at start (`rt.section("tools")`); a key is live only with its own message/RPC that persists through `runtime::write_nested_config_value` (206, knowledge `facts/theuth-tool-registry-hides-and-settings-tab-code-map`). The armory joins `tools` beside `categories` and `builtins`:

```yaml
tools:
  armory:
    enabled: false              # true: describe only the loadout (§6)
    profile: default            # active profile name
    preselect: auto             # auto | off
    preselect_threshold: 0.60   # decide_many confidence margin; tuned from telemetry
    preselect_budget_ms: 2000
    fault_in: run               # run | retry (retry: load, do not run, ask for a re-run)
    menu_max_bytes: 4000        # menu block cap; longest lines are cut first
    profiles:
      default:
        pinned: [engineering, harness]
        default: [web, agents]
      minimal:
        pinned: [engineering, harness]
        default: []
      homelab:
        pinned: [engineering, harness]
        default: [web, server.homeassistant]
      full:
        all: true               # every visible set Pinned = today's behaviour
    menu:                       # override a set's prompt line
      sandbox: "Throwaway Linux desktop VMs: create one, run things inside it, snapshot it"
      server.mikrotik: "Router, firewall, DHCP, Wi-Fi and VPN on the MikroTik"
```

- Unknown set ids in a profile are ignored with a log line, so a removed MCP server never breaks a profile; `tools_load` of a hidden or unknown id is an error (§5).
- Per category, `tools.categories.custom[].menu` (new, optional, beside `description`, `categories.rs:170-181`) sets the line at the source.
- **Per agent:** `agents/<name>.md` front matter gains `loadout: <profile>` or a list of sets, next to the existing `tools:` and `mcp:` keys (hiring is `agent_draft`/`agent_put`, whose field list gains `loadout`). **Per session:** `/tools profile <name>`, `/tools load <set>`, beside `/approvals`, `/communication`, `/model`.
- **A skill can name sets** (`tool_sets: [documentation]` in its front matter): `load_skill` then loads them in the same result. Skills already name runtime functions in their bodies (notes → `doc_*`); fault-in would catch the first call, the front-matter key avoids the blind one (§12 Q6).
- A session started with an explicit `Toolset` allowlist (meeting sessions, `crates/agent/src/lib.rs:750-781`) bypasses the armory: the allowlist is already the minimal loadout.
- `agent.runtime_only: false` (`agent/src/lib.rs:4670-4675`: every tool direct, for models weak at code) makes the armory inert; there is no runtime index to shrink.

## 8. Subagents

- A theuth child inherits the parent's **current** loaded sets by value at spawn (`Via::Inherited`) as its `startup`, so its prompt is fixed before its first call (A5). Hides already inherit through `parents` (`registry.rs`, `SetParent`); the loadout is separate and copied, not shared, so a later load in the parent does not move the child's prefix.
- **Sets named in the brief:** two ways, both cheap. `spawn_subagent` gains an optional `sets: list[str]` (`SpawnSubagentArgs`, `crates/agent/src/peers.rs:40-62`, description at `peers.rs:215-231`); and the child's own preselect (§4.2) runs over its brief. The union joins `startup`.
- The risk cap (`tools: read_only|mutating`, `peers.rs:56-58`; `SetCap`, `registry.rs:899-919`) composes: capped tools are not in `ListTools`, so not in any menu, not callable. Note the known trap: a `read_only` cap also hides the child's own search tools (knowledge `warning/theuth-read-only-tool-cap-denies-a-childs-own-search-tools`); the armory neither fixes nor worsens it.
- An external harness child (`agent:` set) has its own tools; the armory does not apply, and `sets` is read only as a first line of its brief like `tools` is today.
- Desks and routines are parentless roots: they take the profile, plus preselect over the task/prompt.

## 9. Telemetry

One event per change, on the existing agent event bus (a new `AgentEvent::LoadoutChanged`, next to `ToolCallStarted`, `repl.rs:2118`), mirrored to `tracing` target `armory`:

```
{ session, turn, set, via: pinned|profile|preselect|model|fault_in|user|inherited,
  tools: 14, bytes: 3_113, profile, trigger_fn?: "sandbox_create", why?: "…" }
```

Derived per set, per profile, over a window (a `loadout_report` RPC and a CLI view, later a Settings pane):

| Metric | Meaning | Tunes |
|---|---|---|
| loads by `via` | how sets enter | whether Default is right |
| fault-in rate | faults ÷ sessions | recall of preselect and of the menu text |
| preselect precision | preselected sets with ≥ 1 call ÷ preselected | threshold |
| preselect recall | sets called ÷ sets that were loaded before the call | threshold |
| dead weight | loaded, 0 calls by session end — bytes | Pinned/Default membership |
| bytes carried | index bytes per call, by tier | the headline saving |
| cold-cache cost | cache-miss turns right after a load | A5 holding |

`knowledge`'s nightly dreaming (136) could propose profile edits from this report; that is out of scope for v1.

## 10. UI touchpoints

- **Settings › Tools:** `ToolCategories` (`crates/desktop/ui/src/components/library/ToolCategories.tsx:50`) already lists every category with a per-session and a default switch fed by `list_tool_categories` (`crates/agent/src/rpc_tooling.rs:311-332`, `ToolCategoryInfo` at `categories.rs:216-238`). It gains a per-category tier control — *Pinned / Auto / Available / Off*, where Off is today's switch — and the `menu` text as an editable line; plus the profile picker and the `tools.armory.*` keys.
- **Chat tools sheet:** `ToolsSheet.tsx` embeds the same component for the open session. It shows the live loadout: per set loaded/available, `via`, bytes, and a *Load now* button (a user load is `Via::User`: appended as a `<tools>` note, not a prompt edit). A running total ("17.4 k tokens of tools → 3.9 k") makes the saving visible.
- **MCP tab:** a server row shows its set and menu line, next to the category assignment that `Tools.tsx:165` already offers.
- **Wire:** extend `ToolCategoryInfo` with `tier`, `loaded`, `menu`; add `set_tool_tier(session?, set, tier)` and `get_loadout(session)` next to `set_tool_category` on `AgentToolingApi`, forwarded like `list_tool_categories`. Any new method or exported type needs the wire golden accepted (`just wire-schema-accept`) and the TS bindings regenerated (knowledge `facts/theuth-tool-registry-hides-and-settings-tab-code-map`).
- **Slash:** `/tools` (§7), in the TUI and the chat channels that already map `/approvals`.

## 11. Rollout, in phases

Each phase ships behind `tools.armory.enabled: false` except P0.

**P0 — measure and describe (no behaviour change).**
- Log per-call index bytes by set at `rebase` (`loop_.rs:7274-7282`); add `menu` text and the `tools(set=…)`/search-all/`[set: …]` extensions (`repl.rs:2077-2087`, stub `repl.rs:675`).
- **Offline preselect evaluation, before building P2:** `sessions.sqlite` already holds the tool calls of ~463 k messages (207 k `ToolCall` parts, 235 §2). Replay the first prompt of N past sessions through the decision engine and compare the preselected sets to the sets those sessions actually called (name → set). That gives precision, recall and the Default/Pinned membership with real data.

**P1 — loadout + describe-only index.**
- `Loadout` state and the persisted column (§3); `prompt_block_with_header` takes the loaded sets and renders the menu (`repl.rs:690-714`, `loop_.rs:7274-7287`); `runtime_names` stays the full visible set (`loop_.rs:7283-7286`).
- `tools_load`, the fault-in hook and its footer (`repl.rs:2109-2137, 2241-2253`); profiles from config (`crates/tools/src/lib.rs:754-825`, `categories.rs:183-199`). Startup = profile only, no preselect.
- Planned-break fold-in (`loop_.rs:5330-5340`, `tool_pin.rs`, compaction).

**P2 — preselect and subagents.** First-`rebase` preselect via `AskMany`; the `tool.armory` family and capture; `spawn_subagent.sets`, inheritance by value (`peers.rs:40-62`).

**P3 — user surfaces.** RPC and wire golden; Settings tier control, chat sheet, `/tools`, `loadout:` agent key, skill `tool_sets`.

**P4 — tune and decide the default.** The §9 report on real use; fine-tune the sorter from captured labels; set shipped profiles; only then propose `enabled: true` for new sessions. Classic `epochs` and endless keep working either way; the armory is orthogonal to the memory mode.

## 12. Risks and open questions

**Risks**

- **Discoverability.** A model cannot call what it does not know exists. Mitigations: the menu line, fault-in for any name it guesses right, `tools(query)` across all sets, and the near-miss suggestions on a type-check error (§4.3). Names a model knows from training or from a skill body (`doc_insert`, `browser_open`) fault in; invented names do not — that tail is what the menu text must cover.
- **Preselect accuracy.** GLiNER on invented labels is the weak spot of the `tool` family (92 §2, knowledge `facts/laya-base-checkpoint-zero-shot-limits`); a one-word first prompt carries no intent. The design fails open and learns from labels, but the starting precision is unmeasured. P0's offline replay is the gate.
- **Blind mutating calls.** Fault-in runs a call whose signature the model never saw. Approvals and policy still gate it; `fault_in: retry` exists for the cautious.
- **Forgetting after a trim.** Footers are discarded by compaction; §6 rule 4 folds loads into the prompt first. If that is rejected, the cost is a repeat fault-in per set per generation.
- **Taxonomy fit.** `tcat` was built for switches (§2.1); `agents` and `harness` are too coarse to Pin.
- **Other Monty hosts** (decks `crates/decks/src/runtime.rs`, the sensor bridge `agent/src/sensor/bridge.rs:346`, cells) build their own stubs and never use the session prompt; the armory leaves them untouched and complete.
- **Cross-engine sessions.** A session owned by another engine forwards its tooling calls (`forward::route`); loadout RPCs must forward the same way.

**Open questions I could not resolve from the code**

1. Does the MCP loader keep a server's `instructions` / `serverInfo` description? I did not find where; if not, an unassigned server's menu line must come from config or its first tool summary (`crates/tools/src/mcp.rs`, `ToolSource::Mcp` carries only `{server, entry}`, `lib.rs:251-256`).
2. Persist `startup` in a `sessions` column (like `hidden_tools`) or as a journaled event? The column is simpler; the event survives replication to other engines.
3. `fault_in` default for mutating and destructive tools: `run` (matches the agreed "call proceeds") or `retry` for those risk classes only?
4. Is folding loads into the prompt at a planned break acceptable under A5, or must the prompt stay frozen for the whole session and the cost of re-faulting be paid?
5. Loading unit: `tcat` (13) or `tcat` plus `cat:` sub-sets (`agents.tasks`, `harness.schedules`)? Finer units mean a better menu and more lines.
6. Should `load_skill` auto-load a skill's `tool_sets`, and should skills be told which set each of their functions lives in?
7. Direct tools (`direct: true`, `tools/src/lib.rs:227-230`; 23 in the measured session) stay fixed in v1. Their definitions sit before the system prompt in the request, so changing them is a larger cache break than any index edit (201 §11). Categorizing them is a separate design.
8. Do `/tools load` and a UI *Load now* belong in the transcript as a user message, or only as a `<tools>` note the model sees? The note already exists on the endless/log frame (`loop_.rs:5194-5248`); the classic frame has no equivalent channel for user-initiated loads.
