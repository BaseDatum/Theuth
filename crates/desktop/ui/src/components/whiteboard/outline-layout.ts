// Pure layout & viewport-centering helpers for the whiteboard ("Boards") left outline panel.
// Keeps width clamping, localStorage persistence, and available-space viewport math testable without DOM/React Flow.
import type { View } from './canvas/api'
import type { Box } from './canvas/model'

export const OUTLINE_WIDTH_DEFAULT = 300
export const OUTLINE_WIDTH_MIN = 180
export const OUTLINE_WIDTH_MAX_RATIO = 0.6
/** Upper bound used when container width is not yet measured (e.g. initial SSR/test mount). */
export const OUTLINE_WIDTH_FALLBACK_MAX = 960
export const OUTLINE_WIDTH_STORAGE_KEY = 'theuth:whiteboard-outline-width'

export type StorageLike = Pick<Storage, 'getItem' | 'setItem'>
export type RectLike = { left: number; width: number; height: number }
export type AvailableGraphRect = { offsetLeft: number; width: number; height: number }

function safeStorage(): Storage | null {
  try {
    if (typeof globalThis.localStorage?.getItem === 'function') return globalThis.localStorage
  } catch {
    // ignore opaque-origin / private-mode storage errors
  }
  try {
    if (typeof window !== 'undefined' && typeof window.localStorage?.getItem === 'function') return window.localStorage
  } catch {
    // ignore opaque-origin / private-mode storage errors
  }
  return null
}

/** Maximum allowed outline panel width for a container of `containerWidth` CSS px (60%, never below min). */
export function maxOutlineWidth(containerWidth?: number): number {
  if (typeof containerWidth === 'number' && Number.isFinite(containerWidth) && containerWidth > 0) {
    return Math.max(OUTLINE_WIDTH_MIN, Math.floor(containerWidth * OUTLINE_WIDTH_MAX_RATIO))
  }
  return OUTLINE_WIDTH_FALLBACK_MAX
}

/** Clamp a candidate outline width to `[OUTLINE_WIDTH_MIN, maxOutlineWidth(containerWidth)]`. */
export function clampOutlineWidth(width: number, containerWidth?: number): number {
  const max = maxOutlineWidth(containerWidth)
  const raw = Number.isFinite(width) ? width : OUTLINE_WIDTH_DEFAULT
  return Math.round(Math.min(max, Math.max(OUTLINE_WIDTH_MIN, raw)))
}

/** Read the persisted outline width from `localStorage`, falling back to `OUTLINE_WIDTH_DEFAULT`. */
export function readOutlineWidth(storage: Pick<Storage, 'getItem'> | null = safeStorage(), containerWidth?: number): number {
  let raw: string | null = null
  try {
    raw = storage?.getItem(OUTLINE_WIDTH_STORAGE_KEY) ?? null
  } catch {
    raw = null
  }
  if (raw === null || raw.trim() === '') return clampOutlineWidth(OUTLINE_WIDTH_DEFAULT, containerWidth)
  const parsed = Number(raw)
  return Number.isFinite(parsed) ? clampOutlineWidth(parsed, containerWidth) : clampOutlineWidth(OUTLINE_WIDTH_DEFAULT, containerWidth)
}

/** Persist the chosen outline width in `localStorage`. Ignores storage errors (e.g. private mode). */
export function writeOutlineWidth(width: number, storage: Pick<Storage, 'setItem'> | null = safeStorage()): void {
  if (!Number.isFinite(width)) return
  try {
    storage?.setItem(OUTLINE_WIDTH_STORAGE_KEY, String(Math.round(width)))
  } catch {
    // Ignore quota / unavailable storage errors.
  }
}

/**
 * Compute the visible graph rectangle inside the canvas element's local coordinates,
 * excluding any left-side strip covered by the open outline pane at its live width.
 *
 * Works identically for:
 * - Side-by-side layout (`canvas.left >= container.left + paneWidth`): `offsetLeft = 0`, `width = canvas.width`
 * - Overlapping layout (`canvas.left < container.left + paneWidth`): `offsetLeft = paneRight - canvas.left`,
 *   `width = canvas.width - offsetLeft`
 */
export function availableGraphRect(
  canvas: RectLike,
  paneWidth: number,
  container?: RectLike | null,
  fallbackSize: { width: number; height: number } = { width: 500, height: 500 },
): AvailableGraphRect {
  const safePane = Math.max(0, Number.isFinite(paneWidth) ? paneWidth : 0)
  const hasContainer = !!container && Number.isFinite(container.width) && container.width > 0
  const hasCanvas = Number.isFinite(canvas.width) && canvas.width > 0

  if (!hasCanvas) {
    const baseW = hasContainer ? container.width : fallbackSize.width
    const baseH =
      Number.isFinite(canvas.height) && canvas.height > 0
        ? canvas.height
        : hasContainer && Number.isFinite(container.height) && container.height > 0
          ? container.height
          : fallbackSize.height
    return {
      offsetLeft: 0,
      width: Math.max(1, baseW - safePane),
      height: Math.max(1, baseH),
    }
  }

  const containerLeft = hasContainer ? container.left : canvas.left
  const paneRight = containerLeft + safePane
  const offsetLeft = Math.max(0, Math.min(canvas.width - 1, paneRight - canvas.left))
  const height =
    Number.isFinite(canvas.height) && canvas.height > 0
      ? canvas.height
      : hasContainer && Number.isFinite(container.height) && container.height > 0
        ? container.height
        : fallbackSize.height
  return {
    offsetLeft,
    width: Math.max(1, canvas.width - offsetLeft),
    height: Math.max(1, height),
  }
}

/**
 * Compute the React Flow viewport `{ x, y, zoom }` that fits and centers `box` (`[x, y, w, h]`)
 * inside `available` (the visible graph space on the right of the outline pane).
 */
export function viewportToCenterBox(
  box: Box,
  available: AvailableGraphRect,
  opts?: { padding?: number; minZoom?: number; maxZoom?: number },
): View {
  const padding = opts?.padding ?? 0.25
  const minZoom = opts?.minZoom ?? 0.1
  const maxZoom = opts?.maxZoom ?? 1
  const bw = Math.max(1, box[2])
  const bh = Math.max(1, box[3])
  const availW = Math.max(1, available.width)
  const availH = Math.max(1, available.height)
  const rawZoom = Math.min(availW / (bw * (1 + 2 * padding)), availH / (bh * (1 + 2 * padding)))
  const zoom = Math.min(maxZoom, Math.max(minZoom, rawZoom))
  const centerX = available.offsetLeft + availW / 2
  const centerY = availH / 2
  return {
    x: centerX - (box[0] + box[2] / 2) * zoom,
    y: centerY - (box[1] + box[3] / 2) * zoom,
    zoom,
  }
}
