import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent, type WheelEvent } from 'react'
import { useWavesurfer } from '@wavesurfer/react'
import RegionsPlugin from 'wavesurfer.js/plugins/regions'
import {
  BookmarkPlus,
  MessageSquarePlus,
  Pause,
  Play,
  Repeat,
  Send,
  Sparkles,
  Volume2,
  VolumeX,
  ZoomIn,
  ZoomOut,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import {
  checkAbLoopWrap,
  clampRate,
  clampVolume,
  clampZoom,
  dispatchMediaControl,
  type MediaControlTarget,
} from './dispatcher'
import { normalizePeaksForWaveSurfer } from './peaks'
import {
  fetchMediaPeaks,
  loadMediaNotes,
  persistMediaNotes,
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

const SPEED_OPTIONS = [0.5, 0.75, 1, 1.25, 1.5, 2] as const
const AB_REGION_ID = '__ab_loop_region__'

function readCssVar(name: string, fallback: string): string {
  if (typeof window === 'undefined' || typeof document === 'undefined') return fallback
  const val = getComputedStyle(document.documentElement).getPropertyValue(name).trim()
  return val || fallback
}

export interface AudioCardProps {
  artifact: Artifact
  meta?: Partial<MediaMeta>
  compact?: boolean
  fill?: boolean
  className?: string
}

export function AudioCard({ artifact, meta: explicitMeta, compact = false, fill = false, className }: AudioCardProps) {
  const api = useApi()
  const meta = useMemo(() => extractMediaMeta(artifact, explicitMeta), [artifact, explicitMeta])
  const src = useMediaUrl(meta.path, meta.mime, artifact.session)

  const containerRef = useRef<HTMLDivElement | null>(null)
  const regionsPluginRef = useRef<ReturnType<typeof RegionsPlugin.create> | null>(null)
  if (!regionsPluginRef.current) {
    regionsPluginRef.current = RegionsPlugin.create()
  }
  const plugins = useMemo(() => [regionsPluginRef.current!], [])

  const [precomputedPeaks, setPrecomputedPeaks] = useState<{ peaks: number[][]; durationSec?: number } | null>(null)
  const [peaksLoaded, setPeaksLoaded] = useState(!meta.peaks_url)
  const [durationMs, setDurationMs] = useState<number>(meta.duration_ms ?? 0)
  const [timeMs, setTimeMs] = useState(0)
  const [rate, setRate] = useState(1)
  const [muted, setMuted] = useState(false)
  const [volume, setVolume] = useState(1)
  const [loop, setLoop] = useState<MediaLoopState>({ mode: 'off' })
  const [abAnchorMs, setAbAnchorMs] = useState<number | null>(null)
  const [zoomFactor, setZoomFactor] = useState(1)
  const [regions, setRegions] = useState<MediaRegion[]>([])
  const [notes, setNotes] = useState<MediaNote[]>([])
  const [selectedNote, setSelectedNote] = useState<MediaNote | null>(null)
  const [noteInputOpen, setNoteInputOpen] = useState(false)
  const [noteDraft, setNoteDraft] = useState('')
  const [sendingFeedback, setSendingFeedback] = useState(false)
  const [agentHighlight, setAgentHighlight] = useState<AgentHighlight | null>(null)
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)

  const cardId = artifact.call_id || artifact.id

  // Fetch precomputed peaks JSON from MediaMeta.peaks_url when provided.
  useEffect(() => {
    if (!meta.peaks_url) {
      setPrecomputedPeaks(null)
      setPeaksLoaded(true)
      return
    }
    let live = true
    setPeaksLoaded(false)
    void fetchMediaPeaks(api, meta.peaks_url, artifact.session).then((payload) => {
      if (!live) return
      const normalized = normalizePeaksForWaveSurfer(payload)
      setPrecomputedPeaks(normalized)
      if (normalized?.durationSec && durationMs === 0) {
        setDurationMs(Math.round(normalized.durationSec * 1000))
      }
      setPeaksLoaded(true)
    })
    return () => {
      live = false
    }
  }, [api, meta.peaks_url, artifact.session]) // eslint-disable-line react-hooks/exhaustive-deps

  const themeColors = useMemo(
    () => ({
      waveColor: readCssVar('--fg-tertiary', '#8f7f6a'),
      progressColor: readCssVar('--fg-accent', '#1d5f82'),
      cursorColor: readCssVar('--fg-primary', '#1a1612'),
    }),
    [],
  )

  const { wavesurfer, isReady, isPlaying, currentTime } = useWavesurfer({
    container: containerRef,
    url: peaksLoaded && src ? src : undefined,
    peaks: precomputedPeaks?.peaks,
    duration: precomputedPeaks?.durationSec ?? (meta.duration_ms ? meta.duration_ms / 1000 : undefined),
    height: compact ? 52 : 84,
    barWidth: 2,
    barGap: 1.5,
    barRadius: 2,
    cursorWidth: 1.5,
    normalize: true,
    dragToSeek: true,
    autoScroll: true,
    autoCenter: true,
    waveColor: themeColors.waveColor,
    progressColor: themeColors.progressColor,
    cursorColor: themeColors.cursorColor,
    plugins,
  })

  // Keep current time and duration synced from WaveSurfer.
  useEffect(() => {
    const ms = Math.round(currentTime * 1000)
    setTimeMs(ms)
  }, [currentTime])

  // Latest state ref for agent dispatcher.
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
    playing: isPlaying,
    rate,
    muted,
    volume,
    loop,
    captions: null,
    zoom: zoomFactor,
    regions,
    annotations: notes,
  }

  const triggerAgentHighlight = useCallback((action: string, label: string) => {
    if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current)
    setAgentHighlight({ id: Date.now(), action, label, at: Date.now() })
    highlightTimerRef.current = setTimeout(() => setAgentHighlight(null), 1800)
  }, [])

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current) clearTimeout(highlightTimerRef.current)
    }
  }, [])

  // Wire WaveSurfer lifecycle & A-B loop wrap + full-clip loop.
  const loopRef = useRef(loop)
  loopRef.current = loop

  useEffect(() => {
    if (!wavesurfer) return
    const syncDuration = () => {
      const d = wavesurfer.getDuration()
      if (Number.isFinite(d) && d > 0) setDurationMs(Math.round(d * 1000))
    }
    const onTime = (sec: number) => {
      const ms = Math.round(sec * 1000)
      setTimeMs(ms)
      const wrapTo = checkAbLoopWrap(ms, loopRef.current)
      if (wrapTo !== null) {
        wavesurfer.setTime(wrapTo / 1000)
        setTimeMs(wrapTo)
      }
    }
    const onFinish = () => {
      if (loopRef.current.mode === 'all') {
        wavesurfer.setTime(0)
        void wavesurfer.play()
      } else if (loopRef.current.mode === 'ab') {
        wavesurfer.setTime(loopRef.current.a_ms / 1000)
        void wavesurfer.play()
      }
    }
    const unsubs = [
      wavesurfer.on('ready', syncDuration),
      wavesurfer.on('decode', syncDuration),
      wavesurfer.on('timeupdate', onTime),
      wavesurfer.on('finish', onFinish),
    ]
    if (isReady) syncDuration()
    return () => {
      for (const off of unsubs) off()
    }
  }, [wavesurfer, isReady])

  // Keep WaveSurfer RegionsPlugin in sync with user/agent regions + A-B loop overlay.
  useEffect(() => {
    const plugin = regionsPluginRef.current
    if (!plugin || !isReady) return
    plugin.clearRegions()

    const infoBg = readCssVar('--status-info-bg', 'rgba(61, 107, 102, 0.25)')
    const accentBg = 'rgba(29, 95, 130, 0.22)'
    const amberBg = 'rgba(168, 107, 20, 0.26)'

    if (loop.mode === 'ab' && loop.b_ms > loop.a_ms) {
      plugin.addRegion({
        id: AB_REGION_ID,
        start: loop.a_ms / 1000,
        end: loop.b_ms / 1000,
        color: amberBg,
        content: 'A–B',
        drag: false,
        resize: false,
      })
    }

    for (const r of regions) {
      plugin.addRegion({
        id: r.id,
        start: r.a_ms / 1000,
        end: r.b_ms / 1000,
        color: r.author === 'agent' ? infoBg : accentBg,
        content: r.label || undefined,
        drag: true,
        resize: true,
      })
    }
  }, [regions, loop, isReady])

  // Click region to seek & update state when user drags/resizes a region.
  useEffect(() => {
    const plugin = regionsPluginRef.current
    if (!plugin) return
    const offClick = plugin.on('region-clicked', (reg, e) => {
      e.stopPropagation()
      wavesurfer?.setTime(reg.start)
    })
    const offUpdate = plugin.on('region-updated', (reg) => {
      if (reg.id === AB_REGION_ID) return
      setRegions((prev) =>
        prev.map((r) =>
          r.id === reg.id ? { ...r, a_ms: Math.round(reg.start * 1000), b_ms: Math.round(reg.end * 1000) } : r,
        ),
      )
    })
    return () => {
      offClick()
      offUpdate()
    }
  }, [wavesurfer])

  // Load persisted notes & subscribe to agent-pushed notes.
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

  // Imperative actions shared by UI controls, hotkeys, and agent dispatcher.
  const doPlay = useCallback(async () => {
    await wavesurfer?.play()
  }, [wavesurfer])

  const doPause = useCallback(() => {
    wavesurfer?.pause()
  }, [wavesurfer])

  const doSeek = useCallback(
    (ms: number) => {
      const clamped = durationMs > 0 ? Math.max(0, Math.min(durationMs, ms)) : Math.max(0, ms)
      wavesurfer?.setTime(clamped / 1000)
      setTimeMs(Math.round(clamped))
    },
    [wavesurfer, durationMs],
  )

  const doSetRate = useCallback(
    (nextRate: number) => {
      const clamped = clampRate(nextRate)
      wavesurfer?.setPlaybackRate(clamped, true)
      setRate(clamped)
    },
    [wavesurfer],
  )

  const doSetMuted = useCallback(
    (nextMuted: boolean) => {
      wavesurfer?.setMuted(nextMuted)
      setMuted(nextMuted)
    },
    [wavesurfer],
  )

  const doSetVolume = useCallback(
    (nextVol: number) => {
      const clamped = clampVolume(nextVol)
      wavesurfer?.setVolume(clamped)
      if (clamped > 0 && muted) {
        wavesurfer?.setMuted(false)
        setMuted(false)
      }
      setVolume(clamped)
    },
    [wavesurfer, muted],
  )

  const doSetLoop = useCallback((nextLoop: MediaLoopState) => {
    setLoop(nextLoop)
    if (nextLoop.mode !== 'ab') setAbAnchorMs(null)
  }, [])

  const doSetZoom = useCallback(
    (factor: number) => {
      const clamped = clampZoom(factor)
      setZoomFactor(clamped)
      if (!wavesurfer || !isReady) return
      if (clamped <= 1) {
        wavesurfer.zoom(0)
        return
      }
      const durSec = Math.max(1, wavesurfer.getDuration() || durationMs / 1000 || 10)
      const width = containerRef.current?.clientWidth || 400
      const basePxPerSec = Math.max(10, width / durSec)
      wavesurfer.zoom(Math.round(basePxPerSec * clamped))
    },
    [wavesurfer, isReady, durationMs],
  )

  const addRegion = useCallback((r: Omit<MediaRegion, 'id'> & { id?: string }): MediaRegion => {
    const created: MediaRegion = {
      id: r.id ?? `reg-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
      a_ms: r.a_ms,
      b_ms: r.b_ms,
      label: r.label,
      author: r.author ?? 'user',
    }
    setRegions((prev) => [...prev.filter((x) => x.id !== created.id), created])
    return created
  }, [])

  // Subscribe to `media:control` events for this card and reply with `media:reply`.
  useEffect(() => {
    const target: MediaControlTarget = {
      kind: 'audio',
      play: doPlay,
      pause: doPause,
      seek: doSeek,
      setRate: doSetRate,
      setLoop: doSetLoop,
      setMuted: doSetMuted,
      setVolume: doSetVolume,
      setZoom: doSetZoom,
      addRegion: (r) => addRegion({ ...r, author: r.author ?? 'agent' }),
      getState: () => liveStateRef.current,
      onAgentAction: triggerAgentHighlight,
    }

    return subscribeMediaControl([artifact.call_id, artifact.id], async (event) => {
      const reply = await dispatchMediaControl(event, target)
      await sendMediaReply(reply, event.session ?? artifact.session)
    })
  }, [
    addRegion,
    artifact.call_id,
    artifact.id,
    artifact.session,
    doPause,
    doPlay,
    doSeek,
    doSetLoop,
    doSetMuted,
    doSetRate,
    doSetVolume,
    doSetZoom,
    triggerAgentHighlight,
  ])

  const setPointA = () => {
    setAbAnchorMs(timeMs)
    if (loop.mode === 'ab' && loop.b_ms > timeMs) {
      doSetLoop({ mode: 'ab', a_ms: timeMs, b_ms: loop.b_ms })
    }
  }

  const setPointB = () => {
    const a = abAnchorMs ?? (loop.mode === 'ab' ? loop.a_ms : 0)
    if (timeMs > a) doSetLoop({ mode: 'ab', a_ms: a, b_ms: timeMs })
    else if (a > timeMs) doSetLoop({ mode: 'ab', a_ms: timeMs, b_ms: a })
  }

  const addQuickMarker = () => {
    const start = loop.mode === 'ab' ? loop.a_ms : timeMs
    const end =
      loop.mode === 'ab'
        ? loop.b_ms
        : Math.min(durationMs || start + 2000, start + Math.max(1000, Math.round((durationMs || 20_000) * 0.05)))
    addRegion({
      a_ms: start,
      b_ms: Math.max(start + 250, end),
      label: `M${regions.length + 1}`,
      author: 'user',
    })
  }

  const saveTimelineNote = () => {
    const trimmed = noteDraft.trim()
    if (!trimmed) return
    const note: MediaNote = {
      id: `note-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
      card: cardId,
      t_ms: Math.round(timeMs),
      target: {
        selector: {
          type: 'FragmentSelector',
          conformsTo: 'http://www.w3.org/TR/media-frags/',
          value: `t=${(timeMs / 1000).toFixed(2)}`,
        },
        normalized: true,
      },
      body: { text: trimmed },
      author: 'user',
      created: new Date().toISOString(),
    }
    setNotes((prev) => {
      const next = [...prev, note]
      void persistMediaNotes(api, artifact, next, 'put')
      return next
    })
    setSelectedNote(note)
    setNoteDraft('')
    setNoteInputOpen(false)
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

  const onWaveformWheel = (e: WheelEvent<HTMLDivElement>) => {
    if (!e.ctrlKey && !e.metaKey) return
    e.preventDefault()
    const delta = e.deltaY < 0 ? 1.25 : 0.8
    doSetZoom(zoomFactor * delta)
  }

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const tag = (e.target as HTMLElement | null)?.tagName
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return
    switch (e.key) {
      case ' ':
      case 'k':
      case 'K':
        e.preventDefault()
        if (isPlaying) doPause()
        else void doPlay()
        break
      case 'ArrowLeft':
        e.preventDefault()
        doSeek(timeMs - (e.shiftKey ? 1000 : 5000))
        break
      case 'ArrowRight':
        e.preventDefault()
        doSeek(timeMs + (e.shiftKey ? 1000 : 5000))
        break
      case 'm':
      case 'M':
        e.preventDefault()
        doSetMuted(!muted)
        break
      case 'l':
      case 'L':
        e.preventDefault()
        doSetLoop(loop.mode === 'off' ? { mode: 'all' } : { mode: 'off' })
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
      case '+':
      case '=':
        e.preventDefault()
        doSetZoom(zoomFactor * 1.5)
        break
      case '-':
        e.preventDefault()
        doSetZoom(zoomFactor / 1.5)
        break
      default:
        break
    }
  }

  return (
    <div
      tabIndex={0}
      onKeyDown={onKeyDown}
      onClick={(e) => e.stopPropagation()}
      className={cn(
        'relative flex flex-col overflow-hidden rounded-xl border bg-[var(--bg-layer-1)] text-[var(--fg-primary)] outline-none transition-shadow',
        agentHighlight
          ? 'border-[var(--fg-accent)] ring-2 ring-[var(--fg-accent)]/40'
          : 'border-[var(--border-subtle)] focus-visible:border-[var(--fg-accent)]',
        fill ? 'h-full justify-center p-4' : compact ? 'w-full max-w-2xl' : 'w-full',
        className,
      )}
    >
      {/* Header metadata + agent highlight badge */}
      <div className="flex items-center justify-between gap-2 px-3 pt-2 pb-1 text-xs">
        <div className="min-w-0 truncate">
          <span className="font-medium text-[var(--fg-primary)]">{artifact.title || artifact.name}</span>
          {(meta.sample_rate || meta.channels) && (
            <span className="ml-2 font-mono text-[10px] text-[var(--fg-tertiary)]">
              {meta.sample_rate ? `${Math.round(meta.sample_rate / 100) / 10} kHz` : ''}
              {meta.sample_rate && meta.channels ? ' · ' : ''}
              {meta.channels ? (meta.channels === 1 ? 'mono' : meta.channels === 2 ? 'stereo' : `${meta.channels}ch`) : ''}
            </span>
          )}
        </div>
        {agentHighlight && (
          <span
            role="status"
            className="flex shrink-0 items-center gap-1 rounded-full border border-[var(--fg-accent)] bg-[var(--bg-page)] px-2 py-0.5 text-[10px] font-medium text-[var(--fg-accent)]"
          >
            <Sparkles className="size-2.5" />
            {agentHighlight.label}
          </span>
        )}
      </div>

      {/* Waveform container + timeline note pins */}
      <div className="relative px-3 py-1" onWheel={onWaveformWheel}>
        {src === null ? (
          <div className="h-[52px] w-full animate-pulse rounded-lg bg-[var(--bg-layer-2)]" />
        ) : src === '' ? (
          <div className="py-3 text-xs text-[var(--status-danger-fg)]">Could not load {artifact.name}</div>
        ) : (
          <div className="relative rounded-lg bg-[var(--bg-page)]/70 px-2 py-1.5">
            <div ref={containerRef} className="w-full" />

            {/* MediaNote pins along timeline */}
            {durationMs > 0 && notes.length > 0 && (
              <div className="pointer-events-none absolute inset-x-2 top-1 h-3">
                {notes.map((n) => {
                  if (typeof n.t_ms !== 'number') return null
                  const left = Math.max(0, Math.min(100, (n.t_ms / durationMs) * 100))
                  return (
                    <button
                      key={n.id}
                      type="button"
                      title={`${n.author === 'agent' ? 'Agent' : 'User'} @ ${formatTimeMs(n.t_ms, true)}: ${n.body.text}`}
                      onClick={(e) => {
                        e.stopPropagation()
                        doSeek(n.t_ms!)
                        setSelectedNote(n)
                      }}
                      style={{ left: `${left}%` }}
                      className={cn(
                        'pointer-events-auto absolute top-0 size-2.5 -translate-x-1/2 rounded-full border border-[var(--bg-layer-1)] shadow transition-transform hover:scale-125',
                        n.author === 'agent' ? 'bg-[var(--status-info-fg)]' : 'bg-[var(--status-danger-fg)]',
                      )}
                    />
                  )
                })}
              </div>
            )}
          </div>
        )}
      </div>

      {/* Controls row */}
      <div className="flex flex-wrap items-center gap-1 px-2.5 pt-1 pb-2 text-xs">
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label={isPlaying ? 'Pause' : 'Play'}
          disabled={!src}
          onClick={() => (isPlaying ? doPause() : void doPlay())}
        >
          {isPlaying ? <Pause className="size-3.5" /> : <Play className="size-3.5" />}
        </Button>

        <span className="px-1 font-mono text-[11px] tabular-nums text-[var(--fg-secondary)]">
          {formatTimeMs(timeMs)} / {formatTimeMs(durationMs)}
        </span>

        {/* Speed */}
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
          title={loop.mode === 'all' ? 'Loop: on (l)' : loop.mode === 'ab' ? 'Loop: A-B active' : 'Loop: off (l)'}
          aria-label="Toggle loop"
          onClick={() => doSetLoop(loop.mode === 'off' ? { mode: 'all' } : { mode: 'off' })}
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
              (abAnchorMs !== null || loop.mode === 'ab') && 'font-semibold text-[var(--share-amber)]',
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
              loop.mode === 'ab' && 'font-semibold text-[var(--share-amber)]',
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

        {/* Add region/marker */}
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          title="Add region marker"
          aria-label="Add region marker"
          onClick={addQuickMarker}
        >
          <BookmarkPlus className="size-3.5" />
        </Button>

        {/* Zoom controls */}
        <div className="ml-auto flex items-center gap-0.5">
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Zoom out waveform"
            disabled={zoomFactor <= 1}
            onClick={() => doSetZoom(zoomFactor / 1.5)}
          >
            <ZoomOut className="size-3.5" />
          </Button>
          <span className="min-w-7 text-center font-mono text-[10px] text-[var(--fg-tertiary)]">
            {zoomFactor.toFixed(zoomFactor % 1 === 0 ? 0 : 1)}×
          </span>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Zoom in waveform"
            disabled={zoomFactor >= 20}
            onClick={() => doSetZoom(zoomFactor * 1.5)}
          >
            <ZoomIn className="size-3.5" />
          </Button>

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

          {/* Add timeline note */}
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            title="Add timeline note"
            aria-label="Add timeline note"
            onClick={() => setNoteInputOpen((v) => !v)}
            className={cn(noteInputOpen && 'text-[var(--fg-accent)]')}
          >
            <MessageSquarePlus className="size-3.5" />
          </Button>
        </div>
      </div>

      {/* Inline timeline note editor */}
      {noteInputOpen && (
        <div className="flex items-center gap-1.5 border-t border-[var(--border-subtle)] bg-[var(--bg-page)]/80 px-3 py-1.5 text-xs">
          <span className="shrink-0 font-mono text-[10px] text-[var(--fg-tertiary)]">
            @ {formatTimeMs(timeMs, true)}
          </span>
          <input
            type="text"
            value={noteDraft}
            onChange={(e) => setNoteDraft(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                saveTimelineNote()
              } else if (e.key === 'Escape') {
                setNoteInputOpen(false)
              }
            }}
            placeholder="Add note at this timestamp…"
            className="min-w-0 flex-1 rounded-md border border-[var(--border-default)] bg-[var(--bg-layer-1)] px-2 py-1 text-xs text-[var(--fg-primary)] placeholder:text-[var(--fg-tertiary)] focus:border-[var(--fg-accent)] focus:outline-none"
          />
          <Button type="button" size="sm" className="h-6 px-2 text-[11px]" disabled={!noteDraft.trim()} onClick={saveTimelineNote}>
            Add
          </Button>
        </div>
      )}

      {/* Region chips */}
      {regions.length > 0 && (
        <div className="flex flex-wrap items-center gap-1 border-t border-[var(--border-subtle)] px-3 py-1.5 text-[10px]">
          {regions.map((r) => (
            <button
              key={r.id}
              type="button"
              onClick={() => doSeek(r.a_ms)}
              className="rounded-md border border-[var(--border-subtle)] bg-[var(--bg-page)] px-1.5 py-0.5 font-mono text-[var(--fg-secondary)] hover:border-[var(--fg-accent)] hover:text-[var(--fg-primary)]"
            >
              {r.label ? `${r.label} · ` : ''}
              {formatTimeMs(r.a_ms)}–{formatTimeMs(r.b_ms)}
            </button>
          ))}
        </div>
      )}

      {/* Notes + Send feedback footer */}
      {(selectedNote || notes.length > 0) && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-[var(--border-subtle)] bg-[var(--bg-page)]/60 px-3 py-1.5 text-[11px]">
          <div className="min-w-0 flex-1 truncate text-[var(--fg-secondary)]">
            {selectedNote ? (
              <span>
                <strong className="font-medium text-[var(--fg-primary)]">
                  {selectedNote.author === 'agent' ? 'Agent' : 'Note'} @{' '}
                  {typeof selectedNote.t_ms === 'number' ? formatTimeMs(selectedNote.t_ms, true) : '0:00'}:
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
    </div>
  )
}
