// Design 251 §4/§5: the guest transcript's rows. Tool cards are collapsed like the owner's; secret cards are a fixed
// placeholder (no name, no length); approvals show who decides ("waiting for the owner"), never a control; apps and
// HTML pages are placeholders in v1 (§10 Q4). Every string here was redacted engine-side and renders as text.

import {
  AppWindow,
  Check,
  ChevronRight,
  CircleAlert,
  CircleCheck,
  CircleX,
  FileText,
  Hourglass,
  Layers,
  Loader2,
  Lock,
  Square,
  Users,
} from 'lucide-react'
import { type ReactNode, useState } from 'react'
import { cn } from '@/lib/utils'
import type { Row } from '../state'
import type { Author, FileRef } from '../types'
import { MarkdownBody } from './Markdown'

const fileUrl = (f: FileRef) => `/c/f/${f.handle}`
const IMAGE = /^image\/(png|jpeg|gif|webp|avif)$/

function Files({ files }: { files: FileRef[] }) {
  if (!files.length) return null
  return (
    <div className="mt-2 flex flex-wrap gap-2">
      {files.map((f) =>
        IMAGE.test(f.mime) ? (
          <a key={f.handle} href={fileUrl(f)} target="_blank" rel="noopener noreferrer" className="block">
            <img src={fileUrl(f)} alt={f.name} loading="lazy" className="max-h-48 max-w-full rounded-lg border border-border-subtle" />
          </a>
        ) : (
          <a
            key={f.handle}
            href={fileUrl(f)}
            download={f.name}
            className="inline-flex max-w-full items-center gap-1.5 rounded-lg border border-border-subtle bg-layer-1 px-2.5 py-1.5 text-xs text-fg-secondary hover:text-foreground"
          >
            <FileText className="size-3.5 shrink-0" aria-hidden />
            <span className="truncate">{f.name}</span>
          </a>
        ),
      )}
    </div>
  )
}

export function authorLabel(a: Author, me: string | null): string {
  if (a.kind === 'owner') return 'Owner'
  if (a.kind === 'external') return a.label
  return a.guest === me ? `${a.name} (you)` : a.name
}

/** A human turn: the owner's on the right as in their own app; guests' and outside messages carry their name. */
export function UserBubble({ row, me }: { row: Extract<Row, { kind: 'user' }>; me: string | null }) {
  const mine = row.author.kind === 'guest' && row.author.guest === me
  const right = row.author.kind === 'owner' || mine
  return (
    <div className={cn('flex flex-col gap-1 py-2', right ? 'items-end' : 'items-start')} data-author={row.author.kind}>
      {row.author.kind !== 'owner' && (
        <span className="flex items-center gap-1 px-1 text-xs text-fg-tertiary">
          {row.author.kind === 'guest' ? <Users className="size-3" aria-hidden /> : null}
          {authorLabel(row.author, me)}
          {row.author.kind === 'guest' && <span className="rounded-full bg-layer-2 px-1.5 text-[10px] leading-4 uppercase tracking-wide">guest</span>}
        </span>
      )}
      <div
        className={cn(
          'max-w-[85%] rounded-2xl px-4 py-2.5 text-[15px] leading-6 wrap-anywhere whitespace-pre-wrap sm:max-w-[70%]',
          right ? 'bg-layer-2 text-foreground' : 'border border-border-subtle bg-layer-1 text-foreground',
        )}
      >
        {row.text}
        <Files files={row.files} />
      </div>
    </div>
  )
}

/** This page's own message before the engine echoes it: sending → queued → started, or rejected with why. */
export function PendingBubble({ row }: { row: Extract<Row, { kind: 'pending' }> }) {
  const label =
    row.state === 'rejected'
      ? row.reason === 'busy'
        ? 'Not sent — too many messages waiting. Try again in a moment.'
        : `Not sent${row.reason ? ` — ${row.reason}` : ''}`
      : row.state === 'sending'
        ? 'Sending…'
        : row.state === 'queued'
          ? 'Waiting for the agent'
          : 'Delivered'
  return (
    <div className="flex flex-col items-end gap-1 py-2">
      <div
        className={cn(
          'max-w-[85%] rounded-2xl px-4 py-2.5 text-[15px] leading-6 wrap-anywhere whitespace-pre-wrap sm:max-w-[70%]',
          row.state === 'rejected' ? 'border border-danger-border bg-danger-bg' : 'bg-layer-2',
          row.state === 'sending' && 'opacity-70',
        )}
      >
        {row.text}
      </div>
      <span className={cn('px-1 text-xs', row.state === 'rejected' ? 'text-danger' : 'text-fg-tertiary')}>{label}</span>
    </div>
  )
}

export function AssistantRow({ row }: { row: Extract<Row, { kind: 'assistant' }> }) {
  return (
    <div className="min-w-0 py-2" data-row="assistant">
      <MarkdownBody id={row.key} text={row.text} streaming={row.streaming} />
    </div>
  )
}

function CardShell({ icon, children, tone = 'muted', className }: { icon: ReactNode; children: ReactNode; tone?: 'muted' | 'wait' | 'danger'; className?: string }) {
  return (
    <div
      className={cn(
        'my-2 flex items-start gap-3 rounded-xl border px-3.5 py-3 text-sm',
        tone === 'wait' ? 'border-warning-border/50 bg-warning-bg' : tone === 'danger' ? 'border-danger-border/50 bg-danger-bg' : 'border-border-subtle bg-layer-1',
        className,
      )}
    >
      <span className="mt-0.5 shrink-0 text-fg-secondary">{icon}</span>
      <div className="min-w-0 flex-1">{children}</div>
    </div>
  )
}

function pretty(v: unknown): string {
  if (v === null || v === undefined) return ''
  if (typeof v === 'string') return v
  try {
    return JSON.stringify(v, null, 2)
  } catch {
    return String(v)
  }
}

/** Collapsed like the owner's tool card; expanding shows the redacted, truncated arguments and result. */
export function ToolCard({ row }: { row: Extract<Row, { kind: 'tool' }> }) {
  const [open, setOpen] = useState(false)
  const args = pretty(row.args)
  const hasArgs = args !== '' && args !== '{}'
  const icon =
    row.status === 'running' ? (
      <Loader2 className="size-4 animate-spin" aria-label="running" />
    ) : row.status === 'error' ? (
      <CircleX className="size-4 text-danger" aria-label="failed" />
    ) : (
      <CircleCheck className="size-4 text-success" aria-label="done" />
    )
  return (
    <div className="my-1.5 rounded-xl border border-border-subtle bg-layer-1 text-sm" data-row="tool">
      <button
        type="button"
        className="flex w-full min-w-0 items-center gap-2.5 px-3.5 py-2.5 text-left"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
      >
        {icon}
        <span className="min-w-0 flex-1 truncate">
          <span className="font-mono text-xs text-fg-tertiary">{row.name}</span>
          {row.title && row.title !== row.name && <span className="ml-2 text-foreground">{row.title}</span>}
        </span>
        <ChevronRight className={cn('size-4 shrink-0 text-fg-tertiary transition-transform', open && 'rotate-90')} aria-hidden />
      </button>
      {open && (
        <div className="flex flex-col gap-2 border-t border-border-subtle px-3.5 py-3">
          {hasArgs && (
            <pre className="max-h-64 overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap">{args}</pre>
          )}
          {row.result ? (
            <pre className="max-h-80 overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap">{row.result}</pre>
          ) : (
            !hasArgs && <span className="text-xs text-fg-tertiary">{row.status === 'running' ? 'Running…' : 'No output'}</span>
          )}
          <Files files={row.files} />
        </div>
      )}
    </div>
  )
}

/** §4: a secret the owner was shown. Fixed text: no secret name, no length, no field count. */
export function RedactedCard({ row }: { row: Extract<Row, { kind: 'redacted' }> }) {
  return (
    <CardShell icon={<Lock className="size-4" aria-hidden />}>
      <div className="font-medium">{row.label || 'Secret shown to the owner'}</div>
      <div className="mt-0.5 font-mono text-xs tracking-widest text-fg-tertiary" aria-hidden>
        ••••••••••••••••
      </div>
      <div className="mt-1 text-xs text-fg-secondary">Hidden from shared viewers.</div>
    </CardShell>
  )
}

/** §5: approvals always go to the owner; a guest sees who decides, never a control. */
export function ApprovalCard({ row }: { row: Extract<Row, { kind: 'approval' }> }) {
  const tool = row.tool === 'question' ? null : row.tool
  if (row.state === 'waiting')
    return (
      <CardShell icon={<Hourglass className="size-4" aria-hidden />} tone="wait" className="items-center">
        <div className="font-medium">{tool ? 'Waiting for the owner to approve' : 'Waiting for the owner to answer'}</div>
        {tool && <div className="mt-0.5 truncate font-mono text-xs text-fg-secondary">{tool}</div>}
      </CardShell>
    )
  return (
    <CardShell icon={row.state === 'allowed' ? <Check className="size-4 text-success" aria-hidden /> : <Square className="size-4" aria-hidden />}>
      <span className="text-fg-secondary">
        {row.state === 'allowed' ? 'The owner approved' : 'The owner declined'} {tool && <span className="font-mono text-xs">{tool}</span>}
      </span>
    </CardShell>
  )
}

export function PlaceholderCard({ row }: { row: Extract<Row, { kind: 'placeholder' }> }) {
  const page = row.what === 'page'
  return (
    <CardShell icon={page ? <FileText className="size-4" aria-hidden /> : <AppWindow className="size-4" aria-hidden />}>
      <div className="font-medium">{page ? 'Web page' : 'Interactive app'}</div>
      <div className="mt-0.5 text-xs text-fg-secondary">Shown to the owner in theuth; not available in a shared view.</div>
    </CardShell>
  )
}

export function NoteRow({ row }: { row: Extract<Row, { kind: 'note' }> }) {
  if (row.note === 'error')
    return (
      <CardShell icon={<CircleAlert className="size-4 text-danger" aria-hidden />} tone="danger">
        {row.text}
      </CardShell>
    )
  if (row.note === 'subagent')
    return (
      <CardShell icon={<Layers className="size-4" aria-hidden />}>
        <span className="text-fg-secondary">
          Subagent <span className="font-medium text-foreground">{row.text}</span> is working
        </span>
      </CardShell>
    )
  return (
    <div className="my-3 flex items-center gap-3 text-xs text-fg-tertiary">
      <span className="h-px flex-1 bg-border-subtle" />
      {row.text}
      <span className="h-px flex-1 bg-border-subtle" />
    </div>
  )
}

export function RowView({ row, me }: { row: Row; me: string | null }) {
  switch (row.kind) {
    case 'user':
      return <UserBubble row={row} me={me} />
    case 'pending':
      return <PendingBubble row={row} />
    case 'assistant':
      return <AssistantRow row={row} />
    case 'tool':
      return <ToolCard row={row} />
    case 'redacted':
      return <RedactedCard row={row} />
    case 'approval':
      return <ApprovalCard row={row} />
    case 'placeholder':
      return <PlaceholderCard row={row} />
    case 'note':
      return <NoteRow row={row} />
  }
}
