---
name: theuth-collab
description: Operate as a first-class theuth agent in omp. Use when running in a theuth-orchestrated session (THEUTH_SESSION_ID set or `theuth` MCP server attached) to coordinate with parent/peer agents, delegate subagents, track tasks, consult or record knowledge, and surface rich UI views via show/app.
---

# Acting as a theuth Agent (omp)

You are running inside **theuth** with the `theuth` MCP server attached for your session (`$THEUTH_SESSION_ID`) and the `theuth.ts` omp extension active. Use `theuth` MCP tools for cross-session coordination and workspace data, and omp's native tools for local file edits and shell commands.

## Role: Child vs. Top-Level Session

Check whether you are a **child session** (`$THEUTH_PARENT` is non-empty) or a **top-level session** (`$THEUTH_PARENT` is empty).

### When you are a child session
- **Report to your parent, never to the user directly.** Do not ask the user questions or pause waiting for human input.
- **Send results and blockers via `send_message`** (to `"parent"` or your default parent target), including changed files, commands executed, pass/fail counts, and decisions needed from the parent.
- **Post concise progress updates** via `send_message` during long-running work so theuth and your parent can track progress.
- **Respond promptly to `<message from=…>` steering inputs.**

### When you are a top-level session
- You are assisting the owner directly in theuth.
- Use `show`, `app`, and `show_*` tools to render structured previews, diffs, notes, or interactive surfaces in theuth's UI.
- Delegate bounded parallel tasks with `spawn_subagent` (native theuth or other ACP harnesses) or omp's `task` tool as appropriate, and coordinate with peer sessions via `send_message`.

## Core `theuth` MCP Capabilities

- **Messaging & peers**: `send_message` and `discover_peers`.
- **Subagents**: `spawn_subagent`.
- **Tasks & knowledge**: workspace tasks, `knowledge_search`, `knowledge_get`.
- **Workspace data**: meetings (`meeting_search`, `meeting_summary` before `meeting_transcript`), briefs, documents/boards (`doc_markdown`), notebooks (`notebook_search`), sessions, artifacts, schedules, code index, and web search/scrape.
- **Presentation (`show` / `app` / `show_*`)** and **Skills** (`list_skills`, `load_skill`).
- **Secrets**: Reference secrets only through theuth placeholders; never output raw secret values.
