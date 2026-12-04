// The noVNC session shared by the sandbox VM desktop (`VmDesktop`) and a cloud node's watchable desktop
// (`cloud/NodeDesktop`): one RFB on a canvas per access grant and attempt, reconnect with backoff, and the send-keys menu.
// Who may type (view-only) and what Take over means beyond that stay with each caller.
import type RFB from '@novnc/novnc'
import { Keyboard } from 'lucide-react'
import { type RefObject, useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { LinkDesktopChannel } from '@/link/desktop-channel'
import { useConnection } from '@/store/connection'

// X11 keysyms (noVNC's `core/input/keysym.js` is not on the package's export map).
const XK = { Control_L: 0xffe3, Alt_L: 0xffe9, Super_L: 0xffeb, Tab: 0xff09, F4: 0xffc1, Escape: 0xff1b, Print: 0xff61 }
const CHORDS: readonly [string, (r: RFB) => void][] = [
  ['Ctrl-Alt-Del', (r) => r.sendCtrlAltDel()],
  ['Alt-Tab', (r) => chord(r, [[XK.Alt_L, 'AltLeft']], [XK.Tab, 'Tab'])],
  ['Alt-F4', (r) => chord(r, [[XK.Alt_L, 'AltLeft']], [XK.F4, 'F4'])],
  ['Super (app menu)', (r) => r.sendKey(XK.Super_L, 'MetaLeft')],
  ['Escape', (r) => r.sendKey(XK.Escape, 'Escape')],
  ['Print Screen', (r) => r.sendKey(XK.Print, 'PrintScreen')],
]
function chord(r: RFB, mods: [number, string][], key: [number, string]) {
  for (const [k, c] of mods) r.sendKey(k, c, true)
  r.sendKey(key[0], key[1])
  for (const [k, c] of mods.reverse()) r.sendKey(k, c, false)
}

export type Conn = 'connecting' | 'connected' | 'reconnecting' | 'failed'
const RETRY_MS = [1000, 2000, 4000, 8000, 15000]
const MAX_CONSECUTIVE_FAILURES = 5
const NOVNC_DEFAULT_COMPRESSION_LEVEL = 2
const SCALE_COMPRESSION_LEVEL = 1

export type RfbAccess = { ws_url: string; password: string; engine?: string | null }
export type FitMode = 'scale' | 'resize'
export type UseRfbOptions = { fitMode?: FitMode }

export type Rfb = {
  /** The element the canvas mounts in. */
  box: RefObject<HTMLDivElement | null>
  rfb: RefObject<RFB | null>
  conn: Conn
  reason: string | null
  /** `1280×800`, from the framebuffer. */
  geometry: string
  desktopName: string
  reconnect: () => void
}

/**
 * One RFB per access grant and attempt; the cleanup disconnects and drops the canvas.
 * - `fitMode: 'resize'` (default, used by `VmDesktop`): `scaleViewport: false`, `resizeSession: fit` (the box's size is
 *   the guest's geometry).
 * - `fitMode: 'scale'` (used by `NodeDesktop`): `scaleViewport: fit`, `resizeSession: false`, `compressionLevel: 1`
 *   (keeps the remote framebuffer at a fixed size while scaling the canvas to fit the viewport, with lower server-side
 *   zlib effort and default `qualityLevel`).
 * `clipViewport: false`, `showDotCursor: true`. `viewOnly`, `fit`, and `fitMode` are pushed without a reconnect. A
 * dropped socket retries with backoff up to `MAX_CONSECUTIVE_FAILURES` before entering `failed` (or immediately on
 * permanent errors such as server rejection, unsupported engine mode, or security failure).
 */
export function useRfb(
  access: RfbAccess | null | undefined,
  viewOnly: boolean,
  fit: boolean,
  options?: UseRfbOptions,
): Rfb {
  const fitMode: FitMode = options?.fitMode ?? 'resize'
  const box = useRef<HTMLDivElement>(null)
  const rfb = useRef<RFB | null>(null)
  const client = useConnection((s) => s.client)
  const linkEngine = client && !client.loopback ? client.linkEngine : null
  const [conn, setConn] = useState<Conn>('connecting')
  const [attempt, setAttempt] = useState(0)
  const [reason, setReason] = useState<string | null>(null)
  const [geometry, setGeometry] = useState('')
  const [desktopName, setDesktopName] = useState('')
  const consecutiveFailures = useRef(0)
  const prevAccess = useRef<RfbAccess | null | undefined>(access)
  const prevViewOnly = useRef(viewOnly)
  // The latest `viewOnly` / `fit` / `fitMode`, for a session that connects after noVNC loads.
  const latest = useRef({ viewOnly, fit, fitMode })
  latest.current = { viewOnly, fit, fitMode }

  useEffect(() => {
    const target = box.current
    if (!target || !access) return
    if (prevAccess.current !== access) {
      prevAccess.current = access
      consecutiveFailures.current = 0
      setReason(null)
    }
    setConn(consecutiveFailures.current === 0 ? 'connecting' : 'reconnecting')
    let r: RFB | null = null
    let ro: ResizeObserver | null = null
    let mo: MutationObserver | null = null
    let timer: number | undefined
    let dead = false
    let connected = false
    let permanentError: string | null = null
    let channel: LinkDesktopChannel | null = null
    // noVNC is loaded on first use: it reads `window` at import, and most screens that can open a desktop never do.
    void import('@novnc/novnc').then(({ default: Rfb }) => {
      if (dead) return
      let source: string | WebSocket
      if (linkEngine) {
        channel = new LinkDesktopChannel(linkEngine, access.engine ?? null)
        source = channel as unknown as WebSocket
      } else {
        source = access.ws_url
      }
      const s = new Rfb(target, source, { credentials: { password: access.password } })
      r = s
      const cur = latest.current
      s.clipViewport = false
      s.showDotCursor = true
      s.background = 'transparent'
      // Set `viewOnly` before `resizeSession` so noVNC's `_requestRemoteResize()` sees the right `_viewOnly`.
      s.viewOnly = cur.viewOnly
      if (cur.fitMode === 'scale') {
        s.resizeSession = false
        s.scaleViewport = cur.fit
        s.compressionLevel = SCALE_COMPRESSION_LEVEL
      } else {
        s.scaleViewport = false
        s.resizeSession = cur.fit
      }
      // The framebuffer size is the canvas's own width/height (unscaled): watch both layout resize and attribute
      // updates so geometry stays accurate when `scaleViewport` holds the CSS box constant.
      const canvas = target.querySelector('canvas')
      const syncGeometry = () => {
        if (canvas && canvas.width > 0) setGeometry(`${canvas.width}×${canvas.height}`)
      }
      s.addEventListener('connect', () => {
        connected = true
        consecutiveFailures.current = 0
        setConn('connected')
        setReason(null)
        syncGeometry()
      })
      s.addEventListener('securityfailure', (e) => {
        const msg = e.detail.reason ?? `security failure ${e.detail.status}`
        permanentError = msg
        setReason(msg)
      })
      s.addEventListener('desktopname', (e) => setDesktopName(e.detail.name))
      s.addEventListener('disconnect', () => {
        if (dead) return
        const channelFailure = channel?.failure ?? null
        if (permanentError || channelFailure?.permanent) {
          setReason(permanentError ?? channelFailure?.reason ?? 'Could not connect to desktop')
          setConn('failed')
          return
        }
        if (channelFailure?.reason) {
          setReason(channelFailure.reason)
        }
        if (!connected) {
          consecutiveFailures.current += 1
          if (consecutiveFailures.current >= MAX_CONSECUTIVE_FAILURES) {
            setReason((prev) => channelFailure?.reason ?? prev ?? 'Could not connect to desktop')
            setConn('failed')
            return
          }
        } else {
          consecutiveFailures.current = 0
        }
        setConn('reconnecting')
        const delayIdx = Math.min(Math.max(0, consecutiveFailures.current - 1), RETRY_MS.length - 1)
        timer = window.setTimeout(() => setAttempt((n) => n + 1), RETRY_MS[delayIdx])
      })
      rfb.current = s
      if (canvas) {
        ro = new ResizeObserver(syncGeometry)
        ro.observe(canvas)
        if (typeof MutationObserver !== 'undefined') {
          mo = new MutationObserver(syncGeometry)
          mo.observe(canvas, { attributes: true, attributeFilter: ['width', 'height'] })
        }
        syncGeometry()
      }
    })
    return () => {
      dead = true
      clearTimeout(timer)
      ro?.disconnect()
      mo?.disconnect()
      rfb.current = null
      r?.disconnect()
      channel?.close()
    }
  }, [access, attempt, linkEngine])
  useEffect(() => {
    const s = rfb.current
    const wasViewOnly = prevViewOnly.current
    prevViewOnly.current = viewOnly
    if (!s) return
    // Set `viewOnly` before `resizeSession`: noVNC ignores `_requestRemoteResize()` while `_viewOnly` is true.
    s.viewOnly = viewOnly
    s.showDotCursor = true
    if (fitMode === 'scale') {
      s.resizeSession = false
      s.scaleViewport = fit
      s.compressionLevel = SCALE_COMPRESSION_LEVEL
    } else {
      s.scaleViewport = false
      if (s.compressionLevel !== NOVNC_DEFAULT_COMPRESSION_LEVEL) {
        s.compressionLevel = NOVNC_DEFAULT_COMPRESSION_LEVEL
      }
      if (wasViewOnly && !viewOnly && fit) {
        // Re-trigger remote resize now that input is enabled.
        s.resizeSession = false
        s.resizeSession = fit
      } else {
        s.resizeSession = fit
      }
    }
    if (wasViewOnly && !viewOnly) {
      s.focus()
    }
  }, [viewOnly, fit, fitMode])

  return {
    box,
    rfb,
    conn,
    reason,
    geometry,
    desktopName,
    reconnect: () => {
      consecutiveFailures.current = 0
      setReason(null)
      setAttempt((n) => n + 1)
    },
  }
}

/** The keyboard menu: chords a browser cannot pass through (Ctrl-Alt-Del, Alt-Tab, …). */
export function SendKeysMenu({ rfb, disabled }: { rfb: RefObject<RFB | null>; disabled: boolean }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button size="icon-xs" variant="ghost" aria-label="Send keys">
          <Keyboard />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {CHORDS.map(([label, send]) => (
          <DropdownMenuItem key={label} disabled={disabled} onSelect={() => rfb.current && send(rfb.current)}>
            {label}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
