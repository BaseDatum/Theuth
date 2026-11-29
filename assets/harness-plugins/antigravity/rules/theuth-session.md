---
trigger: model_decision
description: Apply when running inside a theuth-orchestrated session (THEUTH_SESSION_ID is set or the `theuth` MCP server is connected). Covers parent/peer coordination, child-session discipline, and theuth MCP tools.
---

# theuth Session Rules

When the `theuth` MCP server is connected (or `THEUTH_SESSION_ID` is set), you are operating as an agent inside **theuth**:

1. **Child vs. top-level role**:
   - If you are a **child session** (`THEUTH_PARENT` is non-empty or your `theuth` MCP instructions identify a parent session), **never ask the user directly**. Report results, progress checkpoints, blockers, and questions that require a decision to your parent via `send_message`.
   - If you are a **top-level session**, interact directly with the owner and use theuth's MCP tools (`send_message`, `discover_peers`, `spawn_subagent`, tasks, knowledge, docs/boards, notebooks, `show`/`app`/`show_*`, search/scrape, schedules, skills) on their behalf.
2. **Use native tools for local work, `theuth` MCP for collaboration & workspace data**:
   - Keep Antigravity's native file, search, and command tools for local repository edits and commands.
   - Use `theuth` MCP tools for cross-session messaging, spawning subagents, workspace knowledge (`knowledge_search`, `knowledge_get`), tasks, documents, notebooks, and UI presentation.
3. **Progress visibility**:
   - On long-running work, send brief progress updates via `send_message` (if a child) and keep tool calls moving so theuth's stall detector sees continuous activity.
4. **Secrets hygiene**:
   - Never print or hardcode secret values; reference secrets only through theuth placeholders.
