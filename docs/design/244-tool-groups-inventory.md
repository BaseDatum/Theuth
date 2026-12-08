# Theuth Tool, Prompt, Skill & MCP Inventory

Anchored to `/Users/sky/Develop/skymoore/theuth` (`6fac7c106`, `v2.40.1`) and live read-only RPCs (`list_tools`, `list_builtins`, `list_tool_categories`, `list_prompt_sections`, `list_mcp`, `list_skills`, `get_prompt`) on `~/.theuth` (`v2.42.0`, `runtime_only: true`, `memory_default: log`). Full tool-by-tool CSV: `/tmp/tool-inventory/tools.csv` (**417 rows**: 344 live native + 51 live MCP + 13 loop-local + 9 inactive/gated native; 0 live `ToolSource::Plugin`).

*Version note:* Live `v2.42.0` registers 2 native `cat:other` tools (`space_list`, `session_move`) not found in `v2.40.1` repo HEAD. Bytes below are UTF-8 (`dir_B` = direct tool JSON, `rt_sig_B` = `## Runtime` signature line + `\n`, `active_B = dir_B + rt_sig_B`).

---

## 1 & 2. Categories (`tcat:`), Builtin Groups (`cat:`), and Tool Bytes

- **13 high-level categories (`tcat:<id>`):** `crates/tools/src/categories.rs#L31-L97` (`DEFAULT_CATEGORIES`). User overrides: `tools.categories.{custom,mcp_assignments,tool_assignments,default_disabled}` (`categories.rs#L186-L199`, `crates/tools/src/registry.rs#L2364-L2376`).
- **21 builtin groups (`cat:<id>`):** `crates/tools/src/builtins.rs#L116-L388` (`CATEGORIES`), matched exact-name-first, then prefix, else `cat:other` (`builtins.rs#L392-L402`).
- **Mapping (`default_category_for_builtin`, `categories.rs#L100-L123`):** `files|shell|code`→`engineering`; `web|browser`→`web`; `agents|tasks`→`agents`; `output`→`interface`; `documents`→`documentation`; `channels`→`comms`; `setup|schedules|decisions|dreaming|other`→`harness`; 1:1 for `sandbox`, `autoresearch`, `computer`, `knowledge`, `meetings`, `secrets`. **3 per-tool overrides** (`categories.rs#L101-L106`): `message_user`→`comms`, `ask_user`→`harness`, `web_views`→`interface`.

### High-Level Categories (344 Live Native Tools)

| `tcat:` id | Label | Description | Total (dir/rt) | `dir_B` | `rt_sig_B` | `active_B` | Full JSON B | R/M/D |
|---|---|---|---:|---:|---:|---:|---:|---|
| `engineering` | Engineering | Files, shell, jobs and code index | 30 (0/30) | 0 | 6,940 | 6,940 | 49,693 | 21/7/2 |
| `sandbox` | Sandbox | Create and manage isolated sandbox VMs | 15 (0/15) | 0 | 2,817 | 2,817 | 9,580 | 2/11/2 |
| `autoresearch` | Autoresearch | Run measured experiments and autoresearch loops | 12 (0/12) | 0 | 3,209 | 3,209 | 37,160 | 3/9/0 |
| `web` | Web | Web search, scraping, HTTP requests and browser automation | 31 (1/30) | 1,541 | 6,660 | 8,201 | 42,202 | 27/4/0 |
| `computer` | Computer | Control the desktop, its apps and system automation | 19 (1/18) | 1,125 | 4,135 | 5,260 | 22,982 | 7/12/0 |
| `interface` | Interface | Interactive apps, previews, tiles and visual output | 26 (13/13) | 27,661 | 3,669 | 31,330 | 109,706 | 23/3/0 |
| `documentation` | Documentation | Documents, notebooks and their sources | 32 (0/32) | 0 | 6,291 | 6,291 | 32,310 | 14/18/0 |
| `knowledge` | Knowledge | Search and maintain the knowledge base and past sessions | 17 (0/17) | 0 | 3,767 | 3,767 | 19,529 | 10/6/1 |
| `comms` | Comms | Link and check messaging channels | 8 (1/7) | 1,048 | 1,035 | 2,083 | 3,899 | 5/3/0 |
| `agents` | Agents | Subagents, peers, tasks and escalations | 33 (2/31) | 7,952 | 7,976 | 15,928 | 96,002 | 16/16/1 |
| `meetings` | Meetings | Join, record, transcribe and brief on meetings | 9 (0/9) | 0 | 1,710 | 1,710 | 7,579 | 9/0/0 |
| `secrets` | Secrets | Store and use secrets from the vault | 16 (2/14) | 6,578 | 3,141 | 9,719 | 24,029 | 10/2/4 |
| `harness` | Harness | Skills, MCP setup, schedules, reminders, decisions and dreaming | 96 (10/86) | 15,124 | 17,454 | 32,578 | 150,111 | 42/48/6 |
| **Total** | | | **344 (30/314)** | **61,029** | **68,804** | **129,833** | **604,782** | **189/139/16** |

### Builtin `cat:` Groups (21 Groups)

| `cat:` id | `tcat:` | Total (dir/rt) | `dir_B` | `rt_sig_B` | `active_B` | Full JSON B |
|---|---|---:|---:|---:|---:|---:|
| `cat:files` | `engineering` | 10 (0/10) | 0 | 2,226 | 2,226 | 16,241 |
| `cat:shell` | `engineering` | 12 (0/12) | 0 | 2,625 | 2,625 | 19,166 |
| `cat:code` | `engineering` | 8 (0/8) | 0 | 2,089 | 2,089 | 14,286 |
| `cat:web` | `web` | 10 (0/10) | 0 | 2,767 | 2,767 | 19,106 |
| `cat:browser` | `web` | 21 (1/20) | 1,541 | 3,893 | 5,434 | 23,096 |
| `cat:computer` | `computer` | 19 (1/18) | 1,125 | 4,135 | 5,260 | 22,982 |
| `cat:sandbox` | `sandbox` | 15 (0/15) | 0 | 2,817 | 2,817 | 9,580 |
| `cat:knowledge` | `knowledge` | 17 (0/17) | 0 | 3,767 | 3,767 | 19,529 |
| `cat:documents` | `documentation` | 32 (0/32) | 0 | 6,291 | 6,291 | 32,310 |
| `cat:output` | `interface` (+2 ovr) | 27 (15/12) | 30,453 | 3,506 | 33,959 | 111,943 |
| `cat:agents` | `agents` | 12 (2/10) | 7,952 | 2,427 | 10,379 | 27,619 |
| `cat:tasks` | `agents` | 21 (0/21) | 0 | 5,549 | 5,549 | 68,383 |
| `cat:schedules` | `harness` | 7 (1/6) | 763 | 1,595 | 2,358 | 15,291 |
| `cat:autoresearch` | `autoresearch` | 12 (0/12) | 0 | 3,209 | 3,209 | 37,160 |
| `cat:meetings` | `meetings` | 9 (0/9) | 0 | 1,710 | 1,710 | 7,579 |
| `cat:secrets` | `secrets` | 16 (2/14) | 6,578 | 3,141 | 9,719 | 24,029 |
| `cat:decisions` | `harness` | 3 (0/3) | 0 | 671 | 671 | 6,093 |
| `cat:dreaming` | `harness` | 9 (0/9) | 0 | 1,825 | 1,825 | 14,392 |
| `cat:setup` | `harness` | 10 (0/10) | 0 | 1,557 | 1,557 | 6,288 |
| `cat:channels` | `comms` | 7 (0/7) | 0 | 1,035 | 1,035 | 2,851 |
| `cat:other` | `harness` (`web_views`→`interface`) | 67 (8/59) | 12,617 | 11,969 | 24,586 | 106,858 |

**Non-registry & inactive tools:**
- **13 loop-local direct tools** (`crates/agent/src/loop_.rs#L4833-L4884`, `#L7602-L7639`): 8 active in root `log` (`python`, `todo`, `set_status`, `log_describe/search/read/query`, `ledger` = **7,779 B**); 5 conditional (`zoom`, `recall`, `date` endless; `advise`, `consult` advisor = **2,637 B**). Plus 5 Monty helpers (`tools`, `help`, `bindings`, `unbind`, `open`; `repl.rs#L680-L685`).
- **9 inactive native tools:** `powershell` (Windows-only, `crates/computer/src/native.rs#L254`) and 8 `double_*` (`crates/double/src/tool.rs#L191-L448`, `double.enabled: false` at `crates/double/src/lib.rs#L97`).
- **`cat:other` (67 tools, 24.6 KB)** holds 10 ungrouped subsystems: `decks` (19), `wb_*` whiteboards (13), `plugin_*` (10), `env_*` (10), `event_*` webhooks (5), `theuth-3d` (4), `share_*` (3), `show_time`+`web_views` (2), `download_file` (1), `space_list`+`session_move` (2).

---

## 3. Prompt Sections (35 `plugin.*` = 73,227 B; 10 `core.*` = 14,685 B)

**Key finding:** `prompt_blocks()` (`crates/agent/src/loop_.rs#L4891-L4908`) **never filters plugin prompt blocks by `cat:`/`tcat:` hides**. Suppression happens only via plugin startup gates, `~/.theuth/prompts/disabled.json` (`prompt_sections.rs#L170-L179`), `!attended` (drops `app`, `cells`; replaces `surface` with 158 B `UNATTENDED_LINE`), meeting `toolset.prompts`, or `without_peek` (`loop_.rs#L4868-L4875`).

| Section ID | Bytes | Explains | Site & current inclusion condition |
|---|---:|---|---|
| `plugin.surface` | 15,579 | `show`, `render_visual`, json-render | `agent/src/supervisor.rs#L16347`; `cfg.surface.enabled`; `!attended`→158 B |
| `plugin.artifact` | 6,738 | `show*`, `pane_*`, `media_*`, `browser_show*`, `web_views` | `artifact/src/lib.rs#L1399`; always |
| `plugin.app` | 6,537 | `app` (OpenUI apps) | `app/src/lib.rs#L394`; attended only |
| `plugin.document` | 4,474 | `doc_*`, boards, `wb_*` | `document/src/tools.rs#L115`; always (no boards on iOS) |
| `plugin.computer` | 4,218 | `computer_*`, `applescript`, `shortcuts` | `computer/src/lib.rs#L426`; always on desktop |
| `plugin.attachments` | 3,662 | Reading `[attached …]` items | `agent/src/supervisor.rs#L16340`; always |
| `plugin.meeting` | 2,913 | `meeting_*`, `brief_*` | `meeting/src/lib.rs#L4878`; always |
| `plugin.cells` | 2,486 | User-runnable cells (`#\|`), `interpreters` | `cells/src/tools.rs#L31`; attended only |
| `plugin.talk` | 2,417 | Live spoken voice style | `talk/src/lib.rs#L1409`; always |
| `plugin.codeindex` | 2,162 | `code_*`, `project_profile` | `codeindex/src/tools.rs#L53`; always |
| `plugin.secrets` | 1,997 | `{{secret:...}}`, `secret_*` | `secrets/src/tools.rs#L93`; always |
| `plugin.tasks` | 1,628 | `task_*` board workflow | `tasks/src/lib.rs#L2057`; always |
| `plugin.schedule` | 1,587 | `schedule*`, loops, routines | `schedule/src/tools.rs#L50`; always |
| `plugin.slack` | 1,433 | Slack formatting (`message_user`, `show`) | `slack/src/lib.rs#L496`; always |
| `plugin.environments` | 1,340 | `env_*` access bundles | `environments/src/tools.rs#L48`; always |
| `plugin.search` | 1,162 | `search()` local history | `rpc-compose/src/search.rs#L1268`; always |
| `plugin.decks` | 1,150 | `deck_*`, `show_deck` | `decks/src/tools.rs#L49`; always |
| `plugin.tools` | 1,027 | `~/.theuth/mcp/`, `add/remove_mcp_server` | `tools/src/lib.rs#L1050`; always |
| `plugin.roster` | 981 | `agents_list`, `agent_draft/propose/put` | `roster/src/lib.rs#L5993`; always |
| `plugin.routes` | 880 | `site_learn/routes/call` | `routes/src/tools.rs#L33`; always |
| `plugin.voice` | 877 | `[voice note]` reply style | `voice/src/lib.rs#L1407`; always |
| `plugin.autoresearch` | 829 | `experiment_*`, `autoresearch_*` | `autoresearch/src/tools.rs#L72`; `autoresearch.enabled` |
| `plugin.decision` | 790 | `decide`, `decide_many`, `decide_label` | `decision/src/tool.rs#L789`; plugin + tool family on |
| `plugin.sandbox` | 724 | `sandbox_*` VMs | `sandbox/src/tools.rs#L96` / `guest.rs#L29`; always |
| `plugin.agent` | 705 | `~/.theuth` layout, `config.yaml`, `/model` | `agent/src/supervisor.rs#L16324`; always |
| `plugin.scrape` | 638 | `scrape_url`, `crawl`, `map_site` | `scrape/src/tools.rs#L30`; always |
| `plugin.webhooks` | 634 | `event_*` webhooks | `webhooks/src/tools.rs#L37`; always |
| `plugin.svg_toolkit` | 623 | `svg_*`, `image_edit`, `svg-craft` | `svg-toolkit/src/lib.rs#L61`; always |
| `plugin.secrets-external` | 593 | External managers (`vw`), `secret_external_*` | `secrets/src/tools_external.rs#L153`; ≥1 external conn |
| `plugin.show_time` | 531 | `show_time` timestamps | `artifact/src/lib.rs#L1405`; always |
| `plugin.plugins` | 514 | `plugin_*` management | `plugins/src/atools.rs#L52`; always |
| `plugin.dreaming` | 451 | Learned standing preferences | `dreaming/src/tools.rs#L58`; non-empty prefs file |
| `plugin.knowledge` | 390 | `knowledge_*`, `peek_memory` | `knowledge/src/tools.rs#L109`; trimmed if `!peek` |
| `plugin.web` | 359 | `search_web`, `read_url` | `web/src/lib.rs#L269`; always |
| `plugin.search-providers` | 198 | `search_x` (xAI) | `search-providers/src/lib.rs#L621`; xAI registered |

*Inactive:* `plugin.double` (`crates/double/src/tool.rs#L96`, `double.enabled: false`). *Core (`prompt_sections.rs#L333-L396`, `loop_.rs#L7550-L7735`):* `core.standing` (76 B), `core.header` (265 B, non-desk), `core.guidance` (7,094 B; −63 B unattended), `core.runtime` (2,897 B, python on), `core.status` (121 B, `status_tool`), `core.log` (807 B, log mode), `core.endless` (1,067 B, endless), `core.notebooks` (1,720 B, bound notebook), `core.advisory` (213 B, advisor), `core.consult` (425 B, consult).

---

## 4. Skills Index (65 Live Skills = 17,644 B Index)

Walked from `~/.theuth/skills/` (`crates/agent/src/skills.rs#L82-L167`; 0 `always`): all **27** repo `skills/system/*.md` files installed flat (`repo: None`) + **24** in `taste-skill` + **14** in `skills`.

| Domain | N | Skills & grepped tool dependencies |
|---|---:|---|
| **Media / UI / Design** | 30 | `apps` (`app,show,http_request,add_mcp_server,schedule_status,task_*`), `svg-craft` (`svg_*,image_edit,message_user`), `visualize` (`show,app,page_preview,read_file,edit`), `motion-film` (`wait`), `photographing-software` (`screen,shell`), `device-frames` (`consult`), `extract-taste` (`start`), `design-taste-frontend` (`consult`), plus 22 zero-tool UI/visual guidance skills (`baseline-ui`, `brandkit`, `component-canvas`, `create-canvas`, `create-design-md`, `design-taste-frontend-v1`, `filming-software`, `fixing-accessibility`, `fixing-metadata`, `fixing-motion-performance`, `gpt-taste`, `high-end-visual-design`, `image-to-code`, `imagegen-frontend-mobile`, `imagegen-frontend-web`, `improve-ui`, `industrial-brutalist-ui`, `minimalist-ui`, `redesign-existing-projects`, `session-reels`, `stitch-design-taste`, `ui-skills-root`) |
| **LLM / Prompting** | 12 | `taste-skill` reference docs, 0 tool deps: `architectural-patterns`, `cognitive-shortcuts`, `copilot-instructions`, `empirical-results`, `full-output-enforcement`, `output-limits`, `parameter-tuning`, `prompt-engineering`, `reference-prompts`, `references`, `rlhf-and-compute`, `training-data-bias` |
| **Ops / Harness** | 9 | `harness` (89 tools), `environments` (`env_*,secret_*,shell,show_pty/view,applescript,app`), `routines` (`routine_draft,schedule*,list_sensors,search_web,read_url,secret_request,message_user`), `loops` (`schedule*,knowledge_*,spawn_subagent,todo,shell,message_user`), `dreaming` (`dreaming_*,case_*,replay_case,preferences_set,skill_learned_edit,knowledge_*,decide_many,session_read`), `cells` (`cell_runs/output,interpreters,doc_insert,python,shell`), `native-apps` (`applescript,shortcuts,computer_open,shell`), `theuth-release` (`start,send,screen,wait`), `double` (0 live) |
| **Docs / Boards / Decks** | 6 | `decks` (`deck_*,show_deck,add_mcp_server,routine_draft,load_skill`), `whiteboard` (`wb_*,show_whiteboard,show,show_diff,pane_list,doc_create/read,artifact_read,task_get`), `board` (`code_*,doc_*,task_*,escalate,read_file`), `notes` (`doc_*,knowledge_put,read_file`), `pdf` (`show`), `scan-to-epub` (`shell,show`) |
| **Software / Experiments** | 3 | `codeindex` (`code_*,project_profile,grep,read_file,edit,write_file,todo`), `autoresearch` (`autoresearch_*,experiment_*,code_map,consult,knowledge_search,search_web,read_url,shell`), `decide` (`decide,decide_many,decide_label,glob,read_file`) |
| **Research / SEO** | 3 | `aeo` (`crawl,map_site,scrape_url,search_web,decide_many,sandbox_create,schedule,routine_draft,spawn_subagent,knowledge_put,secret_*`), `black-hole-seo` (`crawl,scrape_url,search_web,search_x,decide_many,doc_create,show`), `viral-content-research` (`search_web,search_x,secret_request,ledger,message_user`) |
| **3D / CAD** | 1 | `forma` (`model_eval,model_render,model_export,scene3d_build,shell,show`) |
| **Privacy** | 1 | `data-cleanup` (0 tool names grepped) |
| **Home / IoT** | 0 | None |

---

## 5. MCP Servers (`~/.theuth/mcp/`) & Category Plumbing

| Server | Transport | State | Gate (`mcp/config.yaml`) | Tools | `rt_sig_B` | Full JSON B | `tcat:` |
|---|---|---|---|---:|---:|---:|---|
| `kubernetes` | stdio | `running` | `read_only` (+6 M/D) | 21 | 4,561 | 21,432 | *none* |
| `argocd` | stdio | `running` | `read_only` (+5 M/D) | 16 | 3,684 | 21,794 | *none* |
| `homeassistant` | streamable-http | `running` | *none (annotations)* | 14 | 3,113 | 5,342 | *none* |
| `biblio`, `calibre`, `flipper-zero`, `mikrotik`, `windows-build-b` | stdio | `off` | `off` | 0 | 0 | 0 | *none* |
| **Total (8 configured)** | | **3 running** | | **51** | **11,358** | **48,568** | |

- **Category join:** `tools.categories.mcp_assignments: BTreeMap<server, category_id>` (`categories.rs#L190-L192`, `registry.rs#L2373`, `#L4173-L4203`). Unset in `~/.theuth/config.yaml`, so all 3 running servers are uncategorized.
- **Hide/allowlist syntax:** Session hides use **`mcp:<server>`** (`MCP_SERVER_HIDE_PREFIX = "mcp:"`, `registry.rs#L1047-L1053`); **`server.<name>` does not exist**. Desk front matter uses `mcp: [server, server.tool]` (`crates/roster/src/desk.rs#L24-L32`); external plugins use `mcp:plugin.<name>` (`crates/tools/src/mcp.rs#L476-L481`).
- **Generic profiles:** Because installed MCP servers vary per user, profiles must address MCP generically (via assigned categories, custom categories, or default MCP policy), never hardcoded server names.

---

## 6. Non-Software Native Capabilities

| Capability | Source | Tools | Current `cat:` / `tcat:` | Dedicated group? |
|---|---|---|---|---|
| **3D / CAD** | `crates/theuth-3d` | 4: `model_eval/render/export`, `scene3d_build` | `cat:other` / `harness` | **No** (needs `cat:3d`) |
| **SVG & Image** | `crates/svg-toolkit` | 7: `svg_*` (6), `image_edit` | `cat:output` / `interface` | **No** (in `output`) |
| **Media Cards** | `crates/artifact` | 3: `media_control`, `media_notes`, `media_notes_add` | `cat:output` / `interface` | **No** (in `output`) |
| **Visual Render** | `crates/artifact` | 1: `render_visual` | `cat:output` / `interface` | Part of `output` |
| **Decks** | `crates/decks` | 19: `deck_*` (18), `show_deck` | `cat:other` / `harness` | **No** (needs `cat:decks`) |
| **Whiteboards** | `crates/document`+`artifact` | 14: 13 `wb_*` (`other`/`harness`) + `show_whiteboard` (`output`/`interface`) | Split | **No** (needs `cat:whiteboard`) |
| **Meetings & Briefs** | `crates/meeting` | 9: `meeting_*` (5), `brief_*` (4) | `cat:meetings` / `meetings` | **Yes** |
| **Notebooks/Sources** | `crates/document`+`agent` | 20: `notebook_*`, `source_*`, `nb_search`, `insight_*` (+12 `doc_*`) | `cat:documents` / `documentation` | **Yes** (w/ `doc_*`) |
| **Native Apps** | `crates/computer` | 3: `applescript`, `shortcuts` (+ Windows `powershell`) | `cat:computer` / `computer` | Paired w/ `computer_*` |
| **Computer Use** | `crates/computer`+`roster` | 17: 16 `computer_*`, `desktop_handoff` | `cat:computer` / `computer` | **Yes** |
| **Channels** | `signal`/`slack`/`telegram`/`whatsapp`+`agent` | 8: 7 `*_link`/`*_status` + `message_user` (`output`→`comms`) | `cat:channels` / `comms` | **Yes** |
| **Decision Model** | `crates/decision` (+`double`) | 3 live: `decide`, `decide_many`, `decide_label` (+8 `double_*` off) | `cat:decisions` / `harness` | `cat:decisions` under `harness` |
| **Autoresearch** | `crates/autoresearch`+`app` | 12: `experiment_*` (5), `autoresearch_*` (7) | `cat:autoresearch` / `autoresearch` | **Yes** |
| **Sandbox VMs** | `crates/sandbox` | 15: `sandbox_*` | `cat:sandbox` / `sandbox` | **Yes** |
| **Secrets Vault** | `crates/secrets` | 16: `secret_*` | `cat:secrets` / `secrets` | **Yes** |
| **Home Assistant** | **MCP (`homeassistant`)** | 14 MCP tools (`~/.theuth/mcp/homeassistant.json`) | **None** | **NOT native** |

---

## 7. Permission Split: Settings/State-Mutating vs Read-Only (QA Profile)

| Subsystem (`cat:`) | Mutates Settings / Vault / Harness State (Deny QA) | Read-Only / Card-Only / Ephemeral (Allow QA) |
|---|---|---|
| **Config (`config.yaml`)** | *No dedicated tool* — edited via `write_file`/`edit` (`cat:files`) or `shell` | `read_file` |
| **Setup (`cat:setup`)** | `add/remove_mcp_server` (D), `add_mcp_repo` (M), `sync_mcp` (M), `add/remove_skill` (M/D), `add/remove_skill_repo` (M/D), `sync_skills` (M) | **`load_skill`** (R) |
| **Plugins (`cat:other`)** | `plugin_new/install/enable/disable/restart` (M), `plugin_uninstall` (D), `plugin_approve_request` (R card) | `plugin_list`, `plugin_status`, `plugin_logs` (R) |
| **Agents (`cat:agents`)** | `agent_put` (M), `agent_propose` (M), `stop_subagent` (M), `send_message` (M) | `agents_list`, `list_models`, `mesh_peers`, `discover_peers`, `peer_message`, `wait_peer`, `spawn_subagent`, `agent_draft` (R) |
| **Schedules (`cat:schedules`)** | `schedule` (M), **`schedule_done` (R* — deletes schedule)** | `schedule_status`, `list_sensors`, `routine_draft` (card), `remind_me_in`, `cancel_reminder` (R) |
| **Secrets (`cat:secrets`)** | `secret_delete`, `secret_external_update/delete`, `secret_send_create` (D); `secret_external_create`, `secret_send_revoke` (M); **`secret_capture`**, **`secret_restore`**, **`secret_external_import` (R* — write vault)** | `secret_list`, `secret_external_list/describe`, `secret_send_list`, `secret_show` (user card), `secret_request`, `secret_request_form` (R) |
| **Environments (`cat:other`)** | `env_put`, `env_inventory_put`, `env_test`, `env_login`, `env_request`, `env_request_access` (M) | `env_list`, `env_get`, `env_search_access`, `env_draft` (card) (R) |
| **Dreaming (`cat:dreaming`)** | `preferences_set`, `skill_learned_edit`, `case_put`, `dreaming_journal/ledger/undo` (M) | `case_list`, `dreaming_state`, `replay_case` (R) |
| **Channels (`cat:channels`)** | `signal_link`, `telegram_link`, `whatsapp_link` (M — write `config.yaml`) | `signal/slack/telegram/whatsapp_status` (R) |
| **Webhooks/Share (`cat:other`)** | `event_endpoint_create`, `event_replay` (M), `share_publish` (D), **`share_stop` (R* — stops share)** | `event_endpoint_list`, `event_log`, `event_dry_run`, `share_list` (R) |
| **Decisions (`cat:decisions`)** | `decide` (M), **`decide_label` (R* — writes label)** | `decide_many` (R) |

**\*Risk-cap hazard:** Six state-changing harness/vault tools (`secret_capture`, `secret_restore`, `secret_external_import`, `schedule_done`, `share_stop`, `decide_label`) carry `Risk::ReadOnly`. Risk caps alone will not block them—QA profiles must deny them explicitly by group or tool name.
