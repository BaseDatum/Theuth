import { useEffect, useRef } from 'react'

/** The engine holds a pairing lease for 45 s and each `watch(true)` renews it; renewing every 20 s survives one lost call. */
export const LINK_WATCH_INTERVAL_MS = 20_000

/**
 * Hold a channel's pairing lease (`whatsapp_link_watch` / `signal_link_watch`) while the user can still scan.
 *
 * `active` is the panel's decision: true while a QR is on screen or the Link call is in flight, false when the
 * channel is idle (NotLinked, LinkExpired, LinkRefused), Linked or Connected. Beyond `active`, the lease is held only
 * while the page is visible (`document.visibilityState`): hidden (including the app backgrounding) releases it once
 * and stops the interval; visible again renews at once and resumes the cadence if still active.
 *
 * Sends `watch(true)` immediately when the lease starts, then every {@link LINK_WATCH_INTERVAL_MS}; `watch(false)`
 * exactly once when it ends (inactive, hidden or unmount). Never starts pairing: that is the Link button's job.
 * A failing call is dropped silently; the next renewal or the engine's own expiry settles it.
 */
export function useLinkWatch(watch: (watching: boolean) => Promise<unknown>, active: boolean): void {
  const latest = useRef(watch)
  useEffect(() => {
    latest.current = watch
  })

  useEffect(() => {
    if (!active) return
    let timer: ReturnType<typeof setInterval> | null = null
    const send = (watching: boolean) => {
      try {
        void Promise.resolve(latest.current(watching)).catch(() => undefined)
      } catch {
        // A synchronous failure is as harmless as a rejected call.
      }
    }
    const hold = () => {
      if (timer !== null) return
      send(true)
      timer = setInterval(() => send(true), LINK_WATCH_INTERVAL_MS)
    }
    const release = () => {
      if (timer === null) return
      clearInterval(timer)
      timer = null
      send(false)
    }
    const onVisibility = () => (document.visibilityState === 'visible' ? hold() : release())
    if (document.visibilityState === 'visible') hold()
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      document.removeEventListener('visibilitychange', onVisibility)
      release()
    }
  }, [active])
}
