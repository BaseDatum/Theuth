import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type MouseEvent } from 'react'
import { Container } from '@videojs/react'
import { Video, VideoPlayer, usePlayer } from '@videojs/react/video'
import {
  AppWindow,
  Captions,
  ChevronLeft,
  ChevronRight,
  Maximize2,
  MessageSquarePlus,
  Minimize2,
  Pause,
  Play,
  Repeat,
  Send,
  Sparkles,
  Volume2,
  VolumeX,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { notify as toast } from '@/lib/notify'
import { canPopout, openPopout } from '@/lib/popout'
import { isPrivate } from '@/lib/private'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { AnnotationBridge } from './AnnotationBridge'
import { findActiveCues, parseCaptionsContent, type ParsedCaptionCue } from './captions'
import {
  checkAbLoopWrap,
  clampRate,
  clampVolume,
  computeFrameStepMs,
  DEFAULT_FPS,
  dispatchMediaControl,
  type MediaControlTarget,
} from './dispatcher'
import { captureVideoFramePng, ScrubThumbnailGenerator } from './thumbnails'
import {
  fetchCaptionText,
  loadMediaNotes,
  persistMediaNotes,
  saveSnapshotPng,
  sendMediaFeedback,
  sendMediaReply,
  subscribeMediaControl,
  subscribeMediaNotes,
  useMediaUrl,
} from './transport'
import {
  extractMediaMeta,
  formatTimeMs,
  type AgentHighlight,
  type MediaLoopState,
  type MediaMeta,
  type MediaNote,
  type MediaPlaybackState,
  type MediaRegion,
} from './types'

const SPEED_OPTIONS = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 2] as const

export interface VideoCardProps {
  artifact: Artifact
  meta?: Partial<MediaMeta>
  /** Compact layout inside a chat message card vs full-size inside ArtifactView. */
  compact?: boolean
  /** Fill parent height in Viewer / popout. */
  fill?: boolean
  className?: string
}

export function VideoCard(props: VideoCardProps) {
  return (
    <VideoPlayer>
      <VideoCardInner {...props} />
    </VideoPlayer>
  )
}

function VideoCardInner({ artifact, meta: explicitMeta, compact = false, fill = false, className }: VideoCardProps) {
  const api = useApi()
  // Connect to Video.js 10 player store context.
  const playerStore = usePlayer()
  const meta = useMemo(() => extractMediaMeta(artifact, explicitMeta), [artifact, explicitMeta])
  const src = useMediaUrl(meta.path, meta.mime, artifact.session)
  const posterUrl = useMediaUrl(meta.poster ?? null, 'image/png', artifact.session)

  const containerRef = useRef<HTMLDivElement>(null)
  const videoRef = useRef<HTMLVideoElement>(null)
  const scrubRef = useRef<HTMLDivElement>(null)
  const thumbGenRef = useRef<ScrubThumbnailGenerator | null>(null)
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  const [playing, setPlaying] = useState(false)
  const [timeMs, setTimeMs] = useState(0)
  const [durationMs, setDurationMs] = useState<number>(meta.duration_ms ?? 0)
  const [rate, setRate] = useState(1)
  const [muted, setMuted] = useState(false)
  const [volume, setVolume] = useState(1)
  const [loop, setLoop] = useState<MediaLoopState>({ mode: 'off' })
  const [abAnchorMs, setAbAnchorMs] = useState<number | null>(null)
  const [fullscreen, setFullscreen] = useState(false)
  const [regions, setRegions] = useState<MediaRegion[]>([])
  const [notes, setNotes] = useState<MediaNote[]>([])
  const [selectedNote, setSelectedNote] = useState<MediaNote | null>(null)
  const [sendingFeedback, setSendingFeedback] = useState(false)

  // Captions state (parsed via media-captions)
  const tracks = meta.captions ?? []
  const [activeCaptionLang, setActiveCaptionLang] = useState<string | null>(null)
  const [captionCues, setCaptionCues] = useState<ParsedCaptionCue[]>([])

  // Hover scrub preview state (canvas-generated thumbnails)
  const [hoverInfo, setHoverInfo] = useState<{ pct: number; timeMs: number; thumb: string | null } | null>(null)

  // Paused-frame annotation overlay
  const [annotating, setAnnotating] = useState(false)
  const [annotationFrame, setAnnotationFrame] = useState<{ dataUrl: string; width: number; height: number } | null>(null)

  // Visible highlight badge when driven by an agent
  const [agentHighlight, setAgentHighlight] = useState<AgentHighlight | null>(null)

  const fps = meta.fps && meta.fps > 0 ? meta.fps : DEFAULT_FPS
  const cardId = artifact.call_id || artifact.id
  const canPop = canPopout() && !isPrivate(artifact.session)

  // Keep a ref of latest state for the agent control dispatcher.
  const liveStateRef = useRef<MediaPlaybackState>({
    time_ms: 0,
    duration_ms: meta.duration_ms ?? null,
    playing: false,
    rate: 1,
    muted: false,
    volume: 1,
    loop: { mode: 'off' },
    captions: null,
    zoom: 1,
    regions: [],
    annotations: [],
  })
  liveStateRef.current = {
    time_ms: timeMs,
    duration_ms: durationMs > 0 ? durationMs : null,
    playing,
    rate,
    muted,
    volume,
    loop,
    captions: activeCaptionLang,
    zoom: 1,
    regions,
    annotations: notes,
  }

  const triggerAgentHighlight = useCallback((action: string, label: string) => {
    if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current)
    setAgentHighlight({ id: Date.now(), action, label, at: Date.now() })
    highlightTimerRef.current = setTimeout(() => {
      setAgentHighlight(null)
    }, 1800)
  }, [])

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current)
    }
  }, [])

  // Initialize hidden <video> canvas thumbnail generator when src resolves.
  useEffect(() => {
    if (!src) return
    const gen = new ScrubThumbnailGenerator(src, { maxWidth: 160, maxHeight: 90, maxEntries: 64 })
    thumbGenRef.current = gen
    return () => {
      gen.destroy()
      if (thumbGenRef.current === gen) thumbGenRef.current = null
    }
  }, [src])

  // Load persisted notes and subscribe to agent-added note pushes.
  useEffect(() => {
    let live = true
    void loadMediaNotes(api, artifact).then((loaded) => {
      if (live && loaded.length > 0) setNotes(loaded)
    })
    const off = subscribeMediaNotes([artifact.call_id, artifact.id], (incoming) => {
      setNotes((prev) => {
        const byId = new Map(prev.map((n) => [n.id, n]))
        for (const n of incoming) byId.set(n.id, n)
        return Array.from(byId.values())
      })
      triggerAgentHighlight('notes', `Agent: added ${incoming.length} note${incoming.length === 1 ? '' : 's'}`)
    })
    return () => {
      live = false
      off()
    }
  }, [api, artifact, triggerAgentHighlight])

  // Parse selected caption track with media-captions.
  useEffect(() => {
    if (!activeCaptionLang) {
      setCaptionCues([])
      return
    }
    const track = tracks.find((t) => t.lang === activeCaptionLang)
    if (!track) {
      setCaptionCues([])
      return
    }
    let live = true
    void fetchCaptionText(api, track.path, artifact.session).then(async (raw) => {
      if (!live || !raw) return
      const parsed = await parseCaptionsContent(raw, { path: track.path })
      if (live) setCaptionCues(parsed.cues)
    })
    return () => {
      live = false
    }
  }, [activeCaptionLang, tracks, api, artifact.session])

  // Sync fullscreen status from browser events.
  useEffect(() => {
    const onFs = () => {
      setFullscreen(Boolean(document.fullscreenElement && document.fullscreenElement === containerRef.current))
    }
    document.addEventListener('fullscreenchange', onFs)
    return () => document.removeEventListener('fullscreenchange', onFs)
  }, [])

  // Tight A-B loop polling while playing so loop boundaries don't overshoot between coarse timeupdate events.
  useEffect(() => {
    if (!playing || loop.mode !== 'ab') return
    let raf = 0
    const tick = () => {
      const v = videoRef.current
      if (v) {
        const currentMs = Math.round(v.currentTime * 1000)
        const wrapTo = checkAbLoopWrap(currentMs, loop)
        if (wrapTo !== null) {
          v.currentTime = wrapTo / 1000
          setTimeMs(wrapTo)
        }
      }
      raf = requestAnimationFrame(tick)
    }
    raf = requestAnimationFrame(tick)
    return () => cancelAnimationFrame(raf)
  }, [playing, loop])

  // Direct player imperative helpers (shared by UI controls, hotkeys, and agent dispatcher).
  const doPlay = useCallback(async () => {
    const v = videoRef.current
    if (!v) return
    setAnnotating(false)
    await v.play()
  }, [])

  const doPause = useCallback(() => {
    videoRef.current?.pause()
  }, [])

  const doSeek = useCallback((ms: number) => {
    const v = videoRef.current
    if (!v) return
    const clamped = durationMs > 0 ? Math.max(0, Math.min(durationMs, ms)) : Math.max(0, ms)
    v.currentTime = clamped / 1000
    setTimeMs(Math.round(clamped))
  }, [durationMs])

  const doStepFrames = useCallback((n: number) => {
    const v = videoRef.current
    if (!v) return
    v.pause()
    const current = Math.round(v.currentTime * 1000)
    const nextMs = computeFrameStepMs(current, n, fps, durationMs > 0 ? durationMs : null)
    v.currentTime = nextMs / 1000
    setTimeMs(nextMs)
  }, [fps, durationMs])

  const doSetRate = useCallback((nextRate: number) => {
    const clamped = clampRate(nextRate)
    if (videoRef.current) videoRef.current.playbackRate = clamped
    setRate(clamped)
  }, [])

  const doSetMuted = useCallback((nextMuted: boolean) => {
    if (videoRef.current) videoRef.current.muted = nextMuted
    setMuted(nextMuted)
  }, [])

  const doSetVolume = useCallback((nextVol: number) => {
    const clamped = clampVolume(nextVol)
    if (videoRef.current) {
      videoRef.current.volume = clamped
      if (clamped > 0 && videoRef.current.muted) {
        videoRef.current.muted = false
        setMuted(false)
      }
    }
    setVolume(clamped)
  }, [])

  const doSetLoop = useCallback((nextLoop: MediaLoopState) => {
    setLoop(nextLoop)
    if (videoRef.current) {
      videoRef.current.loop = nextLoop.mode === 'all'
    }
    if (nextLoop.mode !== 'ab') {
      setAbAnchorMs(null)
    }
  }, [])

  const toggleFullscreen = useCallback(async () => {
    const el = containerRef.current
    if (!el) return
    try {
      if (document.fullscreenElement === el) {
        await document.exitFullscreen()
      } else {
        await el.requestFullscreen()
      }
    } catch {
      // Ignore fullscreen denial.
    }
  }, [])

  const openAnnotationAtCurrentFrame = useCallback(async () => {
    const v = videoRef.current
    if (!v) return
    v.pause()
    setTimeMs(Math.round(v.currentTime * 1000))
    try {
      const snap = await captureVideoFramePng(v)
      setAnnotationFrame({ dataUrl: snap.dataUrl, width: snap.width, height: snap.height })
    } catch {
      setAnnotationFrame(null)
    }
    setAnnotating(true)
  }, [])

  // Subscribe to `media:control` events for this card and reply with `media:reply`.
  useEffect(() => {
    const target: MediaControlTarget = {
      kind: 'video',
      fps,
      play: doPlay,
      pause: doPause,
      seek: doSeek,
      setRate: doSetRate,
      setLoop: doSetLoop,
      setMuted: doSetMuted,
      setVolume: doSetVolume,
      setCaptions: (lang) => {
        if (lang === null) {
          setActiveCaptionLang(null)
          return true
        }
        const match = tracks.find(
          (t) => t.lang.toLowerCase() === lang.toLowerCase() || t.label.toLowerCase() === lang.toLowerCase(),
        )
        if (!match) return false
        setActiveCaptionLang(match.lang)
        return true
      },
      addRegion: (r) => {
        const created: MediaRegion = {
          id: r.id ?? `reg-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
          a_ms: r.a_ms,
          b_ms: r.b_ms,
          label: r.label,
          author: r.author ?? 'agent',
        }
        setRegions((prev) => [...prev.filter((x) => x.id !== created.id), created])
        return created
      },
      captureSnapshot: async () => {
        const v = videoRef.current
        if (!v) throw new Error('video element not mounted')
        const snap = await captureVideoFramePng(v)
        return await saveSnapshotPng(api, snap.blob, cardId, artifact.session)
      },
      getState: () => liveStateRef.current,
      onAgentAction: triggerAgentHighlight,
    }

    return subscribeMediaControl([artifact.call_id, artifact.id], async (event) => {
      const reply = await dispatchMediaControl(event, target)
      await sendMediaReply(reply, event.session ?? artifact.session)
    })
  }, [
    api,
    artifact.call_id,
    artifact.id,
    artifact.session,
    cardId,
    doPause,
    doPlay,
    doSeek,
    doSetLoop,
    doSetMuted,
    doSetRate,
    doSetVolume,
    fps,
    tracks,
    triggerAgentHighlight,
  ])

  const activeCues = useMemo(
    () => (activeCaptionLang ? findActiveCues(captionCues, timeMs / 1000) : []),
    [activeCaptionLang, captionCues, timeMs],
  )

  // Scrubber mouse handlers (click/drag seek + hover thumbnail preview).
  const scrubTimeAtClientX = (clientX: number): { pct: number; ms: number } | null => {
    const bar = scrubRef.current
    if (!bar || durationMs <= 0) return null
    const rect = bar.getBoundingClientRect()
    const pct = Math.max(0, Math.min(1, (clientX - rect.left) / Math.max(1, rect.width)))
    return { pct, ms: Math.round(pct * durationMs) }
  }

  const onScrubMove = (e: MouseEvent<HTMLDivElement>) => {
    const hit = scrubTimeAtClientX(e.clientX)
    if (!hit) return
    const gen = thumbGenRef.current
    const durSec = durationMs / 1000
    const immediate = gen?.peek(hit.ms / 1000, durSec) ?? null
    setHoverInfo((prev) => ({
      pct: hit.pct,
      timeMs: hit.ms,
      thumb: immediate ?? prev?.thumb ?? null,
    }))
    if (!immediate && gen) {
      const requestedMs = hit.ms
      void gen.request(requestedMs / 1000, durSec).then((url) => {
        if (!url) return
        setHoverInfo((cur) => (cur && Math.abs(cur.timeMs - requestedMs) < 1200 ? { ...cur, thumb: url } : cur))
      })
    }
  }

  const onScrubClick = (e: MouseEvent<HTMLDivElement>) => {
    e.stopPropagation()
    const hit = scrubTimeAtClientX(e.clientX)
    if (hit) doSeek(hit.ms)
  }

  // A-B loop helpers
  const setPointA = () => {
    setAbAnchorMs(timeMs)
    if (loop.mode === 'ab' && loop.b_ms > timeMs) {
      doSetLoop({ mode: 'ab', a_ms: timeMs, b_ms: loop.b_ms })
    }
  }

  const setPointB = () => {
    const a = abAnchorMs ?? (loop.mode === 'ab' ? loop.a_ms : 0)
    if (timeMs > a) {
      doSetLoop({ mode: 'ab', a_ms: a, b_ms: timeMs })
    } else if (a > timeMs) {
      doSetLoop({ mode: 'ab', a_ms: timeMs, b_ms: a })
    }
  }

  const cycleLoop = () => {
    if (loop.mode === 'off') doSetLoop({ mode: 'all' })
    else doSetLoop({ mode: 'off' })
  }

  const cycleCaptions = () => {
    if (tracks.length === 0) return
    if (!activeCaptionLang) {
      setActiveCaptionLang(tracks[0]?.lang ?? null)
      return
    }
    const idx = tracks.findIndex((t) => t.lang === activeCaptionLang)
    const next = tracks[idx + 1]
    setActiveCaptionLang(next ? next.lang : null)
  }

  const handleNotesChange = (nextNotes: MediaNote[]) => {
    setNotes(nextNotes)
    const newest = nextNotes[nextNotes.length - 1] ?? null
    if (newest) setSelectedNote(newest)
    void persistMediaNotes(api, artifact, nextNotes)
  }

  const handleSendFeedback = async () => {
    if (notes.length === 0 || sendingFeedback) return
    setSendingFeedback(true)
    try {
      await sendMediaFeedback(api, artifact.session, cardId, notes)
      toast.success(`Sent ${notes.length} note${notes.length === 1 ? '' : 's'} to agent`)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'Failed to send feedback')
    } finally {
      setSendingFeedback(false)
    }
  }

  // Keyboard shortcuts when the player card has focus.
  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const tag = (e.target as HTMLElement | null)?.tagName
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return

    switch (e.key) {
      case ' ':
      case 'k':
      case 'K':
        e.preventDefault()
        if (playing) doPause()
        else void doPlay()
        break
      case ',':
        e.preventDefault()
        doStepFrames(-1)
        break
      case '.':
        e.preventDefault()
        doStepFrames(1)
        break
      case 'ArrowLeft':
        e.preventDefault()
        doSeek(timeMs - (e.shiftKey ? 1000 : 5000))
        break
      case 'ArrowRight':
        e.preventDefault()
        doSeek(timeMs + (e.shiftKey ? 1000 : 5000))
        break
      case 'ArrowUp':
        e.preventDefault()
        doSetVolume(volume + 0.1)
        break
      case 'ArrowDown':
        e.preventDefault()
        doSetVolume(volume - 0.1)
        break
      case 'm':
      case 'M':
        e.preventDefault()
        doSetMuted(!muted)
        break
      case 'l':
      case 'L':
        e.preventDefault()
        cycleLoop()
        break
      case '[':
        e.preventDefault()
        setPointA()
        break
      case ']':
        e.preventDefault()
        setPointB()
        break
      case '\\':
        e.preventDefault()
        doSetLoop({ mode: 'off' })
        break
      case 'c':
      case 'C':
        e.preventDefault()
        cycleCaptions()
        break
      case 'f':
      case 'F':
        e.preventDefault()
        void toggleFullscreen()
        break
      case '<': {
        e.preventDefault()
        const idx = SPEED_OPTIONS.findIndex((s) => s >= rate)
        doSetRate(SPEED_OPTIONS[Math.max(0, (idx === -1 ? SPEED_OPTIONS.length : idx) - 1)] ?? 0.5)
        break
      }
      case '>': {
        e.preventDefault()
        const idx = SPEED_OPTIONS.findIndex((s) => s > rate)
        doSetRate(SPEED_OPTIONS[idx === -1 ? SPEED_OPTIONS.length - 1 : idx] ?? 2)
        break
      }
      default:
        break
    }
  }

  const progressPct = durationMs > 0 ? Math.max(0, Math.min(100, (timeMs / durationMs) * 100)) : 0
  const abLeftPct = loop.mode === 'ab' && durationMs > 0 ? (loop.a_ms / durationMs) * 100 : null
  const abWidthPct = loop.mode === 'ab' && durationMs > 0 ? ((loop.b_ms - loop.a_ms) / durationMs) * 100 : null

  return (
    <Container
      ref={containerRef}
      tabIndex={0}
      data-videojs-store={playerStore ? 'attached' : 'none'}
      onKeyDown={onKeyDown}
      onClick={(e) => e.stopPropagation()}
      className={cn(
        'group/player relative flex flex-col overflow-hidden rounded-xl border bg-[var(--bg-layer-1)] text-[var(--fg-primary)] outline-none transition-shadow',
        agentHighlight
          ? 'border-[var(--fg-accent)] ring-2 ring-[var(--fg-accent)]/40'
          : 'border-[var(--border-subtle)] focus-visible:border-[var(--fg-accent)]',
        fill ? 'h-full min-h-0' : compact ? 'w-full max-w-2xl' : 'w-full',
        className,
      )}
    >
      {/* Video stage */}
      <div
        className={cn(
          'relative flex items-center justify-center overflow-hidden bg-black/95',
          fill ? 'min-h-0 flex-1' : compact ? 'aspect-video max-h-[340px]' : 'aspect-video max-h-[540px]',
        )}
      >
        {src === null ? (
          <div className="size-full animate-pulse bg-[var(--bg-layer-2)]" />
        ) : src === '' ? (
          <div className="p-4 text-xs text-[var(--status-danger-fg)]">Could not load {artifact.name}</div>
        ) : (
          <Video
            ref={videoRef}
            src={src}
            poster={posterUrl || undefined}
            playsInline
            preload="metadata"
            crossOrigin="anonymous"
            onClick={() => (playing ? doPause() : void doPlay())}
            onLoadedMetadata={(e) => {
              const d = e.currentTarget.duration
              if (Number.isFinite(d) && d > 0) setDurationMs(Math.round(d * 1000))
            }}
            onTimeUpdate={(e) => {
              const curMs = Math.round(e.currentTarget.currentTime * 1000)
              setTimeMs(curMs)
              const wrap = checkAbLoopWrap(curMs, loop)
              if (wrap !== null) {
                e.currentTarget.currentTime = wrap / 1000
                setTimeMs(wrap)
              }
            }}
            onPlay={() => setPlaying(true)}
            onPause={() => setPlaying(false)}
            onEnded={() => {
              if (loop.mode === 'all' && videoRef.current) {
                videoRef.current.currentTime = 0
                void videoRef.current.play()
              } else {
                setPlaying(false)
              }
            }}
            onRateChange={(e) => setRate(e.currentTarget.playbackRate)}
            onVolumeChange={(e) => {
              setMuted(e.currentTarget.muted)
              setVolume(e.currentTarget.volume)
            }}
            className="size-full cursor-pointer object-contain"
          />
        )}

        {/* Agent action highlight badge */}
        {agentHighlight && (
          <div
            role="status"
            className="pointer-events-none absolute top-2.5 left-2.5 z-10 flex items-center gap-1.5 rounded-full border border-[var(--fg-accent)] bg-[var(--bg-layer-1)]/92 px-2.5 py-1 text-[11px] font-medium text-[var(--fg-accent)] shadow-sm backdrop-blur-sm"
          >
            <Sparkles className="size-3" />
            <span>{agentHighlight.label}</span>
          </div>
        )}

        {/* Parsed VTT/SRT Captions overlay */}
        {activeCues.length > 0 && (
          <div className="pointer-events-none absolute inset-x-4 bottom-3 z-10 flex flex-col items-center gap-1 text-center">
            {activeCues.map((cue) => (
              <span
                key={cue.id}
                className="max-w-[90%] whitespace-pre-line rounded-md bg-black/78 px-2.5 py-1 text-xs leading-snug text-white shadow"
              >
                {cue.text}
              </span>
            ))}
          </div>
        )}

        {/* Paused-frame annotation overlay (delegates to Lane C's AnnotationLayer) */}
        {annotating && (
          <AnnotationBridge
            cardId={cardId}
            session={artifact.session}
            tMs={timeMs}
            frameDataUrl={annotationFrame?.dataUrl ?? null}
            frameWidth={annotationFrame?.width}
            frameHeight={annotationFrame?.height}
            notes={notes}
            onNotesChange={handleNotesChange}
            onClose={() => setAnnotating(false)}
          />
        )}
      </div>

      {/* Scrubber with canvas preview thumbnail, A-B range, regions, and MediaNote pins */}
      <div className="relative px-3 pt-2.5 pb-1">
        {hoverInfo && durationMs > 0 && (
          <div
            style={{ left: `${Math.max(12, Math.min(88, hoverInfo.pct * 100))}%` }}
            className="pointer-events-none absolute bottom-full z-20 mb-1.5 -translate-x-1/2 overflow-hidden rounded-lg border border-[var(--border-default)] bg-[var(--bg-elevated)] shadow-lg"
          >
            {hoverInfo.thumb ? (
              <img src={hoverInfo.thumb} alt="" className="block h-[72px] w-[128px] object-cover" />
            ) : (
              <div className="flex h-[54px] w-[96px] items-center justify-center bg-[var(--bg-layer-2)] text-[10px] text-[var(--fg-tertiary)]">
                {formatTimeMs(hoverInfo.timeMs, true)}
              </div>
            )}
            <div className="bg-[var(--bg-layer-1)] px-1.5 py-0.5 text-center font-mono text-[10px] text-[var(--fg-secondary)]">
              {formatTimeMs(hoverInfo.timeMs, true)}
            </div>
          </div>
        )}

        <div
          ref={scrubRef}
          role="slider"
          aria-label="Video timeline"
          aria-valuemin={0}
          aria-valuemax={durationMs}
          aria-valuenow={timeMs}
          onMouseMove={onScrubMove}
          onMouseLeave={() => setHoverInfo(null)}
          onClick={onScrubClick}
          className="relative flex h-4 cursor-pointer items-center"
        >
          <div className="relative h-1.5 w-full overflow-visible rounded-full bg-[var(--bg-layer-2)]">
            {/* Regions */}
            {durationMs > 0 &&
              regions.map((r) => {
                const left = (r.a_ms / durationMs) * 100
                const width = Math.max(0.8, ((r.b_ms - r.a_ms) / durationMs) * 100)
                return (
                  <div
                    key={r.id}
                    title={r.label ? `${r.label} (${formatTimeMs(r.a_ms)}–${formatTimeMs(r.b_ms)})` : `${formatTimeMs(r.a_ms)}–${formatTimeMs(r.b_ms)}`}
                    style={{ left: `${left}%`, width: `${width}%` }}
                    className="absolute inset-y-0 rounded-full bg-[var(--status-info-fg)]/45"
                  />
                )
              })}

            {/* A-B loop range */}
            {abLeftPct !== null && abWidthPct !== null && (
              <div
                style={{ left: `${abLeftPct}%`, width: `${Math.max(0.6, abWidthPct)}%` }}
                className="absolute inset-y-0 rounded-full bg-[var(--share-amber)]/55"
              />
            )}

            {/* Played fill */}
            <div
              style={{ width: `${progressPct}%` }}
              className="absolute inset-y-0 left-0 rounded-full bg-[var(--fg-accent)]"
            />

            {/* Pending A anchor */}
            {abAnchorMs !== null && durationMs > 0 && (
              <div
                style={{ left: `${(abAnchorMs / durationMs) * 100}%` }}
                title={`Loop A: ${formatTimeMs(abAnchorMs, true)}`}
                className="absolute -top-1 size-3.5 -translate-x-1/2 rounded-full border-2 border-[var(--bg-layer-1)] bg-[var(--share-amber)]"
              />
            )}

            {/* MediaNote timeline pins */}
            {durationMs > 0 &&
              notes.map((n) => {
                if (typeof n.t_ms !== 'number') return null
                const left = Math.max(0, Math.min(100, (n.t_ms / durationMs) * 100))
                return (
                  <button
                    key={n.id}
                    type="button"
                    title={`${n.author === 'agent' ? 'Agent' : 'User'} @ ${formatTimeMs(n.t_ms, true)}: ${n.body.text}`}
                    onClick={(e) => {
                      e.stopPropagation()
                      doPause()
                      doSeek(n.t_ms!)
                      setSelectedNote(n)
                    }}
                    style={{ left: `${left}%` }}
                    className={cn(
                      'absolute -top-1.5 z-10 size-3 -translate-x-1/2 rounded-full border border-[var(--bg-layer-1)] shadow transition-transform hover:scale-125',
                      n.author === 'agent' ? 'bg-[var(--status-info-fg)]' : 'bg-[var(--status-danger-fg)]',
                    )}
                  />
                )
              })}

            {/* Playhead thumb */}
            <div
              style={{ left: `${progressPct}%` }}
              className="pointer-events-none absolute top-1/2 size-3 -translate-x-1/2 -translate-y-1/2 rounded-full bg-[var(--fg-accent)] shadow"
            />
          </div>
        </div>
      </div>

      {/* Controls bar */}
      <div className="flex flex-wrap items-center gap-1 px-2.5 pb-2 text-xs">
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label={playing ? 'Pause' : 'Play'}
          onClick={() => (playing ? doPause() : void doPlay())}
        >
          {playing ? <Pause className="size-3.5" /> : <Play className="size-3.5" />}
        </Button>

        {/* Frame step -1 / +1 */}
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          title="Previous frame (,)"
          aria-label="Previous frame"
          onClick={() => doStepFrames(-1)}
        >
          <ChevronLeft className="size-3.5" />
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          title="Next frame (.)"
          aria-label="Next frame"
          onClick={() => doStepFrames(1)}
        >
          <ChevronRight className="size-3.5" />
        </Button>

        {/* Timestamp */}
        <span className="px-1 font-mono text-[11px] tabular-nums text-[var(--fg-secondary)]">
          {formatTimeMs(timeMs)} / {formatTimeMs(durationMs)}
        </span>

        {/* Speed selector */}
        <select
          aria-label="Playback speed"
          value={rate}
          onChange={(e) => doSetRate(Number(e.target.value))}
          className="h-6 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-page)] px-1 font-mono text-[11px] text-[var(--fg-primary)] focus:border-[var(--fg-accent)] focus:outline-none"
        >
          {SPEED_OPTIONS.map((s) => (
            <option key={s} value={s}>
              {s}×
            </option>
          ))}
        </select>

        {/* Loop + A-B loop */}
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          title={loop.mode === 'all' ? 'Loop: on (l)' : loop.mode === 'ab' ? 'Loop: A-B active (l to clear)' : 'Loop: off (l)'}
          aria-label="Toggle loop"
          onClick={cycleLoop}
          className={cn(loop.mode !== 'off' && 'text-[var(--fg-accent)]')}
        >
          <Repeat className="size-3.5" />
        </Button>
        <div className="flex items-center gap-0.5 rounded-md border border-[var(--border-subtle)] px-1 py-0.5 text-[10px]">
          <button
            type="button"
            title="Set A loop start ([)"
            onClick={setPointA}
            className={cn(
              'rounded px-1 font-mono hover:bg-[var(--bg-layer-2)]',
              (abAnchorMs !== null || loop.mode === 'ab') && 'text-[var(--share-amber)] font-semibold',
            )}
          >
            A
          </button>
          <button
            type="button"
            title="Set B loop end (])"
            onClick={setPointB}
            className={cn(
              'rounded px-1 font-mono hover:bg-[var(--bg-layer-2)]',
              loop.mode === 'ab' && 'text-[var(--share-amber)] font-semibold',
            )}
          >
            B
          </button>
          {(loop.mode === 'ab' || abAnchorMs !== null) && (
            <button
              type="button"
              title="Clear A-B loop (\)"
              onClick={() => {
                setAbAnchorMs(null)
                doSetLoop({ mode: 'off' })
              }}
              className="rounded px-1 text-[var(--fg-tertiary)] hover:text-[var(--fg-primary)]"
            >
              ×
            </button>
          )}
        </div>

        <div className="ml-auto flex items-center gap-1">
          {/* Volume / Mute */}
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={muted ? 'Unmute' : 'Mute'}
            onClick={() => doSetMuted(!muted)}
          >
            {muted || volume === 0 ? <VolumeX className="size-3.5" /> : <Volume2 className="size-3.5" />}
          </Button>
          {!compact && (
            <input
              type="range"
              aria-label="Volume"
              min={0}
              max={1}
              step={0.05}
              value={muted ? 0 : volume}
              onChange={(e) => doSetVolume(Number(e.target.value))}
              className="h-1 w-14 accent-[var(--fg-accent)]"
            />
          )}

          {/* Captions selector */}
          {tracks.length > 0 && (
            <label className="flex items-center gap-0.5 rounded-md border border-[var(--border-subtle)] bg-[var(--bg-page)] px-1 py-0.5">
              <Captions
                className={cn('size-3', activeCaptionLang ? 'text-[var(--fg-accent)]' : 'text-[var(--fg-tertiary)]')}
              />
              <select
                aria-label="Captions"
                value={activeCaptionLang ?? 'off'}
                onChange={(e) => setActiveCaptionLang(e.target.value === 'off' ? null : e.target.value)}
                className="bg-transparent text-[11px] text-[var(--fg-primary)] focus:outline-none"
              >
                <option value="off">CC Off</option>
                {tracks.map((t) => (
                  <option key={t.lang} value={t.lang}>
                    {t.label || t.lang}
                  </option>
                ))}
              </select>
            </label>
          )}

          {/* Annotate paused frame */}
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            title="Annotate paused frame"
            aria-label="Annotate paused frame"
            onClick={() => void openAnnotationAtCurrentFrame()}
            className={cn(annotating && 'text-[var(--fg-accent)]')}
          >
            <MessageSquarePlus className="size-3.5" />
          </Button>

          {/* Pop-out window */}
          {canPop && (
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              title="Open in new window"
              aria-label="Open in new window"
              onClick={() => void openPopout({ kind: 'artifact', callId: artifact.call_id }).catch(() => {})}
            >
              <AppWindow className="size-3.5" />
            </Button>
          )}

          {/* Fullscreen */}
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            title={fullscreen ? 'Exit fullscreen (f)' : 'Fullscreen (f)'}
            aria-label={fullscreen ? 'Exit fullscreen' : 'Fullscreen'}
            onClick={() => void toggleFullscreen()}
          >
            {fullscreen ? <Minimize2 className="size-3.5" /> : <Maximize2 className="size-3.5" />}
          </Button>
        </div>
      </div>

      {/* Selected note pill or feedback footer */}
      {(selectedNote || notes.length > 0) && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-page)]/60 px-3 py-1.5 text-[11px]">
          <div className="min-w-0 flex-1 truncate text-[var(--fg-secondary)]">
            {selectedNote ? (
              <span>
                <strong className="font-medium text-[var(--fg-primary)]">
                  {selectedNote.author === 'agent' ? 'Agent' : 'Note'} @{' '}
                  {typeof selectedNote.t_ms === 'number' ? formatTimeMs(selectedNote.t_ms, true) : 'frame'}:
                </strong>{' '}
                {selectedNote.body.text}
              </span>
            ) : (
              <span>
                {notes.length} timeline {notes.length === 1 ? 'note' : 'notes'} — click a pin to inspect
              </span>
            )}
          </div>
          {notes.length > 0 && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={sendingFeedback}
              onClick={() => void handleSendFeedback()}
              className="h-6 gap-1 px-2 text-[11px]"
            >
              <Send className="size-3" />
              Send feedback to agent ({notes.length})
            </Button>
          )}
        </div>
      )}
    </Container>
  )
}
