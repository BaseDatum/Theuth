// 248 §5.4: the phone Inbox's Brief me and the full-screen briefing it opens. Brief me starts the CallKit "theuth"
// call (`talk.open` → `ios-call.ts` → `call_start`) and puts the briefing on it (`briefMe(…, 'phone')`: surface
// phone, aec on — CallKit's voice processing cancels echo, so barge-in stays on). Headset / AirPods presses are
// handled natively (`ios_call.rs`: play-pause → pause/resume, next-track → skip, hang-up → pause) so they work with
// the phone locked; this screen follows along through the briefing events.

import { AudioLines } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Button } from '@/components/ui/button'
import { MobileScreen } from '@/components/ui/safe-chrome'
import { useBriefing } from '@/lib/briefing'
import { briefMe, endBriefing } from '@/lib/briefing-talk'
import { muteNativeCall, onNativeCallEvent } from '@/lib/ios-call'
import { notify } from '@/lib/notify'
import { isIos } from '@/lib/platform'
import { useConnection } from '@/store/connection'
import type { BriefItemInfo } from '../model'
import { PhoneBriefing } from './PhoneBriefing'

const fail = (e: unknown) => notify.error(`Brief me: ${e instanceof Error ? e.message : String(e)}`)

/** The phone Inbox header's Brief me: opens the call and the briefing screen. */
export function PhoneBriefMeButton() {
  const api = useConnection((c) => c.api)
  const { state } = useBriefing('phone')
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
        void briefMe(api, null, 'phone')
          .catch(fail)
          .finally(() => setStarting(false))
      }}
    >
      <AudioLines />
      {starting ? 'Calling…' : running ? 'Briefing' : 'Brief me'}
    </Button>
  )
}

/** Full-screen phone briefing over the Inbox while a briefing runs (and its recap until End). */
export function PhoneBriefingSheet({
  describe,
  onFocusItem,
}: {
  describe: (item: string) => BriefItemInfo | undefined
  onFocusItem: (item: string) => void
}) {
  const b = useBriefing('phone')
  const st = b.state
  const api = useConnection((c) => c.api)
  const [closed, setClosed] = useState<string | null>(null)
  const [muted, setMuted] = useState(false)
  const ios = isIos()

  useEffect(() => {
    if (!ios) return
    return onNativeCallEvent((e) => {
      if (e.kind === 'mute_changed') setMuted(e.muted)
      else if (e.kind === 'ended') setMuted(false)
    })
  }, [ios])

  const live = st?.status === 'running' || st?.status === 'awaiting_read_back' || st?.status === 'paused'
  if (!st || (st.id === closed && !live)) return null
  return (
    <MobileScreen className="z-50" backgroundClassName="bg-[linear-gradient(180deg,#1b1530,#08070c)]">
      <PhoneBriefing
        className="bg-transparent"
        state={st}
        describe={describe}
        muted={muted}
        onFocusItem={(item) => {
          setClosed(st.id)
          onFocusItem(item)
        }}
        actions={{
          answer: (t, o) => b.answer(t, o),
          undo: b.undo,
          skip: () => b.answer('skip', { source: 'button', label: 'skip' }),
          pause: b.stop,
          resume: async () => {
            if (!api) throw new Error('Not connected')
            await briefMe(api, null, 'phone')
          },
          end: async () => {
            if (api) await endBriefing(api, st)
            setClosed(st.id)
          },
          mute: ios
            ? async (m) => {
                await muteNativeCall(m)
                setMuted(m)
              }
            : null,
        }}
      />
    </MobileScreen>
  )
}
