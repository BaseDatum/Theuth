/** Default grid dimensions for embedded cell terminals (fallback when container width is unknown). */
export const CELL_ROWS = 30
export const CELL_COLS = 100
/** 171F B12: a cell terminal opens at this many rows and grows with the rows its program used, up to `CELL_ROWS`. */
export const CELL_MIN_ROWS = 12

/**
 * Estimate terminal columns for a cell container's CSS width in px (12 px monospace, clamped 10..=400).
 * Kept in a zero-dependency module so `CellFence` / `NoteCell` can size `cell_run` without eagerly bundling xterm.
 */
export function estimateCellCols(widthPx: number): number {
  if (!Number.isFinite(widthPx) || widthPx <= 0) return CELL_COLS
  const usable = Math.max(0, widthPx - 24)
  const cols = Math.floor(usable / 7.25)
  return Math.min(400, Math.max(10, cols))
}
