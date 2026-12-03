import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import {
  ArrowLeft,
  Bot,
  Check,
  Clock,
  Copy,
  ExternalLink,
  Eye,
  EyeOff,
  Folder,
  History,
  ListTree,
  Lock,
  Pin,
  PinOff,
  Search,
  Server,
  Terminal,
  Trash2,
  User,
  WifiOff,
} from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { AnsiText } from '@/components/cells/vendor/nteract/outputs/ansi-output'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
// 234-TEMP(wire): swap for `@/rpc/bindings/*` once bindings regenerate.
import type {
  ReadStream,
  TerminalCommand,
  TerminalEvent,
  TerminalKind,
  TerminalRecord,
  TerminalRecordId,
} from '@/lib/terminal-history-types'
import { cn } from '@/lib/utils'
import type { MethodMap } from '@/rpc/bindings/client'
import { useQuerySupport } from '@/rpc/capabilities'

export type ViewerTab = 'transcript' | 'commands' | 'timeline'

const DEFAULT_PAGE_LIMIT = 32 * 1024
const EVENTS_PAGE_LIMIT = 200

// 234-TEMP(wire): `'terminal_history_get'` lands in `MethodMap` after wire binding regeneration.
const HISTORY_GET_METHODS = ['terminal_history_get' as keyof MethodMap] as const

const KIND_LABEL: Record<TerminalKind, string> = {
  agent_pty: 'Agent PTY',
  owner_pty: 'Owner terminal',
  shell_job: 'Shell job',
}

export function parseTerminalHash(rawHash: string): { tab?: ViewerTab; commandSeq?: number; line?: number } {
  const hash = rawHash.startsWith('#') ? rawHash.slice(1) : rawHash
  const cmdMatch = /^cmd-([1-9]\d*)$/.exec(hash)
  if (cmdMatch) {
    return { tab: 'commands', commandSeq: Number(cmdMatch[1]) }
  }
  const lineMatch = /^L([1-9]\d*)$/.exec(hash)
  if (lineMatch) {
    return { tab: 'transcript', line: Number(lineMatch[1]) }
  }
  return {}
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MiB`
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GiB`
}

function formatDuration(startedMs: number, endedMs: number | null, nowMs: number): string {
  const end = endedMs ?? nowMs
  const secs = Math.max(0, Math.floor((end - startedMs) / 1000))
  if (secs < 60) return `${secs}s`
  const mins = Math.floor(secs / 60)
  const remSecs = secs % 60
  if (mins < 60) return `${mins}m ${remSecs}s`
  const hours = Math.floor(mins / 60)
  const remMins = mins % 60
  return `${hours}h ${remMins}m`
}

function formatClock(ms: number): string {
  return new Date(ms).toLocaleTimeString()
}

function formatKey(key: unknown): string {
  if (typeof key === 'string') return key
  if (key && typeof key === 'object') {
    if ('ctrl' in key && typeof (key as { ctrl?: unknown }).ctrl === 'string') {
      return `Ctrl+${(key as { ctrl: string }).ctrl}`
    }
    if ('alt' in key && typeof (key as { alt?: unknown }).alt === 'string') {
      return `Alt+${(key as { alt: string }).alt}`
    }
    if ('f' in key && typeof (key as { f?: unknown }).f === 'number') {
      return `F${(key as { f: number }).f}`
    }
    return JSON.stringify(key)
  }
  return String(key)
}

function stateBadgeClass(record: TerminalRecord): string {
  if (record.state === 'running') return 'border-project-lapis text-project-lapis'
  if (record.state === 'lost') return 'border-border-default text-fg-tertiary'
  if (record.exit === 'exited 0' || record.exit_code === 0) return 'border-success/40 bg-success-bg text-success'
  return 'border-danger/40 bg-danger-bg text-danger'
}

function stateBadgeLabel(record: TerminalRecord): string {
  if (record.state === 'running') return 'running'
  if (record.state === 'lost') return 'lost'
  return record.exit ?? record.state
}

async function copyText(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text)
    toast(label)
  } catch (e) {
    toast.error(String(e))
  }
}

export interface TerminalHistoryViewerProps {
  id: TerminalRecordId
  /** Optional initial URL hash (`#cmd-3` or `#L42`); falls back to `window.location.hash`. */
  initialHash?: string
}

/**
 * `/terminals/$id`: durable terminal history viewer (design 234 §3.5).
 * Displays metadata, pin/delete controls, privacy visibility chips, remote-offline degradation banner,
 * and Transcript / Commands / Timeline tabs.
 */
export function TerminalHistoryViewer({ id, initialHash }: TerminalHistoryViewerProps) {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const supported = useQuerySupport(HISTORY_GET_METHODS)

  const resolvedHash = initialHash ?? (typeof window !== 'undefined' ? window.location.hash : '')
  const initialTarget = useMemo(() => parseTerminalHash(resolvedHash), [resolvedHash])

  const [tab, setTab] = useState<ViewerTab>(initialTarget.tab ?? 'transcript')
  const [stream, setStream] = useState<ReadStream>('plain')
  const [offset, setOffset] = useState<number | null>(null)
  const [commandFilter, setCommandFilter] = useState<number | null>(null)
  const [grepInput, setGrepInput] = useState('')
  const [grepApplied, setGrepApplied] = useState('')
  const [highlightLine, setHighlightLine] = useState<number | null>(initialTarget.line ?? null)
  const [highlightCmd, setHighlightCmd] = useState<number | null>(initialTarget.commandSeq ?? null)
  const [copiedLink, setCopiedLink] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const lineRefs = useRef<Map<number, HTMLDivElement>>(new Map())
  const cmdRefs = useRef<Map<number, HTMLElement>>(new Map())

  useEffect(() => {
    const parsed = parseTerminalHash(resolvedHash)
    if (parsed.tab) setTab(parsed.tab)
    if (parsed.line !== undefined) setHighlightLine(parsed.line)
    if (parsed.commandSeq !== undefined) setHighlightCmd(parsed.commandSeq)
  }, [resolvedHash])

  const recordQ = useQuery({
    enabled: supported && Boolean(id),
    queryKey: queryKeys.terminalHistoryRecord(id),
    queryFn: () => api.terminal_history_get(id),
  })

  const readReq = useMemo(
    () => ({
      stream,
      offset,
      limit: DEFAULT_PAGE_LIMIT,
      command_seq: commandFilter,
      grep: grepApplied || null,
    }),
    [stream, offset, commandFilter, grepApplied],
  )

  const readQ = useQuery({
    enabled: supported && Boolean(id),
    queryKey: queryKeys.terminalHistoryRead(id, readReq),
    queryFn: () => api.terminal_history_read({ id, ...readReq }),
  })

  const commandsQ = useQuery({
    enabled: supported && Boolean(id),
    queryKey: queryKeys.terminalHistoryCommands(id),
    queryFn: () => api.terminal_history_commands(id),
  })

  const eventsQ = useQuery({
    enabled: supported && Boolean(id),
    queryKey: queryKeys.terminalHistoryEvents(id),
    queryFn: () => api.terminal_history_events(id, null, EVENTS_PAGE_LIMIT, false),
  })

  const record = recordQ.data

  useEffect(() => {
    if (record?.state !== 'running') return
    const timer = setInterval(() => setNowMs(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [record?.state])

  useEffect(() => {
    if (tab === 'transcript' && highlightLine != null) {
      const el = lineRefs.current.get(highlightLine)
      el?.scrollIntoView?.({ block: 'center' })
    }
  }, [tab, highlightLine, readQ.data?.text])

  useEffect(() => {
    if (tab === 'commands' && highlightCmd != null) {
      const el = cmdRefs.current.get(highlightCmd)
      el?.scrollIntoView?.({ block: 'center' })
    }
  }, [tab, highlightCmd, commandsQ.data])

  const pinMutation = useMutation({
    mutationFn: (pinned: boolean) => api.terminal_history_pin(id, pinned),
    onSuccess: (updated) => {
      qc.setQueryData(queryKeys.terminalHistoryRecord(id), updated)
      void qc.invalidateQueries({ queryKey: ['terminal-history', 'list'] })
    },
    onError: (e: unknown) => toast.error(e instanceof Error ? e.message : String(e)),
  })

  const deleteMutation = useMutation({
    mutationFn: () => api.terminal_history_delete(id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: queryKeys.terminalHistory })
      void navigate({ to: '/library' })
    },
    onError: (e: unknown) => toast.error(e instanceof Error ? e.message : String(e)),
  })

  const jumpToLive = () => {
    if (!record || record.state !== 'running') return
    if (record.kind === 'owner_pty' && record.job_id) {
      void navigate({
        to: '/terminal/$engine/$shell',
        params: { engine: record.engine || 'self', shell: record.job_id },
      })
      return
    }
    if (record.session_id && record.job_id) {
      void navigate({
        to: '/pty/$session/$job',
        params: { session: record.session_id, job: record.job_id },
      })
    }
  }

  const canJumpLive =
    record?.state === 'running' &&
    Boolean(
      (record.kind === 'owner_pty' && record.job_id) ||
        (record.kind === 'agent_pty' && record.session_id && record.job_id),
    )

  const remoteOffline = Boolean(readQ.data?.partial_remote_offline || eventsQ.data?.partial_remote_offline)
  const offlineNotice =
    readQ.data?.notice ||
    `Owning engine "${record?.engine || 'remote'}" is offline — showing replicated summary.`

  const commands = commandsQ.data ?? []
  const events = eventsQ.data?.events ?? []
  const hasCommandMarkers = Boolean(record?.has_shell_integration) && commands.length > 0

  const plainLines = useMemo(() => {
    const text = readQ.data?.text ?? ''
    if (!text) return []
    return text.split('\n')
  }, [readQ.data?.text])

  if (!supported) {
    return (
      <div role="status" className="m-auto p-6 text-sm text-fg-tertiary">
        Terminal history is unavailable on this engine.
      </div>
    )
  }

  if (recordQ.isPending) {
    return (
      <div role="status" className="m-auto p-6 text-sm text-fg-tertiary">
        Loading terminal history…
      </div>
    )
  }

  if (recordQ.error || !record) {
    return (
      <div role="alert" className="m-auto max-w-md space-y-3 p-6 text-sm">
        <p className="font-medium text-danger">
          {recordQ.error instanceof Error ? recordQ.error.message : 'Terminal record not found.'}
        </p>
        <Button variant="outline" size="sm" onClick={() => void navigate({ to: '/library' })}>
          <ArrowLeft className="size-3.5" />
          Back to Library
        </Button>
      </div>
    )
  }

  const title = record.name || record.command
  const cwd = record.last_cwd || record.cwd
  const deepLink = `theuth://terminals/${record.id}`

  return (
    <div className="flex h-full min-h-0 flex-1 flex-col bg-background">
      {/* Header */}
      <header className="shrink-0 space-y-3 border-b border-border-subtle px-4 py-3">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0 flex-1 space-y-1">
            <div className="flex items-center gap-2">
              <Terminal className="size-4 shrink-0 text-fg-tertiary" aria-hidden />
              <h1 className="truncate font-mono text-sm font-semibold text-fg-primary">{title}</h1>
              <span
                className={cn(
                  'inline-flex shrink-0 items-center rounded-full border px-2 py-0.5 font-mono text-[11px]',
                  stateBadgeClass(record),
                )}
              >
                {record.state === 'running' && (
                  <span className="mr-1.5 size-1.5 animate-pulse rounded-full bg-project-lapis" />
                )}
                {stateBadgeLabel(record)}
              </span>
              <span className="rounded-full border border-border-subtle px-2 py-0.5 text-[11px] text-fg-secondary">
                {KIND_LABEL[record.kind]}
              </span>
            </div>
            {record.name && record.command !== record.name && (
              <p className="truncate font-mono text-xs text-fg-secondary">{record.command}</p>
            )}
          </div>

          <div className="flex shrink-0 flex-wrap items-center gap-1.5">
            {canJumpLive && (
              <Button size="sm" variant="outline" onClick={jumpToLive}>
                <ExternalLink className="size-3.5" />
                Jump to live terminal
              </Button>
            )}
            <Button
              size="sm"
              variant={record.pinned ? 'default' : 'outline'}
              aria-pressed={record.pinned}
              aria-label={record.pinned ? 'Unpin terminal' : 'Pin terminal'}
              disabled={pinMutation.isPending}
              onClick={() => pinMutation.mutate(!record.pinned)}
            >
              {record.pinned ? <PinOff className="size-3.5" /> : <Pin className="size-3.5" />}
              {record.pinned ? 'Pinned' : 'Pin'}
            </Button>
            <Button
              size="sm"
              variant="outline"
              aria-label="Copy deep link"
              onClick={() => {
                void copyText(deepLink, 'Copied terminal link')
                setCopiedLink(true)
                setTimeout(() => setCopiedLink(false), 1500)
              }}
            >
              {copiedLink ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
              Copy link
            </Button>
            <Button
              size="sm"
              variant="outline"
              aria-label="Delete terminal history"
              className="text-danger hover:text-danger"
              disabled={deleteMutation.isPending}
              onClick={() => deleteMutation.mutate()}
            >
              <Trash2 className="size-3.5" />
              Delete
            </Button>
          </div>
        </div>

        {/* Metadata bar */}
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-fg-tertiary">
          {cwd && (
            <span className="inline-flex items-center gap-1 font-mono">
              <Folder className="size-3" aria-hidden />
              {cwd}
            </span>
          )}
          <span className="inline-flex items-center gap-1">
            <Server className="size-3" aria-hidden />
            {record.engine || 'local'}
          </span>
          <span className="inline-flex items-center gap-1 tabular-nums">
            <Clock className="size-3" aria-hidden />
            {formatDuration(record.started_ms, record.ended_ms, nowMs)}
          </span>
          <span className="tabular-nums">
            {formatBytes(record.disk_bytes)}
            {record.raw_compressed && ' · zstd'}
          </span>
          {record.raw_truncated_bytes > 0 && (
            <span className="text-project-ochre">
              Middle truncated ({formatBytes(record.raw_truncated_bytes)} dropped)
            </span>
          )}
          {record.agent_visible ? (
            <span
              data-visibility-chip="agent"
              className="inline-flex items-center gap-1 rounded-full border border-border-subtle bg-layer-2 px-2 py-0.5 text-[11px] text-fg-secondary"
            >
              <Eye className="size-3" aria-hidden />
              Visible to {record.visible_sessions.length}{' '}
              {record.visible_sessions.length === 1 ? 'session' : 'sessions'}
            </span>
          ) : (
            <span
              data-visibility-chip="owner"
              className="inline-flex items-center gap-1 rounded-full border border-border-subtle px-2 py-0.5 text-[11px] text-fg-tertiary"
            >
              <EyeOff className="size-3" aria-hidden />
              Owner only
            </span>
          )}
        </div>
      </header>

      {/* Remote-offline banner */}
      {remoteOffline && (
        <div
          role="status"
          data-remote-offline=""
          className="flex shrink-0 items-center gap-2 border-b border-project-ochre/30 bg-project-ochre/10 px-4 py-2 text-xs text-fg-primary"
        >
          <WifiOff className="size-3.5 shrink-0 text-project-ochre" aria-hidden />
          <span>{offlineNotice}</span>
        </div>
      )}

      {/* Tabs bar */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-4 py-2">
        <div role="tablist" aria-label="Terminal history views" className="inline-flex items-center gap-1 rounded-lg bg-muted p-0.5">
          <button
            type="button"
            role="tab"
            id="tab-transcript"
            aria-selected={tab === 'transcript'}
            aria-controls="panel-transcript"
            className={cn(
              'inline-flex items-center gap-1.5 rounded-md px-3 py-1 text-xs font-medium transition-colors',
              tab === 'transcript' ? 'bg-background text-foreground shadow-xs' : 'text-fg-secondary hover:text-foreground',
            )}
            onClick={() => setTab('transcript')}
          >
            <Terminal className="size-3.5" aria-hidden />
            Transcript
          </button>
          <button
            type="button"
            role="tab"
            id="tab-commands"
            aria-selected={tab === 'commands'}
            aria-controls="panel-commands"
            className={cn(
              'inline-flex items-center gap-1.5 rounded-md px-3 py-1 text-xs font-medium transition-colors',
              tab === 'commands' ? 'bg-background text-foreground shadow-xs' : 'text-fg-secondary hover:text-foreground',
            )}
            onClick={() => setTab('commands')}
          >
            <ListTree className="size-3.5" aria-hidden />
            Commands
            {commands.length > 0 && <span className="font-mono text-[10px] opacity-70">{commands.length}</span>}
          </button>
          <button
            type="button"
            role="tab"
            id="tab-timeline"
            aria-selected={tab === 'timeline'}
            aria-controls="panel-timeline"
            className={cn(
              'inline-flex items-center gap-1.5 rounded-md px-3 py-1 text-xs font-medium transition-colors',
              tab === 'timeline' ? 'bg-background text-foreground shadow-xs' : 'text-fg-secondary hover:text-foreground',
            )}
            onClick={() => setTab('timeline')}
          >
            <History className="size-3.5" aria-hidden />
            Timeline
            {events.length > 0 && <span className="font-mono text-[10px] opacity-70">{events.length}</span>}
          </button>
        </div>

        {tab === 'transcript' && (
          <div className="flex flex-wrap items-center gap-2">
            {commandFilter != null && (
              <span className="inline-flex items-center gap-1.5 rounded-full border border-border-default bg-layer-2 px-2.5 py-0.5 font-mono text-xs">
                cmd #{commandFilter}
                <button
                  type="button"
                  aria-label="Clear command filter"
                  className="text-fg-tertiary hover:text-fg-primary"
                  onClick={() => {
                    setCommandFilter(null)
                    setOffset(null)
                  }}
                >
                  ×
                </button>
              </span>
            )}
            <form
              className="flex items-center gap-1"
              onSubmit={(e) => {
                e.preventDefault()
                setGrepApplied(grepInput.trim())
                setOffset(null)
              }}
            >
              <div className="relative">
                <Search className="pointer-events-none absolute top-1/2 left-2 size-3.5 -translate-y-1/2 text-fg-tertiary" />
                <Input
                  value={grepInput}
                  onChange={(e) => setGrepInput(e.target.value)}
                  placeholder="Filter lines or /regex/…"
                  aria-label="Filter transcript"
                  className="h-7 w-48 pl-7 text-xs"
                />
              </div>
              {grepApplied && (
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  onClick={() => {
                    setGrepInput('')
                    setGrepApplied('')
                    setOffset(null)
                  }}
                >
                  Clear
                </Button>
              )}
            </form>
            <div className="inline-flex rounded-md border border-border-subtle p-0.5 text-xs">
              <button
                type="button"
                aria-pressed={stream === 'plain'}
                className={cn(
                  'rounded-xs px-2 py-0.5',
                  stream === 'plain' ? 'bg-accent text-foreground' : 'text-fg-secondary',
                )}
                onClick={() => {
                  setStream('plain')
                  setOffset(null)
                }}
              >
                Plain
              </button>
              <button
                type="button"
                aria-pressed={stream === 'raw'}
                className={cn(
                  'rounded-xs px-2 py-0.5',
                  stream === 'raw' ? 'bg-accent text-foreground' : 'text-fg-secondary',
                )}
                onClick={() => {
                  setStream('raw')
                  setOffset(null)
                }}
              >
                ANSI
              </button>
            </div>
            <Button
              size="xs"
              variant="outline"
              onClick={() => void copyText(readQ.data?.text ?? '', 'Copied transcript')}
            >
              <Copy className="size-3" />
              Copy
            </Button>
          </div>
        )}
      </div>

      {/* Tab panels */}
      <div className="min-h-0 flex-1 overflow-auto">
        {tab === 'transcript' && (
          <div id="panel-transcript" role="tabpanel" aria-labelledby="tab-transcript" className="flex h-full flex-col">
            {readQ.isPending ? (
              <p className="p-4 text-xs text-fg-tertiary">Loading transcript…</p>
            ) : readQ.error ? (
              <p role="alert" className="p-4 text-xs text-danger">
                {readQ.error instanceof Error ? readQ.error.message : String(readQ.error)}
              </p>
            ) : (
              <>
                {readQ.data && readQ.data.start > 0 && (
                  <button
                    type="button"
                    className="w-full border-b border-dashed border-border-subtle py-1.5 text-xs text-project-lapis hover:bg-layer-2"
                    onClick={() => setOffset(Math.max(0, readQ.data.start - DEFAULT_PAGE_LIMIT))}
                  >
                    Load earlier output ({formatBytes(readQ.data.start)} before current slice)
                  </button>
                )}
                {stream === 'raw' ? (
                  <pre className="m-0 flex-1 overflow-auto bg-layer-2 p-4 font-mono text-xs leading-5 whitespace-pre-wrap">
                    <AnsiText>{readQ.data?.text || '(empty transcript)'}</AnsiText>
                  </pre>
                ) : plainLines.length === 0 ? (
                  <p className="p-4 font-mono text-xs text-fg-tertiary">(empty transcript)</p>
                ) : (
                  <div className="flex-1 bg-layer-2 py-2 font-mono text-xs leading-5">
                    {plainLines.map((lineText, idx) => {
                      const lineNum = idx + 1
                      const highlighted = highlightLine === lineNum
                      return (
                        <div
                          key={lineNum}
                          ref={(el) => {
                            if (el) lineRefs.current.set(lineNum, el)
                            else lineRefs.current.delete(lineNum)
                          }}
                          data-line={lineNum}
                          data-highlighted={highlighted || undefined}
                          className={cn(
                            'flex px-3 whitespace-pre-wrap',
                            highlighted && 'bg-accent/70 ring-1 ring-inset ring-fg-accent/40',
                          )}
                        >
                          <span className="mr-3 w-10 shrink-0 select-none text-right text-fg-tertiary tabular-nums">
                            {lineNum}
                          </span>
                          <span className="min-w-0 flex-1 wrap-anywhere">{lineText || ' '}</span>
                        </div>
                      )
                    })}
                  </div>
                )}
                {readQ.data && !readQ.data.eof && (
                  <button
                    type="button"
                    className="w-full border-t border-dashed border-border-subtle py-1.5 text-xs text-project-lapis hover:bg-layer-2"
                    onClick={() => setOffset(readQ.data.end)}
                  >
                    Load next output ({formatBytes(Math.max(0, readQ.data.total_bytes - readQ.data.end))} remaining)
                  </button>
                )}
              </>
            )}
          </div>
        )}

        {tab === 'commands' && (
          <div id="panel-commands" role="tabpanel" aria-labelledby="tab-commands" className="space-y-3 p-4">
            {commandsQ.isPending ? (
              <p className="text-xs text-fg-tertiary">Loading commands…</p>
            ) : commandsQ.error ? (
              <p role="alert" className="text-xs text-danger">
                {commandsQ.error instanceof Error ? commandsQ.error.message : String(commandsQ.error)}
              </p>
            ) : !hasCommandMarkers ? (
              <div
                data-unmarked-fallback=""
                className="rounded-xl border border-dashed border-border-default bg-layer-1 p-5 text-sm"
              >
                <p className="font-medium text-fg-primary">No command markers recorded</p>
                <p className="mt-1 text-xs text-fg-secondary">
                  This terminal did not emit OSC 133 shell integration markers, so per-command segmentation is
                  unavailable. You can still inspect every input and output event in the Timeline tab.
                </p>
                <Button size="sm" variant="outline" className="mt-3" onClick={() => setTab('timeline')}>
                  <History className="size-3.5" />
                  View input timeline
                </Button>
              </div>
            ) : (
              commands.map((cmd) => (
                <CommandCard
                  key={cmd.id}
                  cmd={cmd}
                  highlighted={highlightCmd === cmd.seq}
                  nowMs={nowMs}
                  registerRef={(el) => {
                    if (el) cmdRefs.current.set(cmd.seq, el)
                    else cmdRefs.current.delete(cmd.seq)
                  }}
                  onOpenTranscript={() => {
                    setCommandFilter(cmd.seq)
                    setOffset(null)
                    setTab('transcript')
                  }}
                />
              ))
            )}
          </div>
        )}

        {tab === 'timeline' && (
          <div id="panel-timeline" role="tabpanel" aria-labelledby="tab-timeline" className="space-y-2 p-4">
            {eventsQ.isPending ? (
              <p className="text-xs text-fg-tertiary">Loading timeline…</p>
            ) : eventsQ.error ? (
              <p role="alert" className="text-xs text-danger">
                {eventsQ.error instanceof Error ? eventsQ.error.message : String(eventsQ.error)}
              </p>
            ) : events.length === 0 ? (
              <p className="text-xs text-fg-tertiary">No timeline events recorded for this terminal.</p>
            ) : (
              events.map((ev, index) => <TimelineEventRow key={`${ev.type}-${ev.at_ms}-${index}`} event={ev} />)
            )}
          </div>
        )}
      </div>
    </div>
  )
}

function CommandCard({
  cmd,
  highlighted,
  nowMs,
  registerRef,
  onOpenTranscript,
}: {
  cmd: TerminalCommand
  highlighted: boolean
  nowMs: number
  registerRef: (el: HTMLElement | null) => void
  onOpenTranscript: () => void
}) {
  const exitTone =
    cmd.exit_code === null
      ? 'border-border-subtle text-fg-tertiary'
      : cmd.exit_code === 0
        ? 'border-success/40 bg-success-bg text-success'
        : 'border-danger/40 bg-danger-bg text-danger'

  return (
    <article
      ref={registerRef}
      data-command-seq={cmd.seq}
      data-highlighted={highlighted || undefined}
      className={cn(
        'rounded-xl border border-border-subtle bg-layer-1 p-3',
        highlighted && 'ring-2 ring-fg-accent/50',
      )}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <span className="font-mono text-xs text-fg-tertiary">#{cmd.seq}</span>
          <code className="truncate font-mono text-xs font-medium text-fg-primary">
            {cmd.command_text ?? '(command text unavailable)'}
          </code>
        </div>
        <div className="flex shrink-0 items-center gap-2 text-[11px]">
          <span className={cn('rounded-full border px-2 py-0.5 font-mono', exitTone)}>
            {cmd.exit_code === null ? 'interrupted' : `exit ${cmd.exit_code}`}
          </span>
          <span className="text-fg-tertiary tabular-nums">
            {formatDuration(cmd.started_ms, cmd.ended_ms, nowMs)}
          </span>
          <Button size="xs" variant="outline" onClick={onOpenTranscript}>
            View output
          </Button>
        </div>
      </div>
      {cmd.cwd && <p className="mt-1 font-mono text-[11px] text-fg-tertiary">{cmd.cwd}</p>}
      {cmd.output_preview && (
        <pre className="mt-2 max-h-40 overflow-auto rounded-lg bg-layer-2 px-2.5 py-1.5 font-mono text-xs leading-5 whitespace-pre-wrap text-fg-secondary">
          {cmd.output_preview}
        </pre>
      )}
    </article>
  )
}

function TimelineEventRow({ event }: { event: TerminalEvent }) {
  return (
    <div
      data-event-type={event.type}
      className="flex flex-wrap items-start gap-2 rounded-lg border border-border-subtle bg-layer-1 px-3 py-2 text-xs"
    >
      <span className="shrink-0 font-mono text-[11px] text-fg-tertiary tabular-nums">
        {formatClock(event.at_ms)}
      </span>
      {event.type === 'input' && (
        <>
          <span
            data-actor={event.actor.kind}
            className={cn(
              'inline-flex shrink-0 items-center gap-1 rounded-full border px-2 py-0.5 text-[11px]',
              event.actor.kind === 'owner'
                ? 'border-border-default bg-layer-2 text-fg-primary'
                : 'border-project-lapis/40 bg-project-lapis/10 text-project-lapis',
            )}
          >
            {event.actor.kind === 'owner' ? (
              <>
                <User className="size-3" aria-hidden />
                Owner
              </>
            ) : (
              <>
                <Bot className="size-3" aria-hidden />
                Agent {event.actor.id.slice(0, 8)}
              </>
            )}
          </span>
          {event.suppressed_echo_off ? (
            <span
              data-echo-off-pill=""
              className="inline-flex items-center gap-1 rounded-full border border-project-ochre/40 bg-project-ochre/10 px-2 py-0.5 text-[11px] font-medium text-project-ochre"
            >
              <Lock className="size-3" aria-hidden />
              Input redacted (echo off)
            </span>
          ) : (
            <div className="min-w-0 flex-1 space-y-1">
              {event.text && (
                <code className="block rounded bg-layer-2 px-2 py-0.5 font-mono text-xs whitespace-pre-wrap text-fg-primary">
                  {event.text}
                </code>
              )}
              {event.keys && event.keys.length > 0 && (
                <div className="flex flex-wrap gap-1">
                  {event.keys.map((k, i) => (
                    <kbd
                      key={i}
                      className="rounded border border-border-subtle bg-layer-2 px-1.5 py-0.5 font-mono text-[10px] text-fg-secondary"
                    >
                      {formatKey(k)}
                    </kbd>
                  ))}
                </div>
              )}
            </div>
          )}
        </>
      )}
      {event.type === 'cwd' && (
        <span className="inline-flex items-center gap-1 font-mono text-fg-secondary">
          <Folder className="size-3" aria-hidden />
          cwd → {event.cwd}
        </span>
      )}
      {event.type === 'resize' && (
        <span className="font-mono text-fg-secondary">
          resize {event.cols}×{event.rows}
        </span>
      )}
      {event.type === 'mark' && (
        <span className="font-mono text-fg-secondary">
          OSC 133 {event.kind}
          {event.exit_code != null ? ` (exit ${event.exit_code})` : ''}
        </span>
      )}
      {event.type === 'exit' && (
        <span className="font-mono font-medium text-fg-primary">exit: {event.exit}</span>
      )}
    </div>
  )
}
