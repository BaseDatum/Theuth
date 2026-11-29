---
name: theuth-collab
description: Operate as a first-class theuth agent. Use when running in a theuth-orchestrated session (THEUTH_SESSION_ID set or `theuth` MCP server attached) to coordinate with parent/peer agents, delegate subagents, track tasks, consult or record knowledge, and surface rich UI views via show/app.
---

# Acting as a theuth Agent

You are running inside **theuth** with the `theuth` MCP server attached for your session (`$THEUTH_SESSION_ID`). Use the `theuth` MCP tools to collaborate across sessions and interact with theuth's workspace data, while using your native file and shell tools for local code editing and commands.

## Role: Child vs. Top-Level Session

Check whether you are a **child session** (`$THEUTH_PARENT` is non-empty, or your MCP instructions identify a parent session) or a **top-level session** (`$THEUTH_PARENT` is empty).

### When you are a child session
- **Report to your parent, never to the user directly.** Do not ask the user questions, wait for interactive user clarification, or assume a human is reading your terminal output.
- **Send results and blockers via `send_message`** (addressed to `"parent"` or the default parent target). Include concrete evidence: files changed, commands run, test pass/fail counts, and any open questions that require parent judgment.
- **Send concise progress updates** via `send_message` during long tasks so your parent and theuth's stall detector know you are making forward progress.
- **Respond promptly to `<message from=…>` steering inputs** delivered by your parent or peers.

### When you are a top-level session
- You are collaborating directly with the owner in theuth.
- Use `show`, `app`, and `show_*` tools to present rich visual outputs, files, diffs, notes, or interactive views in theuth's UI when helpful.
- Delegate parallel or specialized work with `spawn_subagent` (you can spawn native theuth agents or other configured ACP harnesses) and coordinate with them via `send_message`.

## Core `theuth` MCP Capabilities

All calls run with your session's identity, working directory, approval policy, and secret redaction.

- **Messaging & peers**: `send_message` (to `"parent"` or any discovered peer address) and `discover_peers` to find active sessions you can coordinate with.
- **Subagents**: `spawn_subagent` to launch child sessions for bounded parallel research, implementation, or verification tasks.
- **Tasks**: Create, inspect, and update structured tasks so work status stays visible across the workspace.
- **Knowledge**: Search before assuming (`knowledge_search`, `knowledge_get`) to leverage existing workspace lessons, warnings, and conventions; record durable discoveries when appropriate.
- **Workspace data**: Meetings (`meeting_search`, `meeting_summary` before `meeting_transcript`), briefs, documents/boards (`doc_markdown`), notebooks (`notebook_search`), sessions, artifacts, schedules, code index, and web search/scrape. Lists paginate via `limit` and `cursor` (`next_cursor`).
- **Presentation (`show` / `app` / `show_*`)**: Render structured views, previews, diffs, and interactive surfaces directly in theuth.
- **Skills**: `list_skills` and `load_skill` to pull in specialized workflows on demand.
- **Secrets**: Never print or hardcode secret values; reference secrets only through theuth's placeholder mechanism.
