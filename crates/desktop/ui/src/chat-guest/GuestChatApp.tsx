// Design 251 §3/§7 lane 3: the guest page. Opening the link → key entry (if the share has a key) → name entry → the
// live chat, with a composer only in interact mode, and one closed screen per reason. Mobile-first: one column, the
// composer pinned to the bottom with the safe-area inset, 44 px touch targets.

import { ArrowUp, Ban, Clock, Eye, KeyRound, Link2Off, Loader2, MessageSquare, PencilLine, ShieldAlert, Trash2, Users, WifiOff } from 'lucide-react'
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useReducer, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { joinShare, openShare } from './http'
import { cleanName, displayKey, keyChars, keyComplete, keyFromPaste, tokenFromHash } from './key'
import { RowView } from './render/Cards'
import { dropGrant, forgetFragment, linkTag, loadGrant, loadName, sameShare, saveGrant, saveName, type StoredGrant } from './session'
import { useGuestNotice } from './shims/notify'
import { GuestSocket, type SocketStatus, socketUrl } from './socket'
import { initialState, reduce } from './state'
import { type ChatShareMode, type ClosedReason, LIMITS, type OpenOk } from './types'

// ── page flow ──────────────────────────────────────────────────────────────────────────────────────────────────────

export type EndReason = ClosedReason | 'gone' | 'nolink' | 'ip_locked' | 'refused' | 'rejoin'

type Phase =
  | { at: 'opening' }
  | { at: 'key'; open: OpenOk; error?: string }
  | { at: 'name'; open: OpenOk; key: string | null }
  | { at: 'live'; grant: StoredGrant }
  | { at: 'ended'; reason: EndReason; retryAt?: number }
  | { at: 'offline'; retry: () => void }

export function GuestChatApp() {
  // The token lives only here (and in the address bar until a grant exists): never in storage, never in a URL we request.
  const token = useRef<string | null>(tokenFromHash(location.hash))
  const [phase, setPhase] = useState<Phase>({ at: 'opening' })
  const [name, setName] = useState(loadName)
  const [busy, setBusy] = useState(false)

  const begin = useCallback(async () => {
    const t = token.current
    const stored = loadGrant()
    if (!t) {
      setPhase(stored ? { at: 'live', grant: stored } : { at: 'ended', reason: 'nolink' })
      return
    }
    setPhase({ at: 'opening' })
    const r = await openShare(t)
    if (!r.ok) {
      if (r.error.error === 'network') setPhase({ at: 'offline', retry: () => void begin() })
      else if (r.error.error === 'locked') setPhase({ at: 'ended', reason: 'ip_locked', retryAt: Date.now() + r.error.retry_ms })
      else setPhase({ at: 'ended', reason: 'gone' })
      return
    }
    // T1: a share with a key tells nothing about the chat before the key; the welcome frame brings the title.
    document.title = !r.value.key && r.value.title ? `${r.value.title} · shared chat` : 'Shared chat'
    if (stored && sameShare(stored, r.value, await linkTag(t))) {
      forgetFragment()
      setPhase({ at: 'live', grant: stored })
      return
    }
    dropGrant()
    setPhase(r.value.key ? { at: 'key', open: r.value } : { at: 'name', open: r.value, key: null })
  }, [])

  useEffect(() => {
    void begin()
    // Pasting another share link into this tab only changes the fragment (no reload): start over with the new token.
    const onHash = () => {
      const t = tokenFromHash(location.hash)
      if (t && t !== token.current) {
        token.current = t
        void begin()
      }
    }
    window.addEventListener('hashchange', onHash)
    return () => window.removeEventListener('hashchange', onHash)
  }, [begin])

  const join = async (open: OpenOk, key: string | null, who: string) => {
    const t = token.current
    if (!t) return setPhase({ at: 'ended', reason: 'nolink' })
    setBusy(true)
    const r = await joinShare(t, key ? displayKey(key) : null, who)
    setBusy(false)
    if (r.ok) {
      saveName(who)
      const grant: StoredGrant = {
        share: open.key ? null : open.share,
        link: await linkTag(t),
        grant: r.value.grant,
        guest: r.value.guest,
        name: who,
        mode: open.mode,
        title: open.key ? '' : open.title,
        key: open.key,
      }
      saveGrant(grant)
      forgetFragment()
      setPhase({ at: 'live', grant })
      return
    }
    const e = r.error
    if (e.error === 'bad_key')
      setPhase({ at: 'key', open, error: e.left > 0 ? `That key is not right. ${e.left} ${e.left === 1 ? 'try' : 'tries'} left.` : 'That key is not right.' })
    else if (e.error === 'locked') setPhase({ at: 'ended', reason: 'ip_locked', retryAt: Date.now() + e.retry_ms })
    else if (e.error === 'rate_limited') setPhase({ at: 'key', open, error: 'Too many attempts. Wait a minute, then try again.' })
    else if (e.error === 'network') setPhase({ at: 'offline', retry: () => void join(open, key, who) })
    else setPhase({ at: 'ended', reason: 'gone' })
  }

  /** The engine dropped our grant (restart, key rotated): join again from the in-memory token when we still have it. */
  const rejoin = useCallback(() => {
    dropGrant()
    if (token.current) void begin()
    else setPhase({ at: 'ended', reason: 'rejoin' })
  }, [begin])

  switch (phase.at) {
    case 'opening':
      return (
        <Centered>
          <Loader2 className="size-6 animate-spin text-fg-tertiary" aria-label="Opening" />
        </Centered>
      )
    case 'offline':
      return (
        <EndCard icon={<WifiOff />} title="Can’t reach the chat" body="The owner’s computer may be offline, or your connection dropped.">
          <Button className="h-11 w-full" onClick={phase.retry}>
            Try again
          </Button>
        </EndCard>
      )
    case 'key':
      return <KeyEntry open={phase.open} error={phase.error} onKey={(key) => setPhase({ at: 'name', open: phase.open, key })} />
    case 'name':
      return (
        <NameEntry
          open={phase.open}
          name={name}
          busy={busy}
          onName={setName}
          onBack={phase.open.key ? () => setPhase({ at: 'key', open: phase.open }) : undefined}
          onJoin={(who) => void join(phase.open, phase.key, who)}
        />
      )
    case 'live':
      return <LiveChat key={phase.grant.grant} grant={phase.grant} onEnded={(reason) => setPhase({ at: 'ended', reason })} onRejected={rejoin} />
    case 'ended':
      return <Ended reason={phase.reason} retryAt={phase.retryAt} onRetry={() => void begin()} />
  }
}

// ── shared chrome ──────────────────────────────────────────────────────────────────────────────────────────────────

function Mark() {
  return (
    <div className="flex items-center gap-2 text-sm font-semibold tracking-tight text-fg-secondary">
      <span className="inline-block size-2.5 rounded-sm bg-danger" aria-hidden />
      theuth
    </div>
  )
}

function Centered({ children }: { children: ReactNode }) {
  return <div className="flex h-full items-center justify-center p-6">{children}</div>
}

function Panel({ children }: { children: ReactNode }) {
  return (
    <div className="flex h-full flex-col items-center overflow-y-auto px-5 pt-[max(env(safe-area-inset-top),3rem)] pb-[max(env(safe-area-inset-bottom),1.5rem)] sm:justify-center sm:pt-6">
      <div className="flex w-full max-w-sm flex-col gap-6">{children}</div>
    </div>
  )
}

/** T1: the title of a share with a key stays unknown until the join, so the page says only "Shared chat". */
function ShareHeading({ open }: { open: OpenOk }) {
  return (
    <div className="flex flex-col gap-3">
      <Mark />
      {open.key ? (
        <h1 className="text-2xl leading-8 font-semibold">Shared chat</h1>
      ) : (
        <div>
          <div className="text-xs font-medium tracking-wide text-fg-tertiary uppercase">Shared chat</div>
          <h1 className="mt-1 text-2xl leading-8 font-semibold wrap-anywhere">{open.title || 'Untitled chat'}</h1>
        </div>
      )}
      <ModePill mode={open.mode} />
    </div>
  )
}

function ModePill({ mode, className }: { mode: ChatShareMode; className?: string }) {
  return (
    <span className={cn('inline-flex w-fit items-center gap-1.5 rounded-full bg-layer-2 px-2.5 py-1 text-xs text-fg-secondary', className)}>
      {mode === 'interact' ? <MessageSquare className="size-3.5" aria-hidden /> : <Eye className="size-3.5" aria-hidden />}
      {mode === 'interact' ? 'You can watch and write' : 'View only'}
    </span>
  )
}

const FIELD =
  'h-12 w-full rounded-xl border border-border bg-layer-1 px-4 text-base text-foreground outline-none placeholder:text-fg-tertiary focus-visible:border-fg-accent focus-visible:ring-2 focus-visible:ring-fg-accent/30'

// ── key entry ──────────────────────────────────────────────────────────────────────────────────────────────────────

function KeyEntry({ open, error, onKey }: { open: OpenOk; error?: string; onKey: (key: string) => void }) {
  const [chars, setChars] = useState('')
  const input = useRef<HTMLInputElement>(null)
  useEffect(() => input.current?.focus(), [])
  return (
    <Panel>
      <ShareHeading open={open} />
      <form
        className="flex flex-col gap-3"
        noValidate
        onSubmit={(e) => {
          e.preventDefault()
          if (keyComplete(chars)) onKey(chars)
        }}
      >
        <label htmlFor="key" className="flex items-center gap-2 text-sm font-medium">
          <KeyRound className="size-4 text-fg-secondary" aria-hidden />
          Access key
        </label>
        <input
          ref={input}
          id="key"
          name="key"
          value={displayKey(chars)}
          onChange={(e) => setChars(keyChars(e.target.value))}
          onPaste={(e) => {
            e.preventDefault()
            setChars(keyFromPaste(e.clipboardData.getData('text')))
          }}
          placeholder="ABCD-EFGH"
          inputMode="text"
          autoCapitalize="characters"
          autoComplete="one-time-code"
          autoCorrect="off"
          spellCheck={false}
          maxLength={9}
          aria-invalid={error ? true : undefined}
          aria-describedby="key-help"
          className={cn(FIELD, 'text-center font-mono text-2xl tracking-[0.3em] uppercase placeholder:text-fg-tertiary/45', error && 'border-danger-border')}
        />
        <p id="key-help" className={cn('text-sm', error ? 'text-danger' : 'text-fg-secondary')} role={error ? 'alert' : undefined}>
          {error ?? 'The owner gave you an 8-character key with this link.'}
        </p>
        <Button type="submit" className="h-12 w-full rounded-xl text-base" disabled={!keyComplete(chars)}>
          Continue
        </Button>
      </form>
    </Panel>
  )
}

// ── name entry ─────────────────────────────────────────────────────────────────────────────────────────────────────

function NameEntry({
  open,
  name,
  busy,
  onName,
  onBack,
  onJoin,
}: {
  open: OpenOk
  name: string
  busy: boolean
  onName: (n: string) => void
  onBack?: () => void
  onJoin: (n: string) => void
}) {
  const input = useRef<HTMLInputElement>(null)
  useEffect(() => input.current?.focus(), [])
  const clean = cleanName(name)
  return (
    <Panel>
      <ShareHeading open={open} />
      <form
        className="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault()
          if (clean) onJoin(clean)
        }}
      >
        <label htmlFor="name" className="text-sm font-medium">
          Your name
        </label>
        <input
          ref={input}
          id="name"
          name="name"
          value={name}
          onChange={(e) => onName(e.target.value)}
          placeholder="How others see you"
          autoComplete="nickname"
          maxLength={80}
          className={FIELD}
        />
        <p className="text-sm text-fg-secondary">
          {open.mode === 'interact'
            ? 'Shown on your messages and to the owner. The agent sees you as a guest, not the owner.'
            : 'The owner sees who is watching.'}
        </p>
        <Button type="submit" className="h-12 w-full rounded-xl text-base" disabled={!clean || busy}>
          {busy ? <Loader2 className="size-4 animate-spin" aria-hidden /> : null}
          {open.mode === 'interact' ? 'Join chat' : 'Open chat'}
        </Button>
        {onBack && (
          <Button type="button" variant="ghost" className="h-11 w-full" onClick={onBack} disabled={busy}>
            Change key
          </Button>
        )}
      </form>
    </Panel>
  )
}

// ── closed screens ─────────────────────────────────────────────────────────────────────────────────────────────────

const ENDED: Record<EndReason, { icon: ReactNode; title: string; body: string }> = {
  revoked: { icon: <Ban />, title: 'Sharing stopped', body: 'The owner stopped sharing this chat.' },
  expired: { icon: <Clock />, title: 'This link has expired', body: 'Ask the owner for a new link if you need it again.' },
  locked: { icon: <ShieldAlert />, title: 'This link is locked', body: 'Too many wrong keys were tried. The owner needs to issue a new key.' },
  ip_locked: { icon: <ShieldAlert />, title: 'Too many wrong keys', body: 'Entering the key is paused for this network.' },
  switch_off: { icon: <Ban />, title: 'Sharing is off', body: 'The owner turned sharing off.' },
  stopped: { icon: <Ban />, title: 'Sharing stopped', body: 'The owner stopped all shares.' },
  session_deleted: { icon: <Trash2 />, title: 'This chat is gone', body: 'The owner deleted or moved the chat.' },
  replaced: { icon: <Eye />, title: 'Open in another tab', body: 'This chat is now open somewhere else.' },
  gone: { icon: <Link2Off />, title: 'This link doesn’t work', body: 'It may have expired or been stopped, or it was copied incompletely.' },
  nolink: { icon: <Link2Off />, title: 'Open the full link', body: 'This page needs the complete link the owner sent you.' },
  rejoin: { icon: <Link2Off />, title: 'Open the link again', body: 'Your session ended. Open the link the owner sent you to come back.' },
  refused: { icon: <ShieldAlert />, title: 'Disconnected', body: 'The chat closed the connection. Reload to try again.' },
}

function EndCard({ icon, title, body, children }: { icon: ReactNode; title: string; body: string; children?: ReactNode }) {
  return (
    <Panel>
      <Mark />
      <div className="flex flex-col gap-3" role="status">
        <span className="flex size-12 items-center justify-center rounded-2xl bg-layer-2 text-fg-secondary [&_svg]:size-6">{icon}</span>
        <h1 className="text-2xl leading-8 font-semibold">{title}</h1>
        <p className="text-base text-fg-secondary">{body}</p>
      </div>
      {children}
    </Panel>
  )
}

function useCountdown(until?: number): number {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    if (!until) return
    const id = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(id)
  }, [until])
  return until ? Math.max(0, until - now) : 0
}

const minutes = (ms: number) => Math.max(1, Math.ceil(ms / 60_000))

function Ended({ reason, retryAt, onRetry }: { reason: EndReason; retryAt?: number; onRetry: () => void }) {
  const c = ENDED[reason]
  const left = useCountdown(retryAt)
  const body = reason === 'ip_locked' && retryAt ? `${c.body} Try again in ${minutes(left)} min.` : c.body
  return (
    <EndCard icon={c.icon} title={c.title} body={body}>
      {reason === 'ip_locked' && (
        <Button className="h-11 w-full" disabled={left > 0} onClick={onRetry}>
          Try again
        </Button>
      )}
      {reason === 'replaced' && (
        <Button className="h-11 w-full" onClick={() => location.reload()}>
          Use here
        </Button>
      )}
    </EndCard>
  )
}

// ── live chat ──────────────────────────────────────────────────────────────────────────────────────────────────────

function expiresIn(ms: number): string {
  if (ms <= 0) return 'now'
  const h = Math.floor(ms / 3_600_000)
  if (h >= 48) return `in ${Math.round(h / 24)} days`
  if (h >= 1) return `in ${h} h`
  return `in ${minutes(ms)} min`
}

function LiveChat({ grant, onEnded, onRejected }: { grant: StoredGrant; onEnded: (r: EndReason) => void; onRejected: () => void }) {
  const [s, dispatch] = useReducer(reduce, undefined, initialState)
  const [status, setStatus] = useState<SocketStatus>('connecting')
  const sock = useRef<GuestSocket | null>(null)
  const scroller = useRef<HTMLDivElement>(null)
  const pinned = useRef(true)
  const loadedFirst = useRef(false)
  const [people, setPeople] = useState(false)
  const notice = useGuestNotice()
  const mode = s.mode ?? grant.mode
  // The parent's callbacks change identity on its renders; the socket must live as long as the grant, not a render.
  const ended = useRef({ onEnded, onRejected })
  ended.current = { onEnded, onRejected }

  useEffect(() => {
    const socket = new GuestSocket({
      url: socketUrl(),
      grant: grant.grant,
      events: {
        frame: (f) => {
          dispatch(f)
          // First welcome of this page: fetch the newest history page. A resumed welcome replays from `after` instead.
          if (f.t === 'welcome' && !loadedFirst.current) {
            loadedFirst.current = true
            socket.send({ t: 'history', before: null, limit: LIMITS.historyPage })
          }
        },
        status: setStatus,
        closed: (reason) => {
          if (reason === 'revoked' || reason === 'locked') dropGrant()
          ended.current.onEnded(reason)
        },
        rejected: () => ended.current.onRejected(),
      },
    })
    sock.current = socket
    socket.start()
    const nudge = () => document.visibilityState === 'visible' && socket.nudge()
    window.addEventListener('online', nudge)
    document.addEventListener('visibilitychange', nudge)
    return () => {
      window.removeEventListener('online', nudge)
      document.removeEventListener('visibilitychange', nudge)
      socket.stop()
    }
  }, [grant.grant])

  useEffect(() => {
    document.title = s.title ? `${s.title} · shared chat` : document.title
  }, [s.title])

  // Follow the bottom while the reader is there; a reader scrolled up keeps their place.
  useLayoutEffect(() => {
    const el = scroller.current
    if (el && pinned.current) el.scrollTop = el.scrollHeight
  }, [s.rows, s.thinking, s.running])

  const onScroll = () => {
    const el = scroller.current
    if (el) pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80
  }

  const loadOlder = () => {
    const el = scroller.current
    const before = el ? el.scrollHeight - el.scrollTop : 0
    if (s.older && sock.current?.send({ t: 'history', before: s.older, limit: LIMITS.historyPage })) {
      pinned.current = false
      // Keep the reader's place once the page lands above.
      requestAnimationFrame(() => requestAnimationFrame(() => el && (el.scrollTop = el.scrollHeight - before)))
    }
  }

  const send = (text: string): boolean => {
    const id = crypto.randomUUID()
    if (!sock.current?.send({ t: 'send', id, text })) return false
    pinned.current = true
    dispatch({ t: 'local_send', id, text })
    return true
  }

  const rename = (n: string) => sock.current?.send({ t: 'name', name: n }) && saveName(n)

  const streaming = s.rows.some((r) => r.kind === 'assistant' && r.streaming)
  const me = s.guest ?? grant.guest

  return (
    <div className="flex h-full flex-col">
      <header className="z-10 shrink-0 border-b border-border-subtle bg-background/95 px-4 pt-[env(safe-area-inset-top)] backdrop-blur supports-[backdrop-filter]:bg-background/80 sm:px-6">
        <div className="mx-auto flex max-w-3xl items-center gap-3">
          <div className="flex h-14 min-w-0 flex-1 items-center gap-3">
            <span className="inline-block size-2.5 shrink-0 rounded-sm bg-danger" aria-hidden />
            <div className="min-w-0 flex-1">
              <div className="truncate text-[15px] leading-5 font-semibold">{s.title || grant.title || 'Shared chat'}</div>
              <div className="flex items-center gap-1.5 truncate text-xs text-fg-tertiary">
                {mode === 'interact' ? <MessageSquare className="size-3" aria-hidden /> : <Eye className="size-3" aria-hidden />}
                {mode === 'interact' ? 'Shared · you can write' : 'Shared · view only'}
                {s.expires > 0 && <span className="hidden sm:inline">· link expires {expiresIn(s.expires - Date.now())}</span>}
              </div>
            </div>
          </div>
          <Button
            variant="ghost"
            className="h-9 shrink-0 gap-1.5 rounded-full px-3 text-fg-secondary"
            aria-expanded={people}
            aria-label={`${s.count || 1} viewing`}
            onClick={() => setPeople((p) => !p)}
          >
            <Users className="size-4" aria-hidden />
            {s.count || 1}
          </Button>
        </div>
      </header>

      {people && <PeopleSheet viewers={s.viewers} me={me} expires={s.expires} onRename={rename} onClose={() => setPeople(false)} />}

      {status === 'reconnecting' && (
        <div className="flex shrink-0 items-center justify-center gap-2 bg-warning-bg px-4 py-1.5 text-xs text-warning" role="status">
          <Loader2 className="size-3.5 animate-spin" aria-hidden />
          Reconnecting…
        </div>
      )}

      <div ref={scroller} onScroll={onScroll} className="min-h-0 flex-1 overflow-y-auto overscroll-contain" data-scroller>
        <main className="mx-auto w-full max-w-3xl px-4 pt-4 pb-6 sm:px-6">
          {s.older && (
            <div className="flex justify-center pb-2">
              <Button variant="ghost" size="sm" className="text-fg-secondary" onClick={loadOlder}>
                Load earlier messages
              </Button>
            </div>
          )}
          {s.older === undefined && status !== 'open' ? (
            <div className="flex justify-center py-16">
              <Loader2 className="size-5 animate-spin text-fg-tertiary" aria-label="Loading" />
            </div>
          ) : s.rows.length === 0 && s.older !== undefined ? (
            <p className="py-16 text-center text-sm text-fg-tertiary">No messages yet.</p>
          ) : null}
          {s.rows.map((r) => (
            <RowView key={r.key} row={r} me={me} />
          ))}
          {s.running && !streaming && (
            <div className="flex items-center gap-2 py-3 text-sm text-fg-tertiary" role="status">
              <span className="flex gap-1" aria-hidden>
                <span className="size-1.5 animate-pulse rounded-full bg-fg-tertiary" />
                <span className="size-1.5 animate-pulse rounded-full bg-fg-tertiary [animation-delay:150ms]" />
                <span className="size-1.5 animate-pulse rounded-full bg-fg-tertiary [animation-delay:300ms]" />
              </span>
              {s.thinking ? 'Thinking…' : 'Working…'}
            </div>
          )}
          {s.queue > 0 && <p className="py-1 text-xs text-fg-tertiary">{s.queue === 1 ? '1 message waiting' : `${s.queue} messages waiting`}</p>}
        </main>
      </div>

      {notice && (
        <div className="pointer-events-none absolute inset-x-0 bottom-28 flex justify-center px-4" role="status">
          <span className={cn('rounded-full bg-foreground px-3 py-1.5 text-xs text-background shadow', notice.kind === 'error' && 'bg-danger')}>{notice.text}</span>
        </div>
      )}

      {mode === 'interact' ? (
        <Composer name={grant.name} ready={status === 'open'} onSend={send} />
      ) : (
        <footer className="shrink-0 border-t border-border-subtle px-4 pt-3 pb-[max(env(safe-area-inset-bottom),0.75rem)] text-center text-xs text-fg-tertiary">
          View only · the chat updates live
        </footer>
      )}
    </div>
  )
}

function PeopleSheet({
  viewers,
  me,
  expires,
  onRename,
  onClose,
}: {
  viewers: { guest: string; name: string; me: boolean }[]
  me: string
  expires: number
  onRename: (n: string) => void
  onClose: () => void
}) {
  const mine = viewers.find((v) => v.me || v.guest === me)
  const [editing, setEditing] = useState(false)
  const [draft, setDraft] = useState(mine?.name ?? '')
  return (
    <div className="shrink-0 border-b border-border-subtle bg-layer-1 px-4 py-3 text-sm">
      <div className="mx-auto flex max-w-3xl flex-col gap-2">
        <div className="text-xs font-medium tracking-wide text-fg-tertiary uppercase">Here now</div>
        <ul className="flex flex-col gap-1.5">
          {viewers.map((v) => (
            <li key={v.guest} className="flex items-center gap-2">
              <span className="flex size-6 items-center justify-center rounded-full bg-layer-2 text-xs font-medium uppercase">{[...v.name][0] ?? '?'}</span>
              <span className="truncate">{v.name}</span>
              {(v.me || v.guest === me) && <span className="text-xs text-fg-tertiary">you</span>}
            </li>
          ))}
        </ul>
        {editing ? (
          <form
            className="flex gap-2"
            onSubmit={(e) => {
              e.preventDefault()
              const n = cleanName(draft)
              if (n) onRename(n)
              setEditing(false)
            }}
          >
            <input value={draft} onChange={(e) => setDraft(e.target.value)} className={cn(FIELD, 'h-10')} autoFocus maxLength={80} aria-label="Your name" />
            <Button type="submit" className="h-10">
              Save
            </Button>
          </form>
        ) : (
          <div className="flex items-center justify-between gap-2">
            <Button variant="ghost" size="sm" className="-ml-2 text-fg-secondary" onClick={() => setEditing(true)}>
              <PencilLine className="size-3.5" aria-hidden />
              Change your name
            </Button>
            <Button variant="ghost" size="sm" className="text-fg-secondary" onClick={onClose}>
              Close
            </Button>
          </div>
        )}
        {expires > 0 && <p className="text-xs text-fg-tertiary">This link expires {expiresIn(expires - Date.now())}.</p>}
      </div>
    </div>
  )
}

function Composer({ name, ready, onSend }: { name: string; ready: boolean; onSend: (text: string) => boolean }) {
  const [text, setText] = useState('')
  const area = useRef<HTMLTextAreaElement>(null)
  const size = new TextEncoder().encode(text).length
  const over = size > LIMITS.sendBytes
  const can = ready && text.trim().length > 0 && !over

  useLayoutEffect(() => {
    const el = area.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight, 200)}px`
  }, [text])

  const submit = () => {
    if (!can) return
    if (onSend(text.trim())) setText('')
  }

  return (
    <footer className="shrink-0 border-t border-border-subtle bg-background px-3 pt-2 pb-[max(env(safe-area-inset-bottom),0.5rem)] sm:px-6">
      <form
        className="mx-auto flex max-w-3xl items-end gap-2 rounded-3xl border border-border bg-layer-1 py-1.5 pr-1.5 pl-4 focus-within:border-fg-accent"
        onSubmit={(e) => {
          e.preventDefault()
          submit()
        }}
      >
        <textarea
          ref={area}
          rows={1}
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            // Enter sends on a keyboard; on touch keyboards Enter is a newline and the button sends.
            if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing && matchMedia('(pointer: fine)').matches) {
              e.preventDefault()
              submit()
            }
          }}
          placeholder={ready ? `Message as ${name}` : 'Connecting…'}
          aria-label="Message"
          className="max-h-[200px] min-h-9 flex-1 resize-none bg-transparent py-1.5 text-base leading-6 text-foreground outline-none placeholder:text-fg-tertiary"
        />
        <Button type="submit" size="icon" className="size-9 shrink-0 rounded-full" disabled={!can} aria-label="Send">
          <ArrowUp className="size-4" />
        </Button>
      </form>
      <div className="mx-auto mt-1 flex max-w-3xl justify-between px-2 text-[11px] text-fg-tertiary">
        <span>The agent sees you as a guest. Tool approvals go to the owner.</span>
        {size > LIMITS.sendBytes * 0.8 && <span className={cn(over && 'text-danger')}>{over ? 'Too long' : `${LIMITS.sendBytes - size} left`}</span>}
      </div>
    </footer>
  )
}
