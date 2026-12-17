// 123 W2 — what every chart component shares: the `<svg>` shell (`<desc>` first, the drawn title as the accessible
// name, inline token colours, `min-width` = viewBox width inside an `overflow-x: auto` wrapper), the hooks a
// `<NameView>` needs (theme tokens, the unit contract, the legend toggle) and the `DiagramFrame` + tooltip host. The
// pure `<NameSvg>`s take a `Units` so a test renders them with `staticUnits()` and no hooks.
import { type KeyboardEvent, type ReactNode, useId, useRef } from 'react'
import type { DiagramTokens } from '../../diagram-theme'
import { useThemeTokens } from '../../snapshot-mode'
import { DiagramFrame } from '@/components/chat/DiagramFrame'
import { svgA11y } from '../a11y'
import { useLegend } from '../legend'
import { DiagramTooltip, type TooltipRow } from '../tooltip'
import type { UnitState } from '../types'
import { paintOf, UNITS_IDLE, type Units, useUnits } from '../units'
import { NAME_PX } from './series'

/** Default drawing width; charts widen for many categories. */
export const CHART_W = 560
/** Outer padding (4 px grid). */
export const PAD = 12
/** Height the drawn title takes above the plot. */
export const TITLE_H = 28
/** Minimum hit area of a unit (§5.3 #1). */
export const HIT = 18

/** Height reserved for `title` above the plot. */
export function titleH(title: string | null | undefined): number {
  return title ? TITLE_H : 0
}

/** A `Units` with no state or handlers: `highlight` ids draw `active`, everything else its own state. */
export function staticUnits(highlight?: readonly string[]): Units {
  return {
    state: UNITS_IDLE,
    paint: (id, own) => paintOf(id, own, UNITS_IDLE, [], highlight),
    unit: (id, label) => ({
      'data-unit': id,
      role: 'button',
      tabIndex: 0,
      'aria-label': label,
      'aria-pressed': false,
      style: { cursor: 'pointer' },
      onClick: () => {},
      onKeyDown: () => {},
      onPointerEnter: () => {},
      onPointerLeave: () => {},
      onFocus: () => {},
      onBlur: () => {},
    }),
    root: { onKeyDown: () => {} },
    dispatch: () => {},
  }
}

export interface ChartSvgProps {
  /** Component name (`BarChart`) — the a11y id base with `id`. */
  name: string
  /** Unique per mounted svg. */
  id: string
  title?: string | null
  /** The first line of the Rust lowering (`describe()`), the `<desc>`. */
  desc: string
  W: number
  H: number
  tokens: DiagramTokens
  interactive: boolean
  root?: { onKeyDown: (e: KeyboardEvent) => void }
  children: ReactNode
}

/**
 * The svg shell: `<desc>` first, the drawn title, then the drawing. No root `<title>`: a browser shows an inline svg's
 * `<title>` as the native tooltip of everything inside it, over the hovered datum's own tooltip. The drawn title text
 * is the accessible name instead (`aria-labelledby` → it and the `<desc>`; the `<desc>` alone when untitled).
 */
export function ChartSvg({ name, id, title, desc, W, H, tokens: t, interactive, root, children }: ChartSvgProps) {
  const a = svgA11y(`${name.toLowerCase()}-${id}`, interactive)
  return (
    // `max-width` lets the wrapper scroll a chart wider than its column instead of overflowing (and being clipped by) it.
    <div style={{ overflowX: 'auto', maxWidth: '100%' }}>
      <svg
        xmlns="http://www.w3.org/2000/svg"
        viewBox={`0 0 ${W} ${H}`}
        width={W}
        height={H}
        style={{ minWidth: W, height: 'auto', display: 'block' }}
        {...a.svg}
        aria-labelledby={title ? a.svg['aria-labelledby'] : a.descId}
        {...root}
        data-chart={name}
      >
        <desc id={a.descId}>{desc}</desc>
        {title && (
          <text id={a.titleId} x={PAD} y={PAD + NAME_PX} fontFamily={t.font} fontSize={NAME_PX} fontWeight={600} fill={t.foreground}>
            {title}
          </text>
        )}
        {children}
      </svg>
    </div>
  )
}

/** `useLegend()`'s shape (the kernel exports the hook, not the type). */
export interface LegendToggle {
  hidden: readonly string[]
  toggle: (id: string) => void
  visible: (id: string) => boolean
}

export interface ChartHooks {
  id: string
  tokens: DiagramTokens
  units: Units
  legend: LegendToggle
}

/** The hooks every `<NameView>` runs: tokens, the unit contract over `ids`, the legend toggle. */
export function useChart(opts: { ids: readonly string[]; incident?: (id: string) => readonly string[]; highlight?: readonly string[]; onSelect?: (id: string) => void }): ChartHooks {
  const id = useId().replace(/:/g, '')
  const tokens = useThemeTokens()
  const units = useUnits(opts)
  const legend = useLegend()
  return { id, tokens, units, legend }
}

export interface Tip {
  title: string
  rows?: readonly TooltipRow[]
}

/** `DiagramFrame` around a chart, with the one tooltip for the hovered/focused unit. */
export function ChartHost({ name, id, units, tip, children }: { name: string; id: string; units: Units; tip: (id: string) => Tip | null; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null)
  const kind = name.toLowerCase()
  const hover = units.state.hover
  const t = hover === null ? null : tip(hover)
  return (
    <DiagramFrame name={`${kind}-${id}`} label={kind} kind={`${kind}-block`}>
      <div ref={ref} style={{ maxWidth: '100%' }}>
        {children}
      </div>
      {t && <DiagramTooltip hover={hover} root={ref.current} title={t.title} rows={t.rows} />}
    </DiagramFrame>
  )
}

/** The state a unit's own `state` field contributes, `null` for absent. */
export function ownState(s: string | null | undefined): UnitState | null {
  return (s as UnitState | undefined) ?? null
}
