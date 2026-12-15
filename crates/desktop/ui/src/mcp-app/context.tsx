import { createContext, useContext } from 'react'

export interface McpAppHostBridge {
  openLink: (url: string) => void
  copyText: (text: string) => Promise<boolean>
}

const defaultBridge: McpAppHostBridge = {
  openLink: (url: string) => {
    if (/^https?:\/\//i.test(url) && typeof window !== 'undefined') {
      window.open(url, '_blank', 'noopener,noreferrer')
    }
  },
  copyText: copyToClipboardSafe,
}

/** Graceful clipboard copy inside sandboxed MCP App iframes where Clipboard API may be blocked. */
export async function copyToClipboardSafe(text: string): Promise<boolean> {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      // Fall through to execCommand fallback.
    }
  }
  if (typeof document === 'undefined') return false
  try {
    const ta = document.createElement('textarea')
    ta.value = text
    ta.setAttribute('readonly', '')
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    ta.style.pointerEvents = 'none'
    document.body.appendChild(ta)
    ta.select()
    const ok = document.execCommand('copy')
    ta.remove()
    return ok
  } catch {
    return false
  }
}

export const McpAppContext = createContext<McpAppHostBridge>(defaultBridge)

export function useMcpAppHost(): McpAppHostBridge {
  return useContext(McpAppContext)
}
