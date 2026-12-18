// 248 §5.4: the Inbox's Brief me button and the side panel it opens. The button starts (or resumes) a briefing on
// a Talk (`briefMe`); the dock shows the current briefing while it runs and its recap until closed.

import { AudioLines } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Button } from '@/components/ui/button'
import { type BriefingLogRow, ingestState, useBriefing } from '@/lib/briefing'
import { briefMe, endBriefing } from '@/lib/briefing-talk'
import { notify } from '@/lib/notify'
import { useTalk } from '@/lib/talk'
import { useConnection } from '@/store/connection'
import { BriefingPanel } from './BriefingPanel'
import type { BriefItemInfo } from './model'

const fail = (e: unknown) => notify.error(`Brief me: ${e instanceof Error ? e.message : String(e)}`)

/** Header button: Brief me (busy while the talk and briefing start; off while one runs). The briefing rides the
 * running talk, else a new talk on a draft session (the Inbox views no session). */
export function BriefMeButton() {
  const api = useConnection((c) => c.api)
  const { state } = useBriefing()
  const [starting, setStarting] = useState(false)
  const running = state?.status === 'running' || state?.status === 'awaiting_read_back'
  return (
    <Button
      size="xs"
      variant="outline"
      className="shrink-0 rounded-[7px]"
      disabled={!api || starting || running}
      title="Hear what needs you and answer by voice"
      onClick={() => {
        if (!api) return
        setStarting(true)
        void briefMe(api)
          .catch(fail)
          .finally(() => setStarting(false))
      }}
    >
      <AudioLines />
      {starting ? 'Starting…' : running ? 'Briefing' : 'Brief me'}
    </Button>
  )
}

/** The current briefing beside the Inbox list; hidden before any and after Close/End until it runs again. */
export function BriefingDock({
  describe,
  onFocusItem,
}: {
  describe: (item: string) => BriefItemInfo | undefined
  onFocusItem: (item: string) => void
}) {
  const b = useBriefing()
  const st = b.state
  const client = useConnection((c) => c.client)
  const api = useConnection((c) => c.api)
  const talk = useTalk()
  const [closed, setClosed] = useState<string | null>(null)
  const [log, setLog] = useState<BriefingLogRow[] | null>(null)

  // A briefing started elsewhere (a spoken "brief me", the phone) shows when the Inbox opens.
  useEffect(() => {
    if (!b.api) return
    void b.api.state(null).then(
      (s) => s && (s.status === 'running' || s.status === 'awaiting_read_back') && ingestState(s),
      () => undefined,
    )
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client])

  const id = st?.id
  const lines = (st?.said.length ?? 0) + (st?.heard.length ?? 0)
  useEffect(() => {
    if (!id || !b.api) return
    let live = true
    void b.api.log(id).then(
      (rows) => live && setLog(rows),
      () => live && setLog(null),
    )
    return () => {
      live = false
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id, lines, client])

  // Closed stays closed until that briefing runs again (Brief me resumes it).
  if (!st || (st.id === closed && st.status !== 'running' && st.status !== 'awaiting_read_back')) return null
  return (
    <aside
      aria-label="Briefing"
      className="flex w-[min(46%,560px)] min-w-[360px] shrink-0 flex-col border-l border-border-subtle"
    >
      <BriefingPanel
        className="flex-1"
        state={st}
        log={log}
        describe={describe}
        onFocusItem={onFocusItem}
        aec={talk.aec ? talk.aec === 'vpio' : undefined}
        actions={{
          answer: (t, o) => b.answer(t, o),
          undo: b.undo,
          next: b.next,
          pause: b.stop,
          resume: async () => {
            if (!api) throw new Error('Not connected')
            await briefMe(api)
          },
          end: async () => {
            if (api) await endBriefing(api, st)
            setClosed(st.id)
          },
        }}
      />
    </aside>
  )
}
