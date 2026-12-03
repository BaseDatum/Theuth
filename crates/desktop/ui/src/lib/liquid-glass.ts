// Liquid Glass chrome (`html[data-glass="on"]`) is always enabled; on standard macOS Tauri desktop windows
// we also request the native behind-window blur (`html[data-window-glass="on"]`) and keep its light/dark
// appearance synced with the app theme.

import { invoke } from '@tauri-apps/api/core'
import { container } from './platform'
import { isIsland, isOverlay, isTauri, setWindowGlass as invokeSetWindowGlass } from './tauri'
import { subscribeDark } from './theme'

const LEGACY_LIQUID_GLASS_KEY = 'ui.liquidGlass'
const LEGACY_WINDOW_GLASS_KEY = 'ui.windowGlass'

function applyWindowGlassAttribute(on: boolean): void {
  const root = globalThis.document?.documentElement
  if (!root) return
  if (on) root.setAttribute('data-window-glass', 'on')
  else root.removeAttribute('data-window-glass')
}

/** True when running in a standard macOS Tauri desktop window (never island/overlay, which own their own transparency). */
export function supportsWindowGlass(): boolean {
  if (!isTauri() || container() !== 'macos') return false
  try {
    if (isIsland() || isOverlay()) return false
  } catch {
    // Test environments may stub `__TAURI_INTERNALS__` without a full Tauri window handle.
  }
  return true
}

let syncSeq = 0
let darkSubscribed = false

function syncNativeBackdropTheme(): void {
  if (!supportsWindowGlass()) return
  if (globalThis.document?.documentElement.getAttribute('data-window-glass') !== 'on') return
  const dark = globalThis.document?.documentElement.classList.contains('dark') ?? false
  void invoke<void>('set_window_glass', { enabled: true, dark }).catch(() => {})
}

function enableNativeWindowGlass(): void {
  const seq = ++syncSeq
  if (!supportsWindowGlass()) {
    applyWindowGlassAttribute(false)
    return
  }
  void invokeSetWindowGlass(true).then(
    () => {
      if (seq === syncSeq) {
        applyWindowGlassAttribute(true)
        syncNativeBackdropTheme()
      }
    },
    () => {
      // Graceful fallback: the native command may not exist yet or may fail on an unsupported OS version.
      if (seq === syncSeq) applyWindowGlassAttribute(false)
    },
  )
}

/** Enable Liquid Glass unconditionally at boot, clear legacy opt-in keys, and request macOS native backdrop. */
export function initLiquidGlass(): void {
  globalThis.document?.documentElement?.setAttribute('data-glass', 'on')
  try {
    globalThis.localStorage?.removeItem(LEGACY_LIQUID_GLASS_KEY)
    globalThis.localStorage?.removeItem(LEGACY_WINDOW_GLASS_KEY)
  } catch {
    // Ignore storage access errors in restricted webviews.
  }
  enableNativeWindowGlass()
  if (!darkSubscribed && typeof document !== 'undefined' && typeof MutationObserver !== 'undefined') {
    subscribeDark(syncNativeBackdropTheme)
    darkSubscribed = true
  }
}
