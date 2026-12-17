import {
  Activity,
  AlertTriangle,
  ArrowDownRight,
  ArrowRight,
  ArrowUpRight,
  Bell,
  Bolt,
  Calendar,
  Check,
  CheckCircle2,
  Clock,
  Cloud,
  Code2,
  Cpu,
  Flame,
  Folder,
  Globe,
  Hammer,
  Heart,
  Inbox,
  Layers,
  Link2,
  Mail,
  MessageSquare,
  Minus,
  Network,
  RefreshCw,
  Server,
  Sparkles,
  Star,
  Terminal,
  TrendingDown,
  TrendingUp,
  User,
  Video,
  type LucideIcon,
} from 'lucide-react'
import type { CSSProperties } from 'react'
import {
  type ButtonIntent,
  type DateStyle,
  type ListItem,
  type StackAlign,
  type TextStyle,
  type Tone,
  type Trend,
  WIDGET_FAMILY_SIZE,
  type WidgetFamily,
  type WidgetNode,
  type WidgetSnapshot,
  resolveDotPath,
  resolveTemplate,
  toNumberMs,
} from './types'

type Palette = {
  surface: string
  border: string
  fg: string
  muted: string
  accent: string
  success: string
  warning: string
  danger: string
  subtleBg: string
  divider: string
  track: string
}

const DARK_PALETTE: Palette = {
  surface: 'linear-gradient(155deg, #1c1d22 0%, #15161a 100%)',
  border: 'rgba(255, 255, 255, 0.12)',
  fg: '#f5f6f8',
  muted: 'rgba(235, 238, 245, 0.6)',
  accent: '#6ea8fe',
  success: '#4cd984',
  warning: '#f7b955',
  danger: '#ff6b6b',
  subtleBg: 'rgba(255, 255, 255, 0.1)',
  divider: 'rgba(255, 255, 255, 0.1)',
  track: 'rgba(255, 255, 255, 0.14)',
}

const LIGHT_PALETTE: Palette = {
  surface: 'linear-gradient(155deg, #ffffff 0%, #f4f5f8 100%)',
  border: 'rgba(15, 23, 42, 0.1)',
  fg: '#111318',
  muted: 'rgba(17, 19, 24, 0.58)',
  accent: '#2563eb',
  success: '#15803d',
  warning: '#b45309',
  danger: '#dc2626',
  subtleBg: 'rgba(15, 23, 42, 0.06)',
  divider: 'rgba(15, 23, 42, 0.08)',
  track: 'rgba(15, 23, 42, 0.1)',
}

function toneColor(tone: Tone | null | undefined, p: Palette): string {
  switch (tone) {
    case 'muted':
      return p.muted
    case 'accent':
      return p.accent
    case 'success':
      return p.success
    case 'warning':
      return p.warning
    case 'danger':
      return p.danger
    default:
      return p.fg
  }
}

const SYMBOL_MAP: Record<string, LucideIcon> = {
  calendar: Calendar,
  'calendar.badge.clock': Calendar,
  clock: Clock,
  'clock.fill': Clock,
  timer: Clock,
  hammer: Hammer,
  'hammer.fill': Hammer,
  checkmark: Check,
  'checkmark.circle': CheckCircle2,
  'checkmark.circle.fill': CheckCircle2,
  'exclamationmark.triangle': AlertTriangle,
  'exclamationmark.triangle.fill': AlertTriangle,
  'arrow.clockwise': RefreshCw,
  'arrow.triangle.2.circlepath': RefreshCw,
  'arrow.up.right': ArrowUpRight,
  'arrow.down.right': ArrowDownRight,
  'arrow.right': ArrowRight,
  video: Video,
  'video.fill': Video,
  bell: Bell,
  'bell.fill': Bell,
  bolt: Bolt,
  'bolt.fill': Bolt,
  flame: Flame,
  'flame.fill': Flame,
  star: Star,
  'star.fill': Star,
  heart: Heart,
  'heart.fill': Heart,
  network: Network,
  globe: Globe,
  server: Server,
  'server.rack': Server,
  cpu: Cpu,
  terminal: Terminal,
  'chevron.left.forwardslash.chevron.right': Code2,
  sparkles: Sparkles,
  tray: Inbox,
  'tray.fill': Inbox,
  envelope: Mail,
  'envelope.fill': Mail,
  bubble: MessageSquare,
  'message.fill': MessageSquare,
  person: User,
  'person.fill': User,
  folder: Folder,
  cloud: Cloud,
  link: Link2,
  'square.stack': Layers,
  'chart.xyaxis.line': Activity,
  'chart.line.uptrend.xyaxis': TrendingUp,
  'chart.line.downtrend.xyaxis': TrendingDown,
}

function renderSymbol(name: string, color: string, size = 14) {
  const normalized = name.trim().toLowerCase()
  const Icon =
    SYMBOL_MAP[normalized] ??
    SYMBOL_MAP[normalized.replace(/\.fill$/, '')] ??
    (normalized.includes('calendar')
      ? Calendar
      : normalized.includes('clock') || normalized.includes('timer')
        ? Clock
        : normalized.includes('video')
          ? Video
          : normalized.includes('check')
            ? CheckCircle2
            : normalized.includes('warn') || normalized.includes('exclamation')
              ? AlertTriangle
              : normalized.includes('arrow') || normalized.includes('refresh')
                ? RefreshCw
                : normalized.includes('mail') || normalized.includes('envelope')
                  ? Mail
                  : Sparkles)
  return <Icon size={size} strokeWidth={2} style={{ color, flexShrink: 0 }} aria-hidden="true" />
}

function textStyleCss(style: TextStyle, compact: boolean): CSSProperties {
  switch (style) {
    case 'title':
      return {
        fontSize: compact ? 16 : 20,
        fontWeight: 700,
        lineHeight: 1.15,
        letterSpacing: '-0.02em',
      }
    case 'headline':
      return {
        fontSize: compact ? 12 : 14,
        fontWeight: 600,
        lineHeight: 1.25,
        letterSpacing: '-0.01em',
      }
    case 'body':
      return {
        fontSize: compact ? 11 : 13,
        fontWeight: 400,
        lineHeight: 1.32,
      }
    case 'caption':
      return {
        fontSize: compact ? 10 : 11,
        fontWeight: 500,
        lineHeight: 1.25,
      }
    case 'mono':
      return {
        fontSize: compact ? 10 : 11.5,
        fontWeight: 500,
        lineHeight: 1.25,
        fontFamily: 'ui-monospace, SFMono-Regular, Menlo, monospace',
        fontVariantNumeric: 'tabular-nums',
      }
  }
}

function alignToCss(align: StackAlign | null | undefined): CSSProperties['alignItems'] {
  switch (align) {
    case 'leading':
      return 'flex-start'
    case 'center':
      return 'center'
    case 'trailing':
      return 'flex-end'
    default:
      return 'stretch'
  }
}

export function formatWidgetDate(raw: string, style: DateStyle, nowMs = Date.now()): string {
  const parsed = Date.parse(raw)
  if (Number.isNaN(parsed)) return raw
  const d = new Date(parsed)
  if (style === 'time') {
    return d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
  }
  if (style === 'date') {
    return d.toLocaleDateString([], { month: 'short', day: 'numeric' })
  }
  const diffSec = Math.round((parsed - nowMs) / 1000)
  const abs = Math.abs(diffSec)
  const suffix = diffSec >= 0 ? 'from now' : 'ago'
  if (abs < 60) return diffSec >= 0 ? 'in <1m' : 'just now'
  if (abs < 3600) {
    const mins = Math.round(abs / 60)
    return diffSec >= 0 ? `in ${mins}m` : `${mins}m ${suffix}`
  }
  if (abs < 86_400) {
    const hrs = Math.round(abs / 3600)
    return diffSec >= 0 ? `in ${hrs}h` : `${hrs}h ${suffix}`
  }
  const days = Math.round(abs / 86_400)
  return diffSec >= 0 ? `in ${days}d` : `${days}d ${suffix}`
}

function renderTrend(trend: Trend | null | undefined, p: Palette) {
  if (trend === 'up') return <TrendingUp size={12} style={{ color: p.success }} aria-hidden="true" />
  if (trend === 'down') return <TrendingDown size={12} style={{ color: p.danger }} aria-hidden="true" />
  if (trend === 'flat') return <Minus size={12} style={{ color: p.muted }} aria-hidden="true" />
  return null
}

function resolveNumber(val: number | string, data: unknown): number {
  if (typeof val === 'number' && Number.isFinite(val)) return val
  if (typeof val === 'string') {
    const interpolated = resolveTemplate(val, data)
    const n = Number(interpolated)
    if (Number.isFinite(n)) return n
  }
  return 0
}

function resolveSparklineValues(values: number[] | string, data: unknown): number[] {
  if (Array.isArray(values)) return values.filter((v) => typeof v === 'number' && Number.isFinite(v))
  if (typeof values === 'string') {
    const m = values.trim().match(/^\{\{([^{}|]+)/)
    if (m?.[1]) {
      const raw = resolveDotPath(data, m[1].trim())
      if (Array.isArray(raw)) {
        return raw.map((v) => Number(v)).filter((v) => Number.isFinite(v))
      }
    }
  }
  return []
}

function resolveListItems(items: ListItem[] | string, data: unknown, max?: number | null): ListItem[] {
  let out: ListItem[] = []
  if (Array.isArray(items)) {
    out = items.map((item) => ({
      title: resolveTemplate(item.title, data),
      detail: item.detail ? resolveTemplate(item.detail, data) : undefined,
      tone: item.tone,
    }))
  } else if (typeof items === 'string') {
    const m = items.trim().match(/^\{\{([^{}|]+)/)
    if (m?.[1]) {
      const raw = resolveDotPath(data, m[1].trim())
      if (Array.isArray(raw)) {
        out = raw
          .map((entry): ListItem | null => {
            if (typeof entry === 'string') return { title: entry }
            if (entry && typeof entry === 'object') {
              const obj = entry as Record<string, unknown>
              const title = String(obj.title ?? obj.name ?? obj.label ?? '')
              if (!title) return null
              const detail = obj.detail ?? obj.subtitle ?? obj.value
              return {
                title,
                detail: detail !== undefined && detail !== null ? String(detail) : undefined,
                tone: typeof obj.tone === 'string' ? (obj.tone as Tone) : undefined,
              }
            }
            return null
          })
          .filter((x): x is ListItem => x !== null)
      }
    }
  }
  if (max && max > 0) return out.slice(0, max)
  return out
}

export type WidgetNodeProps = {
  node: WidgetNode | unknown
  data: unknown
  palette: Palette
  compact?: boolean
  nowMs?: number
  onButtonIntent?: (intent: ButtonIntent) => void
}

/** Recursive closed-set Node renderer. Unknown node types render `null` and never crash. */
export function WidgetNodeView({
  node,
  data,
  palette: p,
  compact = false,
  nowMs,
  onButtonIntent,
}: WidgetNodeProps) {
  if (!node || typeof node !== 'object' || !('type' in node)) return null
  const n = node as WidgetNode

  switch (n.type) {
    case 'Stack': {
      const dir = n.dir === 'h' ? 'row' : 'column'
      const gap = typeof n.gap === 'number' && Number.isFinite(n.gap) ? n.gap : compact ? 4 : 6
      return (
        <div
          data-widget-node="Stack"
          style={{
            display: 'flex',
            flexDirection: dir,
            gap,
            alignItems: alignToCss(n.align),
            minWidth: 0,
            minHeight: 0,
            flex: dir === 'column' ? undefined : undefined,
          }}
        >
          {(Array.isArray(n.children) ? n.children : []).map((child, i) => (
            <WidgetNodeView
              key={i}
              node={child}
              data={data}
              palette={p}
              compact={compact}
              nowMs={nowMs}
              onButtonIntent={onButtonIntent}
            />
          ))}
        </div>
      )
    }

    case 'Text': {
      const text = resolveTemplate(n.text ?? '', data)
      const clamp: CSSProperties =
        n.lines && n.lines > 0
          ? {
              display: '-webkit-box',
              WebkitLineClamp: n.lines,
              WebkitBoxOrient: 'vertical',
              overflow: 'hidden',
            }
          : {}
      return (
        <div
          data-widget-node="Text"
          style={{
            ...textStyleCss(n.style ?? 'body', compact),
            color: toneColor(n.tone, p),
            minWidth: 0,
            wordBreak: 'break-word',
            ...clamp,
          }}
        >
          {text}
        </div>
      )
    }

    case 'Metric': {
      const label = resolveTemplate(n.label ?? '', data)
      const value = resolveTemplate(n.value ?? '', data)
      const delta = n.delta ? resolveTemplate(n.delta, data) : null
      return (
        <div data-widget-node="Metric" style={{ display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0 }}>
          <div style={{ fontSize: compact ? 10 : 11, fontWeight: 600, color: p.muted, lineHeight: 1.2 }}>
            {label}
          </div>
          <div style={{ display: 'flex', alignItems: 'baseline', gap: 6, flexWrap: 'wrap' }}>
            <span
              style={{
                fontSize: compact ? 22 : 28,
                fontWeight: 700,
                lineHeight: 1.05,
                letterSpacing: '-0.03em',
                fontVariantNumeric: 'tabular-nums',
                color: p.fg,
              }}
            >
              {value}
            </span>
            {delta && (
              <span
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 2,
                  fontSize: 11,
                  fontWeight: 600,
                  color:
                    n.trend === 'up'
                      ? p.success
                      : n.trend === 'down'
                        ? p.danger
                        : p.muted,
                }}
              >
                {renderTrend(n.trend, p)}
                {delta}
              </span>
            )}
          </div>
        </div>
      )
    }

    case 'Gauge': {
      const min = typeof n.min === 'number' && Number.isFinite(n.min) ? n.min : 0
      const max = typeof n.max === 'number' && Number.isFinite(n.max) && n.max > min ? n.max : 1
      const rawVal = resolveNumber(n.value, data)
      const pct = Math.max(0, Math.min(1, (rawVal - min) / (max - min)))
      const size = compact ? 52 : 76
      const stroke = compact ? 6 : 8
      const r = (size - stroke) / 2
      const circ = 2 * Math.PI * r
      const dash = circ * pct
      const label = n.label ? resolveTemplate(n.label, data) : null
      const displayPct = max === 1 && min === 0 ? `${Math.round(pct * 100)}%` : String(Math.round(rawVal * 10) / 10)
      return (
        <div
          data-widget-node="Gauge"
          style={{
            display: 'flex',
            flexDirection: 'column',
            alignItems: 'center',
            gap: 4,
            flexShrink: 0,
          }}
        >
          <div style={{ position: 'relative', width: size, height: size }}>
            <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} aria-label={label ?? displayPct}>
              <circle
                cx={size / 2}
                cy={size / 2}
                r={r}
                fill="none"
                stroke={p.track}
                strokeWidth={stroke}
              />
              <circle
                cx={size / 2}
                cy={size / 2}
                r={r}
                fill="none"
                stroke={pct >= 0.8 ? p.success : pct >= 0.5 ? p.accent : p.warning}
                strokeWidth={stroke}
                strokeLinecap="round"
                strokeDasharray={`${dash} ${circ - dash}`}
                transform={`rotate(-90 ${size / 2} ${size / 2})`}
              />
            </svg>
            <div
              style={{
                position: 'absolute',
                inset: 0,
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'center',
                fontSize: compact ? 12 : 16,
                fontWeight: 700,
                fontVariantNumeric: 'tabular-nums',
                color: p.fg,
              }}
            >
              {displayPct}
            </div>
          </div>
          {label && (
            <div style={{ fontSize: 10, fontWeight: 600, color: p.muted, lineHeight: 1.1 }}>
              {label}
            </div>
          )}
        </div>
      )
    }

    case 'Sparkline': {
      const vals = resolveSparklineValues(n.values, data)
      if (vals.length === 0) return null
      const w = 140
      const h = compact ? 22 : 30
      const lo = Math.min(...vals)
      const hi = Math.max(...vals)
      const span = hi - lo || 1
      const pts = vals
        .map((v, i) => {
          const x = vals.length === 1 ? w / 2 : (i / (vals.length - 1)) * (w - 4) + 2
          const y = h - 3 - ((v - lo) / span) * (h - 6)
          return `${x.toFixed(1)},${y.toFixed(1)}`
        })
        .join(' ')
      const areaPts = `2,${h - 1} ${pts} ${w - 2},${h - 1}`
      return (
        <svg
          data-widget-node="Sparkline"
          width="100%"
          height={h}
          viewBox={`0 0 ${w} ${h}`}
          preserveAspectRatio="none"
          style={{ display: 'block', overflow: 'visible' }}
          aria-hidden="true"
        >
          <polygon points={areaPts} fill={p.accent} opacity={0.14} />
          <polyline
            points={pts}
            fill="none"
            stroke={p.accent}
            strokeWidth={2}
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      )
    }

    case 'List': {
      const rows = resolveListItems(n.items, data, n.max)
      return (
        <div data-widget-node="List" style={{ display: 'flex', flexDirection: 'column', gap: 3, minWidth: 0 }}>
          {rows.map((item, i) => (
            <div
              key={i}
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 6,
                fontSize: compact ? 10.5 : 12,
                lineHeight: 1.25,
                minWidth: 0,
              }}
            >
              <span
                style={{
                  width: 6,
                  height: 6,
                  borderRadius: '50%',
                  flexShrink: 0,
                  background: item.tone ? toneColor(item.tone, p) : p.accent,
                }}
              />
              <span
                style={{
                  color: p.fg,
                  fontWeight: 500,
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                  flex: 1,
                  minWidth: 0,
                }}
              >
                {item.title}
              </span>
              {item.detail && (
                <span
                  style={{
                    color: p.muted,
                    fontSize: compact ? 9.5 : 11,
                    flexShrink: 0,
                    fontVariantNumeric: 'tabular-nums',
                  }}
                >
                  {item.detail}
                </span>
              )}
            </div>
          ))}
        </div>
      )
    }

    case 'Symbol': {
      const sym = resolveTemplate(n.name ?? '', data)
      return (
        <span data-widget-node="Symbol" style={{ display: 'inline-flex', alignItems: 'center' }}>
          {renderSymbol(sym, toneColor(n.tone, p), compact ? 13 : 15)}
        </span>
      )
    }

    case 'Spacer':
      return <div data-widget-node="Spacer" style={{ flex: 1, minHeight: 4, minWidth: 4 }} />

    case 'Divider':
      return (
        <div
          data-widget-node="Divider"
          style={{
            height: 1,
            width: '100%',
            background: p.divider,
            flexShrink: 0,
          }}
        />
      )

    case 'Button': {
      const label = resolveTemplate(n.label ?? '', data)
      const sym = n.symbol ? resolveTemplate(n.symbol, data) : null
      return (
        <button
          type="button"
          data-widget-node="Button"
          onClick={(e) => {
            e.stopPropagation()
            onButtonIntent?.(n.intent)
          }}
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            gap: 5,
            alignSelf: 'flex-start',
            padding: compact ? '3px 9px' : '5px 11px',
            borderRadius: 999,
            background: p.subtleBg,
            color: p.fg,
            fontSize: compact ? 10.5 : 12,
            fontWeight: 600,
            border: `1px solid ${p.border}`,
            cursor: onButtonIntent ? 'pointer' : 'default',
            lineHeight: 1.2,
          }}
        >
          {sym && renderSymbol(sym, p.accent, compact ? 11 : 12)}
          <span>{label}</span>
        </button>
      )
    }

    case 'Date': {
      const rawDate = resolveTemplate(n.date ?? '', data)
      return (
        <span
          data-widget-node="Date"
          style={{
            fontSize: compact ? 11 : 12.5,
            fontWeight: 600,
            fontVariantNumeric: 'tabular-nums',
            color: p.accent,
          }}
        >
          {formatWidgetDate(rawDate, n.style ?? 'relative', nowMs)}
        </span>
      )
    }

    default:
      // Contract: unknown node types render as nothing; never crash.
      return null
  }
}

export type WidgetFrameProps = {
  snapshot: WidgetSnapshot
  family: WidgetFamily
  appearance?: 'dark' | 'light'
  nowMs?: number
  onButtonIntent?: (intent: ButtonIntent) => void
  /** Optional scale multiplier when fitting large widgets into compact UI cards. */
  scale?: number
}

/** Framed iOS WidgetKit preview surface at exact family proportions. */
export function WidgetFrame({
  snapshot,
  family,
  appearance = 'dark',
  nowMs,
  onButtonIntent,
  scale = 1,
}: WidgetFrameProps) {
  const dims = WIDGET_FAMILY_SIZE[family] ?? WIDGET_FAMILY_SIZE.medium
  const palette = appearance === 'light' ? LIGHT_PALETTE : DARK_PALETTE
  const compact =
    family === 'small' ||
    family === 'accessoryCircular' ||
    family === 'accessoryRectangular' ||
    family === 'accessoryInline'
  const padding =
    family === 'accessoryInline'
      ? '4px 10px'
      : family === 'accessoryCircular'
        ? '8px'
        : family === 'accessoryRectangular'
          ? '8px 10px'
          : '14px'

  const generatedMs = toNumberMs(snapshot.generated_ms)
  const staleAfterMs = toNumberMs(snapshot.stale_after_ms)
  const effectiveNow = nowMs ?? Date.now()
  const isStale = staleAfterMs !== null && effectiveNow > staleAfterMs

  const inner = (
    <div
      data-widget-frame={snapshot.widget_id}
      data-widget-family={family}
      data-widget-appearance={appearance}
      style={{
        width: dims.width,
        height: dims.height,
        borderRadius: dims.radius,
        background: palette.surface,
        border: `1px solid ${palette.border}`,
        boxShadow:
          appearance === 'dark'
            ? '0 8px 24px rgba(0, 0, 0, 0.35)'
            : '0 6px 20px rgba(15, 23, 42, 0.08)',
        padding,
        boxSizing: 'border-box',
        display: 'flex',
        flexDirection: 'column',
        overflow: 'hidden',
        fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif',
        color: palette.fg,
        position: 'relative',
      }}
    >
      <div style={{ flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', overflow: 'hidden' }}>
        <WidgetNodeView
          node={snapshot.layout}
          data={snapshot.data}
          palette={palette}
          compact={compact}
          nowMs={effectiveNow}
          onButtonIntent={onButtonIntent}
        />
      </div>
      {isStale && family !== 'accessoryCircular' && family !== 'accessoryInline' && generatedMs !== null && (
        <div
          style={{
            marginTop: 4,
            fontSize: 9.5,
            color: palette.warning,
            lineHeight: 1.1,
            flexShrink: 0,
          }}
        >
          Stale · updated {formatWidgetDate(new Date(generatedMs).toISOString(), 'relative', effectiveNow)}
        </div>
      )}
    </div>
  )

  if (scale === 1) return inner
  return (
    <div
      style={{
        width: Math.round(dims.width * scale),
        height: Math.round(dims.height * scale),
        overflow: 'hidden',
        flexShrink: 0,
      }}
    >
      <div style={{ transform: `scale(${scale})`, transformOrigin: 'top left' }}>{inner}</div>
    </div>
  )
}
