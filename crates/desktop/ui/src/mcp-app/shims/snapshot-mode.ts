// Standalone shim for `@/lib/snapshot-mode` inside the `ui://theuth/json-render.html` MCP App bundle (design 246 §5).
// `useSnapshot()` is always `null` (false); `useThemeTokens()` resolves live CSS variables and reacts to `.dark` or
// `data-theme="dark"` flips from `@modelcontextprotocol/ext-apps`'s `applyDocumentTheme`.

import { useMemo, useSyncExternalStore } from 'react'
import { type DiagramTokens, diagramTokens } from '@/lib/diagram-theme'

export type SnapshotMode = null

export const useSnapshot = (): null => null

function isDark(): boolean {
  if (typeof document === 'undefined') return false
  const root = document.documentElement
  return root.classList.contains('dark') || root.getAttribute('data-theme') === 'dark'
}

function subscribeTheme(cb: () => void): () => void {
  if (typeof document === 'undefined' || typeof MutationObserver === 'undefined') return () => {}
  const observer = new MutationObserver(cb)
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['class', 'data-theme', 'style'],
  })
  return () => observer.disconnect()
}

export function useThemeTokens(): DiagramTokens {
  const dark = useSyncExternalStore(subscribeTheme, isDark, () => false)
  const styleKey = useSyncExternalStore(
    subscribeTheme,
    () => (typeof document === 'undefined' ? '' : document.documentElement.getAttribute('style') ?? ''),
    () => '',
  )
  return useMemo(() => {
    if (typeof document === 'undefined') {
      return {
        background: '#e8dcc8',
        foreground: '#1a1612',
        primary: '#1a1612',
        muted: '#d4c4a8',
        mutedForeground: '#6b5e4f',
        border: '#d4c4a8',
        card: '#f3eadf',
        accent: '#1d5f82',
        success: '#265c47',
        danger: '#8f2f1f',
        font: 'ui-sans-serif, system-ui, sans-serif',
        series: ['#3d6b66', '#8a6f42', '#3c5a86', '#265c47', '#7d3f5c', '#566472'],
      }
    }
    void dark
    void styleKey
    return diagramTokens(document.documentElement)
  }, [dark, styleKey])
}
