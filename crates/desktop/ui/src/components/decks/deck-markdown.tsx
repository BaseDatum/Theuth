import { code } from '@streamdown/code'
import { ExternalLink, Link2, Lock, MessageSquare } from 'lucide-react'
import {
  type ComponentProps,
  type DragEvent,
  type MouseEvent,
  type ReactNode,
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { type Components, type PluginConfig, Streamdown, defaultRehypePlugins } from 'streamdown'
import type { PluggableList } from 'unified'
import { MermaidFence } from '@/components/chat/Mermaid'
import { TypstFence } from '@/components/chat/TypstBlock'
import { rehypePlugins } from '@/components/chat/MessageAssistant'
import { JsonRenderFence } from '@/components/chat/surface/JsonRenderFence'
import { MarkdownTd } from '@/components/chat/surface/registry'
import { type AttachRef, DRAG_TYPE, frontpageRef } from '@/lib/attach'
import { type DeckAnchor, type ParsedFrontpageLink, parseDeepLink, parseFrontpageLink } from '@/lib/deep-links'
import { copyDeepLink, openDeepLink } from '@/lib/open-deep-link'
import { openLink } from '@/lib/open-link'
import { touch } from '@/lib/platform'
import { cn } from '@/lib/utils'
import { useConnection } from '@/store/connection'
import { lookupPath } from './DeckSurfaceSection'
import { askAboutFrontpage } from './frontpage-ask'
import { frontpageGet, frontpageRefFromGetResult } from './frontpage-rpc'

const PLACEHOLDER_RE = /\{\{([^}|]+?)(?:\|([^}]*))?\}\}/g

/**
 * Strict Deck image URL policy:
 * - Blocks ALL external `http:` / `https:` / protocol-relative `//` URLs (prevents tracking beacons
 *   and data exfiltration via dynamically interpolated image URLs).
 * - Blocks `svg+xml`, `javascript:`, `file:`, `blob:`, and relative paths.
 * - Allows ONLY inline base64 raster `data:image/(png|jpeg|jpg|gif|webp|avif);base64,...` URIs.
 */
const ALLOWED_DATA_IMAGE_RE = /^data:image\/(?:png|jpeg|jpg|gif|webp|avif);base64,[A-Za-z0-9+/=\s]+$/i
const MAX_DATA_IMAGE_CHARS = 4 * 1024 * 1024

export function isAllowedDeckImageUrl(src: unknown): src is string {
  if (typeof src !== 'string') return false
  const trimmed = src.trim()
  if (!trimmed || trimmed.length > MAX_DATA_IMAGE_CHARS) return false
  return ALLOWED_DATA_IMAGE_RE.test(trimmed)
}

/** Strict allow-list for Deck external links and OpenUI `@OpenUrl` actions. */
export function isSafeDeckExternalUrl(url: unknown): url is string {
  if (typeof url !== 'string') return false
  const trimmed = url.trim()
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) return false
  try {
    const parsed = new URL(trimmed)
    return parsed.protocol === 'http:' || parsed.protocol === 'https:'
  } catch {
    return false
  }
}

function formatMarkdownValue(val: unknown, fallback?: string): string {
  if (val === undefined || val === null) return fallback ?? ''
  if (typeof val === 'string') return val
  if (typeof val === 'number' || typeof val === 'boolean') return String(val)
  try {
    const serialized = JSON.stringify(val)
    return serialized === undefined ? (fallback ?? '') : serialized
  } catch {
    return fallback ?? ''
  }
}

/**
 * Single-pass `{{path|default}}` interpolation for Deck Markdown/Note sections.
 * Supports dot paths (`a.b.0.c`), prototype-safe via `lookupPath`, and never re-interpolates substituted strings.
 */
export function interpolateDeckMarkdown(template: string, data: unknown): string {
  if (!template.includes('{{')) return template
  return template.replace(PLACEHOLDER_RE, (_m, rawPath: string, fallback?: string) => {
    const val = lookupPath(data, rawPath.trim())
    return formatMarkdownValue(val, fallback)
  })
}

// ---- 249 §9.5: Front-page metadata context for note sections -------------------------------------------------------

export type FrontpageStoryMeta = {
  id: string
  headline: string
  edition?: number | null
  sourceCount?: number | null
}

export type FrontpageItemMeta = {
  id: string
  title: string
  feed?: string | null
  publishedLabel?: string | null
  summaryOnly?: boolean
}

export type FrontpageEditionMeta = {
  n: number
  timeLabel?: string | null
  storyCount?: number | null
}

export type DeckFrontpageMeta = {
  deckId?: string
  deckTitle?: string
  edition?: FrontpageEditionMeta | null
  stories?: Record<string, FrontpageStoryMeta>
  items?: Record<string, FrontpageItemMeta>
}

export type DeckFrontpageContextValue = {
  meta?: DeckFrontpageMeta
  /** Active deep-link anchor currently highlighted inside this deck. */
  highlightedAnchor?: DeckAnchor | null
  /** Optional custom handler for "Ask about this" (defaults to `askAboutFrontpage`). */
  onAskAbout?: (ref: AttachRef) => void
  /** Optional custom external link opener (defaults to `openLink`). */
  onOpenExternal?: (url: string) => void
  /** Optional navigation handler for opening `/new` on phones. */
  navigate?: (href: string) => void
}

const DeckFrontpageContext = createContext<DeckFrontpageContextValue>({})

export function DeckFrontpageProvider({
  value,
  children,
}: {
  value: DeckFrontpageContextValue
  children: ReactNode
}) {
  return <DeckFrontpageContext.Provider value={value}>{children}</DeckFrontpageContext.Provider>
}

/** Extract front-page story/item/edition lookup tables from a Deck frame's data payload when present. */
export function extractFrontpageMetaFromData(
  data: unknown,
  deckId?: string,
  deckTitle?: string,
): DeckFrontpageMeta | undefined {
  if (!data || typeof data !== 'object') {
    return deckId || deckTitle ? { deckId, deckTitle } : undefined
  }
  const root = data as Record<string, unknown>
  const fp = (root.frontpage && typeof root.frontpage === 'object' ? root.frontpage : root) as Record<
    string,
    unknown
  >
  const stories: Record<string, FrontpageStoryMeta> = {}
  const items: Record<string, FrontpageItemMeta> = {}

  const rawStories = fp.stories
  if (rawStories && typeof rawStories === 'object') {
    const entries = Array.isArray(rawStories) ? rawStories : Object.values(rawStories)
    for (const entry of entries) {
      if (!entry || typeof entry !== 'object') continue
      const rec = entry as Record<string, unknown>
      const id = typeof rec.id === 'string' ? rec.id : typeof rec.cluster === 'string' ? rec.cluster : ''
      const headline = typeof rec.headline === 'string' ? rec.headline : typeof rec.title === 'string' ? rec.title : ''
      if (id && headline) {
        const sourceCount =
          typeof rec.sourceCount === 'number'
            ? rec.sourceCount
            : typeof rec.source_count === 'number'
              ? rec.source_count
              : Array.isArray(rec.items)
                ? rec.items.length
                : null
        const edition = typeof rec.edition === 'number' ? rec.edition : null
        stories[id] = { id, headline, edition, sourceCount }
      }
    }
  }

  const rawItems = fp.items
  if (rawItems && typeof rawItems === 'object') {
    const entries = Array.isArray(rawItems) ? rawItems : Object.values(rawItems)
    for (const entry of entries) {
      if (!entry || typeof entry !== 'object') continue
      const rec = entry as Record<string, unknown>
      const id = typeof rec.id === 'string' ? rec.id : ''
      const title = typeof rec.title === 'string' ? rec.title : ''
      if (id && title) {
        items[id] = {
          id,
          title,
          feed: typeof rec.feed === 'string' ? rec.feed : null,
          publishedLabel:
            typeof rec.publishedLabel === 'string'
              ? rec.publishedLabel
              : typeof rec.published_label === 'string'
                ? rec.published_label
                : null,
          summaryOnly: Boolean(rec.summaryOnly ?? rec.summary_only),
        }
      }
    }
  }

  let edition: FrontpageEditionMeta | null = null
  const rawEd = fp.edition
  if (rawEd && typeof rawEd === 'object') {
    const rec = rawEd as Record<string, unknown>
    if (typeof rec.n === 'number') {
      edition = {
        n: rec.n,
        timeLabel: typeof rec.timeLabel === 'string' ? rec.timeLabel : typeof rec.time === 'string' ? rec.time : null,
        storyCount:
          typeof rec.storyCount === 'number'
            ? rec.storyCount
            : typeof rec.story_count === 'number'
              ? rec.story_count
              : null,
      }
    }
  }

  return {
    deckId,
    deckTitle,
    edition,
    stories: Object.keys(stories).length > 0 ? stories : undefined,
    items: Object.keys(items).length > 0 ? items : undefined,
  }
}

function buildAttachRefForLink(
  parsed: ParsedFrontpageLink,
  meta: DeckFrontpageMeta | undefined,
  fallbackLabel?: string,
): AttachRef {
  const deckTitle = meta?.deckTitle ?? null
  if (parsed.anchor.type === 'story') {
    const story = meta?.stories?.[parsed.anchor.id]
    return frontpageRef({
      type: 'story',
      deckId: parsed.id,
      storyId: parsed.anchor.id,
      edition: parsed.anchor.edition ?? story?.edition ?? meta?.edition?.n ?? null,
      title: story?.headline || fallbackLabel || parsed.anchor.id,
      sourceCount: story?.sourceCount ?? null,
      deckTitle,
    })
  }
  if (parsed.anchor.type === 'item') {
    const item = meta?.items?.[parsed.anchor.id]
    return frontpageRef({
      type: 'item',
      deckId: parsed.id,
      itemId: parsed.anchor.id,
      title: item?.title || fallbackLabel || parsed.anchor.id,
      feed: item?.feed ?? (fallbackLabel || null),
      publishedLabel: item?.publishedLabel ?? null,
      deckTitle,
    })
  }
  return frontpageRef({
    type: 'edition',
    deckId: parsed.id,
    edition: parsed.anchor.edition,
    timeLabel: meta?.edition?.timeLabel ?? null,
    storyCount: meta?.edition?.storyCount ?? null,
    deckTitle,
  })
}

function textFromChildren(children: ReactNode): string {
  if (typeof children === 'string' || typeof children === 'number') return String(children)
  if (Array.isArray(children)) return children.map(textFromChildren).join('')
  if (children && typeof children === 'object' && 'props' in children) {
    const props = (children as { props?: { children?: ReactNode } }).props
    return props ? textFromChildren(props.children) : ''
  }
  return ''
}

function anchorMatches(a: DeckAnchor | null | undefined, b: DeckAnchor): boolean {
  if (!a || a.type !== b.type) return false
  if (a.type === 'edition' && b.type === 'edition') return a.edition === b.edition
  return a.id === b.id
}

/** Deterministic mineral chart token background for a source initial glyph (theme tokens only). */
const GLYPH_BG_TOKENS = [
  'bg-[var(--chart-1)]',
  'bg-[var(--chart-2)]',
  'bg-[var(--chart-3)]',
  'bg-[var(--chart-4)]',
  'bg-[var(--chart-5)]',
  'bg-[var(--chart-6)]',
] as const

export function sourceGlyphStyle(name: string): { glyph: string; bgClass: string } {
  const clean = name.replace(/^the\s+/i, '').trim()
  const words = clean.split(/\s+/).filter(Boolean)
  let glyph = '?'
  if (words.length >= 2) {
    glyph = (words[0]![0] ?? '').toUpperCase()
  } else if (clean.length >= 2) {
    glyph = clean.slice(0, 1).toUpperCase()
  } else if (clean.length === 1) {
    glyph = clean.toUpperCase()
  }
  let hash = 0
  for (let i = 0; i < name.length; i++) hash = (hash * 31 + name.charCodeAt(i)) >>> 0
  const bgClass = GLYPH_BG_TOKENS[hash % GLYPH_BG_TOKENS.length] ?? GLYPH_BG_TOKENS[0]
  return { glyph, bgClass }
}

function DeckMarkdownImage({
  node: _node,
  src,
  alt,
}: ComponentProps<'img'> & { node?: unknown }) {
  if (!isAllowedDeckImageUrl(src)) {
    return (
      <span
        data-deck-blocked-image
        className="inline-block rounded bg-layer-2 px-1.5 py-0.5 text-[11px] text-fg-tertiary"
      >
        [blocked image{alt ? `: ${alt}` : ''}]
      </span>
    )
  }
  return <img src={src.trim()} alt={alt ?? ''} className="max-w-full rounded-lg" />
}

/** 249 §9.5: `theuth://decks/<deck>/(stories|items|editions)/…` rendered as an interactive Ask-about-this chip. */
function FrontpageAskChip({
  parsed,
  children,
}: {
  parsed: ParsedFrontpageLink
  children: ReactNode
}) {
  const ctx = useContext(DeckFrontpageContext)
  const label = textFromChildren(children).trim() || 'Ask about this'
  const isHighlighted = anchorMatches(ctx.highlightedAnchor, parsed.anchor)

  const currentRef = useCallback((): AttachRef => {
    const fallbackTitle = label.toLowerCase().startsWith('ask about') ? undefined : label
    return buildAttachRefForLink(parsed, ctx.meta, fallbackTitle)
  }, [parsed, ctx.meta, label])

  const triggerAsk = useCallback(async () => {
    let ref = currentRef()
    // If we only had a bare id (no story/item metadata in frame data), try `frontpage_get` to enrich title/meta.
    if (ref.title === parsed.anchor.id) {
      const client = useConnection.getState().client
      const res = await frontpageGet(client, parsed.theuthUrl).catch(() => null)
      if (res?.supported) {
        const enriched = frontpageRefFromGetResult(res.data, parsed.id)
        if (enriched) ref = enriched
      }
    }
    if (ctx.onAskAbout) {
      ctx.onAskAbout(ref)
    } else {
      askAboutFrontpage(ref, { navigate: ctx.navigate })
    }
  }, [currentRef, parsed, ctx])

  const onDragStart = (e: DragEvent<HTMLButtonElement>) => {
    e.dataTransfer.setData(DRAG_TYPE, JSON.stringify(currentRef()))
    e.dataTransfer.setData('text/plain', parsed.theuthUrl)
    e.dataTransfer.effectAllowed = 'copy'
  }

  const onContextMenu = (e: MouseEvent<HTMLButtonElement>) => {
    e.preventDefault()
    e.stopPropagation()
    void copyDeepLink(parsed.theuthUrl, 'front-page link')
  }

  const dataAttrs: Record<string, string | undefined> = {
    'data-frontpage-ask': parsed.attachId,
    'data-frontpage-url': parsed.theuthUrl,
    ...(parsed.anchor.type === 'story' ? { 'data-frontpage-story': parsed.anchor.id } : {}),
    ...(parsed.anchor.type === 'item' ? { 'data-frontpage-item': parsed.anchor.id } : {}),
    ...(parsed.anchor.type === 'edition' ? { 'data-frontpage-edition': String(parsed.anchor.edition) } : {}),
    ...(isHighlighted ? { 'data-frontpage-highlighted': 'true' } : {}),
  }

  return (
    <button
      type="button"
      {...dataAttrs}
      draggable={!touch()}
      onDragStart={onDragStart}
      onContextMenu={onContextMenu}
      onClick={(e) => {
        e.preventDefault()
        e.stopPropagation()
        void triggerAsk()
      }}
      title={`Ask about this · drag into a chat · right-click to copy ${parsed.theuthUrl}`}
      className={cn(
        'inline-flex h-6.5 items-center gap-1.5 rounded-full border border-border bg-card px-2.5 text-xs font-semibold text-foreground no-underline transition-colors hover:border-fg-accent hover:bg-info-bg hover:text-fg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:min-h-11 pointer-coarse:px-3.5',
        isHighlighted && 'border-fg-accent bg-info-bg text-fg-accent ring-2 ring-fg-accent/30',
      )}
    >
      <MessageSquare className="size-3 shrink-0" aria-hidden="true" />
      <span>{label}</span>
    </button>
  )
}

/**
 * 249 §9.5: Source link `[Orbit Weekly](https://… "theuth://decks/…/items/it-…")`:
 * - Click opens the original article (`openLink`)
 * - Draggable with `application/x-theuth-attach`
 * - Hover (desktop) or long-press (phone) opens the menu: Open original · Ask about this item · Copy link
 */
function FrontpageSourceChip({
  href,
  itemLink,
  children,
}: {
  href: string
  itemLink: ParsedFrontpageLink
  children: ReactNode
}) {
  const ctx = useContext(DeckFrontpageContext)
  const [menuOpen, setMenuOpen] = useState(false)
  const [alignRight, setAlignRight] = useState(false)
  const closeTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const pressTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const longPressed = useRef(false)
  const wrapRef = useRef<HTMLSpanElement>(null)

  const openMenu = useCallback(() => {
    if (wrapRef.current && typeof window !== 'undefined') {
      const rect = wrapRef.current.getBoundingClientRect()
      setAlignRight(rect.left + 248 > window.innerWidth - 12 && rect.right > 248)
    }
    setMenuOpen(true)
  }, [])

  const label = textFromChildren(children).trim() || 'Source'
  const { glyph, bgClass } = sourceGlyphStyle(label)
  const itemMeta = itemLink.anchor.type === 'item' ? ctx.meta?.items?.[itemLink.anchor.id] : undefined
  const isHighlighted = anchorMatches(ctx.highlightedAnchor, itemLink.anchor)

  const clearTimers = () => {
    if (closeTimer.current) {
      clearTimeout(closeTimer.current)
      closeTimer.current = null
    }
    if (pressTimer.current) {
      clearTimeout(pressTimer.current)
      pressTimer.current = null
    }
  }

  useEffect(() => () => clearTimers(), [])

  // Close menu on outside click/tap or Escape.
  useEffect(() => {
    if (!menuOpen) return
    const onDocPointer = (ev: PointerEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(ev.target as Node)) {
        setMenuOpen(false)
      }
    }
    const onKey = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape') setMenuOpen(false)
    }
    document.addEventListener('pointerdown', onDocPointer)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('pointerdown', onDocPointer)
      document.removeEventListener('keydown', onKey)
    }
  }, [menuOpen])

  const currentRef = useCallback((): AttachRef => {
    return buildAttachRefForLink(itemLink, ctx.meta, label)
  }, [itemLink, ctx.meta, label])

  const openOriginal = () => {
    setMenuOpen(false)
    if (ctx.onOpenExternal) {
      ctx.onOpenExternal(href)
    } else {
      void openLink(href)
    }
  }

  const askAboutItem = async () => {
    setMenuOpen(false)
    let ref = currentRef()
    if (ref.title === label || ref.title === itemLink.anchor.id) {
      const client = useConnection.getState().client
      const res = await frontpageGet(client, itemLink.theuthUrl).catch(() => null)
      if (res?.supported) {
        const enriched = frontpageRefFromGetResult(res.data, itemLink.id)
        if (enriched) ref = enriched
      }
    }
    if (ctx.onAskAbout) {
      ctx.onAskAbout(ref)
    } else {
      askAboutFrontpage(ref, { navigate: ctx.navigate })
    }
  }

  const copyItemLink = () => {
    setMenuOpen(false)
    void copyDeepLink(itemLink.theuthUrl, 'item link')
  }

  const scheduleClose = () => {
    if (closeTimer.current) clearTimeout(closeTimer.current)
    closeTimer.current = setTimeout(() => setMenuOpen(false), 180)
  }

  const cancelClose = () => {
    if (closeTimer.current) {
      clearTimeout(closeTimer.current)
      closeTimer.current = null
    }
  }

  const onDragStart = (e: DragEvent<HTMLAnchorElement>) => {
    setMenuOpen(false)
    e.dataTransfer.setData(DRAG_TYPE, JSON.stringify(currentRef()))
    e.dataTransfer.setData('text/plain', itemLink.theuthUrl)
    e.dataTransfer.effectAllowed = 'copy'
  }

  const shortItemHint =
    itemLink.anchor.type === 'item'
      ? `theuth://…/items/${itemLink.anchor.id.slice(0, 7)}…`
      : itemLink.theuthUrl

  return (
    <span
      ref={wrapRef}
      data-frontpage-source-chip={itemLink.anchor.id}
      data-frontpage-item={itemLink.anchor.type === 'item' ? itemLink.anchor.id : undefined}
      data-frontpage-highlighted={isHighlighted ? 'true' : undefined}
      className="relative inline-flex items-center align-baseline"
      onMouseEnter={() => {
        if (touch()) return
        cancelClose()
        openMenu()
      }}
      onMouseLeave={() => {
        if (touch()) return
        scheduleClose()
      }}
    >
      <a
        href={href}
        target="_blank"
        rel="noopener noreferrer"
        draggable={!touch()}
        onDragStart={onDragStart}
        onTouchStart={() => {
          longPressed.current = false
          pressTimer.current = setTimeout(() => {
            longPressed.current = true
            openMenu()
          }, 420)
        }}
        onTouchEnd={() => {
          if (pressTimer.current) {
            clearTimeout(pressTimer.current)
            pressTimer.current = null
          }
        }}
        onTouchMove={() => {
          if (pressTimer.current) {
            clearTimeout(pressTimer.current)
            pressTimer.current = null
          }
        }}
        onClick={(e) => {
          if (longPressed.current) {
            e.preventDefault()
            longPressed.current = false
            return
          }
          if (ctx.onOpenExternal) {
            e.preventDefault()
            ctx.onOpenExternal(href)
          }
        }}
        onContextMenu={(e) => {
          e.preventDefault()
          e.stopPropagation()
          openMenu()
        }}
        className={cn(
          'inline-flex items-center gap-1 rounded px-1 py-0.5 text-[11.5px] font-medium text-fg-accent !no-underline transition-colors hover:bg-info-bg pointer-coarse:min-h-9 pointer-coarse:px-1.5',
          (menuOpen || isHighlighted) && 'bg-info-bg ring-1 ring-fg-accent',
        )}
      >
        <span
          aria-hidden="true"
          className={cn(
            'inline-flex size-3.5 shrink-0 items-center justify-center rounded-[4px] text-[8.5px] font-bold text-primary-foreground',
            bgClass,
          )}
        >
          {glyph}
        </span>
        <span>{children}</span>
        {itemMeta?.summaryOnly && (
          <span title="summary only" aria-label="summary only" className="inline-flex items-center">
            <Lock className="size-2.5 shrink-0 text-fg-tertiary" aria-hidden="true" />
          </span>
        )}
      </a>

      {menuOpen && (
        <span
          role="menu"
          data-frontpage-source-menu={itemLink.anchor.id}
          onMouseEnter={cancelClose}
          onMouseLeave={scheduleClose}
          className={cn(
            'absolute top-full z-30 mt-1 block w-60 max-w-[calc(100vw-2rem)] rounded-lg border border-border bg-popover p-1 text-xs text-popover-foreground shadow-lg',
            alignRight ? 'right-0' : 'left-0',
          )}
        >
          <button
            type="button"
            role="menuitem"
            data-source-menu-action="open"
            onClick={(e) => {
              e.preventDefault()
              e.stopPropagation()
              openOriginal()
            }}
            className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left hover:bg-layer-2 pointer-coarse:min-h-11"
          >
            <span className="whitespace-nowrap">Open original</span>
            <ExternalLink className="ml-auto size-3 shrink-0 text-fg-tertiary" aria-hidden="true" />
          </button>
          <button
            type="button"
            role="menuitem"
            data-source-menu-action="ask"
            onClick={(e) => {
              e.preventDefault()
              e.stopPropagation()
              void askAboutItem()
            }}
            className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left font-medium hover:bg-layer-2 pointer-coarse:min-h-11"
          >
            <span className="whitespace-nowrap">Ask about this item</span>
          </button>
          <button
            type="button"
            role="menuitem"
            data-source-menu-action="copy"
            onClick={(e) => {
              e.preventDefault()
              e.stopPropagation()
              copyItemLink()
            }}
            className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left hover:bg-layer-2 pointer-coarse:min-h-11"
          >
            <span className="shrink-0 whitespace-nowrap">Copy link</span>
            <span className="ml-auto min-w-0 truncate font-mono text-[10px] text-fg-tertiary">{shortItemHint}</span>
            <Link2 className="size-3 shrink-0 text-fg-tertiary" aria-hidden="true" />
          </button>
        </span>
      )}
    </span>
  )
}

function DeckMarkdownLink({
  node: _node,
  href,
  title,
  children,
}: ComponentProps<'a'> & { node?: unknown }) {
  // 249 §9.5: front-page deep links in note sections render as interactive Ask-about-this chips.
  const fpLink = parseFrontpageLink(href)
  if (fpLink) {
    return <FrontpageAskChip parsed={fpLink}>{children}</FrontpageAskChip>
  }

  const deep = parseDeepLink(href)
  if (deep) {
    return (
      <a
        href={deep.theuthUrl}
        data-deck-deep-link={deep.path}
        className="underline underline-offset-2"
        onClick={(e) => {
          e.preventDefault()
          e.stopPropagation()
          openDeepLink(deep.path)
        }}
      >
        {children}
      </a>
    )
  }

  if (!isSafeDeckExternalUrl(href)) {
    return (
      <span data-deck-blocked-link className="text-fg-tertiary">
        {children}
      </span>
    )
  }

  // 249 §9.5: external article source links carry their item's `theuth://` link in the Markdown title.
  const itemLink = title ? parseFrontpageLink(title) : null
  if (itemLink) {
    return (
      <FrontpageSourceChip href={href.trim()} itemLink={itemLink}>
        {children}
      </FrontpageSourceChip>
    )
  }

  return (
    <a
      href={href.trim()}
      title={title}
      target="_blank"
      rel="noopener noreferrer"
      className="underline underline-offset-2"
    >
      {children}
    </a>
  )
}

/**
 * Safe rehype pipeline for Deck Markdown:
 * - Omits `defaultRehypePlugins.raw` so raw HTML is NEVER parsed (`skipHtml` drops it).
 * - Preserves `data` protocol on `img.src` so inline base64 raster data URIs reach `DeckMarkdownImage`
 *   while external `http(s)` images are blocked both by harden/sanitize and by `DeckMarkdownImage`.
 */
const sanitizeTuple = defaultRehypePlugins.sanitize as [
  unknown,
  {
    protocols?: { href?: string[]; src?: string[] }
    attributes?: Record<string, unknown[]>
  },
]
const hardenTuple = defaultRehypePlugins.harden as
  | [unknown, Record<string, unknown>]
  | undefined

// Built on first use, not at module init: `rehypePlugins` is an imported const (release chunk order).
const buildDeckMarkdownRehype = (): PluggableList => rehypePlugins
  .filter((p) => p !== defaultRehypePlugins.raw)
  .map((p) => {
    if (Array.isArray(p) && p[0] === sanitizeTuple[0]) {
      const cfg = (p[1] ?? {}) as {
        protocols?: { href?: string[]; src?: string[] }
        attributes?: Record<string, unknown[]>
      }
      const existingA = Array.isArray(cfg.attributes?.a) ? cfg.attributes.a : []
      return [
        p[0],
        {
          ...cfg,
          attributes: {
            ...cfg.attributes,
            a: existingA.includes('title') ? existingA : [...existingA, 'title'],
          },
          protocols: {
            ...cfg.protocols,
            href: ['http', 'https', 'theuth'],
            src: ['data'],
          },
        },
      ]
    }
    if (hardenTuple && Array.isArray(p) && p[0] === hardenTuple[0]) {
      const cfg = (p[1] ?? {}) as Record<string, unknown>
      return [
        p[0],
        {
          ...cfg,
          defaultOrigin: 'https://deck.invalid',
          allowedImagePrefixes: ['data:image/'],
          allowedLinkPrefixes: ['*'],
          allowedProtocols: ['http:', 'https:', 'theuth:'],
          allowDataImages: true,
        },
      ]
    }
    return p
  }) as PluggableList
let deckMarkdownRehypeCache: PluggableList | undefined
export const deckMarkdownRehype = (): PluggableList => (deckMarkdownRehypeCache ??= buildDeckMarkdownRehype())

export const deckMarkdownComponents: Components = {
  td: MarkdownTd,
  img: DeckMarkdownImage,
  a: DeckMarkdownLink,
}

/**
 * Module-scoped Streamdown plugins for Deck notes: renders fenced `json-render` and `mermaid`
 * blocks as diagrams and `typst` blocks typeset by the engine (after `{{a.b}}` interpolation has been applied).
 */
export const deckMarkdownPlugins: PluginConfig = {
  code,
  renderers: [
    { language: 'json-render', component: JsonRenderFence },
    { language: 'mermaid', component: MermaidFence },
    { language: 'typst', component: TypstFence },
  ],
}

/**
 * Restricted static Markdown renderer shared by Deck `note` sections and Deck OpenUI
 * `MarkDownRenderer` components: `mode="static"`, `skipHtml`, no raw HTML parsing,
 * external image blocking, safe `http(s)`-only links, and fenced `json-render`/`mermaid` diagrams.
 */
export function DeckMarkdown({ children, className }: { children: string; className?: string }) {
  return (
    <Streamdown
      mode="static"
      skipHtml
      plugins={deckMarkdownPlugins}
      rehypePlugins={deckMarkdownRehype()}
      components={deckMarkdownComponents}
      className={
        className ??
        'text-xs leading-relaxed text-fg-secondary [&_a]:underline [&_a]:underline-offset-2 [&_p]:my-1 [&_ul]:my-1 [&_ol]:my-1 [&_pre]:my-1.5 [&_code]:font-mono'
      }
    >
      {children}
    </Streamdown>
  )
}

/** Live-interpolated collaborative Markdown note section for Decks. */
export function DeckNoteSection({
  content,
  data,
  deckId,
  deckTitle,
  highlightedAnchor,
  onAskAbout,
  onOpenExternal,
  navigate,
}: {
  content: string
  data: unknown
  deckId?: string
  deckTitle?: string
  highlightedAnchor?: DeckAnchor | null
  onAskAbout?: (ref: AttachRef) => void
  onOpenExternal?: (url: string) => void
  navigate?: (href: string) => void
}) {
  const rendered = useMemo(() => interpolateDeckMarkdown(content, data), [content, data])
  const parentCtx = useContext(DeckFrontpageContext)
  const fpMeta = useMemo(
    () => extractFrontpageMetaFromData(data, deckId ?? parentCtx.meta?.deckId, deckTitle ?? parentCtx.meta?.deckTitle),
    [data, deckId, deckTitle, parentCtx.meta?.deckId, parentCtx.meta?.deckTitle],
  )
  const ctxValue = useMemo<DeckFrontpageContextValue>(
    () => ({
      meta: fpMeta ?? parentCtx.meta,
      highlightedAnchor: highlightedAnchor ?? parentCtx.highlightedAnchor,
      onAskAbout: onAskAbout ?? parentCtx.onAskAbout,
      onOpenExternal: onOpenExternal ?? parentCtx.onOpenExternal,
      navigate: navigate ?? parentCtx.navigate,
    }),
    [fpMeta, parentCtx, highlightedAnchor, onAskAbout, onOpenExternal, navigate],
  )

  return (
    <DeckFrontpageProvider value={ctxValue}>
      <div data-deck-note-markdown>
        <DeckMarkdown>{rendered}</DeckMarkdown>
      </div>
    </DeckFrontpageProvider>
  )
}
