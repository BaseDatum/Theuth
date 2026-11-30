// Explicit "follow transcript to bottom" signal emitted when the user sends a message from any composer for a session.
// Mounted `Transcript` instances for that session subscribe to their own counter and re-pin + scroll to bottom.
import { create } from 'zustand'

type FollowStore = {
  /** Monotonic counter per session; incremented whenever the user sends a message to that session. */
  by: Record<string, number>
  /** Request every mounted transcript for `session` to pin to the bottom and follow incoming output. */
  follow(session: string): void
}

export const useTranscriptFollow = create<FollowStore>()((set) => ({
  by: {},
  follow: (session) =>
    set((s) => ({
      by: { ...s.by, [session]: (s.by[session] ?? 0) + 1 },
    })),
}))

/** Signal every mounted transcript for `session` to scroll to the bottom and pin to follow streaming output. */
export function requestFollowBottom(session: string | null | undefined): void {
  if (!session) return
  useTranscriptFollow.getState().follow(session)
}
