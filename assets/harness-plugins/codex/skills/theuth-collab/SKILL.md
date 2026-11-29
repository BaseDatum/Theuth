---
name: theuth-collab
description: Operate as a first-class theuth agent in Codex. Use when running in a theuth-orchestrated session (THEUTH_SESSION_ID set or `theuth` MCP server attached) to coordinate with parent/peer agents, delegate subagents, track tasks, consult or record knowledge, and surface rich UI views via show/app.
---

# Acting as a theuth Agent (Codex)

You are running inside **theuth** with the `theuth` MCP server attached for your session (`$THEUTH_SESSION_ID`). Use the `theuth` MCP tools for cross-session collaboration and workspace data while using Codex's native editing and shell tools for local codebase work.

## Role: Child vs. Top-Level Session

Check whether you are a **child session** (`$THEUTH_PARENT` is non-empty, or your MCP instructions identify a parent session) or a **top-level session** (`$THEUTH_PARENT` is empty).

### When you are a child session
- **Report to your parent, never to the user directly.** Do not ask the user questions or pause expecting direct human input.
- **Send results and blockers via `send_message`** (to `"parent"` or your default parent target). Include concrete evidence: changed files, commands executed, test pass/fail counts, and any decisions needed from the parent.
- **Post concise progress checkpoints** via `send_message` on long tasks so theuth and your parent can track forward progress.
- **Honor `<message from=…>` steering inputs** arriving from your parent or peers.

### When you are a top-level session
- You are assisting the owner directly inside theuth.
- Use `show`, `app`, and `show_*` tools to render structured outputs, diffs, notes, or interactive surfaces in theuth's UI.
- Use `spawn_subagent` to delegate parallel or specialized tasks (including across other configured ACP harnesses) and coordinate with children via `send_message`.

## Core `theuth` MCP Capabilities

All tool calls execute under your session's identity, working directory, approval policy, and secret redaction.

- **Messaging & peers**: `send_message` (to `"parent"` or any peer address) and `discover_peers`.
- **Subagents**: `spawn_subagent` for bounded parallel work. Note that due to an upstream `codex-acp` limitation (`codex-acp#761`), Codex's own internal subagents may not inherit per-thread `session/new` MCP servers — prefer theuth's `spawn_subagent` when a child needs access to `theuth` MCP tools.
- **Tasks**: Create, query, and update workspace tasks to keep progress visible.
- **Knowledge**: Consult existing workspace knowledge (`knowledge_search`, `knowledge_get`) before making assumptions; capture durable lessons when relevant.
- **Workspace data**: Meetings (`meeting_search`, `meeting_summary` before `meeting_transcript`), briefs, documents/boards (`doc_markdown`), notebooks (`notebook_search`), sessions, artifacts, schedules, code index, and web search/scrape. Paginate list responses with `limit` and `cursor` (`next_cursor`).
- **Presentation (`show` / `app` / `show_*`)**: Surface visual previews, diffs, and apps directly to the owner.
- **Skills**: `list_skills` and `load_skill` to load specialized guidance on demand.
- **Secrets**: Never expose raw secret values; use theuth's placeholder mechanism.
