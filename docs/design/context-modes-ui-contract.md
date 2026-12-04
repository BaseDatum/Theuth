# Context modes UI pass — lane contract

Owner, 2026-12-03 13:31: "on the new chat view … remove the little fractal context switch. And just add a new picker. Like epochs, fractal or log … all of those are one word. In the settings … change the icon on context [→ brain-circuit]. And then context needs … its defaults area to give you the option of epochs, fractal, or log for everything. And then it needs … sub tabs to control the settings for epochs, fractal and log … right now it's all jumbled together … And the defaults only allow defaults for fractal, not log."

Recon with file:line pointers: /tmp/theuth-context-ui-recon.md (read it; use its pointers).

## Labels (exact, everywhere in the UI)
`epochs` → **Epochs**, `endless` → **Fractal**, `log` → **Log**. One word each. Wire values unchanged (`epochs | endless | log`).

## Backend (lane B)

### Per-kind defaults
```rust
// crates/agent/src/endless/mod.rs, re-exported from lib.rs
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct MemoryDefaultConfig { pub chat: Option<MemoryMode>, pub desk: Option<MemoryMode>, pub meeting: Option<MemoryMode> }   // config.yaml agent.memory_default.{chat,desk,meeting}
impl MemoryDefaultConfig { pub fn resolve(&self, e: &EndlessConfig) -> MemoryDefaults; } // None → legacy bool (true = Endless, false = Epochs)

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MemoryDefaults { pub chat: MemoryMode, pub desk: MemoryMode, pub meeting: MemoryMode }
```
- `AgentConfig.memory_default: MemoryDefaultConfig`.
- Actor messages `GetMemoryDefaults`, `SetMemoryDefaults { defaults }`, bus event `MemoryDefaultsChanged(MemoryDefaults)`.
- RPCs (rpc_settings.rs, listed in rpc_machines.rs SETTINGS_FORWARDABLE): `memory_defaults_get() -> MemoryDefaults`, `memory_defaults_set(defaults: MemoryDefaults) -> MemoryDefaults`.
- `memory_defaults_set` persists `agent.memory_default.*` AND mirrors the legacy booleans (`default_x = mode == Endless`) into `agent.endless` (YAML + live + `EndlessConfigChanged`) so older clients read something sensible. `SetEndlessSettings` from an old client: only when a `default_*` boolean actually changes, set the matching `memory_default.*` to Endless/Epochs; never clobber Log otherwise.
- Saving a `log` default while `agent.log.index` is false is allowed (a default is a preference); resolution falls back as below.
- **Resolution** (create time, only when the caller did not pass `memory`):
  - chat (`CreateSession`, supervisor ~L15572): `defaults.chat`; private retention + Log → Epochs; `!cfg.log.index` + Log → Epochs; external harness: unchanged (ignores defaults). An explicit `memory: Log` on a private session still errors (B3) — unchanged.
  - `NewRootSession` (`api.new_session`, supervisor ~L9090) also applies `defaults.chat` with the same fallbacks (today it always makes epochs).
  - desk (`Roster::desk_mode`, roster lib.rs ~L1221): `memory:` in the agent file wins, else `defaults.desk`; subscribe to `MemoryDefaultsChanged`.
  - meeting (`meeting::endless::Config`, meeting endless.rs/lib.rs): `defaults.meeting`, and **Log is allowed for meetings** (pass it through to the meeting session; fall back to Epochs when the index is off). Subscribe to `MemoryDefaultsChanged`.
- Default values (`context-defaults`, 2026-12-04): with no `agent.memory_default` in `config.yaml`, `chat` resolves to `epochs`, `desk` resolves to `log` (unless legacy `agent.endless.default_desk: true` is set, which resolves to `endless`), and `meeting` resolves to `epochs`. Desk and desk-stream `log` sessions default to a long tail (`fixed`, 256 KB low / 512 KB high) unless overridden by `config.yaml`, agent front matter, or per-session tail override.

### Epochs settings (so the Epochs sub-tab is real)
```rust
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct EpochsSettings { pub compact_at: f32, pub tail_tokens: u32, pub image_tokens: u32, pub target_tokens: u32 }
```
- RPCs `epochs_settings_get() -> EpochsSettings`, `epochs_settings_set(settings: EpochsSettings) -> EpochsSettings` (listed in rpc_machines.rs), persisting `agent.compact_at` and `agent.compaction.{tail_tokens,image_tokens,target_tokens}`, applied live (find where these are read; if a running session caches them, note it). Validation: compact_at 0 or 0.3–0.98; tail_tokens 2_000–200_000; image_tokens 0–200_000; target_tokens 20_000–1_000_000; error text names key, value, range.
- `compact_style` stays on its existing RPC (`set_compact_style`, read via info).

## Settings UI (lane S) — `Settings › Context`
- Tab icon: lucide `BrainCircuit` (replaces `InfinityIcon`). id `memory` and label `Context` unchanged. Do not add the new RPCs to the tab's `required.methods` (older engines keep the tab).
- **Defaults** section at top: three rows **Chats**, **Agents**, **Meetings**, each a segmented 3-way control (ToggleGroup, single) `Epochs | Fractal | Log`. Reads/writes `memory_defaults_get/set`; on an engine without them, fall back to the legacy `endless_settings_get/set` booleans with Log disabled (tooltip "Needs a newer engine"). Log disabled when the log index is off, with a hint linking to the Log tab. Hint under the section: "Used when a chat, agent or meeting doesn't pick its own mode."
- Then line sub-tabs **Epochs | Fractal | Log** (copy the existing settings Tabs/TabsList variant="line" pattern the recon found). Default selected tab: the chat default's mode. `focus='model'|'spend'` deep links select Fractal.
  - **Epochs**: Compact style (summary/cut/snap, moved from Defaults), Compact at (% of window, 0 = off), Tail kept after a fold (tokens), Image budget (tokens), Head + tail ceiling (tokens). One-line intro: "Classic windows: when the window fills, older turns are folded into a summary head."
  - **Fractal**: View (view size, slack, start merging at), Tail*, Compactor (model, test call, profile, describe images, guards, Advanced), Ledger* (+ summary-model suggestions), Recall (prefetch size, keep zoomed lines unmerged). Intro: "Older turns are summarised into a tree the model can zoom into."
  - **Log**: Index (status, Rebuild, Delete, build index, trigram), Markers (marker turns, marker bytes, view bytes), Search (prefetch, query time, rows, bytes, index cap), Tail*, Ledger*. Intro: "Older turns stay verbatim in a searchable log; the model searches it with log_* tools."
  - *Tail and Ledger are the same settings in Fractal and Log: render the same section in both tabs with a small "Shared with Log" / "Shared with Fractal" note.
- Every control keeps its current key, range and copy-to-machine behaviour.

## New chat & drafts (lane N)
- New chat view (`NewChatPane.tsx` CreateOptions): remove the `∞` Fractal switch; add one segmented picker `Epochs | Fractal | Log` (ToggleGroup single, size sm, same height as the other bars) where the switch was. Initial value: the draft's `memory` if set, else `memory_defaults_get().chat` (fallback legacy `default_chat`). Log disabled when Private is on or the engine lacks log (`logRequirements`); picking Private while Log is selected moves the draft to Epochs. Keep the existing per-mode notices (Fractal compactor notice, Log notice) under the row.
- `DraftCreate.endless: boolean` → `memory?: MemoryMode` (Composer.tsx); `createOptions` passes `memory` whenever it differs from the engine default or is explicit; the send guard checks `logRequirements` for Log.
- `DraftMemoryBody` (MemoryPanel.tsx): read the 3-way default; Log disabled when private.
- Notebook chat header (ChatColumn.tsx, NotebookContext.ts): replace its `∞` switch with the same picker; `ensureCreateOptions(notebook, pick, memory: MemoryMode)`.
- Meeting start form (StartForm.tsx): replace its `∞` switch with the same picker; default `memory_defaults_get().meeting`.
- Put the shared picker in one component `crates/desktop/ui/src/components/chat/ModePicker.tsx` (lane N owns it) and a hook `useMemoryDefaults()` in `crates/desktop/ui/src/lib/memoryDefaults.ts` (lane S owns it; lane N imports it — signature: `useMemoryDefaults(): { data?: MemoryDefaults; legacy: boolean; isLoading: boolean }` plus `setMemoryDefaults(d)`; lane N may create a local fallback if the file is not there yet, but must switch to the import before committing).

## Bindings
Both UI lanes hand-add to the git-ignored `crates/desktop/ui/src/rpc/bindings/` exactly: `MemoryDefaults {chat, desk, meeting: MemoryMode}`, `EpochsSettings {compact_at, tail_tokens, image_tokens, target_tokens}`, methods `memory_defaults_get/set`, `epochs_settings_get/set`. The integrator regenerates them from the fixture.

## Rules
Same as design 235's contract (path-scoped commits with gpgsign off, build lock one command at a time, rustfmt own files only, no wire-schema-accept, no bun install, single vitest files).
