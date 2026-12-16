// The one router for a clicked link. Every place that opens an address for the user calls `openLink`; the scanner test
// (`open-link.guard.test.ts`) fails on a raw `openUrl`, `shell.open` or `window.open` anywhere else.
//
//   - `theuth://`, `file://`, `mailto:` and every other non-http(s) address: the system opener, as before, untouched
//     (in-app `theuth://` routing is the caller's: `useOpenChatLink`, `parseTheuthHref`).
//   - http(s) with "Open links in theuth's browser" on (Settings › General › Appearance › Links) and no modifier: a web
//     tile, where the shell has native web views (desktop, iPad, iPhone) and a chat surface is on screen to hold it.
//   - Anything else: the system browser, exactly as `openExternal` did.
//   - `forceSystem`, ⌘/Ctrl-click and middle-click always take the system browser.
//
// Which chat owns the tile: the chat the user is in. `usePanes.focused` is the chat of the route (`/c/$id`: the route
// keeps the URL on it) and stays the last active chat when the user moves to another page. On a desktop or iPad that
// chat must be laid out here (a page without panes, Settings, has none: the link then opens in the system browser,
// since a tile placed behind that page would never show); on a phone a `PhoneWebView` must be mounted.
//
// The tile half (`open-link-tile.ts`) pulls in the panes and the web view stores, so it is registered by `App`
// (`installLinks`) instead of imported here: a settings page or a wizard that only calls `openLink` stays light, and a
// window without it (a pop-out, a test) opens the system browser.
//
// The tile is what `show_web` makes (`web-arrival.ts`): same id (`sha256(session ‖ "\n" ‖ origin)`, 205 D4), so a second
// link to an origin navigates the tile that is open (a popped-out window included) and a later `show_web` of that origin
// reuses it; `webViewOpened` places it beside the chat, or full screen on a phone (`PhoneWebView`, whose chrome comes
// from `ui/safe-chrome`). The native view is created by the tile's own frame when it mounts (`WebFrame`, `PhoneWebView`
// attach), so no engine call is needed to open it; the frame then reports its address to the engine with the existing
// `web_view_state` (a tile the engine never listed: it is left out of `open_tiles`, as every client-only tile is).

import { parseDeepLink } from '@/lib/deep-links'
import { useLinkSettings } from '@/lib/link-settings'
import { installLongPress, useLinkMenu } from '@/lib/link-longpress'
import { openSystem, openSystemStrict } from '@/lib/platform'

/** The tile half: open `href` in a web tile when the shell and the screen allow it; whether it did. */
export type TileOpener = (href: string) => boolean
/** The in-app deep-link half: open a parsed theuth route in a pane beside the current one (switching/peeking across Spaces). */
export type DeepLinkOpener = (path: string) => boolean

let tiler: TileOpener | null = null
let deepOpener: DeepLinkOpener | null = null

/** The parts of a click that pick the system browser. */
export type LinkClick = { metaKey?: boolean; ctrlKey?: boolean; button?: number }

export type LinkOpts = {
  /** The system browser, whatever the setting says: sign-in flows, OS settings panes, the tile's own Open in browser. */
  forceSystem?: boolean
  /** The click behind the link: ⌘/Ctrl or the middle button means the system browser. */
  event?: LinkClick
  /** A refusal of the OS opener rejects the returned promise (a privacy-pane deep link) instead of falling back to a tab. */
  strict?: boolean
}

/** ⌘/Ctrl-click or middle-click: the user asked for the system browser. */
export const wantsSystem = (e: LinkClick | undefined): boolean => e !== undefined && (e.metaKey === true || e.ctrlKey === true || e.button === 1)

/** The tile, when the setting is on, `tiler` is installed and it takes the address. */
const openTile = (href: string): boolean => useLinkSettings.getState().inTile && tiler !== null && tiler(href)

/**
 * Plain `<a target="_blank">` anchors (a LinkList card, a scraped source, a read-only note, a deck's markdown) have no
 * handler of their own; with the setting on, a left click on one opens the tile instead. Everything else is left to the
 * anchor, as today (the shell sends a `_blank` to the system browser): setting off, a modifier, an anchor some component
 * already handled (`defaultPrevented`), a link inside editable text, a download, an in-app address, or no chat surface
 * to hold a tile.
 *
 * It also owns the long-press: on touch, holding any http(s) anchor the setting routes to the tile offers **Open in
 * system browser** (`lib/link-longpress.ts`, drawn by `LinkMenuHost`), wherever the link is drawn. With the setting off
 * a tap already opens the system browser, so there is no menu. Installed once, by `App`, with the tile half.
 */
export function installLinks(tile: TileOpener, deepLink?: DeepLinkOpener): () => void {
  tiler = tile
  if (deepLink) deepOpener = deepLink
  const onClick = (e: MouseEvent) => {
    if (e.defaultPrevented || e.button !== 0 || !(e.target instanceof Element)) return
    const a = e.target.closest('a[href]')
    if (!(a instanceof HTMLAnchorElement) || a.target !== '_blank' || a.hasAttribute('download')) return
    if (a.closest('[contenteditable="true"]') || a.origin === location.origin) return
    if (!wantsSystem(e) && openTile(a.href)) e.preventDefault()
  }
  document.addEventListener('click', onClick)
  const offPress = installLongPress(
    (a) =>
      useLinkSettings.getState().inTile &&
      tiler !== null &&
      /^https?:$/.test(a.protocol) &&
      a.origin !== location.origin &&
      !a.hasAttribute('download') &&
      // Editable text keeps the platform's selection gesture; `LinkMenu` anchors already carry their own menu.
      !a.closest('[contenteditable="true"],[data-link-menu]'),
    useLinkMenu.getState().show,
  )
  return () => {
    if (tiler === tile) tiler = null
    if (deepLink && deepOpener === deepLink) deepOpener = null
    document.removeEventListener('click', onClick)
    offPress()
  }
}

/** Open a link the user clicked. Resolves when handed to the opener; rejects only for `strict` and a refused system open. */
export function openLink(href: string, opts: LinkOpts = {}): Promise<void> {
  if (!opts.forceSystem && !wantsSystem(opts.event) && openTile(href)) return Promise.resolve()
  if (opts.strict) return openSystemStrict(href)
  openSystem(href)
  return Promise.resolve()
}

/** An OpenUI `@OpenUrl` (an `open_url` action) from an app, a chat fence or a plugin surface: an http(s) address opens
 * through `openLink` (the owner's click on the card is the user gesture); a valid `theuth://` deep link or app route
 * (`/tasks/<id>`, `/c/<session>`, `/decks/<id>#<section>`, `/notes/<id>#<block>`, `/attention/<item>`, `/settings/…`)
 * opens in a pane beside the current one (switching/peeking across Spaces as needed); `false` for anything else. */
export function openUrlAction(url: unknown, openDeep?: DeepLinkOpener): boolean {
  if (typeof url !== 'string') return false
  const trimmed = url.trim()
  if (/^https?:\/\//i.test(trimmed)) {
    void openLink(trimmed)
    return true
  }
  const parsed = parseDeepLink(trimmed)
  if (!parsed) return false
  if (openDeep) return openDeep(parsed.path)
  if (deepOpener) return deepOpener(parsed.path)
  void import('@/lib/open-deep-link').then((m) => m.openDeepLink(parsed.path))
  return true
}

/** The one member of `window` the polyfill replaces. */
type WindowOpener = { open: Window['open'] }

/**
 * The Tauri webview has no popup handler, so `window.open` (Streamdown's link-safety "Open link", a library's own
 * popup) is a silent no-op: replace it on `target` with the router. An http(s) address then follows the setting (the
 * tile when on, else the system browser); anything else (`mailto:`, `tel:`, a custom scheme) is `forceSystem`. `strict`
 * keeps the end of the chain at `openSystemStrict`, which never calls `window.open` again, so the polyfill cannot
 * recurse through `openSystem`'s browser fallback. A refusal goes to `onError`. Returns the restore.
 */
export function installWindowOpen(target: WindowOpener, onError: (err: unknown) => void): () => void {
  const original = target.open
  target.open = (url) => {
    if (url) {
      const href = String(url)
      void openLink(href, { strict: true, forceSystem: !/^https?:\/\//i.test(href) }).catch(onError)
    }
    return null
  }
  return () => {
    target.open = original
  }
}
