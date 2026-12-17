/**
 * Shared contract types for agent-made declarative iOS/Home Screen widgets (T-820).
 * Matches `crates/widgets/src/model.rs` byte-for-byte.
 */

export type WidgetFamily =
  | 'small'
  | 'medium'
  | 'large'
  | 'extraLarge'
  | 'accessoryCircular'
  | 'accessoryRectangular'
  | 'accessoryInline'

export type StackDir = 'v' | 'h'
export type StackAlign = 'leading' | 'center' | 'trailing'
export type TextStyle = 'title' | 'headline' | 'body' | 'caption' | 'mono'
export type Tone = 'default' | 'muted' | 'accent' | 'success' | 'warning' | 'danger'
export type Trend = 'up' | 'down' | 'flat'
export type DateStyle = 'relative' | 'time' | 'date'

export type ListItem = {
  title: string
  detail?: string | null
  tone?: Tone | null
}

export type ButtonIntent =
  | { kind: 'open_url'; url: string }
  | { kind: 'deck_action'; deck: string; action: string; args?: unknown }

export type WidgetNode =
  | {
      type: 'Stack'
      dir: StackDir
      gap?: number | null
      align?: StackAlign | null
      children: WidgetNode[]
    }
  | {
      type: 'Text'
      text: string
      style: TextStyle
      tone?: Tone | null
      lines?: number | null
    }
  | {
      type: 'Metric'
      label: string
      value: string
      delta?: string | null
      trend?: Trend | null
    }
  | {
      type: 'Gauge'
      value: number | string
      min?: number | null
      max?: number | null
      label?: string | null
    }
  | {
      type: 'Sparkline'
      values: number[] | string
    }
  | {
      type: 'List'
      items: ListItem[] | string
      max?: number | null
    }
  | {
      type: 'Symbol'
      name: string
      tone?: Tone | null
    }
  | { type: 'Spacer' }
  | { type: 'Divider' }
  | {
      type: 'Button'
      label: string
      symbol?: string | null
      intent: ButtonIntent
    }
  | {
      type: 'Date'
      date: string
      style: DateStyle
    }

export type WidgetDataSource =
  | { deck: string; key?: string | null }
  | { static: unknown }

export type WidgetRefresh = {
  min_interval_secs: number
}

export type WidgetTap = {
  open?: string | null
}

export type WidgetSpec = {
  id: string
  name: string
  rev: number
  families: WidgetFamily[]
  layout: WidgetNode
  data?: WidgetDataSource | null
  refresh: WidgetRefresh
  tap?: WidgetTap | null
  created_by: string
  updated_ms: number | bigint
}

export type WidgetSnapshot = {
  widget_id: string
  rev: number
  generated_ms: number | bigint
  layout: WidgetNode
  data: unknown
  stale_after_ms: number | bigint
}

export type WidgetSummary = WidgetSpec & {
  last_push_ms?: number | bigint | null
  last_snapshot_ms?: number | bigint | null
  pushes_today: number
  daily_budget: number
  last_error?: string | null
  latest_snapshot?: WidgetSnapshot | null
}

export const WIDGET_FAMILY_SIZE: Record<WidgetFamily, { width: number; height: number; radius: number }> = {
  small: { width: 170, height: 170, radius: 22 },
  medium: { width: 364, height: 170, radius: 22 },
  large: { width: 364, height: 382, radius: 24 },
  extraLarge: { width: 715, height: 382, radius: 24 },
  accessoryCircular: { width: 76, height: 76, radius: 38 },
  accessoryRectangular: { width: 172, height: 76, radius: 14 },
  accessoryInline: { width: 220, height: 28, radius: 10 },
}

export const WIDGET_FAMILY_LABEL: Record<WidgetFamily, string> = {
  small: 'Small',
  medium: 'Medium',
  large: 'Large',
  extraLarge: 'Extra Large',
  accessoryCircular: 'Circular',
  accessoryRectangular: 'Lock Rect',
  accessoryInline: 'Lock Inline',
}

export function isDeckDataSource(data: WidgetDataSource | null | undefined): data is { deck: string; key?: string | null } {
  return Boolean(data && typeof data === 'object' && 'deck' in data && typeof data.deck === 'string')
}

export function isStaticDataSource(data: WidgetDataSource | null | undefined): data is { static: unknown } {
  return Boolean(data && typeof data === 'object' && 'static' in data)
}

/** Resolve a dot path (`a.b.0.c`) against a JSON object; empty or `.` returns root. */
export function resolveDotPath(root: unknown, path: string): unknown {
  const trimmed = path.trim()
  if (!trimmed || trimmed === '.') return root
  let cur: unknown = root
  for (const seg of trimmed.split('.')) {
    if (!seg) return undefined
    if (Array.isArray(cur)) {
      const idx = Number.parseInt(seg, 10)
      if (!Number.isInteger(idx) || idx < 0 || idx >= cur.length) return undefined
      cur = cur[idx]
    } else if (cur && typeof cur === 'object') {
      cur = (cur as Record<string, unknown>)[seg]
    } else {
      return undefined
    }
  }
  return cur
}

/** Interpolate `{{path}}` and `{{path|default}}` placeholders against `data`. */
export function resolveTemplate(text: string, data: unknown): string {
  if (!text || !text.includes('{{')) return text
  return text.replace(/\{\{([^{}]+)\}\}/g, (_match, raw: string) => {
    const pipe = raw.indexOf('|')
    const path = (pipe >= 0 ? raw.slice(0, pipe) : raw).trim()
    const fallback = pipe >= 0 ? raw.slice(pipe + 1) : ''
    const resolved = resolveDotPath(data, path)
    if (resolved === null || resolved === undefined) return fallback
    if (typeof resolved === 'string') return resolved
    if (typeof resolved === 'number' || typeof resolved === 'boolean') return String(resolved)
    try {
      return JSON.stringify(resolved)
    } catch {
      return fallback
    }
  })
}

export function toNumberMs(v: number | bigint | null | undefined): number | null {
  if (v === null || v === undefined) return null
  return typeof v === 'bigint' ? Number(v) : v
}
