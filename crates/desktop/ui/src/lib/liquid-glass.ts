// Settings › General › Appearance › Liquid Glass: client-only opt-in toggle for translucent macOS 26-style glass
// chrome (`html[data-glass="on"]`) plus optional native behind-window blur on the macOS desktop app
// (`html[data-window-glass="on"]`). Syncs across open windows via the `storage` event.

import { invoke } from '@tauri-apps/api/core'
import { create } from 'zustand'
import { container } from './platform'
import { isIsland, isOverlay, isTauri, setWindowGlass as invokeSetWindowGlass } from './tauri'
import { subscribeDark } from './theme'

export const LIQUID_GLASS_KEY = 'ui.liquidGlass'
export const WINDOW_GLASS_KEY = 'ui.windowGlass'

type LiquidGlassStore = {
  enabled: boolean
  windowGlass: boolean
  setEnabled(on: boolean): void
  setWindowGlass(on: boolean): void
}

function defaultGlass(): boolean {
  return import.meta.env.DEV && import.meta.env.VITE_GLASS_DEFAULT === 'on'
}

function readGlass(): boolean {
  const stored = globalThis.localStorage?.getItem(LIQUID_GLASS_KEY)
  if (stored === 'true') return true
  if (stored === 'false') return false
  return defaultGlass()
}

function readWindowGlass(): boolean {
  return globalThis.localStorage?.getItem(WINDOW_GLASS_KEY) !== 'false'
}

function applyGlassAttribute(on: boolean): void {
  const root = globalThis.document?.documentElement
  if (!root) return
  if (on) root.setAttribute('data-glass', 'on')
  else root.removeAttribute('data-glass')
}

function applyWindowGlassAttribute(on: boolean): void {
  const root = globalThis.document?.documentElement
  if (!root) return
  if (on) root.setAttribute('data-window-glass', 'on')
  else root.removeAttribute('data-window-glass')
}

/** True when running in a standard macOS Tauri desktop window (never island/overlay, which own their own transparency). */
export function supportsWindowGlass(): boolean {
  if (container() !== 'macos') return false
  try {
    if (isIsland() || isOverlay()) return false
  } catch {
    // Test environments may stub `__TAURI_INTERNALS__` without a full Tauri window handle.
  }
  return true
}

let syncSeq = 0
let storageListening = false
let darkSubscribed = false

function syncNativeBackdropTheme(): void {
  if (!supportsWindowGlass() || !isTauri()) return
  const state = useLiquidGlass.getState()
  if (!state.enabled || !state.windowGlass) return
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
      const state = useLiquidGlass.getState()
      if (seq === syncSeq && state.enabled && state.windowGlass) {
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

function disableNativeWindowGlass(): void {
  ++syncSeq
  applyWindowGlassAttribute(false)
  if (!supportsWindowGlass()) return
  void invokeSetWindowGlass(false).catch(() => {})
}

export const useLiquidGlass = create<LiquidGlassStore>()((set, get) => ({
  // `globalThis.` so the module loads cleanly under vitest's node environment.
  enabled: readGlass(),
  windowGlass: readWindowGlass(),
  setEnabled(on) {
    globalThis.localStorage?.setItem(LIQUID_GLASS_KEY, String(on))
    applyGlassAttribute(on)
    set({ enabled: on })
    if (on && get().windowGlass) {
      enableNativeWindowGlass()
    } else {
      disableNativeWindowGlass()
    }
  },
  setWindowGlass(on) {
    globalThis.localStorage?.setItem(WINDOW_GLASS_KEY, String(on))
    set({ windowGlass: on })
    if (get().enabled && on) {
      enableNativeWindowGlass()
    } else {
      disableNativeWindowGlass()
    }
  },
}))

function onStorage(e: StorageEvent): void {
  if (e.key !== null && e.key !== LIQUID_GLASS_KEY && e.key !== WINDOW_GLASS_KEY) return
  const prev = useLiquidGlass.getState()
  const enabled = readGlass()
  const windowGlass = readWindowGlass()
  applyGlassAttribute(enabled)
  useLiquidGlass.setState({ enabled, windowGlass })
  const prevWant = prev.enabled && prev.windowGlass
  const nextWant = enabled && windowGlass
  if (nextWant) {
    enableNativeWindowGlass()
  } else if (prevWant || !enabled) {
    disableNativeWindowGlass()
  }
}

/** Apply the stored Liquid Glass preference synchronously at boot and wire cross-window storage sync. */
export function initLiquidGlass(): void {
  const enabled = readGlass()
  const windowGlass = readWindowGlass()
  useLiquidGlass.setState({ enabled, windowGlass })
  applyGlassAttribute(enabled)
  if (enabled && windowGlass) {
    enableNativeWindowGlass()
  } else {
    ++syncSeq
    applyWindowGlassAttribute(false)
  }
  if (!storageListening && typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.addEventListener('storage', onStorage)
    storageListening = true
  }
  if (!darkSubscribed && typeof document !== 'undefined' && typeof MutationObserver !== 'undefined') {
    subscribeDark(syncNativeBackdropTheme)
    darkSubscribed = true
  }
}
