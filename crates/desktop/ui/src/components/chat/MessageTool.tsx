import { Timer, Wrench } from 'lucide-react'
import { memo, useEffect, useMemo, useState } from 'react'
import { Streamdown } from 'streamdown'
import { ToolSpinner } from './Indicators'
import { codeDetails, describe, resultLine } from '@/lib/describe'
import { invokeVisible } from '@/lib/invoke-record'
import { toolDiff } from '@/lib/editDiff'
import { DiffStats, DiffView } from './DiffView'
import { cn } from '@/lib/utils'
import { type Entry, useSessions } from '@/store/sessions'
import { ArtifactCard, Progress, SourceControl } from './ArtifactCard'
import { WebArchiveCard } from './WebArchiveCard'
import { AnsweredAskCard, askQuestions } from './AskCard'
import { BoardCard, isBoardCreate } from './BoardCard'
import { ScrapeCard } from './ScrapeCard'
import { WebViewCard } from './WebViewCard'
import { ElementFormCard } from './ElementFormCard'
import { PtyViewCard } from './PtyViewCard'
import { WindowViewCard } from './WindowViewCard'
import { NoteViewCard } from './NoteViewCard'
import { WhiteboardViewCard } from './WhiteboardViewCard'
import { FileViewCard } from './FileViewCard'
import { DiffViewCard } from './DiffViewCard'
import { ShowTimeCard, isShowTimeCard } from './ShowTimeCard'
import { ViewOpenedCard } from './ViewOpenedCard'
import { RosterCard, rosterRows } from './RosterCard'
import { Attachments } from './Attachments'
import { fenced, plugins, shikiTheme } from './MessageAssistant'
import { toolKey } from './disclosure'
import { useDisclosure } from '@/lib/tool-runs'
import { TranscriptJob } from './JobCard'
import { DesktopHandoffCard } from './DesktopHandoffCard'
import { SecretShowCard } from './SecretShowCard'
import { SharePublishCard } from '@/components/public-share/SharePublishCard'
import { toolCardFill } from './tool-card'
import { EnvDraftCard } from '@/components/environments/EnvDraftCard'
import { EnvLoginCard } from '@/components/environments/EnvLoginCard'
import { EnvRequestCard } from '@/components/environments/EnvRequestCard'
import { AccessRequestCard } from '@/components/environments/AccessRequestCard'
import { McpAppFrame } from './McpAppFrame'
import { ProfileDraftCard } from '@/components/profiles/ProfileDraftCard'
import { ToolEnvChips, extractToolCallEnvs } from './ToolEnvChips'

type Tool = Extract<Entry, { kind: 'tool' }>


/** Source shown only inside an expanded tool card. */
export function Source({ code, language }: { code: string; language: string }) {
  return (
    <Streamdown
      mode="static"
      plugins={plugins}
      shikiTheme={shikiTheme}
      className="mt-2 text-xs [&_[data-streamdown=code-block]]:my-0 [&_pre]:max-h-96 [&_pre]:overflow-auto"
    >
      {fenced(code, language)}
    </Streamdown>
  )
}

/** `mm:ss` under an hour, `h:mm` from there. */
function countdown(ms: number): string {
  const s = Math.max(0, Math.ceil(ms / 1000))
  const pad = (n: number) => String(n).padStart(2, '0')
  return s >= 3600 ? `${Math.floor(s / 3600)}:${pad(Math.floor((s % 3600) / 60))}` : `${pad(Math.floor(s / 60))}:${pad(s % 60)}`
}

/** `remind_me_in` (14 as-built): the message and a countdown to `fires_at` (parsed from the result line), ticking each
 * second; `fired` at zero, `delivered` once the `<reminder>` card with the same id is in the transcript. */
function ReminderCard({ tool, session }: { tool: Tool; session: string }) {
  const message = typeof tool.args === 'object' && tool.args !== null ? String((tool.args as Record<string, unknown>).message ?? '') : ''
  const output = tool.result?.output ?? ''
  const id = /^(r\d+) set/.exec(output)?.[1]
  const firesAt = useMemo(() => {
    const t = /fires at (\S+)/.exec(output)?.[1]
    const ms = t === undefined ? Number.NaN : new Date(t).getTime()
    return Number.isNaN(ms) ? undefined : ms
  }, [output])
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    if (firesAt === undefined || firesAt <= now) return
    const t = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(t)
  }, [firesAt, now])
  const delivered = useSessions((s) => id !== undefined && !!s.sessions[session]?.entries.some((e) => e.kind === 'peer' && e.from.startsWith(`Reminder ${id} `)))
  const failed = tool.result?.isError
  const state = failed ? undefined : delivered ? 'delivered' : firesAt === undefined ? undefined : firesAt > now ? countdown(firesAt - now) : 'fired'
  return (
    <div className={cn('my-2 min-w-0 rounded-xl border border-border-subtle px-4 py-3 text-sm', toolCardFill)}>
      <div className="flex items-center gap-2 font-medium">
        <Timer className="size-3.5 shrink-0 text-fg-secondary" />
        <span className="wrap-anywhere">Reminder{id ? ` ${id}` : ''}</span>
        {(tool.pending || !tool.result) && <ToolSpinner />}
        {state && <span className={cn('ml-auto shrink-0 font-mono text-xs tabular-nums', state === 'delivered' ? 'text-success' : 'text-fg-tertiary')}>{state}</span>}
      </div>
      {message && <div className="mt-1 wrap-anywhere whitespace-pre-wrap text-fg-secondary">{message}</div>}
      {failed && <div className="mt-1 truncate font-mono text-xs text-danger">✗ {resultLine(output)}</div>}
    </div>
  )
}

/** Wrench + `name` row with the described arguments; ✓/✗ + first result line when done, click shows the whole output. A `show` or `app` call is an artifact card; `crawl`/`map_site`/`scrape_url`/`search_web` show stacked site favicons (search lists its sources, read ones first).
 * Specialized cards draw their own previews; the stored, model-visible occurrences (48 §2.3) render beneath them with their removal controls, since an artifact on screen is not necessarily in the frame and removing an occurrence never deletes the artifact.
 * `readOnly` (an inspection page) shows the occurrences without removal controls. */
export const MessageTool = memo(function MessageTool({ tool, session, readOnly }: { tool: Tool; session: string; readOnly?: boolean }) {
  // 141 §9.2(b): a call that spawned watch-only children renders as their roster; until a child names it (`observed.tool_call`), the plain card.
  const children = useSessions((s) => s.sessions[session]?.children)
  const roster = useMemo(() => rosterRows(children ?? {}, tool.callId), [children, tool.callId])
  // An answered `ask_user` keeps its questions and the sent answers on screen (`AskCard` while it is pending).
  const asked = tool.name === 'ask_user' && tool.result && !tool.result.isError ? askQuestions(tool.args) : null
  if (asked && tool.result) return <AnsweredAskCard questions={asked} output={tool.result.output} session={session} callId={tool.callId} />
  if (roster.length > 0) return <RosterCard tool={tool} rows={roster} />
  const card =
    tool.mcpApp ? (
      <McpAppCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'show' || tool.name === 'app' || tool.name === 'task_draft' || tool.name === 'agent_draft' || tool.name === 'routine_draft' || tool.name === 'autoresearch_draft' ? (
      <ArtifactCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'archive_page' ? (
      <WebArchiveCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'show_web' ? (
      <WebViewCard tool={tool} session={session} />
    ) : tool.name === 'browser_show_element' ? (
      <ElementFormCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'show_view' || tool.name === 'show_deck' ? (
      <ViewOpenedCard tool={tool} session={session} />
    ) : tool.name === 'show_time' && isShowTimeCard(tool) ? (
      <ShowTimeCard tool={tool} />
    ) : tool.name === 'show_pty' ? (
      <PtyViewCard tool={tool} session={session} />
    ) : tool.name === 'show_window' || tool.name === 'show_desktop' ? (
      <WindowViewCard tool={tool} session={session} />
    ) : tool.name === 'show_note' ? (
      <NoteViewCard tool={tool} />
    ) : tool.name === 'show_whiteboard' || tool.name === 'wb_create' ? (
      <WhiteboardViewCard tool={tool} session={session} />
    ) : tool.name === 'show_file' ? (
      <FileViewCard tool={tool} session={session} />
    ) : tool.name === 'show_diff' ? (
      <DiffViewCard tool={tool} session={session} />
    ) : tool.name === 'crawl' || tool.name === 'map_site' || tool.name === 'scrape_url' || tool.name === 'search_web' ? (
      <ScrapeCard tool={tool} session={session} />
    ) : tool.name === 'desktop_handoff' ? (
      <DesktopHandoffCard tool={tool} session={session} />
    ) : tool.name === 'share_publish' ? (
      <SharePublishCard tool={tool} session={session} />
    ) : tool.name === 'secret_show' ? (
      <SecretShowCard tool={tool} session={session} />
    ) : tool.name === 'env_draft' ? (
      <EnvDraftCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'profile_draft' ? (
      <ProfileDraftCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'env_request' ? (
      <EnvRequestCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'env_login' ? (
      <EnvLoginCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'env_request_access' ? (
      <AccessRequestCard tool={tool} session={session} readOnly={readOnly} />
    ) : tool.name === 'remind_me_in' ? (
      <ReminderCard tool={tool} session={session} />
    ) : isBoardCreate(tool) ? (
      <BoardCard tool={tool} session={session} readOnly={readOnly} />
    ) : null
  if (!card) return <PlainTool tool={tool} session={session} readOnly={readOnly} />
  return (
    <>
      {card}
      <Attachments occurrences={tool.context?.attachments} session={readOnly ? undefined : session} active={tool.context?.active} className="-mt-1 mb-2" />
    </>
  )
})

function McpAppCard({ tool, session, readOnly }: { tool: Tool; session: string; readOnly?: boolean }) {
  const ref = tool.mcpApp
  const [fallbackReason, setFallbackReason] = useState<string | null>(ref?.unavailable_reason ?? null)
  const reason = ref?.unavailable_reason ?? fallbackReason

  if (!ref || reason) {
    return (
      <div>
        <PlainTool tool={tool} session={session} readOnly={readOnly} />
        {reason && (
          <div className="mt-1 px-1 text-[11px] text-fg-tertiary">
            App view unavailable · {reason}
          </div>
        )}
      </div>
    )
  }

  return (
    <div className="my-1.5 min-w-0">
      <McpAppFrame
        session={session}
        callId={tool.callId}
        toolName={tool.name}
        args={tool.args}
        server={ref.server}
        prefersBorderHint={ref.prefers_border}
        onUnavailable={setFallbackReason}
      />
    </div>
  )
}

function PlainTool({ tool, session, readOnly }: { tool: Tool; session: string; readOnly?: boolean }) {
  const [expanded, setExpanded] = useDisclosure(toolKey(tool.callId))
  const source = useMemo(() => codeDetails(tool.name, tool.args), [tool.name, tool.args])
  const lines = useMemo(() => describe(tool.name, source?.args ?? tool.args), [tool.name, tool.args, source])
  const progress = useSessions((s) => (tool.pending ? s.sessions[session]?.progress.get(tool.callId) : undefined))
  const sandbox = useSessions((s) => (tool.pending ? s.sessions[session]?.sandbox.get(tool.callId) : undefined))
  const { result } = tool
  const shown = result && tool.name === 'invoke' ? invokeVisible(result.output) : (result?.output ?? '')
  const running = !tool.interrupted && (tool.pending || !result)
  const edit = useMemo(() => toolDiff(tool.name, tool.args, result), [tool.name, tool.args, result])
  const callEnvs = useMemo(() => extractToolCallEnvs(tool.args), [tool.args])
  const expandable = !!(source || edit || result || tool.job)
  // 197 §5.1: a `page_preview` card carries its call's source piece; its header keeps the control beside the fold button.
  const header = (
      <button
        type="button"
        className="flex w-full min-w-0 flex-col gap-1 text-left"
        aria-expanded={expandable ? expanded : undefined}
        onClick={() => expandable && setExpanded((v) => !v)}
      >
        <div className="flex flex-wrap items-center gap-2 font-medium">
          {tool.child ? <span className="shrink-0 text-fg-secondary">↳</span> : <Wrench className="size-3.5 shrink-0 text-fg-secondary" />}
          <span className="wrap-anywhere">{tool.name}</span>
          {callEnvs.length > 0 && <ToolEnvChips envs={callEnvs} session={session} />}
          {edit && <><span className="min-w-0 break-all font-mono text-xs text-fg-secondary">{edit.path}</span><DiffStats {...edit} /></>}
          {edit && result && <span className={cn('ml-auto truncate font-mono text-xs', result.isError ? 'text-danger' : 'text-success')}>{result.isError ? '✗' : '✓'} {result.output.split('\n')[0]}</span>}
          {running && <ToolSpinner />}
        </div>
        {!edit && lines.length > 0 && (
          <pre className="w-full font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap text-fg-secondary">
            {lines.join('\n')}
          </pre>
        )}
        {progress && <Progress tool={tool.name} progress={progress} />}
        {sandbox && (
          <div className="w-full truncate font-mono text-xs text-fg-secondary">
            {sandbox.step} · {sandbox.line}
            {sandbox.pct !== null && ` · ${sandbox.pct}%`}
          </div>
        )}
        {tool.interrupted && <div className="w-full font-mono text-xs text-fg-tertiary opacity-70">interrupted by restart</div>}
        {result && !edit && (
          <div className={cn('w-full truncate font-mono text-xs', result.isError ? 'text-danger' : 'text-success')}>
            {result.isError ? '✗' : '✓'} {resultLine(shown)}
          </div>
        )}
      </button>
  )
  return (
    <div className={cn('my-2 min-w-0 rounded-xl border border-border-subtle px-4 py-3 text-sm', toolCardFill)}>
      {tool.name === 'page_preview' ? (
        // Below `sm` the tag or control wraps under the header, so the argument and result lines keep the card's width.
        <div className="flex min-w-0 flex-col items-start gap-2 sm:flex-row max-sm:[&>:last-child]:my-0 max-sm:[&>:last-child]:ml-0">
          {header}
          <SourceControl tool={tool} session={session} readOnly={readOnly} />
        </div>
      ) : (
        header
      )}
      {expanded && !tool.job && source && !edit && <Source code={source.code} language={source.language} />}
      {expanded && !tool.job && edit && <DiffView model={edit} disclosure={toolKey(tool.callId)} />}
      {expanded && !tool.job && result && (!edit || result.isError) && (
        <pre className="mt-2 max-h-56 overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap">
          {shown}
        </pre>
      )}
      {result && <Attachments files={result.files} occurrences={tool.context?.attachments} session={readOnly ? undefined : session} active={tool.context?.active} className="mt-2" />}
      {expanded && tool.job && <TranscriptJob tool={tool} session={session} />}
    </div>
  )
}