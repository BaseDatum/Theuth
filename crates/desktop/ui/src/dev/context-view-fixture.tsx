import '@/styles.css'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Layers, ScrollText } from 'lucide-react'
import { createRoot } from 'react-dom/client'
import {
  CONTEXT_VIEW_NOTE,
  ContextViewBody,
  type ContextViewData,
  PROMPT_VIEW_NOTE,
  PromptViewBody,
} from '@/components/context-view'

const params = new URLSearchParams(window.location.search)
const view = params.get('view') === 'prompt' ? 'prompt' : 'context'
const light = params.has('light')

document.documentElement.classList.toggle('dark', !light)

const LONG_RUNTIME = [
  '## Runtime',
  'Call runtime tools inside python: `res = await read_file(path="...")`.',
  '',
  '### files',
  'def read_file(path: str, offset: int | None = None, limit: int | None = None) -> str: ...',
  'def write_file(path: str, content: str) -> str: ...',
  'def edit_file(path: str, old: str, new: str) -> str: ...',
  'def list_dir(path: str) -> list[dict]: ...',
  '',
  '### knowledge',
  'def knowledge_search(query: str, limit: int = 10) -> list[dict]: ...',
  'def knowledge_get(id: str) -> str: ...',
  'def knowledge_put(id: str, body: str) -> dict: ...',
  '',
  '### tasks',
  'def task_list(project: str | None = None) -> list[dict]: ...',
  'def task_update(id: str, status: str) -> dict: ...',
].join('\n')

const DEMO_DATA: ContextViewData = {
  session: '01a25031-01e8-702e-9e32-aab18ee415ca',
  model: 'anthropic/claude-opus-5-5',
  memory_mode: 'log',
  transport: 'anthropic',
  window_tokens: 200_000,
  estimated_tokens: 94_280,
  total_bytes: 250_236,
  cached_tokens: 89_840,
  fresh_tokens: 4_440,
  bytes_per_token: 2.7,
  last_input_tokens: 93_950,
  last_cache_read_tokens: 89_840,
  cache_warm: true,
  live: true,
  raw_system_prompt: [
    'You are theuth, a meta-harness on the user\'s machine: an orchestrator that gets work done by delegating it to subagents and to other AI harnesses, then checking and reporting the result.\nMachine: workstation (macOS, aarch64)\nWorking directory: /workspace/theuth',
    'Prefer theme tokens over raw colours. Verify builds and tests before handing back.',
    '## Skills\n- git-workflow: safe branch and worktree practices\n- release-gate: pre-merge verification checklist\n- ui-design: mineral palette and responsive layout rules',
    '## Visual output\nShow first, then tell: prefer interactive cards, diagrams, and crisp tables over walls of prose.',
    '## Guidance\nDelegate multi-file work to focused subagents. Reconcile todos before reporting done.',
    LONG_RUNTIME,
    'Log memory: older turns have left this context window verbatim into the raw event log. Use log_search and log_read to inspect trimmed ranges.',
  ].join('\n\n'),
  blocks: [
    {
      id: 'sys:core.header',
      kind: 'system_section',
      label: 'Persona & environment',
      subtitle: 'core.header',
      section_id: 'core.header',
      tokens: 240,
      bytes: 648,
      window_share: 240 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content:
        "You are theuth, a meta-harness on the user's machine: an orchestrator that gets work done by delegating it to subagents and to other AI harnesses, then checking and reporting the result.\nMachine: workstation (macOS, aarch64)\nWorking directory: /workspace/theuth",
      raw: "You are theuth, a meta-harness on the user's machine: an orchestrator that gets work done by delegating it to subagents and to other AI harnesses, then checking and reporting the result.\nMachine: workstation (macOS, aarch64)\nWorking directory: /workspace/theuth",
      raw_is_json: false,
    },
    {
      id: 'sys:core.standing',
      kind: 'system_section',
      label: 'Standing instructions (prompt.md)',
      subtitle: 'core.standing',
      section_id: 'core.standing',
      tokens: 180,
      bytes: 486,
      window_share: 180 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content: 'Prefer theme tokens over raw colours. Verify builds and tests before handing back.',
      raw: 'Prefer theme tokens over raw colours. Verify builds and tests before handing back.',
      raw_is_json: false,
    },
    {
      id: 'sys:skills.index',
      kind: 'system_section',
      label: 'Skills index',
      subtitle: 'skills.index',
      section_id: 'skills.index',
      tokens: 6_240,
      bytes: 16_848,
      window_share: 6_240 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content:
        '## Skills\n- git-workflow: safe branch and worktree practices\n- release-gate: pre-merge verification checklist\n- ui-design: mineral palette and responsive layout rules',
      raw: '## Skills\n- git-workflow: safe branch and worktree practices\n- release-gate: pre-merge verification checklist\n- ui-design: mineral palette and responsive layout rules',
      raw_is_json: false,
    },
    {
      id: 'sys:plugin.surface',
      kind: 'system_section',
      label: 'Visual output',
      subtitle: 'plugin.surface',
      section_id: 'plugin.surface',
      tokens: 5_720,
      bytes: 15_444,
      window_share: 5_720 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content:
        '## Visual output\nShow first, then tell: prefer interactive cards, diagrams, and crisp tables over walls of prose.',
      raw: '## Visual output\nShow first, then tell: prefer interactive cards, diagrams, and crisp tables over walls of prose.',
      raw_is_json: false,
    },
    {
      id: 'sys:core.guidance',
      kind: 'system_section',
      label: 'Guidance',
      subtitle: 'core.guidance',
      section_id: 'core.guidance',
      tokens: 2_620,
      bytes: 7_074,
      window_share: 2_620 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content:
        '## Guidance\nDelegate multi-file work to focused subagents. Reconcile todos before reporting done.',
      raw: '## Guidance\nDelegate multi-file work to focused subagents. Reconcile todos before reporting done.',
      raw_is_json: false,
    },
    {
      id: 'sys:core.runtime',
      kind: 'system_section',
      label: 'Runtime tools index',
      subtitle: 'core.runtime',
      section_id: 'core.runtime',
      tokens: 25_340,
      bytes: 68_418,
      window_share: 25_340 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content: LONG_RUNTIME,
      raw: LONG_RUNTIME,
      raw_is_json: false,
    },
    {
      id: 'sys:core.log',
      kind: 'system_section',
      label: 'Log memory',
      subtitle: 'core.log',
      section_id: 'core.log',
      tokens: 340,
      bytes: 918,
      window_share: 340 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content:
        'Log memory: older turns have left this context window verbatim into the raw event log. Use log_search and log_read to inspect trimmed ranges.',
      raw: 'Log memory: older turns have left this context window verbatim into the raw event log. Use log_search and log_read to inspect trimmed ranges.',
      raw_is_json: false,
    },
    {
      id: 'tools:cat:output',
      kind: 'tools',
      label: 'Tools · Display & output',
      subtitle: '15 tools · cat:output',
      group: 'cat:output',
      tokens: 18_400,
      bytes: 49_680,
      window_share: 18_400 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content:
        '• show(kind, title, content) — Present a rich visual card to the user\n• show_file(path, line) — Open a syntax-highlighted file tile\n• show_diff(spec) — Present a structured diff review',
      raw: JSON.stringify(
        [
          { name: 'show', description: 'Present a rich visual card to the user' },
          { name: 'show_file', description: 'Open a syntax-highlighted file tile' },
          { name: 'show_diff', description: 'Present a structured diff review' },
        ],
        null,
        2,
      ),
      raw_is_json: true,
    },
    {
      id: 'tools:mcp:kubernetes',
      kind: 'tools',
      label: 'Tools · MCP · kubernetes',
      subtitle: '21 tools · mcp:kubernetes',
      group: 'mcp:kubernetes',
      tokens: 4_200,
      bytes: 11_340,
      window_share: 4_200 / 200_000,
      cache: 'cached',
      cache_note: '1h system breakpoint',
      entered_at: '2026-12-16T01:02:00Z',
      content:
        '• k8s_pods(namespace) — List pods and their phase\n• k8s_logs(pod, tail) — Fetch recent container logs\n• k8s_events(namespace) — Inspect cluster warning events',
      raw: JSON.stringify(
        [
          { name: 'k8s_pods', description: 'List pods and their phase' },
          { name: 'k8s_logs', description: 'Fetch recent container logs' },
        ],
        null,
        2,
      ),
      raw_is_json: true,
    },
    {
      id: 'log:1-24:0',
      kind: 'log_marker',
      label: 'Log range · seq 1–24',
      subtitle: '6 turns',
      seq: 1,
      tokens: 1_120,
      bytes: 3_024,
      window_share: 1_120 / 200_000,
      cache: 'cached',
      cache_note: 'marker breakpoint',
      entered_at: '2026-12-16T01:18:00Z',
      content:
        '<log seq="1-24" turns="6" tools="read_file(8),grep(5)" files="frame.rs,SessionMenu.tsx">Audited prompt assembly and theme token palette.</log>',
      raw: '<log seq="1-24" turns="6" tools="read_file(8),grep(5)" files="frame.rs,SessionMenu.tsx">Audited prompt assembly and theme token palette.</log>',
      raw_is_json: false,
    },
    {
      id: 'ledger:1',
      kind: 'ledger',
      label: 'Ledger snapshot',
      subtitle: 'frozen for generation',
      tokens: 1_450,
      bytes: 3_915,
      window_share: 1_450 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:22:00Z',
      content:
        '<ledger>\nConstraints:\n- Kind chips must use theme CSS tokens only (guard-tested)\n- Add Context item next to Show prompt in session three-dots menu\nDecisions:\n- Expose session_context_view RPC returning blocks in exact request order\n</ledger>',
      raw: '<ledger>\nConstraints:\n- Kind chips must use theme CSS tokens only (guard-tested)\n- Add Context item next to Show prompt in session three-dots menu\nDecisions:\n- Expose session_context_view RPC returning blocks in exact request order\n</ledger>',
      raw_is_json: false,
    },
    {
      id: 'msg:25:0',
      kind: 'user',
      label: 'User',
      subtitle: 'seq 25',
      seq: 25,
      tokens: 310,
      bytes: 837,
      window_share: 310 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:38:00Z',
      mark: 'pin',
      mark_reason: 'owner design direction',
      content:
        'For context view I want it to be user friendly, colorized, on theme, like cards for each block with a switch to view it raw. Give the prompt view the same UX treatment.',
      raw: 'For context view I want it to be user friendly, colorized, on theme, like cards for each block with a switch to view it raw. Give the prompt view the same UX treatment.',
      raw_is_json: false,
    },
    {
      id: 'msg:25:1',
      kind: 'knowledge',
      label: 'Knowledge hints',
      subtitle: 'seq 25',
      seq: 25,
      tokens: 680,
      bytes: 1_836,
      window_share: 680 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:38:00Z',
      content:
        '<knowledge>\nConcepts that may be relevant:\n- design/theme-tokens: warm ink on bone light & soot dark mineral tokens\n- design/prompt-weight: fixed per-request prompt and tool overhead measurements\n</knowledge>',
      raw: '<knowledge>\nConcepts that may be relevant:\n- design/theme-tokens: warm ink on bone light & soot dark mineral tokens\n- design/prompt-weight: fixed per-request prompt and tool overhead measurements\n</knowledge>',
      raw_is_json: false,
    },
    {
      id: 'msg:26:tc:0',
      kind: 'tool_call',
      label: 'Tool call · read_file',
      subtitle: 'call_91a · seq 26',
      seq: 26,
      tokens: 180,
      bytes: 486,
      window_share: 180 / 200_000,
      cache: 'cached',
      cache_note: 'cached prefix',
      entered_at: '2026-12-16T01:39:00Z',
      content: '{\n  "path": "crates/desktop/ui/src/components/chat/SessionMenu.tsx"\n}',
      raw: JSON.stringify(
        {
          call_id: 'call_91a',
          name: 'read_file',
          arguments: { path: 'crates/desktop/ui/src/components/chat/SessionMenu.tsx' },
        },
        null,
        2,
      ),
      raw_is_json: true,
    },
    {
      id: 'msg:27:tr:0',
      kind: 'tool_result',
      label: 'Tool result · read_file',
      subtitle: 'call_91a · seq 27',
      seq: 27,
      tokens: 22_820,
      bytes: 61_614,
      window_share: 22_820 / 200_000,
      cache: 'cached',
      cache_note: '5m tail breakpoint',
      entered_at: '2026-12-16T01:39:02Z',
      mark: 'trim',
      mark_reason: 'file already inspected and edited',
      mark_applied: false,
      content:
        '532: <DropdownMenuItem onSelect={() => show(\'prompt\')}>Show prompt</DropdownMenuItem>\n533: <DropdownMenuItem onSelect={() => show(\'context\')}>Context</DropdownMenuItem>\n534: <DropdownMenuItem onSelect={() => show(\'jobs\')}>Jobs</DropdownMenuItem>',
      raw: '532: <DropdownMenuItem onSelect={() => show(\'prompt\')}>Show prompt</DropdownMenuItem>\n533: <DropdownMenuItem onSelect={() => show(\'context\')}>Context</DropdownMenuItem>\n534: <DropdownMenuItem onSelect={() => show(\'jobs\')}>Jobs</DropdownMenuItem>',
      raw_is_json: false,
    },
    {
      id: 'msg:27:img:0',
      kind: 'attachment',
      label: 'Image · layout-sketch.png',
      subtitle: 'image/png · ~1600 flat tok · seq 27',
      seq: 27,
      tokens: 1_600,
      bytes: 0,
      flat_tokens: 1_600,
      window_share: 1_600 / 200_000,
      cache: 'fresh',
      cache_note: 'new since last call',
      entered_at: '2026-12-16T01:41:00Z',
      content: 'layout-sketch.png\nMIME: image/png\nSource: inline base64 (~184 KB)\nToken charge: 1600 flat tokens',
      raw: JSON.stringify(
        {
          type: 'binary',
          name: 'layout-sketch.png',
          content_type: 'image/png',
          source: { kind: 'base64', approx_bytes: 188_416 },
          flat_tokens: 1600,
        },
        null,
        2,
      ),
      raw_is_json: true,
    },
    {
      id: 'msg:28:asst',
      kind: 'assistant',
      label: 'Assistant',
      subtitle: 'seq 28',
      seq: 28,
      tokens: 2_680,
      bytes: 7_236,
      window_share: 2_680 / 200_000,
      cache: 'fresh',
      cache_note: 'new since last call',
      entered_at: '2026-12-16T01:43:00Z',
      content:
        'Added the session_context_view RPC, colour-coded theme-token BlockCards with per-card and global Raw switches, and rebuilt the System Prompt view on the same component.',
      raw: 'Added the session_context_view RPC, colour-coded theme-token BlockCards with per-card and global Raw switches, and rebuilt the System Prompt view on the same component.',
      raw_is_json: false,
    },
    {
      id: 'trailer:session_context',
      kind: 'note',
      label: 'Session context',
      subtitle: 'per-turn trailer',
      tokens: 160,
      bytes: 432,
      window_share: 160 / 200_000,
      cache: 'fresh',
      cache_note: 'uncached trailer',
      content: 'project: theuth · branch: th/context-view',
      raw: '<session_context>\nproject: theuth · branch: th/context-view\n</session_context>',
      raw_is_json: false,
    },
  ],
}

const qc = new QueryClient()

function FixtureApp() {
  const isPrompt = view === 'prompt'
  return (
    <QueryClientProvider client={qc}>
      <div className="flex h-dvh w-full flex-col bg-background text-foreground">
        <header className="flex shrink-0 items-center justify-between gap-2 border-b border-border-subtle bg-layer-1/80 px-4 py-3">
          <div className="flex min-w-0 items-center gap-2">
            {isPrompt ? (
              <ScrollText className="size-4 shrink-0 text-fg-accent" />
            ) : (
              <Layers className="size-4 shrink-0 text-fg-accent" />
            )}
            <div className="min-w-0">
              <h1 className="truncate text-sm font-semibold text-foreground">
                {isPrompt ? 'System prompt' : 'Context'}
              </h1>
              <p className="truncate text-[11px] text-fg-tertiary">
                {isPrompt ? PROMPT_VIEW_NOTE : CONTEXT_VIEW_NOTE}
              </p>
            </div>
          </div>
          <span className="shrink-0 rounded-full border border-border-subtle bg-background px-2 py-0.5 font-mono text-[10px] text-fg-tertiary">
            {light ? 'light' : 'dark'}
          </span>
        </header>
        <main className="flex min-h-0 flex-1 flex-col pt-3">
          {isPrompt ? (
            <PromptViewBody session={DEMO_DATA.session} dataOverride={DEMO_DATA} />
          ) : (
            <ContextViewBody session={DEMO_DATA.session} dataOverride={DEMO_DATA} />
          )}
        </main>
      </div>
    </QueryClientProvider>
  )
}

createRoot(document.getElementById('root')!).render(<FixtureApp />)
;(window as unknown as { __ready?: boolean }).__ready = true
