// 248 §5.7 / briefme contract §7: when Talk reports no echo cancellation a briefing is push-to-talk. The island
// webview owns the voice key (`voice-key.ts`); on each press it asks `briefingPttTalk()` and, when a push-to-talk
// briefing runs, holds `talk_push_to_talk` instead of dictating to the desk. The main window's talk/briefing stores
// are not shared with the island, so `installBriefingPtt` keeps the target from `briefing_state` + `talk_status`.
// Kept apart from `briefing-talk.ts` so the island never loads the talk module.
//
// `talk_push_to_talk` is not in the generated bindings yet; it goes through the raw JSON-RPC client.

import { type BriefingState, BRIEFING_TOPIC, briefingApi } from '@/lib/briefing'
import { useConnection } from '@/store/connection'
import { on, onTopic } from '@/store/sessions'

/** The talk to hold push-to-talk on: a live push-to-talk briefing on a running talk. */
export function pttTarget(st: BriefingState | null, talkId: string | null): string | null {
  return st && talkId && st.push_to_talk && (st.status === 'running' || st.status === 'awaiting_read_back') ? talkId : null
}

/** `talk_push_to_talk(talkId, down)`: mic input counts only while the key is down. */
export function pushToTalk(talkId: string, down: boolean): Promise<void> {
  const c = useConnection.getState().client
  if (!c) return Promise.reject(new Error('Not connected'))
  return c.call<null>('talk_push_to_talk', [talkId, down]).then(() => undefined)
}

let ptt: string | null = null
/** The voice key's push-to-talk target now (island webview; `installBriefingPtt` keeps it). */
export const briefingPttTalk = (): string | null => ptt

/**
 * Island webview: keep `briefingPttTalk()` current from `briefing_state` + `talk_status`, refreshed at boot, on a new
 * connection, on every briefing event and on talk start/end/degrade. Main-window talk/briefing stores are not shared
 * with the island, hence the RPCs. Returns the unsubscribe.
 */
export function installBriefingPtt(): () => void {
  let gen = 0
  const refresh = () => {
    const { client: c, api } = useConnection.getState()
    const mine = ++gen
    if (!c || !api) {
      ptt = null
      return
    }
    void Promise.all([briefingApi(c).state(null), api.talk_status()]).then(
      ([st, ts]) => {
        if (mine === gen) ptt = pttTarget(st, ts.active?.id ?? null)
      },
      () => {
        if (mine === gen) ptt = null
      },
    )
  }
  const offs = [
    onTopic(BRIEFING_TOPIC as unknown as Parameters<typeof onTopic>[0], refresh),
    on('talk.events@1', 'TalkStarted', refresh),
    on('talk.events@1', 'Degraded', refresh),
    on('talk.events@1', 'TalkFinished', refresh),
    useConnection.subscribe((s, prev) => s.client !== prev.client && refresh()),
  ]
  refresh()
  return () => {
    gen++
    ptt = null
    for (const off of offs) off()
  }
}
