/**
 * theuth integration extension for omp (Oh My Pi).
 *
 * Loaded via `omp acp -e <data_dir>/harness-plugins/omp/theuth.ts`.
 * No-op when `THEUTH_SESSION_ID` is unset (standalone interactive `omp`).
 *
 * Responsibilities:
 *  1. Inject theuth session instructions in `before_agent_start` to work around
 *     omp#16882 (omp ACP dropping MCP server `instructions`).
 *  2. Forward turn, tool, and subagent (`task` / `before_subagent_spawn`) lifecycle
 *     events to `t hook` as detached fire-and-forget processes (never waits > 1 s).
 */
import { spawn } from "node:child_process";

const SENTINEL = "<!-- theuth-session-instructions -->";
const MAX_HOOK_LIFETIME_MS = 1000;

export interface BeforeAgentStartEvent {
  type?: "before_agent_start";
  reason?: "prompt" | "revive" | string;
  prompt?: string;
  systemPrompt?: string[] | string;
}

export interface BeforeAgentStartEventResult {
  systemPrompt?: string[];
}

export interface BeforeSubagentSpawnEvent {
  type?: "before_subagent_spawn";
  agent?: string;
  invocationKind?: "task" | "eval" | string;
  modelRole?: string;
  patterns?: string[];
  spawnKey?: string;
  parentToolCallId?: string;
  itemIndex?: number;
}

export interface TurnStartEvent {
  type?: "turn_start";
  turnIndex?: number;
  timestamp?: number;
}

export interface TurnEndEvent {
  type?: "turn_end";
  turnIndex?: number;
  message?: unknown;
  toolResults?: unknown[];
}

export interface ToolCallEvent {
  type?: "tool_call";
  toolCallId?: string;
  parentToolCallId?: string;
  toolName?: string;
  input?: Record<string, unknown>;
}

export interface ToolResultEvent {
  type?: "tool_result";
  toolCallId?: string;
  parentToolCallId?: string;
  toolName?: string;
  input?: Record<string, unknown>;
  isError?: boolean;
  details?: unknown;
}

export interface AgentEndEvent {
  type?: "agent_end";
  willContinue?: boolean;
  awaitingAsyncWork?: boolean;
}

export interface ExtensionAPI {
  setLabel?(label: string): void;
  on(event: "session_start", handler: (event: Record<string, unknown>) => void | Promise<void>): void;
  on(event: "session_shutdown", handler: (event: Record<string, unknown>) => void | Promise<void>): void;
  on(
    event: "before_agent_start",
    handler: (
      event: BeforeAgentStartEvent,
    ) => BeforeAgentStartEventResult | void | Promise<BeforeAgentStartEventResult | void>,
  ): void;
  on(
    event: "before_subagent_spawn",
    handler: (event: BeforeSubagentSpawnEvent) => void | Promise<void>,
  ): void;
  on(event: "turn_start", handler: (event: TurnStartEvent) => void | Promise<void>): void;
  on(event: "turn_end", handler: (event: TurnEndEvent) => void | Promise<void>): void;
  on(event: "tool_call", handler: (event: ToolCallEvent) => void | Promise<void>): void;
  on(event: "tool_result", handler: (event: ToolResultEvent) => void | Promise<void>): void;
  on(event: "agent_end", handler: (event: AgentEndEvent) => void | Promise<void>): void;
}

interface TheuthEnv {
  sessionId: string;
  dataDir: string;
  bin: string;
  harness: string;
  parent: string;
}

function readTheuthEnv(): TheuthEnv | null {
  const sessionId = (process.env.THEUTH_SESSION_ID ?? "").trim();
  if (!sessionId) {
    return null;
  }
  return {
    sessionId,
    dataDir: (process.env.THEUTH_DATA_DIR ?? "").trim(),
    bin: (process.env.THEUTH_BIN ?? "").trim(),
    harness: (process.env.THEUTH_HARNESS ?? "omp").trim() || "omp",
    parent: (process.env.THEUTH_PARENT ?? "").trim(),
  };
}

function buildSessionInstructions(env: TheuthEnv): string {
  const roleBlock = env.parent
    ? [
        `Role: child session of parent ${env.parent}.`,
        "- Report results, milestones, and blockers to your parent via the `theuth` MCP `send_message` tool.",
        "- Never ask the user directly; escalate all questions or missing decisions to your parent via `send_message`.",
        "- Respond promptly to incoming `<message from=…>` steering inputs.",
      ].join("\n")
    : [
        "Role: top-level theuth session conversing directly with the owner.",
        "- Use the `theuth` MCP server tools (`send_message`, `discover_peers`, `spawn_subagent`, tasks, knowledge, docs/boards, notebooks, `show`/`app`/`show_*`, search/scrape, schedules, skills) on the owner's behalf.",
      ].join("\n");

  return [
    SENTINEL,
    `# theuth Session Context (session: ${env.sessionId}, harness: ${env.harness})`,
    "",
    "You are operating inside theuth with the `theuth` MCP server attached.",
    roleBlock,
    "- Keep your native editing and shell tools for local codebase operations; use `theuth` MCP tools for cross-session coordination, workspace data, knowledge (`knowledge_search`/`knowledge_get`), tasks, and UI presentation.",
    "- Never print or hardcode raw secret values; reference secrets only through theuth placeholders.",
  ].join("\n");
}

/**
 * Forward a hook event to `t hook` in a detached background process.
 * Never throws and never blocks the omp agent loop.
 */
function forwardHook(env: TheuthEnv, eventName: string, payload: Record<string, unknown>): void {
  if (!env.bin || !env.dataDir) {
    return;
  }

  let body: string;
  try {
    body = JSON.stringify({
      hook_event_name: eventName,
      session_id: env.sessionId,
      harness: env.harness,
      timestamp: Date.now(),
      ...payload,
    });
  } catch {
    return;
  }

  try {
    const child = spawn(
      env.bin,
      [
        "--data-dir",
        env.dataDir,
        "hook",
        "--session",
        env.sessionId,
        "--harness",
        "omp",
        "--event",
        eventName,
      ],
      {
        detached: true,
        stdio: ["pipe", "ignore", "ignore"],
      },
    );

    const timer = setTimeout(() => {
      try {
        child.kill("SIGKILL");
      } catch {
        // Ignore if already exited.
      }
    }, MAX_HOOK_LIFETIME_MS);
    timer.unref();

    child.once("exit", () => {
      clearTimeout(timer);
    });
    child.on("error", () => {
      clearTimeout(timer);
    });

    if (child.stdin) {
      child.stdin.on("error", () => {
        // Ignore EPIPE if the hook exits before consuming stdin.
      });
      child.stdin.end(body);
    }

    child.unref();
  } catch {
    // Never disrupt omp if spawning fails.
  }
}

function summarizeTaskInput(input: Record<string, unknown> | undefined): Record<string, unknown> {
  if (!input) {
    return {};
  }
  const summary: Record<string, unknown> = {};
  if (typeof input.agent === "string") {
    summary.agent = input.agent;
  }
  if (typeof input.description === "string") {
    summary.description = input.description;
  }
  if (Array.isArray(input.tasks)) {
    summary.task_count = input.tasks.length;
  }
  return summary;
}

export default function theuthExtension(pi: ExtensionAPI): void {
  const env = readTheuthEnv();
  if (!env) {
    return;
  }

  pi.setLabel?.("theuth");
  const instructions = buildSessionInstructions(env);

  pi.on("session_start", () => {
    forwardHook(env, "SessionStart", {});
  });

  pi.on("before_agent_start", (event) => {
    const existing = event?.systemPrompt;
    if (Array.isArray(existing)) {
      if (existing.some((segment) => typeof segment === "string" && segment.includes(SENTINEL))) {
        return;
      }
      return { systemPrompt: [...existing, instructions] };
    }
    if (typeof existing === "string") {
      if (existing.includes(SENTINEL)) {
        return;
      }
      return { systemPrompt: [existing, instructions] };
    }
    return { systemPrompt: [instructions] };
  });

  pi.on("turn_start", (event) => {
    forwardHook(env, "TurnStart", {
      turn_index: event?.turnIndex ?? null,
      event_timestamp: event?.timestamp ?? null,
    });
  });

  pi.on("turn_end", (event) => {
    forwardHook(env, "TurnEnd", {
      turn_index: event?.turnIndex ?? null,
      tool_result_count: Array.isArray(event?.toolResults) ? event.toolResults.length : 0,
    });
  });

  pi.on("tool_call", (event) => {
    const toolName = event?.toolName ?? "";
    const base: Record<string, unknown> = {
      tool_call_id: event?.toolCallId ?? null,
      parent_tool_call_id: event?.parentToolCallId ?? null,
      tool_name: toolName,
    };
    forwardHook(env, "PreToolUse", base);

    if (toolName === "task") {
      forwardHook(env, "SubagentStart", {
        ...base,
        ...summarizeTaskInput(event?.input),
      });
    }
  });

  pi.on("tool_result", (event) => {
    const toolName = event?.toolName ?? "";
    const base: Record<string, unknown> = {
      tool_call_id: event?.toolCallId ?? null,
      parent_tool_call_id: event?.parentToolCallId ?? null,
      tool_name: toolName,
      is_error: Boolean(event?.isError),
    };
    forwardHook(env, "PostToolUse", base);

    if (toolName === "task") {
      forwardHook(env, "SubagentStop", {
        ...base,
        ...summarizeTaskInput(event?.input),
      });
    }
  });

  pi.on("before_subagent_spawn", (event) => {
    forwardHook(env, "SubagentStart", {
      agent: event?.agent ?? null,
      invocation_kind: event?.invocationKind ?? null,
      parent_tool_call_id: event?.parentToolCallId ?? null,
      item_index: event?.itemIndex ?? null,
      spawn_key: event?.spawnKey ?? null,
    });
  });

  pi.on("agent_end", (event) => {
    forwardHook(env, "Stop", {
      will_continue: Boolean(event?.willContinue),
      awaiting_async_work: Boolean(event?.awaitingAsyncWork),
    });
  });

  pi.on("session_shutdown", () => {
    forwardHook(env, "SessionEnd", {});
  });
}
