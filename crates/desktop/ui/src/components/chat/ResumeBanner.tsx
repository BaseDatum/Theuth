import { useEffect, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { useMesh } from '@/components/tasks/queries'
import { Button } from '@/components/ui/button'
import { useAttentionActions } from '@/components/hud/queries'
import { engineLabel } from '@/lib/owner'
import { useApi } from '@/lib/rpc'
import type { Moved, ResumeBanner as State } from '@/store/sessions'
import { usePauseAll } from '@/store/pause-all'
import { useSessionField } from '@/store/sessions'

const hhmm = (ms: number): string => new Date(ms).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })

const MIN = 60_000
const DAY = 24 * 60 * MIN
/** How often the parked line's countdown refreshes. */
export const COUNTDOWN_TICK_MS = 30_000

/** 1068: the turn is parked on a provider usage limit and will resume by itself (the owner's view; a replica only says who runs it). */
export const parked = (r: State): boolean => r.here && r.kind === 'suspended' && r.cause === 'usage_limit' && !r.resumed

/** `09:15` today, `Thu 09:15` within the next week, `Dec 20 09:15` beyond; local time. */
function resumesAt(at: number, now: number): string {
  const d = new Date(at)
  const start = new Date(now).setHours(0, 0, 0, 0)
  if (at >= start && at < start + DAY) return hhmm(at)
  const day = at < start + 7 * DAY ? { weekday: 'short' } : { month: 'short', day: 'numeric' }
  return `${d.toLocaleDateString(undefined, day as Intl.DateTimeFormatOptions)} ${hhmm(at)}`
}

/** 1068: the muted tail of the parked line: `in 12 min`, `in 3 h 12 min`, `resuming…` at/after the reset. Never negative. */
export function untilText(resumeAt: number, now: number): string {
  const left = resumeAt - now
  if (left <= 0) return 'resuming…'
  const mins = Math.max(1, Math.ceil(left / MIN))
  if (mins < 60) return `in ${mins} min`
  return mins % 60 === 0 ? `in ${mins / 60} h` : `in ${Math.floor(mins / 60)} h ${String(mins % 60).padStart(2, '0')} min`
}

/** 181 D4: the line a deliberate move leaves — on the origin (`to`, with Continue here beside it) and on the target (`from`).
 * 183 D1: a send from the origin forwards to the new owner, so only Continue here brings the session back. */
export function movedText(m: Moved, label: (engine: string) => string = (e) => e): string {
  const at = hhmm(m.at)
  if (m.to) return `Moved to ${label(m.to)} at ${at} — it runs there; what you send here runs there too.`
  return `The session moved here at ${at} — moved from ${m.from ? label(m.from) : 'another engine'}.`
}

/** The counts once the `ResumeReport` lands: ` (2 tool calls replayed, 1 skipped: …, 1 job lost)`; empty before. */
function counts(r: State): string {
  if (!r.report) return ''
  const { replayed, skipped, lostJobs } = r.report
  const parts = [`${replayed} tool ${replayed === 1 ? 'call' : 'calls'} replayed`]
  if (skipped.length) parts.push(`${skipped.length} skipped: ${skipped.join(', ')}, effect unknown`)
  if (lostJobs) parts.push(`${lostJobs} ${lostJobs === 1 ? 'job' : 'jobs'} lost`)
  return ` (${parts.join(', ')})`
}

/**
 * 109 §8.2 / 139 §9.3: the one line the banner says for a resume state, first match wins. `label` renders an engine
 * id (the mesh name when known). A replica (`!here`) only says who runs the turn; the owner says what its resume did.
 */
export function resumeText(r: State, label: (engine: string) => string = (e) => e, now: number = Date.now()): string {
  const at = hhmm(r.at)
  if (!r.here) {
    const owner = r.owner ? label(r.owner) : 'another machine'
    if (r.kind === 'interrupted' || r.resumed) return `Running on ${owner}`
    if (r.cause === 'transfer') return `Moving to ${owner}…`
    return `Paused on ${owner} — resumes there`
  }
  // 1068: a usage-limit park says when it resumes; once resumed the turn runs and the line goes (empty text → no row).
  if (r.cause === 'usage_limit') {
    if (r.resumed) return ''
    return r.resumeAt === undefined ? 'Paused · waiting for the usage limit to reset' : `Paused · resumes ${resumesAt(r.resumeAt, now)}`
  }
  if (r.cause === 'transfer' || r.cause === 'takeover') {
    const from = r.from ? label(r.from) : 'another machine'
    const head = `Taken from ${from} at ${at} — `
    if (r.cause === 'takeover') {
      return r.resumed
        ? `${head}resumed here; ${from} may still have been working, its unshipped work was discarded${counts(r)}`
        : `${head}resumes when you continue here`
    }
    // The owner side of a release (`TurnSuspended{release}`) and a taker under `resume: ask` share this state.
    if (!r.resumed) return `Paused for a transfer at ${at} — resumes on the new owner`
    // 183 R1 (H3): a move is not a takeover; "Taken from" stays for an orphan or offline take.
    return `Moved here ${r.from ? `from ${from} ` : ''}at ${at} — resumed here${counts(r)}`
  }
  if (r.kind === 'suspended') return r.resumed ? `Paused for an update at ${at} — resumed` : `Paused for an update at ${at} — resumes after the restart`
  const head = `Interrupted by a restart at ${at} — `
  if (!r.resumed && !r.report) return `${head}resuming…`
  return `${head}resumed automatically${counts(r)}`
}

/** 139 §9.3: the takeover left the turn open here (D5); the Resume beside the line is the `resume_turn` call. */
export const offersResume = (r: State): boolean => r.here && r.cause === 'takeover' && !r.resumed

/** 1068: ` · in 12 min`, live. Ticks every 30 s while the page is visible; the timer is gone when hidden or unmounted. */
function Until({ resumeAt }: { resumeAt: number }) {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    let timer: ReturnType<typeof setInterval> | undefined
    const stop = () => {
      if (timer !== undefined) clearInterval(timer)
      timer = undefined
    }
    const start = () => {
      stop()
      setNow(Date.now())
      timer = setInterval(() => setNow(Date.now()), COUNTDOWN_TICK_MS)
    }
    const sync = () => (document.visibilityState === 'hidden' ? stop() : start())
    sync()
    document.addEventListener('visibilitychange', sync)
    return () => {
      document.removeEventListener('visibilitychange', sync)
      stop()
    }
  }, [])
  return (
    <span aria-hidden="true" className="text-fg-tertiary">
      {' · '}
      {untilText(resumeAt, now)}
    </span>
  )
}

/** Above the composer, one line each, no modal (71/101): a move (181 D4), then what the restart did to this session. */
export function ResumeBanner({ session }: { session: string }) {
  const api = useApi()
  const resume = useSessionField(session, 'resume')
  const moved = useSessionField(session, 'moved')
  const { data: mesh } = useMesh()
  const { resume: resumeTurn } = useAttentionActions()
  const pause = usePauseAll()
  if (!resume && !moved) return null
  const label = (e: string) => engineLabel(e, mesh?.peers)
  // 1068: the kill switch's own banner owns the line while it is thrown; the parked line yields to it.
  const yielded = !!resume && parked(resume) && pause.available && pause.paused && !pause.unknown
  const text = resume && !yielded && resumeText(resume, label)
  const live = !!resume && !!text && parked(resume) && resume.resumeAt !== undefined
  const tone = resume && parked(resume) ? 'text-fg-secondary' : resume?.report?.skipped.length ? 'text-warning' : 'text-fg-tertiary'
  return (
    <>
      {moved && (
        <div className="mx-auto flex w-full shrink-0 items-center gap-2 px-4 py-1 text-xs md:max-w-[768px]">
          <span role="status" className="min-w-0 flex-1 truncate text-fg-secondary" title={movedText(moved, label)}>
            {movedText(moved, label)}
          </span>
          {moved.to && (
            <Button
              size="sm"
              variant="outline"
              onClick={() => void api.session_take(session, 'user').catch((e: unknown) => toast.error(e instanceof Error ? e.message : String(e)))}
            >
              Continue here
            </Button>
          )}
        </div>
      )}
      {resume && text && (
        <div className="mx-auto flex w-full shrink-0 items-center gap-2 px-4 py-1 text-xs md:max-w-[768px]">
          <span role="status" className={`min-w-0 flex-1 ${parked(resume) ? 'break-words' : 'truncate'} ${tone}`} title={text}>
            {text}
            {live && resume.resumeAt !== undefined && <Until resumeAt={resume.resumeAt} />}
          </span>
          {offersResume(resume) && (
            <Button size="sm" variant="outline" disabled={resumeTurn.isPending} onClick={() => resumeTurn.mutate(session)}>
              Resume
            </Button>
          )}
        </div>
      )}
    </>
  )
}
