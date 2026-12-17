// Guest shim for `@/lib/open-link` (design 251 §6 T4): only `https:` and `mailto:` leave the page, always in a new
// tab with no opener and no referrer. No tiles, no `theuth://` deep links (they mean nothing to a guest).

export type LinkClick = { metaKey?: boolean; ctrlKey?: boolean; button?: number }
export type LinkOpts = { event?: LinkClick; forceSystem?: boolean; strict?: boolean }

/** `href` when a guest may follow it, else `null`. */
export function safeHref(href: unknown): string | null {
  if (typeof href !== 'string') return null
  const t = href.trim()
  try {
    const u = new URL(t)
    return u.protocol === 'https:' || u.protocol === 'mailto:' ? u.href : null
  } catch {
    return null
  }
}

export const wantsSystem = (_e: LinkClick | undefined): boolean => true

export function openLink(href: string, _opts: LinkOpts = {}): Promise<void> {
  const safe = safeHref(href)
  if (safe) window.open(safe, '_blank', 'noopener,noreferrer')
  return Promise.resolve()
}

export function openUrlAction(url: unknown): boolean {
  const safe = safeHref(url)
  if (!safe) return false
  void openLink(safe)
  return true
}
