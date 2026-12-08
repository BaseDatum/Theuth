# Theuth Fixed Per-Request Prompt & Tool Overhead

Measured on `/Users/sky/Develop/skymoore/theuth` and live `~/.theuth` (`v2.42.0`, `runtime_only: true`, `memory_default: log`, `communication: true`, `status_tool: true`).

## Headline Table (Tokens)

Live bytes from read-only RPC (`get_prompt`, `list_tools`, `list_prompt_sections`, `list_mcp`) + loop-local tools, at **2.70 B/tok** (empirical Dec 6–7 `anthropic/claude-opus-5-5` prefix ratio) with **`bytes/3.6`** (tracks DeepSeek/Grok/Gemini) in parentheses.

| Session kind | System (pre-MCP) | Tool defs (`tools[]`) | **Total before MCP** | MCP add-on (51) | Total w/ MCP |
|---|---:|---:|---:|---:|---:|
| **(a) Root chat** (`log`, default) | 62,850 (47,138) | 25,424 (19,068) | **88,274 (66,206)** | +4,199 (+3,149) | **92,474 (69,356)** |
| *(a′) Root chat (`epochs`)* | 62,558 (46,918) | 23,927 (17,946) | **86,485 (64,864)** | +4,199 (+3,149) | **90,684 (68,013)** |
| **(b) Desk** (`eng-lead`/`backend-a`, `log`) | 67,039/66,224 (50,279/49,668) | 25,424 (19,068) | **92,463/91,648 (69,347/68,736)** | +4,199 (+3,149) | **96,662/95,847 (72,497/71,885)** |
| **(c) Native subagent** (full, `epochs`) | 53,554 (40,166) | 22,367 (16,775) | **75,921 (56,941)** | +4,199 (+3,149) | **80,120 (60,090)** |

**Real first-turn provider usage** (`sessions.sqlite`, `anthropic/claude-opus-5-5`, live MCP included):
- **Root (`log`, Dec 5, n=6 `<600B`):** median `input_tokens` **90,072**; exact fresh `cache_read_tokens` (n=4) = **89,230** (`epochs` n=9 = **87,104**). A Dec 6 `11:22` `~/.theuth/skills/skills` update added ~9.1 KB (~3.2k tok), bringing Dec 7 root (`log`) to **~92.5k**.
- **Desks (`log`, Dec 5–7, n=5 Opus / n=2 Sonnet):** median `input_tokens` **94,064** (`backend-a/b/c`, `frontend`, `qa` pre-update: 93.4k–94.1k); post-update `eng-lead` (98,497) and `research` (98,207) minus ~1.7k first msg+`<knowledge>` = **~96.6k**.
- **Native subagents (`epochs`, Dec 5–7):** full Opus (n=175) median **82,730** (prefix **~80.7k**; live `01a25027` = 82,171); Sonnet pre-update (n=48) **78,782** (~76.8k). `cap: ReadOnly` (−171 tools) drops to **61,729** (n=20; `<600B` n=8 = **62,192**).

## Assembly & Section Breakdown

Built in `Turn::rebase` (`crates/agent/src/loop_.rs#L7463-L7815`) → `frame::baseline_dated` (`crates/agent/src/frame.rs#L509-L600`) → `Frame::request` (`crates/agent/src/frame.rs#L267-L356`). Anthropic OAuth adds a 57 B Claude Code system block and `mcp__` tool prefix (`crates/agent/src/backend.rs#L590-L600`, `crates/agent/src/claude_code/wire.rs#L51-L106`).

| Pre-MCP Section | Source & condition | Bytes | Tok (3.6 / 2.70) |
|---|---|---:|---:|
| `## Runtime` sigs (314 non-MCP) | `repl::prompt_block_with_header` (`crates/agent/src/repl.rs#L692-L720`), `!direct` when `runtime_only: true` (`crates/agent/src/lib.rs#L5031`) | 68,417 | 19,005 / 25,340 |
| Plugin prompts (35 att./32 unatt.) | `prompt_blocks` (`loop_.rs#L4891-L4908`); subagents drop `app` (6,533 B), `cells` (2,476 B), replace `surface` (15,469 B) w/ 158 B `UNATTENDED_LINE` | 72,812 / 48,492 | 20,226/26,967 (unatt: 13,470/17,960) |
| `## Skills` index (65; 0 `always`) | `skills::prompt_index` (`crates/agent/src/skills.rs#L110-L167`), non-advisor/contact | 16,871 | 4,686 / 6,249 |
| `## Guidance` (`core.guidance`) | `frame::default_guidance` (`frame.rs#L31-L118`); −63 B if unatt. | 7,090 / 7,027 | 1,969 / 2,626 |
| `## Runtime` header | `repl::RUNTIME_BLOCK` (`repl.rs#L105-L141`) | 2,893 | 804 / 1,071 |
| Header / charter / peers | Root: `THEUTH_HEADER` + `prompt.md` (76 B) + machine/cwd/defaults (`frame.rs#L524-L564`). Desk: charter + `<journal>` + manual (`crates/roster/src/desk.rs#L54-L212`). Subagent: child header + `## Peers` (`crates/agent/src/supervisor.rs#L10300-L10327`) | 608 root / 11,916 `eng-lead` / 9,715 `backend-a` / 712 sub | 169/225 (`eng-lead`: 3,310/4,413) |
| `core.log` + `core.status` | `LOG_DOC` (809 B, `log`) + `status::PROMPT` (122 B) (`loop_.rs#L7671-L7735`) | 931 log / 122 ep | 259 / 345 |

**Tool groups (344 non-MCP registered + 8 loop-local; `loop_.rs#L4833-L4864`):**
- **Direct `tools[]` (root `log`: 38 tools, 68,644 B):** `output` (15, 30.5 KB), `other` (8, 12.6 KB), `agents` (2, 8.0 KB; subagents drop `spawn_subagent` −4.2 KB at `max_depth=1`), `secrets` (2, 6.6 KB), loop-local `log_*`+`ledger` (5, 4.0 KB), `python`+`todo`+`set_status` (3, 3.6 KB), `browser` (1, 1.5 KB), `computer` (1, 1.1 KB), `schedules` (1, 0.8 KB).
- **Non-MCP runtime-indexed (314 tools, 68,417 B):** `other` (59, 11.9 KB), `documents` (32, 6.2 KB), `tasks` (21, 5.5 KB), `computer` (18, 4.1 KB), `browser` (20, 3.9 KB), `knowledge` (17, 3.7 KB), `output` (12, 3.5 KB), `autoresearch` (12, 3.2 KB), `secrets` (14, 3.1 KB), `sandbox` (15, 2.8 KB), `web` (10, 2.8 KB), `shell` (12, 2.6 KB), `agents` (10, 2.4 KB), `files` (10, 2.2 KB), `code` (8, 2.1 KB), `dreaming` (9, 1.8 KB), `meetings` (9, 1.7 KB), `schedules` (6, 1.6 KB), `setup` (10, 1.6 KB), `channels` (7, 1.0 KB), `decisions` (3, 0.7 KB). *(If `runtime_only: false`, all 344 non-MCP schemas = **604,782 B**.)*

## Top 10 Largest Single Items (Pre-MCP)

1. `## Runtime` non-MCP index (314 fns): **68,417 B** (19,005@3.6 / 25,340@2.70)
2. `## Skills` index (65): **16,871 B** (4,686 / 6,249)
3. `plugin.surface`: **15,469 B** (4,297 / 5,729)
4. Desk identity + manual (`eng-lead`): **11,916 B** (3,310 / 4,413)
5. `core.guidance`: **7,090 B** (1,969 / 2,626)
6. `plugin.artifact`: **6,709 B** (1,864 / 2,485)
7. `plugin.app`: **6,533 B** (1,815 / 2,420)
8. `tool:secret_request` (JSON): **5,178 B** (1,438 / 1,918)
9. `tool:show` (JSON): **4,661 B** (1,295 / 1,726)
10. `plugin.document`: **4,430 B** (1,231 / 1,641) *(next tool: `spawn_subagent`, 4,214 B)*

## Configured MCP Delta

8 configs in `~/.theuth/mcp/`: **3 connected** (`kubernetes` 21, `argocd` 16, `homeassistant` 14 → **51 tools**); **5 `risk: off`** (`biblio`, `calibre`, `flipper-zero`, `mikrotik`, `windows-build-b`, 0 tools). All 51 are `!direct`, adding **0 B** to `tools[]` and **11,338 B** to `## Runtime` (`kubernetes` 4,543 B, `argocd` 3,682 B, `homeassistant` 3,113 B) = **+3,149 tok @ 3.6 (+4,199 tok Opus)** — **4.5%** of total overhead. *(If `runtime_only: false`, full schemas = **48,568 B** ≈ +13.5k tok @ 3.6.)*

## Prompt Caching & Cache-Busters

- **Stable (`frame.rs#L279-L348`):** Anthropic marks `tools[]`+`system` `Ephemeral1h` and last history msg `Ephemeral` (5 m); `<session_context>` is an uncached trailer (`frame.rs#L310-L321`). OpenAI uses `prompt_cache_key = session_id` + `Ephemeral24h`. `log`/`endless` omit `Date:` (`loop_.rs#L7652-L7666`); desk streams reuse their desk's exact prefix (`loop_.rs#L7515-L7522`, `desk.rs#L214-L216`). `ToolPin` (`crates/agent/src/endless/tool_pin.rs#L1-L120`, `loop_.rs#L5703-L5779`) freezes `## Runtime`+`tools[]` per generation so MCP additions/removals defer until trim/cold cache.
- **Cache-busters:** explicit hides/builtin switches (`tool_pin.rs#L96-L118`); any tool change in `epochs`; `epochs` crossing midnight (`Date:`); `prompt.md`/`prompts/`/`skills/` edits; notebook bind/unbind or `toolset`/advisor toggles.

## Method & Error Bars

Exact live bytes from read-only RPC + loop-local `schemars`, validated against `t session context` (`loop_.rs#L5462-L5471`: reconstructed subagent 54,081 vs live `01a25027` **54,359**, 0.5% delta) and read-only `sessions.sqlite` `model_calls` (`kind='round'`, local only). Anthropic `cache_read_tokens` isolates prefix to ±0 tok; cold starts subtract `msg0`(+`<knowledge>`) at ~3.4 B/tok (±400 tok). Claude Opus prefix averages **2.70 ± 0.08 B/tok** (dense sigs/JSON vs 2.92 EWMA in `token_ratios.json`); DeepSeek (3.68), Grok (3.51), and Gemini (4.00) track `bytes/3.6` (±12%).
