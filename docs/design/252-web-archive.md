# 252 — Web archive: save a page as an offline artifact (reader, single-file page, screenshot, PDF)

Status: **design for sign-off · 2026-12-18 · nothing built.** Written against `bd/main` `6d113e33a`. Number 252 was free
on `bd/main` (highest was 251). Builds on 35 (artifacts), 49 (search), 68 (mesh artifacts), 122 (web reading),
144 (notebooks), 205 (web view tile), 209 (shared browser profile), 233 (projects), 249 §9.7 (article cache) and the
iOS Share Extension (`067127a96`, 2026-12-16).

The owner's ask (2026-12-18 00:58): *"I want a feature in theuth kinda like linkwarden that can archive a webpage as an
artifact in a few formats, agents should have tools, and i should have a nice ux for viewing in pane, in chat session,
and in library. … I want to be able to tell an agent to archive this page or save this for later and it becomes an
artifact so it's accessible even offline."* Related (2026-12-09): an iOS/iPadOS share-sheet "send to theuth" action
with a "save this for later" prompt.

Mocks (open in a browser; `#pane`, `#library`, add `-dark` for the dark theme): [`252-web-archive/mock.html`](252-web-archive/mock.html)

| Screen | Light | Dark |
|---|---|---|
| Chat card + pane viewer (Reader tab, snapshot rail) | [png](252-web-archive/png/pane-light.png) | [png](252-web-archive/png/pane-dark.png) |
| Library, `type:archive` grid + list | [png](252-web-archive/png/library-light.png) | [png](252-web-archive/png/library-dark.png) |

All titles, sites and sizes in the mocks are invented. The PNGs were rendered with headless Chrome at 1440×900, 2×,
and checked by eye before commit.

## 0. Decisions in one screen (proposed; the owner rules on §14)

1. **One new artifact kind, `webarchive`.** A capture is an ordinary artifact record in the existing store (35): it
   belongs to the session that made it, shows as a chat card, lists in the Library and travels over the existing mesh
   blob fetch (68 §7). Its blob is a small **manifest** (`<slug>.webarchive.json`); each captured format is its own
   content-addressed blob in the same store, so unchanged formats dedupe across snapshots for free. It is **never**
   `Kind::Html`, because html artifacts run scripts in chat (`HtmlPage.tsx` uses `sandbox="allow-scripts allow-forms"`).
2. **Formats by default:** reader (markdown + clean HTML with images inlined), single-file page (HTML, all assets
   inlined, scripts removed), screenshot (full-page), thumbnail, metadata. **On demand or opt-in:** PDF, WARC (and a
   WACZ export), video. Budgets in §5; a typical article costs 1–4 MB.
3. **Capture is in-process Rust, no Docker, Node or Python.** [monolith](https://github.com/Y2Z/monolith) (0BSD) as a
   library with theuth's own fetcher plugged in; [dom_smoothie](https://github.com/niklak/dom_smoothie) (MIT, a
   Readability.js port) for reader metadata and HTML; theuth's existing `html-to-markdown-rs` for markdown. Screenshot
   and PDF come from the **native webview the user already has** (the tile, or an offscreen render in the connected
   app), because the embedded obscura browser is V8 + its own layout, not Chromium, and cannot print.
4. **Four ways in, one pipeline:** a URL, the page in the user's web view tile (captured from the live DOM, so
   signed-in and paywalled pages the user can see are saved as seen), a batch of URLs, and the iOS share sheet.
5. **The user's sign-in is used, never stored.** Cookies from the shared profile (209) go only to the page's own site,
   never into the archive; scripts, hidden inputs and token-bearing JSON islands are stripped from credentialed
   captures (§10).
6. **Viewing never runs a script or touches the network.** Archived HTML renders in `<iframe sandbox="">` with a CSP of
   `default-src 'none'` plus `data:` for images, fonts, styles and media; "Open live" opens the URL in a web view tile
   instead.
7. **A replicated index makes the Library whole on every device.** Two small tables ride `replica::attach` (URL,
   title, tags, "later" and read state, snapshot list with format sizes). Blobs stay lazy, except that phones prefetch
   the thumbnail and reader for "Saved for later" and recent items inside an offline budget (default 1 GB).
8. **Agent tools:** `archive_page` (read-only tier, like `show` and `scrape_url`: no approval), `archive_list` and
   `archive_read` (read-only), `archive_update` (mutating) and `archive_delete` (destructive). "Archive this", "save
   this for later" and "keep a copy" route to `archive_page` through a prompt line and the `web-archive` skill (§7.6).
9. **The share sheet gets a "Save for later" mode** that queues an archive intent. The app drains it straight into the
   engine's capture RPC: no model turn, nothing to approve, and it works when the model is down (§8.5).
10. **WARC/WACZ is export-grade, not a viewer.** Full-fidelity replay (wabac.js) needs a service worker on https or
    localhost, which our sandboxed, opaque-origin viewer cannot have. Phase 3 writes WARC and exports WACZ for
    ReplayWeb.page; in-app replay is a later question (§14 Q4).

## 1. Goal and non-goals

### 1.1 Goal

Any theuth user can say "archive this page" or "save this for later" (in chat, from a web view tile, or from the iOS
share sheet), and get an artifact that:

- opens **offline** on every device they own, with a readable view first and the page as it looked second;
- is **searchable** by its text, site, title and tags, from the Library and by agents;
- keeps **snapshots over time**, with "what changed" between them;
- can be read by agents **without touching the network again** (`archive_read`), so a saved page is a durable source.

### 1.2 User stories

- *Chat.* "Save this for later: https://…" → a card appears in a few seconds with the reader preview, an Offline
  badge and an "Open in pane" button; the item is in Library › Saved for later.
- *Tile.* The user is reading a signed-in page in a web view tile and says "archive this". The agent captures the
  tile's live DOM, so what the user sees, paywall lifted by their own sign-in, is what is saved.
- *Batch.* "Archive every link in yesterday's thread" → one background job; one stacked card that fills in per URL.
- *Phone.* In Safari: Share → theuth → **Save for later** → done. Later, on the subway, the reader opens with no
  signal.
- *Agent as reader.* "What did that article I saved last week say about two-phase borrows?" → `archive_list` +
  `archive_read` answer from the saved text, citing the snapshot.

### 1.3 Non-goals (v1)

- **Not a crawler or a site mirror.** One page per capture. Whole-site capture stays with `crawl()` and, for archivists,
  browsertrix-crawler (§3.8).
- **Not a bookmark sync service.** No browser extension, no Floccus/Netscape sync in v1 (import is phase 4).
- **No public sharing of archives by default.** `share_publish` of an archive is possible later and never for a
  credentialed snapshot (§10.4).
- **No in-app full-fidelity replay** of script-driven pages (§4.4, §14 Q4).
- **No video download by default** (§5.3, phase 4).
- **Not a replacement for notebooks.** An archive can be added to a notebook as a source without refetching (§12.3);
  notebooks stay the place for research and insights.

## 2. What theuth already has (evidence, `bd/main` `6d113e33a`)

| Piece | Where | What it gives us | Gap for this feature |
|---|---|---|---|
| Artifact store | `crates/artifact/src/store.rs`, `lib.rs` | Content-addressed blobs `<data_dir>/artifacts/<sha16>.<ext>`, sqlite index, per-`(session, name)` versions, `Commit`/`CommitWithSidecars` (`lib.rs:401`) for tool-made artifacts with a source and a preview | No multi-file record; `MAX_BYTES` is 32 MiB for non-media (`lib.rs:109`); `sweep()` keeps only `id` and `source` blobs alive (`store.rs:3256`), so format blobs need a live-set hook |
| Artifact kinds | `Kind` enum (`lib.rs:153-188`), `kind.rs`, viewer dispatch `components/artifacts/Viewer.tsx` | 18 kinds incl. `Html`, `Pdf`, `Image`, `Archive` (zip listing) | No web-archive kind; `Html` renders in a no-script iframe in the pane, but its CSP allows `img-src https: http:` (`Viewer.tsx:62`), so an archived page could still beacon out |
| Chat cards | `components/chat/ArtifactCard.tsx`, `HtmlPage.tsx` | Card per `show`; html pages run with `allow-scripts allow-forms` (`HtmlPage.tsx:227`); iOS "heavy page" guard (`lib/page-weight.ts`) | Wrong sandbox for archived pages; needs its own card |
| Library | `components/library/UnifiedLibrary.tsx`, `librarySources.ts` registry, `sources/artifacts.ts` | One filtered list, type chips, `type:`/`sub:` tokens; a new type is one adapter file + one registry line | No grid/thumbnail mode, no tags |
| Tiles | `lib/tiles.ts`, `components/tiles/*`; `show_web` (205) native child webview; `WebViewOp` {Script, Navigate, Back, Forward, Reload, Snapshot, Stop} (`artifact/src/webview.rs:393`) | The agent can already run a script in the user's tile and take a viewport PNG (`apple_tile.rs` uses WebKit `takeSnapshot`) | No full-page snapshot, no print-to-PDF op |
| Headless browser | `crates/browser` — obscura (V8 + own DOM/layout, `skymoore/obscura` fork), 16 `browser_*` tools, `browser_screenshot` | Renders JS pages; loads the shared profile (209) | Not Chromium: no print-to-PDF; screenshots are approximate (known CSS misrenders) |
| Shared sign-in | `crates/webprofile` (209): one sealed, mesh-replicated cookie jar + localStorage for the tile and obscura | Signed-in fetches without the user re-logging | The plain `web` fetcher sends no cookies (122 §5) |
| Fetch, scrape, crawl | `crates/web` (fetcher, SSRF `check_url`, `url::canonicalize`), `crates/scrape` (fetch → obscura ladder, `article.rs` paywall/consent classification), `crates/firecrawl-native` (`extract::select_main`, 122 D8) + `html-to-markdown-rs` 3.12 | Good main-content markdown, wall detection, canonical URL keys | No asset inlining, no byline/date/lead-image metadata, no image-preserving reader HTML |
| Notebook URL sources | `document/src/ingest/routes/url.rs` (144) | `source_add(url=…)` stores page **markdown** as a source document, indexed in `documents/index.sqlite` (FTS5 `nb_blocks` + `vec0`, `index/db.rs:22`) | Text only, no page, no images; tied to a notebook; `source_add` is mutating (asks) |
| Article cache | `crates/decks/src/article_cache.rs` (249 §9.7) | Engine-local, anonymous, 256 MB LRU cache of article text keyed by canonical URL | A cache, not a keepsake: evicts, no cookies, not synced |
| Search | `artifact/src/search.rs` (49 §3.2), `search()` | Artifacts are matched on name/title and on their complete saved text (UTF-8 kinds; PDFs/Office through `tools::doc`), in an in-memory index rebuilt per store generation | Would read a manifest, not the page text; no FTS for artifacts |
| Mesh | `artifact/src/mesh.rs` (`theuth/artifacts/1`), `blobs.rs` (iroh-blobs, not on iOS), `crates/replica` (LWW small-record replication) | Any engine fetches a missing blob or record from peers on demand and caches it | Nothing is prefetched: a phone has an archive only after opening it online |
| Tool risk | `tools/src/lib.rs:229` `Risk`; default policy read_only=allow, mutating=ask, destructive=ask (`:1033`) | `show`, `scrape_url`, `read_url`, `browser_open` are read-only; `source_add`, `doc_insert` are mutating; browser acting calls on signed-in pages escalate to mutating (209 D14, `browser/src/tools.rs:622`) | — |
| iOS Share Extension | `crates/desktop/gen/apple/ShareExtension/*`, `crates/desktop/src/ios_share_queue.rs`, `ui/src/lib/ios-share-queue.ts` (`067127a96`, `0d73ce22a`) | **Exists on main.** Accepts up to 10 URLs, 1 web page, text, images, files (`Info.plist:27-38`); writes an App Group queue; the app drains it into a chosen desk/chat as a message (`composeSharedMessage`, which sends *"Save this for later"* when the item has no note and no text, `ios-share-queue.ts:68`) | Only a chat message: no archive intent, no page DOM (no `NSExtensionJavaScriptPreprocessingFile`), so a signed-in Safari page is refetched anonymously |
| File formats | `crates/formats-*`, `crates/archives` | Viewers for engineering files, zip/tar listings | Nothing reads WARC, WACZ, MHTML or `.webarchive` today |

**Overlaps to resolve, not duplicate.** Reader extraction exists three times already (scrape markdown, notebook URL
sources, the article cache), all built on `select_main` + `html-to-markdown-rs`. The archive reuses that path for its
markdown so the text an agent reads from an archive matches what `read_url` would have said, and adds dom_smoothie
only for what that path lacks: byline, dates, site name, lead image and image-preserving reader HTML (§4.3). The
notebook URL source and the article cache stay as they are; §12.3 lets a notebook take an archive as a source.

## 3. Prior art (primary sources read 2026-12-18)

### 3.1 Linkwarden — [github.com/linkwarden/linkwarden](https://github.com/linkwarden/linkwarden) · AGPL-3.0 · TypeScript · 20.7k★ · v2.17.0 (2026-11-10)

A self-hosted collaborative bookmark manager whose README promises "a screenshot, PDF, and single html file of each
webpage", a reader view with highlights and annotations, optional Wayback Machine submission, collections,
sub-collections, tags, AI tagging, full-text search, iOS/Android apps and RSS subscriptions. Its worker
([`apps/worker/lib/archiveHandler.ts`](https://github.com/linkwarden/linkwarden/blob/main/apps/worker/lib/archiveHandler.ts))
asserts the URL is safe for a server-side fetch, opens it once in a Playwright context (`waitUntil: "domcontentloaded"`,
a whole-job timeout of `BROWSER_TIMEOUT` minutes, default 5), reads `page.content()` and fans out: readability
(Mozilla Readability over JSDOM after DOMPurify), a preview image, a full-page JPEG screenshot and `page.pdf()` after an
auto-scroll, and **monolith run as a subprocess with the rendered DOM piped to stdin** (`-I -b <url> -j …`), behind an
SSRF proxy. Every format ends as a path or the literal `"unavailable"`, and `lastPreserved` is stamped; "archival tags"
override the user's per-format defaults. Its Preservation view switches between formats from one navbar.
**We take:** capture once, derive every format from the same rendered DOM; feed monolith the DOM we already have
instead of refetching; an explicit per-format status (never a silent gap); per-tag format policy (§6.4).

### 3.2 Karakeep (formerly Hoarder) — [github.com/karakeep-app/karakeep](https://github.com/karakeep-app/karakeep) · AGPL-3.0 · TypeScript · 31.3k★ · v0.36.0 (2026-12-06)

Bookmarks, notes, images and PDFs with automatic metadata, LLM tagging and summaries, full-text **and semantic**
search, OCR, highlights, a rule engine, RSS auto-hoarding, browser extensions, iOS/Android apps with **offline
reading**, monolith full-page archival, yt-dlp video archiving, and — new — a CLI and
"[official skills](https://docs.karakeep.com/integrations/agentic-skills)" for agents. Its crawler
(`apps/workers/workers/crawler/localCrawler.ts`) runs monolith via `execa`, takes a configurable full-page screenshot,
and accepts a **precrawled archive** (a SingleFile capture uploaded by the extension) in place of its own fetch.
**We take:** agent-first tooling as a first-class surface; accept a capture the client already made (our tile and
share-sheet paths); phone offline reading as a requirement, not a nicety; semantic search over saved text (§12).

### 3.3 ArchiveBox — [github.com/ArchiveBox/ArchiveBox](https://github.com/ArchiveBox/ArchiveBox) · MIT · Python · 29.2k★ · v0.9.77 (2026-10-27)

The archivist's tool: a Snapshot folder per URL of ordinary files — `index.json`/`index.html`, `singlefile.html`
(SingleFile in headless Chrome), a wget clone with `warc/*.gz`, `output.pdf`, a 1440×900 `screenshot.png`, a DOM
dump, `article.html/json` (Readability and Mercury), an archive.org link, `media/` via yt-dlp and `git/` clones —
"no complex proprietary formats, all data is readable without needing to run ArchiveBox". It runs as Docker or a `uv`
install that drives Chrome, wget and yt-dlp. **We take:** redundant formats per snapshot, a plain-files export that
needs no theuth to read (§6.6), and timestamped snapshots as the unit. **We leave:** the external-tool zoo.

### 3.4 wallabag — [github.com/wallabag/wallabag](https://github.com/wallabag/wallabag) · MIT · PHP · 13.1k★ · 2.6.19 (2026-11-24)

The long-running read-it-later server: it "extracts content so that you won't be distracted by pop-ups", stores the
cleaned article (images optionally downloaded), with tags, annotations, reading time and e-book export, plus mobile
apps. **We take:** reader-first presentation and reading time; e-book/PDF export of the reader as an on-demand format
rather than a default capture.

### 3.5 Omnivore — [github.com/omnivore-app/omnivore](https://github.com/omnivore-app/omnivore) · AGPL-3.0 · TypeScript · 16.5k★

A polished reader with highlights, notes, labels, a newsletter inbox and Obsidian/Logseq export. Its README now says
"The Cloud application was deprecated in November of 2024"; the project survives only as a self-hosted stack kept up
by the community. The hosted service ended when the team joined another company (widely reported; not re-verified
from a primary source here), and users had days to export. **We take:** the lesson — a read-later library must be
**local-first and exportable** in open formats, which an engine on the user's own machines gives us; highlights that
flow into notes (phase 4).

### 3.6 Shiori — [github.com/go-shiori/shiori](https://github.com/go-shiori/shiori) · MIT · Go · 11.9k★ · v1.8.0 (2025-09-26)

A Pocket clone "distributed as a single binary" with CLI and web UI; it parses readable content and creates an offline
archive with its sibling library [obelisk](https://github.com/go-shiori/obelisk) (MIT, 324★, a monolith-inspired
single-HTML saver that "accepts cookies, useful for pages that need login or article behind paywall"). **We take:**
proof that a single-binary archiver with readable + single-file formats is enough for most users; cookies are the
paywall answer.

### 3.7 Readeck — [codeberg.org/readeck/readeck](https://codeberg.org/readeck/readeck) · AGPL-3.0 · Go · 1.2k★ (Codeberg) · 0.23.6 (2026-11-21)

Saves "the precious readable content" with text and images stored "the moment you save a link"; "with the exception
of videos, not a single request is made from your browser to an external website". **Every bookmark is one
immutable ZIP** served piecewise or converted to a page or e-book on demand. Labels, favourites, highlights,
**collections as saved search queries**, EPUB export and OPDS. **We take:** the no-external-request rule for viewing
(§10.1); immutable snapshots (§6.3); collections as saved searches, which maps onto Library tokens (§8.3).

### 3.8 Webrecorder — [webrecorder.net](https://webrecorder.net)

The high-fidelity end: [browsertrix-crawler](https://github.com/webrecorder/browsertrix-crawler) (AGPL-3.0, Docker,
Puppeteer + Brave over CDP) writes WARC/WACZ, and [ReplayWeb.page](https://github.com/webrecorder/replayweb.page) /
[wabac.js](https://github.com/webrecorder/wabac.js) (AGPL-3.0) replay it in the browser through a **service worker**
("the static site must be served from either localhost or an HTTPS endpoint"). The
[WACZ 1.1.1 spec](https://github.com/webrecorder/specs/blob/main/wacz/1.1.1/index.md) is a ZIP of `archive/*.warc.gz`, `indexes/index.cdx.gz`,
`pages/pages.jsonl` and `datapackage.json` (+ digest). **We take:** WARC/WACZ as the interchange format for export
(phase 3), so a theuth archive opens in ReplayWeb.page; not the replay stack itself (§4.4).

### 3.9 What the best of them share, and the UX we adopt

- One capture, several **formats**, each with its own status (Linkwarden's navbar, ArchiveBox's folder).
- **Reader first**: every reader-app's default view is clean text with images; the page and screenshot are proof.
- **Highlights** live on the reader (Linkwarden, Readeck, Omnivore, Karakeep) — phase 4 here, on W3C Web Annotation
  selectors theuth already uses for media notes.
- **Saved searches as collections** (Readeck) instead of a folder tree.
- **Mobile offline reading** (Karakeep, Readeck apps) as a sync policy, not a manual download.
- **Accept the client's capture** (Karakeep precrawled archive, Linkwarden SingleFile upload, monolith's capture API).

## 4. Library choices

theuth is AGPL-3.0-or-later; every candidate below is AGPL-compatible unless marked. Versions and dates are from the
crates.io API and the GitHub API on 2026-12-18; stars are GitHub's. "In lock" means `bd/main`'s `Cargo.lock` already
resolves it.

### 4.1 Candidates

| Candidate | Licence | Lang | Embeddable? | Maintenance | Verdict |
|---|---|---|---|---|---|
| [monolith](https://github.com/Y2Z/monolith) ([crate](https://crates.io/crates/monolith)) | 0BSD (repo `LICENSE`, `Cargo.toml` on master); crates.io metadata for 2.12.0 says CC0-1.0 | Rust | **Yes**: `[lib]`, `default-features = false` drops CLI/GUI/browser/reqwest | 15.7k★; v2.12.0 2026-11-02; master is `3.0.0` with commits to 2026-12-14 | **Adopt** (single-file page, later WARC). Master adds a pluggable `Fetcher` trait, `create_monolithic_document_from_capture(Session, CapturedPage)` + `SNAPSHOT_SCRIPT` for apps that already have a webview, `max_asset_size`/`max_total_size`, `isolate`, WARC/HAR/MHTML/WebArchive read and WARC write, and "freeze authenticated browser captures" (`c21335858`). 2.12.0 has only its own blocking reqwest. Pin a master rev (as theuth pins obscura) until 3.0 is published. Its `=` pins already match the lock (`html5ever 0.40.1`, `cssparser 0.38.0`, `reqwest 0.13.5`, `url 2.5.9`, `serde_json 1.0.157`, `base64 0.23.1`, `sha2 0.11.3`) |
| [SingleFile](https://github.com/gildas-lormeau/SingleFile) / [single-file-cli](https://github.com/gildas-lormeau/single-file-cli) | AGPL-3.0 | JS | No: runs as a script injected over CDP/BiDi from **Deno** into Chrome/Firefox | 23.2k★ / 1.7k★; cli v2.37.0 2026-12-17 | **Reject as a runtime** (Deno + a browser). **Accept its output**: a user-supplied SingleFile `.html` imports as an archive (phase 4) |
| [obelisk](https://github.com/go-shiori/obelisk) | MIT | Go | Go only | 324★; last push 2026-02-01 | Reject (language, momentum) |
| [dom_smoothie](https://github.com/niklak/dom_smoothie) ([crate](https://crates.io/crates/dom_smoothie)) | MIT | Rust | Yes | 240★; 0.20.0 2026-11-21; ~914k downloads/90 days | **Adopt** for reader HTML + metadata (title, byline, excerpt, site name, published/modified time, lead image, `dir`, lang). Its parser `dom_query 0.30.0` is in lock |
| [readabilityrs](https://github.com/theiskaa/readabilityrs) | Apache-2.0 | Rust | Yes | 98★; 0.1.5 2026-12-04 | Alternative if dom_smoothie stalls; younger, pre-1.0 |
| [readability](https://github.com/kumabook/readability) | MIT | Rust | Yes | 134★; 0.3.0 2023-12; repo push 2024-04 | Reject (stale) |
| [readable-readability](https://github.com/readable-app/readability.rs) | MIT (crate) | Rust | Yes | 18★; 0.4.0 2022-12 | Reject (stale) |
| [legible](https://github.com/ryanfowler/legible) | Apache-2.0 | Rust | Yes | 4★; 0.5.1 | Reject (tiny) |
| [trafilatura-rs](https://github.com/nchapman/trafilatura-rs) | Apache-2.0 | Rust | Yes | 10★; 0.6.1 2026-11-18 | Watch (port of [trafilatura](https://github.com/adbar/trafilatura), 7.3k★, Python) |
| [llm_readability](https://github.com/spider-rs/readability) | MIT | Rust | Yes | 17★; 0.0.17 | Reject (pre-release, spider-specific) |
| theuth `firecrawl-native::extract::select_main` + [html-to-markdown-rs](https://github.com/xberg-io/html-to-markdown) | AGPL (ours) / MIT | Rust | In tree; html-to-markdown-rs 3.12 in lock (4.1.0 latest) | ours; 906★ | **Keep** for the reader **markdown**, so archive text = `read_url` text |
| [htmd](https://github.com/letmutex/htmd) | Apache-2.0 | Rust | Yes | 466★; 0.8.0 | Not needed (we have a converter) |
| [lol_html](https://github.com/cloudflare/lol-html) | BSD-3-Clause | Rust | Yes; 2.9.0 in lock (3.0.3 latest) | 2.1k★ | **Adopt** for the streaming sanitiser passes (§10.2); already a `browser` dependency |
| [warc](https://github.com/jedireza/warc) | MIT | Rust | Yes | 61★; 0.4.0 2024-11 | Fallback only if monolith's WARC writer falls short |
| [warcio](https://github.com/webrecorder/warcio) | Apache-2.0 | Python | No | 488★ | Reference for the format; reject as a runtime |
| [py-wacz](https://github.com/webrecorder/py-wacz) | MIT | Python | No | 66★ | Reference; we write WACZ with the `zip` crate already in lock |
| [wabac.js](https://github.com/webrecorder/wabac.js) / [ReplayWeb.page](https://github.com/webrecorder/replayweb.page) | AGPL-3.0 | TS | Bundleable in the UI, but needs a **service worker** on https/localhost | 131★ / 1.0k★; v2.28.3 / v2.5.8 2026-12-14 | **Not in v1** (§4.4); WACZ export targets it |
| [browsertrix-crawler](https://github.com/webrecorder/browsertrix-crawler) | AGPL-3.0 | TS | No: Docker + Brave | 1.2k★; v1.15.6 2026-12-11 | Reject (Docker) |
| [chromiumoxide](https://github.com/mattsse/chromiumoxide) | MIT OR Apache-2.0 | Rust | Yes, but drives an **installed Chrome** over CDP | 0.9.1 2026-02-25 | Reject: would require Chrome; the native webview already prints and snapshots |
| obscura (`skymoore/obscura`, [upstream](https://github.com/h4ckf0r0day/obscura)) | Apache-2.0 | Rust | In tree | 41.7k★ upstream | **Keep** for fetch-and-render of JS pages; its PNG render is the last-resort screenshot only |
| Native webviews (WKWebView `takeSnapshot`/`createPDF`, WebView2 `CapturePreview`/`PrintToPdf`, WebKitGTK snapshot/print) | platform | — | Already embedded via Tauri/wry | OS-maintained | **Adopt** for screenshot and page PDF (§9.4) |
| [similar](https://github.com/mitsuhiko/similar) | Apache-2.0 | Rust | Yes; 3.3.0 in workspace | — | **Adopt** for snapshot text diffs |
| `typst-as-lib` (in workspace, 250) | Apache-2.0 | Rust | In tree | — | **Adopt** for the reader PDF (on demand) |
| `image` 0.25 (in workspace) | MIT/Apache-2.0 | Rust | In tree (`png` only today) | — | **Adopt** with its `jpeg` feature for thumbnails and screenshot compression |
| [yt-dlp](https://github.com/yt-dlp/yt-dlp) | Unlicense | Python (standalone binaries published) | No; external process | 216k★ | **Optional, phase 4**, only when the user has it or opts in to a downloaded release binary |

### 4.2 Recommended stack

- **Single-file page:** monolith (git rev of master, `default-features = false`), with a theuth `Fetcher` over the
  `web` fetcher: SSRF `check_url` on every asset, per-asset and total caps, the shared-profile cookies only for the
  page's own site, and theuth's user agent.
- **Reader:** `select_main` + `html-to-markdown-rs` for markdown (one text truth with `read_url`), dom_smoothie for the
  reader HTML and metadata; images inlined after downscaling with `image`.
- **Capture source:** the user's tile (`WebViewOp::Script` running monolith's `SNAPSHOT_SCRIPT`) when the page is in
  a tile; else `scrape`'s fetch → obscura ladder for the DOM; the share sheet may hand over Safari's DOM.
- **Screenshot / page PDF:** the connected app's native webview, rendering the **frozen single-file HTML** offscreen
  (no network, no scripts) — or the tile itself; obscura's render as a labelled approximation when no app is connected.
- **Diff, PDF, sanitiser:** `similar`, Typst, `lol_html` — all already in the workspace.

New dependencies: `monolith` (git) and `dom_smoothie`; both lean on crates already in the lock.

### 4.3 Why two reader extractors

`select_main` chooses the main region well (122 D8) and is what `read_url`, `scrape_url`, notebook URL sources and
the article cache already print, so an agent reading an archive sees the same text it would have read live. It does
not produce byline, dates, site name or a lead image, and its output is markdown, which drops figure layout. dom_smoothie
is a faithful Readability.js port that returns exactly those fields and clean article HTML with images in place. The
reader tab renders dom_smoothie's HTML; `archive_read` and search use the markdown. If the two disagree badly
(dom_smoothie under 30 % of `select_main`'s words), the reader tab falls back to the markdown rendering.

### 4.4 Is full-fidelity WARC replay worth it?

Not for v1. Replay needs wabac.js in a service worker, which needs a secure context (https or localhost) and an origin
that can register workers. Archived content in theuth must render in an opaque-origin, script-free sandbox (§10.1),
and every local origin in the Tauri app inherits the window's IPC rights (`facts/tauri-child-webview-inherits-window-capability-on-local-origins`).
Running archived pages' own scripts in a worker-backed origin would undo both. What users lose is interactivity on
script-driven pages (tabs, lazy carousels, SPAs). Monolith captures the **rendered DOM**, so what was on screen is
kept. Writing WARC (phase 3) still preserves the raw responses for anyone who wants ReplayWeb.page, and a later design
could host replay on a separate, non-IPC origin (§14 Q4).

## 5. Formats and size budgets

### 5.1 Captured by default

| Format | File (blob) | How | Budget (hard cap) | Typical |
|---|---|---|---|---|
| **Metadata** | inside the manifest | URL, final URL, canonical URL, title, site, byline, published/modified, lang, excerpt, lead image URL, word count, reading time, HTTP status, content type, capture source | 64 KB | 2–6 KB |
| **Reader** | `reader.md` + `reader.html` | `select_main` → markdown; dom_smoothie HTML with images inlined as `data:` after downscaling to ≤ 1600 px long side, JPEG q80 (PNG kept for line art under 200 KB) | text 1 MiB; reader HTML incl. images 6 MB (images over budget become a captioned placeholder) | 30–600 KB |
| **Single-file page** | `page.html` | monolith over the captured DOM: CSS, images, fonts, SVG and frames inlined as `data:`; `<script>` removed; `isolate` CSP injected; `max_asset_size` 8 MB, `max_total_size` 24 MB; `<video>`/`<audio>` sources dropped, posters kept | 25 MB (under `MAX_BYTES` 32 MiB) | 0.5–5 MB |
| **Screenshot** | `shot.jpg` | full-page, 1280 CSS px wide at 1×, height capped at 16 384 px (taller pages: first 16 384 px + `truncated: true`), JPEG q75 | 4 MB | 200 KB–1.5 MB |
| **Thumbnail** | `thumb.jpg` | 640×400 crop of the top of the screenshot, else of the lead image, JPEG q70 | 80 KB | 25–50 KB |

A page that is itself a PDF or an image (content-type sniffed first, as Linkwarden's `determineLinkType` does) is
stored as that file plus metadata and a thumbnail; the reader for a PDF is its text through `tools::doc`.

### 5.2 On demand or opt-in

| Format | File | When | Budget |
|---|---|---|---|
| **Page PDF** | `page.pdf` | Pressing PDF in the viewer, `formats: ["pdf"]`, or a per-tag/per-project policy. Printed by the native webview from `page.html` (§9.4); no app connected → the reader PDF instead, labelled | 20 MB |
| **Reader PDF / EPUB** | `reader.pdf` / `reader.epub` | Export only, from `reader.md` via Typst (EPUB phase 4) | 10 MB |
| **WARC** | `page.warc.gz` | `formats: ["warc"]` or policy (phase 3); monolith writes the request/response records it fetched; Cookie/Authorization/Set-Cookie headers removed | 64 MB (streamed like media, outside `MAX_BYTES`) |
| **WACZ** | exported file | Export of one or many snapshots (phase 3) | sum of WARCs + indexes |
| **Video/audio** | `media/*` | Phase 4, opt-in per capture or per site; yt-dlp; best ≤ 1080p | 2 GB per item, never synced by default |
| **Wayback link** | in the manifest | Opt-in "also save to the Internet Archive" (phase 4): an SPN request with the URL only; off by default because it tells a third party what you read | — |

### 5.3 Media, images and fonts

- Images are inlined (`data:`) so viewing needs no network; `srcset` is collapsed to the candidate that best fits
  1280 px (monolith keeps one), and lazy-load attributes (`data-src`, `loading=lazy`) are resolved from the rendered
  DOM, which is why the capture prefers the tile or obscura's rendered DOM over raw HTML.
- Web fonts are inlined up to 1 MB each and 4 MB per page; over that they are dropped and the page falls back to
  system fonts (the reader never needs them).
- Embedded video (YouTube iframes, `<video>`) is not inlined: the page keeps a poster and a link; the manifest lists
  `media: [{url, kind, duration?}]` so phase 4 can fetch it with yt-dlp on request. yt-dlp needs Python or its
  PyInstaller release binary and often ffmpeg, so it is never bundled: theuth uses `yt-dlp` on `PATH` or, after one
  opt-in in Settings, downloads the official release binary and checks its published SHA-256.

### 5.4 Engine-wide budget

`archive.max_bytes` (default 5 GB per engine) caps the sum of web-archive blobs that engine **captured**; fetched
copies on other engines count against their own `archive.offline_bytes` cache (§11). Over budget, new captures still
save metadata, reader and thumbnail and mark heavier formats `skipped: budget`; Settings › Storage shows the total and
the largest items (the existing `storage_stats`, `store.rs:3221`).

## 6. Data model

### 6.1 The kind

`Kind::WebArchive` (wire `"webarchive"`) joins the enum in `crates/artifact/src/lib.rs`. Like `Kind::App` it is
**never derived from an extension**: only the archive pipeline's `CommitWithSidecars`-style commit creates one, so a
model cannot forge a manifest that points at arbitrary blobs by `show`ing a JSON file. The record is an ordinary
`Artifact` (`lib.rs:252`): `session`, `call_id` (the `archive_page` call), `name` (`<site>-<slug>.webarchive.json`),
`title` (page title), `bytes` (manifest size), `version` (per `(session, name)`, so re-archiving in the same chat bumps
it), `preview` (the thumbnail), `project` (233 resolution). The TUI, Slack and other text channels show it as a
title + URL + reader excerpt; `snapshot.rs` renders the thumbnail for channel pictures.

### 6.2 The manifest (the record's blob)

```jsonc
{
  "v": 1,
  "url": "https://lwn.net/Articles/1001234/?utm_source=rss",
  "final_url": "https://lwn.net/Articles/1001234/",
  "canonical": "https://lwn.net/Articles/1001234/",
  "url_key": "9b1f…",                      // web::url::canonicalize key, shared with 249 item identity
  "title": "Why the borrow checker rejects this loop",
  "site": "lwn.net", "byline": "Jonathan Corbet", "lang": "en",
  "published": "2026-12-16T00:00:00Z", "modified": null,
  "excerpt": "Two-phase borrows were meant to…", "words": 2140, "reading_min": 9,
  "http": {"status": 200, "content_type": "text/html; charset=utf-8"},
  "captured_at": "2026-12-18T01:12:07Z", "engine": "333", "session": "01a1…",
  "source": "tile",                          // url | tile | share | batch | import
  "via": "tile_dom",                         // fetch | obscura | tile_dom | safari_dom | upload
  "credentialed": true,                      // the shared profile's cookies were used (§10.3)
  "formats": {
    "reader_md":   {"status": "ok", "blob": "a1b2….md",   "bytes": 14210,  "sha256": "…"},
    "reader_html": {"status": "ok", "blob": "c3d4….html", "bytes": 38411,  "sha256": "…"},
    "page_html":   {"status": "ok", "blob": "e5f6….html", "bytes": 1930112, "sha256": "…", "skipped_assets": 2},
    "shot":        {"status": "ok", "blob": "0718….jpg",  "bytes": 412003, "w": 1280, "h": 9120, "truncated": false, "renderer": "wkwebview"},
    "thumb":       {"status": "ok", "blob": "2930….jpg",  "bytes": 31877},
    "pdf":         {"status": "off"},
    "warc":        {"status": "off"}
  },
  "skipped": [{"url": "https://…/clip.mp4", "kind": "media", "bytes": 48211000, "why": "max_asset_size"}],
  "text_sha256": "…",                        // of the whitespace-normalised reader markdown: change detection
  "prev": "7f3e…",                           // previous snapshot's manifest id for this url_key, if any
  "note": "remind me Friday"                 // the user's own note from chat or the share sheet
}
```

Format status is one of `ok`, `partial` (saved with skipped assets), `pending` (capturing), `skipped:<why>`
(`budget`, `size`, `policy`), `failed:<why>` (`timeout`, `login`, `paywall`, `blocked`, `http_<code>`, `render`) or
`off` (not requested). The whole snapshot's status is derived: `ok` when reader and page are `ok`, `partial` when
one of them is, `failed` when neither is, `pending` while any requested format is.

### 6.3 Blobs, dedupe and the live set

Every format file is an ordinary content-addressed blob in `<data_dir>/artifacts/` (`<sha16>.<ext>`), so an unchanged
screenshot or page across snapshots is stored once, and mesh fetch (§11) moves them like any artifact blob.
`State::sweep` (`store.rs:3256`) today keeps blobs named by `artifacts.id` or `artifacts.source`; it gains a third live
set: every `blob` named by a non-deleted `web_archive_snapshots.formats` row (§6.4). Deleting a chat therefore removes
its card but **not** the archive (§14 Q6): the Library item, its snapshots and their blobs stay until the user deletes
them.

Dedupe rules:

1. **Item identity** is the canonical URL key (`web::url::canonicalize`, the function 249 §4.3 uses), so `?utm_*`
   variants and the page's `rel=canonical` land on one item.
2. **Re-capture of unchanged content**: if the new reader `text_sha256` equals the latest snapshot's, no snapshot is
   added; the latest gets `checked_at = now` and the tool answers `unchanged since <date>` (pass `force: true` to keep
   a new snapshot anyway, e.g. for a fresh screenshot).
3. **Concurrent captures** of one `url_key` on one engine join the in-flight job.
4. **Same URL from two sessions** → one item, two snapshots, each card in its own chat.

### 6.4 The index (replicated)

Two tables in the artifact store's database, attached with `replica::attach` (67 §5.1) so every engine, phones
included, has the whole list (per-column LWW under the HLC):

```sql
CREATE TABLE web_archives (
  id TEXT PRIMARY KEY,            -- uuid v7
  url_key TEXT NOT NULL UNIQUE, url TEXT NOT NULL,
  title TEXT, site TEXT, excerpt TEXT, lang TEXT,
  thumb_blob TEXT,                -- latest snapshot's thumbnail
  latest_snapshot TEXT, snapshots INTEGER NOT NULL DEFAULT 0, bytes INTEGER NOT NULL DEFAULT 0,
  later INTEGER NOT NULL DEFAULT 0, read_at INTEGER, note TEXT,
  project TEXT,                   -- 233 label; default: the capturing session's project
  offline_pin INTEGER NOT NULL DEFAULT 0,   -- "keep offline on every device" (§11)
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, deleted INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE web_archive_tags (   -- one row per (item, tag): add/remove merge across devices, unlike a JSON column
  archive_id TEXT NOT NULL, tag TEXT NOT NULL, deleted INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (archive_id, tag)
);
CREATE TABLE web_archive_snapshots (
  id TEXT PRIMARY KEY,            -- the manifest's artifact id (sha16)
  archive_id TEXT NOT NULL, call_id TEXT NOT NULL, session TEXT, engine TEXT NOT NULL,
  captured_at INTEGER NOT NULL, checked_at INTEGER,
  source TEXT NOT NULL, credentialed INTEGER NOT NULL,
  status TEXT NOT NULL, formats TEXT NOT NULL,   -- JSON {name: {status, blob, bytes}}
  text_sha256 TEXT, words INTEGER, bytes INTEGER NOT NULL,
  deleted INTEGER NOT NULL DEFAULT 0
);
```

Private (incognito) sessions write their record to the private store (`Stores::private_for`) and **no index row**:
their archives vanish with the private tree, as everything else there does (51 §4.5). Contacts and A2A peers never
see these tables (the replica only syncs owner engines).

Per-tag format policy (Linkwarden's archival tags): a later `web_archive_policies(tag, formats JSON)` row set, edited
in Settings › Web archive; a capture with a policy tag uses the union of the defaults and the tag's formats (phase 4).

### 6.5 Fit with the Library, projects and notebooks

- **Library:** a new adapter `components/library/sources/webArchives.ts` with `type: 'archive'` and `sub` values
  `later`, `unread`, `read`, `partial`, `failed`, `credentialed`, reading the replicated index (not the per-session
  artifact list), so the count and the grid are the same on every device. Web-archive records are filtered out of the
  generic `artifacts` source so nothing is listed twice.
- **Tags** are new to the Library; they appear as a `tag:` token and chip for archives (generalising to other types is
  out of scope here).
- **Collections** are saved Library searches (Readeck): "Rust reading" = `type:archive tag:rust unread`. Saving a
  search is a Library feature this design asks for but does not specify.
- **Projects** (233): an item carries the project label like any artifact; the Library's project lens filters it.
- **Notebooks** (144): "Add to notebook" uses the existing `notebook_add(kind: "artifact")`; phase 3 adds
  `source_add(archive=<ref>)`, which ingests `reader.md` as a source without refetching (§12.3).

### 6.6 Export

"Export" writes a zip readable without theuth (ArchiveBox's rule): `index.json` (the manifest with blob names
replaced by file names), `reader.md`, `reader.html`, `page.html`, `screenshot.jpg`, `thumb.jpg`, and `page.pdf` /
`page.warc.gz` when present. Exporting many items writes one folder per item plus a top-level `index.json`; phase 3
adds `.wacz` (WARC + CDX + `pages.jsonl` + `datapackage.json`).

## 7. Agent tools

All five live in a new module `crates/artifact/src/webarchive/` (or a new crate `webarchive` if the dependency weight
argues for it at build time; §13 P1 decides on measured build cost) and register through the tool registry like `show`.

### 7.1 `archive_page` — capture (risk **read_only**, `DIRECT: true`)

```python
await archive_page(
    url: str | None = None,          # a URL; or
    urls: list[str] | None = None,   # a batch (≤ 50); or
    view: str | None = None,         # "web:<id>" — the user's web view tile (web_views lists them); "current" = the
                                     #   tile this session opened most recently
    formats: list[str] | None = None,  # default ["reader","page","shot"]; add "pdf", "warc"; "minimal" = reader+thumb
    later: bool = False,             # "save this for later": sets the Later flag
    tags: list[str] | None = None,   # lower-case, no '#'
    note: str | None = None,         # the user's words ("remind me Friday")
    signed_in: bool | None = None,   # None = auto (§9.3); False = never use the shared profile
    force: bool = False,             # keep a snapshot even when the text is unchanged
    wait: bool = True,               # False = return at once with pending formats
)
```

Returns (one dict, or `{"items": [...], "job": id}` for a batch):

```jsonc
{"status": "ok" | "partial" | "unchanged" | "pending" | "failed",
 "archive": "arc_01J…", "snapshot": "9f3ca21e…", "call_id": "toolu_…",
 "url": "https://…", "title": "…", "site": "lwn.net", "captured_at": "…",
 "formats": {"reader": "ok", "page": "ok", "shot": "ok", "pdf": "off"},
 "words": 2140, "bytes": 2404410, "credentialed": true, "later": true,
 "excerpt": "first 400 chars of the reader text",
 "why": "…"}   // only for partial / failed: "login wall (HTTP 200, login form)", "timeout after 45 s", …
```

Why read-only: like `show`, it writes into theuth's own store and changes nothing outside it; like `scrape_url` and
`read_url` (both read-only), it performs GETs. Two escalations keep it honest:

- **Credentialed captures** (the shared profile's cookies would be sent, or `view` is a tile showing a signed-in site)
  answer `credentialed() == true` (`tools/src/lib.rs:510-525`, as browser tools do in 209 D14), so the registry gates
  them as **mutating**, which the default policy asks about (`tools/src/lib.rs:1033`). To avoid a routine approval for the most
  common case, a capture from the user's **own tile in their own session** is exempt: the user is looking at the page
  and asked for it (§14 Q2 asks the owner to confirm this rule). Agent-initiated credentialed captures of URLs the user
  did not open keep the mutating gate.
- **Contacts, A2A peers and restricted sessions** (no `tools::egress::lan()` grant) get anonymous fetches only and no
  tile access, exactly as `browser_*` refuse them today (`browser/src/tools.rs:599`).

Batch: each URL is one job item; at most 4 captures run at once per engine and 1 per host (the 249 `HostPacer`),
the card stacks results, and the tool returns when all finish or after 60 s with the rest `pending` (the job keeps
going and later updates the card).

### 7.2 `archive_list` — find (read_only)

`archive_list(query?, tags?, site?, later?, unread?, status?, since?, until?, project?, limit=20, cursor?)` →
`{"items": [{archive, url, title, site, tags, later, read, captured_at, snapshots, status, excerpt, offline_here}],
"next": cursor}`. `query` runs the full-text index (§12). This is what agents use for "what did I save about X".

### 7.3 `archive_read` — read the saved copy (read_only)

`archive_read(ref, format="reader"|"text"|"meta"|"diff", snapshot?, offset?, max_chars=20000)` where `ref` is an
archive id, snapshot id, URL or `theuth://archives/<id>` link. `reader` returns the markdown (paged like `read_url`),
`meta` the manifest without blob names, `diff` a unified word diff between `snapshot` and its predecessor (`similar`),
`text` plain text. Never touches the network: on an engine without the blob it fetches it **from the mesh** (68 §7),
and if no peer has it answers `unavailable: <engine> offline` rather than refetching the live page.

### 7.4 `archive_update` — organise (mutating)

`archive_update(ref, later?, read?, tags_add?, tags_remove?, note?, project?, offline_pin?)`. Mutating because it edits
the user's library. It is rarely needed: tags, later and note are set at capture time, and the user edits them in
the UI without any tool.

### 7.5 `archive_delete` — remove (destructive)

`archive_delete(ref, snapshot?)`: one snapshot or the whole item (all snapshots, all blobs, tombstoned in the replica so
every engine drops its copies). Always asks.

### 7.6 How "archive this" and "save this for later" map

| The user says | Context | Call |
|---|---|---|
| "archive this" / "save a copy of this page" | a web view tile is open in this session | `archive_page(view="current")` |
| "save this for later" | a tile is open | `archive_page(view="current", later=True)` |
| "archive https://…" / "keep a copy of this link" | URL in the message | `archive_page(url=…)` |
| "save these for later" | several URLs in the message or the thread | `archive_page(urls=[…], later=True)` |
| "what was in that article I saved about X" | — | `archive_list(query="X")` → `archive_read(ref)` |
| share sheet "Save for later" | iOS | no model turn: the app calls the capture RPC directly (§8.5) |
| share sheet "Send to theuth" with note "save this for later" | iOS | the model sees the URL + note; the prompt line below routes it to `archive_page(url, later=True)` |

**Prompt line** (one sentence in the tools section of the system prompt, next to `show_web`):

> When the user asks to archive, save, keep or bookmark a web page, or to "save this for later", call
> `archive_page` (`view="current"` for the page in their web view tile, `url`/`urls` otherwise, `later=True` for
> "later"); answer from saved copies with `archive_list` / `archive_read` before fetching the live page again.

**Skill** `web-archive` (`skills/web-archive.md`, description: "Archive web pages as offline artifacts and answer from
saved copies — archive_page, archive_list, archive_read; formats, sign-in, batches, snapshots"): the routing table
above, when to ask for `pdf`/`warc`, never to pass `signed_in=True` for a URL the user did not open, how to read a
`partial`/`failed` result aloud ("I saved the text but the page needed a sign-in; open it in a tile and say archive
this again"), and that `read_url` of a saved URL should prefer `archive_read` when the user refers to "the saved one".

## 8. UX

Mocks: [`252-web-archive/mock.html`](252-web-archive/mock.html) — `#pane` shows the chat card and the pane viewer,
`#library` the Library grid and list; add `-dark` for the dark theme. Screenshots in `252-web-archive/png/`.

![Chat card and pane viewer](252-web-archive/png/pane-light.png)

### 8.1 The chat card (`components/chat/WebArchiveCard.tsx`)

- **Header:** favicon letter (or the captured favicon), title, `site · captured <time> · N formats · size`, and one
  status pill: **Offline** (green: the reader and page are on this device), **On 333** (grey: on another engine; opens
  over the mesh), **Capturing** (blue, with per-format progress: "reader ✓ · page 61% · screenshot queued"),
  **Partial** (amber, with the reason on hover), **Needs sign-in** / **Failed** (red, with "Open in a tile and try
  again").
- **Inline preview:** the reader's first ~150 px (title, byline, first paragraph) rendered from `reader.md` — never
  the page HTML in chat, so no iframe and nothing heavy on phones (`lib/page-weight.ts` stays out of it).
- **Format switcher:** `Reader · Page · Shot` segmented control swaps the preview (the Shot preview is the thumbnail;
  Page is the thumbnail with a "single-file page, 1.9 MB" caption). PDF appears when it exists.
- **Actions:** **Open in pane** (primary), **Open live ↗** (a `show_web` tile with the URL), ⋯ menu: Later on/off,
  Tags…, Add to notebook…, Export…, Copy link (`theuth://archives/<id>`), Delete.
- **Batches** collapse into one stacked card: "Archived 7 of 9 · 2 need sign-in", expanding to rows.
- Text channels (Slack, Telegram, Signal, WhatsApp) get the thumbnail picture plus `title — url — Saved, offline in
  theuth`; the TUI card prints title, URL, formats and the first lines of the reader.

### 8.2 The pane viewer (tile kind `archive`, `components/tiles/kinds/archive.tsx`)

Opened by **Open in pane**, from the Library, or by the agent (`archive_page` may return a `view` hint; a new
`show_archive` is not needed: `show_view("/archives/<id>")` opens it).

- **Top bar:** favicon, the **original URL** in a read-only URL bar (with a lock if it was https), an **Offline copy**
  badge (or "Fetching from 333…" while blobs arrive over the mesh), **Open live ↗**, **↻ Re-archive**, ⋯ (Export,
  Print/Save PDF, Add to notebook, Copy link, Delete snapshot).
- **Tabs, each with its size:** **Reader** (default) · **Original page** · **Screenshot** · **PDF** (shows "make PDF"
  until one exists; pressing it renders on this device) · **Text diff** (only with ≥ 2 snapshots). A tab whose format
  is `failed`/`skipped` is shown disabled with the reason.
- **Reader:** our own typography (serif 16.5/1.65, 660 px measure), light/dark from the theme, images inline; phase 4
  adds highlights (W3C Web Annotation text selectors, the media-notes model) that save into the item.
- **Original page:** `page.html` in the sandbox of §10.1, scaled to fit width with a zoom control; links inside it are
  intercepted and offered as "Open live" (no in-frame navigation).
- **Screenshot:** a scrollable image at 1×, with "truncated at 16 384 px" when so.
- **Side rail (collapsible):** snapshot metadata (captured when and where, from URL/tile/share, signed-in or not,
  session link, hash, tags, project), the **format list** with status and size, and **snapshot history** (each
  snapshot with `+words −words` against its predecessor; selecting one switches every tab to it). A footnote says
  archived pages never run scripts or reach the network.

### 8.3 The Library (`type:archive`)

![Library grid](252-web-archive/png/library-light.png)

- **Source adapter** `sources/webArchives.ts` adds the **Web archives** chip and count to the unified Library; picking
  it (or typing `type:archive`) switches the list to a **grid** of thumbnail cards by default, with a **List** toggle
  that falls back to the standard dense rows (title, site, tags, formats·size, captured).
- **Card:** thumbnail with a status badge (preserved / capturing / partial / needs sign-in) and a corner tag for
  signed-in or paywall captures; favicon + site + date; title (2 lines); tags; **Later** pill; format chips (failed
  formats struck through); an **offline here** dot when the reader and page are on this device.
- **Filters:** chips All · Later · Unread · Preserved · Partial · Failed · Has video; tokens `tag:`, `site:`,
  `status:`, `later:`, `unread:`, `offline:here`, `captured:<range>`, plus the existing `project:` and `updated:`.
  Saved searches act as collections.
- **Search** (free text) runs the archive FTS index (§12) and shows snippets under the title in list mode.
- **Bulk:** select → tag, mark read, Later, add to notebook, export (zip / WACZ later), re-archive, delete.
- **Header button** **+ Archive a URL** (paste box; also accepts several lines) calls the same capture RPC as the
  share sheet, so it works without a model.

### 8.4 Desktop, iPhone/iPad and web

| Surface | Chat card | Viewer | Library |
|---|---|---|---|
| **Desktop (Tauri)** | as above | tile beside the chat; pop-out window like other tiles | grid/list |
| **iPad** | as above | tile on wide layouts; full-screen sheet in compact width | grid, 2–3 columns; **Offline on this iPad** chip |
| **iPhone** | as above, preview shorter | full-screen view (phones have no tiles, `isMobileLayout()`); tabs become a segmented control under the title; the rail is a bottom sheet | single-column cards; pull to refresh; swipe for Later / Read |
| **Web client** | as above | route `/archives/<id>` in the main pane | same grid |

All four render `page.html` the same way (§10.1). iOS keeps one WKWebView for the app, so the Original page tab on
phones loads only when selected and unloads on leaving the tab (the reader is the default precisely because it is
cheap); a page over 8 MB shows "Large page · 12 MB · Load" first, as `page-weight.ts` does for html artifacts.

### 8.5 The iOS / iPadOS share sheet

What exists: the extension shows a target picker (main chat, desks, recent chats, new chat), a **Note** field
("Add a note (e.g. remind me Friday)") and Send; the app drains the App Group queue into `send_input` with an
idempotency key.

What this design adds (phase 2):

1. **A mode switch** above the note: **Save for later** (default when the shared item is a single URL or web page) ·
   **Send to chat** (today's behaviour). Save for later hides the target picker.
2. **Queue schema v2:** `QueuedShareItem` gains `intent: "chat" | "archive"` (absent = chat; `SCHEMA_VERSION` 2,
   readers accept v1). An archive item carries the URL(s), the note, optional tags, `later: true`, and, when Safari
   shared a page, the **page snapshot**.
3. **Safari's DOM, not a refetch:** the extension adds an `NSExtensionJavaScriptPreprocessingFile` that runs in the
   page Safari shows and returns `document.documentElement.outerHTML`, `document.title`, `location.href` and the
   canonical link, capped at 4 MB (larger pages send URL only). The capture then treats it as `via: "safari_dom"`:
   what the user saw, including a paywall their Safari session lifted, without theuth ever seeing their Safari cookies.
   Assets are fetched anonymously by monolith (images on paywalled sites are almost always public CDN URLs).
4. **Drain without a model turn:** for `intent: "archive"` the app calls a new engine RPC
   `web_archive_capture({urls, html?, note, tags, later, source: "share"})` on the default engine (the paired desktop
   when reachable, else the phone's embedded engine, which captures reader + page and leaves the screenshot `pending`
   for the next desktop to fill in). It shows a status bar line ("Saved for later · lwn.net") and no chat message. No
   approval: it is the user's own action in a UI they control.
5. **Offline phone:** the item waits in the App Group queue, as items do today, and drains when the app next runs with
   an engine.

The same RPC backs the Library's **+ Archive a URL** and a future browser extension or macOS Share extension.

## 9. Capture pipeline

### 9.1 Sequence

```mermaid
sequenceDiagram
  participant A as agent / UI / share drain
  participant E as engine (capture job)
  participant T as user's tile or app webview
  participant W as web (fetcher, obscura)
  A->>E: archive_page / web_archive_capture
  E->>E: canonicalise URL, SSRF check, dedupe (join in-flight / unchanged?)
  E-->>A: card: pending (record committed with status pending)
  alt view = tile
    E->>T: WebViewOp::Script(SNAPSHOT_SCRIPT) → DOM + resources list
  else share sheet with DOM
    Note over E: use Safari's outerHTML
  else URL
    E->>W: HEAD/GET (content-type sniff); thin or JS page → obscura render
  end
  E->>E: reader: select_main → markdown; dom_smoothie → reader HTML + meta
  E-->>A: card update: reader ok
  E->>W: monolith Session with theuth Fetcher → page.html (assets inlined, scripts removed)
  E->>T: render page.html offscreen (no network) → full-page PNG, optional PDF
  E->>E: thumbnail, hashes, sanitise, commit blobs + manifest, index rows, FTS
  E-->>A: ArtifactShown (final) → card: Offline
```

### 9.2 Steps, timeouts and states

| Step | Budget | On failure |
|---|---|---|
| Pre-flight: canonicalise, `web::fetch::check_url` (SSRF, 122 §5), robots is **not** consulted (a user-requested single page, as browsers do) | 2 s | `failed:blocked` (private address without the LAN grant) |
| Content sniff (HEAD, else first bytes of GET) | 10 s | continue as HTML |
| DOM source: tile script / Safari DOM / fetch → obscura ladder (`scrape` engine, `rendered` when thin) | 30 s (fetch 15 s, render 25 s) | reader and page `failed:timeout`; still store metadata |
| Wall detection (`scrape::article::classify_article`, `detect_paywall`) | — | mark `credentialed`-able: "This page wants a sign-in. Open it in a tile, sign in, and say archive this." status `failed:login` / `partial:paywall` |
| Reader (markdown + HTML + images) | 10 s CPU, images 20 s | `failed:extract`; the page format still proceeds |
| Single-file page (monolith, 8 parallel asset fetches, 1 per host beyond 4) | 45 s total, 15 s per asset | `partial` with `skipped_assets`; over 25 MB → `skipped:size` |
| Screenshot (native webview from `page.html`, scrolled to load lazy images that were captured, viewport 1280×800) | 20 s | obscura render, labelled `renderer: obscura (approximate)`; else `pending` (next app connection fills it) |
| PDF (when requested) | 30 s | `failed:render` |
| Commit + index | 5 s | the job retries once; the record stays `pending` and the card says so |

The whole job has a 120 s ceiling (Linkwarden uses 5 minutes; our formats are cheaper). Formats are committed **as
they finish**, so the card shows the reader within a few seconds even when the page or screenshot is slow.

### 9.3 Sign-in: which cookies, when

- `view` = a tile: the DOM comes from the user's own webview, already signed in; theuth sends **no** cookies itself.
  Assets are fetched by monolith with the shared-profile cookies **for the page's registrable domain only** (eTLD+1,
  `webprofile::site_of`), so a signed-in image CDN on the same site works and third parties get nothing.
- `url` with `signed_in: None` (auto): anonymous first. If the result is a login or paywall wall **and** the shared
  profile has cookies for that site **and** the capture came from the user (share sheet, Library button, or a chat
  where the user wrote the URL), retry once credentialed (obscura with the profile loaded, 209 D4). Agent-initiated
  credentialed retries are gated as mutating (§7.1).
- `signed_in: False`: never use the profile. Contacts and restricted sessions are always anonymous.
- The manifest records `credentialed: true` so the UI marks the item and §10.4 keeps it out of public shares.

### 9.4 Rendering screenshots and PDFs

The engine has no Chromium. A new client op `WebViewOp::Capture { html_blob, width, full_page, pdf }` asks a connected
desktop/iOS app (the same request/answer broker as the tile ops, 209 D8) to load `page.html` into an **offscreen,
network-disabled** webview and return a full-page PNG (macOS/iOS: `WKWebView.takeSnapshot` with a tall rect and
`createPDF`; Windows: WebView2 `CapturePreview` over `Page.captureScreenshot` with `captureBeyondViewport`, and
`PrintToPdfAsync`; Linux: WebKitGTK snapshot of `WEBKIT_SNAPSHOT_REGION_FULL_DOCUMENT` and `WebKitPrintOperation`).
Rendering the frozen page, not the live one, means the screenshot matches the archive exactly and no live script runs.
For a tile capture the op can instead snapshot the live tile (209's `Snapshot`, extended to full page). With no app
connected (a headless engine), obscura's render is used and labelled approximate, or the screenshot stays `pending`
until an app connects. Exact API coverage per platform is a phase-2 spike (§15).

### 9.5 Background job, progress and retries

Captures run on the artifact actor's job pool (not the chat turn): `archive_page` with `wait=True` awaits the job up
to 60 s, then returns `pending` while the job finishes and updates the card (`ArtifactShown` again with the same
`call_id`, as `show` versions do). A per-engine queue (4 concurrent, 1 per host) and a per-day cap
(`archive.max_per_day`, default 500) bound batches. A failed format can be retried from the viewer ("Retry PDF"),
which runs only that format against the stored `page.html`.

### 9.6 Re-archive and scheduled refresh

**↻ Re-archive** captures a new snapshot (same `url_key`); unchanged text → "unchanged since …" and the latest
snapshot's `checked_at` moves. Phase 4 adds per-item **watch**: a routine (existing schedule machinery, no new
scheduler) re-archives weekly and notifies in the Attention inbox when the text diff exceeds a threshold.

## 10. Security

### 10.1 Viewing: no scripts, no network

Archived HTML (`page.html`, `reader.html`) is rendered only as `<iframe sandbox="" srcdoc=…>` — no `allow-scripts`,
no `allow-same-origin`, no forms, popups or top navigation — with a CSP prepended:

```
default-src 'none'; img-src data:; media-src data:; font-src data:; style-src 'unsafe-inline' data:;
frame-src data:; form-action 'none'; base-uri 'none'
```

This is stricter than today's `Viewer.tsx` CSP (which allows `img-src https: http:`): an archive must not load a
tracking pixel or reveal when the user reopens it. monolith's `isolate` option injects the same kind of policy into
the file itself, so an exported `page.html` opened in a browser is also offline. On iOS the iframe lives in the app's
WKWebView like other content; it is not a child webview, so no Tauri IPC is attached to it, and an opaque origin cannot
reach `ipc.localhost` or the asset scheme. Links in the Original page are inert (the sandbox blocks navigation and
popups); the side rail lists the page's outbound links (extracted at capture) with **Open live** for each.

The **Reader** tab is different: `reader.html` is re-sanitised against an allowlist (headings, paragraphs, lists,
tables, figures, `img[src^=data:]`, `a[href^=http]`, code, quotes; no `style`, no `class`) and rendered in the app's
own DOM so it takes the theme's typography and phase 4's highlights; its links open a web view tile.

### 10.2 What never enters an archive

A streaming `lol_html` pass runs over every HTML format before commit:

- `<script>` (all), `on*=` attributes, `javascript:` URLs, `<meta http-equiv=refresh>`, `<base>`, `<object>`/`<embed>`;
- `<input type=password>` values and **all** `value` attributes of inputs, `<textarea>` contents, hidden inputs
  (CSRF tokens), `<form>` actions rewritten to `#`;
- JSON islands (`<script type=application/json>`, `__NEXT_DATA__`, `__NUXT__`) — removed with scripts; for
  credentialed captures their text is also excluded from the reader extraction;
- `data-*` attributes over 1 KB on credentialed captures (frameworks park session state there);
- query strings matching common token names (`token`, `sig`, `signature`, `X-Amz-*`, `key`, `auth`, `session`) are
  dropped from link `href`s on credentialed captures (asset URLs are already inlined, so nothing breaks).

Cookies, `Authorization` and `Set-Cookie` are never written: monolith's HTML output has none; the WARC writer
(phase 3) strips those headers from request and response records, and credentialed snapshots get no WARC unless the
user asks for one by name (§14 Q5). The share-sheet DOM is sanitised the same way before it leaves the phone's queue.
Secrets from the vault (`{{secret:…}}`) are never expanded into capture requests.

### 10.3 Fetching safely

Every request — page and assets — goes through `web::fetch::check_url` (SSRF; private ranges only with the LAN grant
and `web.allow_private_network`, 16 §5), follows at most 10 redirects re-checking each hop, and has per-asset and
total byte caps enforced while streaming (monolith's `max_asset_size` / `max_total_size`, plus our fetcher's own
counter). Decompression is bounded (the `archives` crate's ratio guard pattern). SVGs inlined as `data:` images
cannot run script in an `<img>` context; inline `<svg>` loses `<script>` and `on*` in the sanitiser.

### 10.4 Sharing and export

`credentialed` snapshots are marked in every surface and are refused by `share_publish` and by contact/A2A file
sends unless the user overrides in the UI (never by an agent). Export zips include them, since the user is exporting
their own data, with a warning line in `index.json`.

### 10.5 Size caps

Per-format caps in §5.1/§5.2, a 120 s job ceiling, 50 URLs per batch, 500 captures per day, `archive.max_bytes`
per engine. The manifest itself is capped at 64 KB (the `skipped` list truncates with a count).

## 11. Mesh sync and offline

| Data | Size | Where it lives | Replication |
|---|---|---|---|
| Index rows (`web_archives`, `web_archive_tags`, `web_archive_snapshots`) | ~1–3 KB per snapshot | every owner engine, phones included | `replica::attach`, eager (as session lists are) |
| Manifest record (artifact row + JSON) | ≤ 64 KB | capturing engine; fetched on demand | existing `fetch_record` (68 §7) |
| Thumbnail | ≤ 80 KB | capturing engine + **every** engine | prefetched eagerly after the index row arrives, so the Library grid is complete offline |
| Reader (`reader.md`, `reader.html`) | 30–600 KB | capturing engine; prefetched by phones/tablets for **Later**, **unread items from the last 30 days** and **pinned** items, within `archive.offline_bytes` (default 1 GB on phones, unlimited on desktops) | existing blob fetch, run by a prefetcher |
| Single-file page | 0.5–25 MB | capturing engine; desktops prefetch everything by default (`archive.mirror: all`, so a laptop has the library on a plane); phones only for pinned items or on open | blob fetch |
| Screenshot | ≤ 4 MB | capturing engine; desktops prefetch; phones on open | blob fetch |
| PDF, WARC, media | large | capturing engine only; fetched on open/export | blob fetch (iroh-blobs on desktop, framed chunks on iOS) |

- **Prefetcher.** A new small task in the artifact plugin watches `web_archive_snapshots` inserts and policy changes
  and calls the existing `fetch_blob` for the blobs its policy wants, lowest priority, only on Wi-Fi or Ethernet on
  phones (platform reachability), and evicts fetched copies LRU past the budget (never on the capturing engine).
- **Offline here** is a per-engine fact computed from local blob presence; the card and Library show it, and the
  `offline:here` token filters by it.
- **"Keep offline on every device"** (`offline_pin`) is a replicated flag that makes every engine fetch reader, page
  and screenshot regardless of budget (the budget then warns rather than evicts).
- **The capturing engine is the home** of its blobs. If it is retired, the mirror policy on desktops has normally
  copied everything; Settings › Storage offers "Copy all archives here" for a one-time full pull.
- **Deletion** tombstones the index rows; each engine removes its own blobs on the next sweep.

## 12. Search and indexing

### 12.1 What exists

`search()` over artifacts (49 §3.2) matches names/titles and the complete saved text of UTF-8 kinds in an in-memory
index built per store generation; notebooks have a real FTS5 + `vec0` index in `documents/index.sqlite`
(`document/src/index/db.rs`). A webarchive's record blob is a manifest, so the generic artifact search would only find
titles and JSON keys.

### 12.2 The archive index

An engine-local, derived FTS5 table (not replicated, rebuilt from blobs; same pattern as the notebook index and
terminal history, `agent/migrations/0090_terminal_history.sql`):

```sql
CREATE VIRTUAL TABLE web_archive_fts USING fts5(
  snapshot UNINDEXED, archive UNINDEXED, title, site, byline, tags, note, body,
  tokenize = 'porter unicode61 remove_diacritics 2');
```

`body` is `reader.md` (≤ 1 MiB). Only the **latest** snapshot of each item is indexed by default (older snapshots are
searched by `archive_read(format="diff")` and the history view). Engines without the reader blob index the index row
fields (title, site, tags, note, excerpt) and report coverage `partial: N archives not on this device`, the same
coverage notice `search()` already prints. Phase 3 adds embeddings into the existing `vec0` table for semantic search
(Karakeep's model), reusing the notebook embedder.

### 12.3 Hooks

- `search()` gains category `archives`; its hits carry `theuth://archives/<id>#snapshot=<sha16>` links.
- `archive_list(query=…)` and the Library omnibox use the same FTS query.
- The generic artifact search skips webarchive records (no double hits).
- Notebooks: `source_add(archive=<ref>)` (phase 3) ingests the snapshot's `reader.md` as a source with
  `SourceOrigin::Archive { archive, snapshot, url }`, so research notebooks cite the saved copy, not a live page that
  may have changed.

## 13. Phased plan

Every phase ships on its own and keeps the iOS compile check green (owner rule 2026-12-09). Sizes are rough lines of
non-test code.

### P1 — MVP: archive a URL or the tile, view it, find it (≈ 3.5k Rust + 2k TS)

- **Scope:** `Kind::WebArchive`; manifest + format blobs + `sweep` live set; index tables (replicated) and FTS;
  `archive_page` (url, urls ≤ 10, `view`), `archive_list`, `archive_read` (reader/meta/text); formats **reader, page,
  thumbnail**, and **screenshot from the tile only** (viewport-tall pages: stitched `Snapshot`s; else `pending`);
  sanitiser; dedupe/unchanged; the chat card; the pane viewer with Reader / Original page / Screenshot tabs and the
  snapshot list (no diff yet); the Library source (grid + list, Later/Unread/status chips, free-text search); prompt
  line + `web-archive` skill. Desktop and web; iOS gets the card, viewer and Library through the shared UI.
- **Crates:** `artifact` (kind, store live set, commit path, tools, search category), new module or crate `webarchive`
  (pipeline, monolith fetcher adapter, sanitiser, manifest), `scrape` (expose the DOM-producing ladder step), `web`
  (fetcher hooks for monolith), `replica` (attach the tables — no protocol change), `browser`/`artifact::webview`
  (run `SNAPSHOT_SCRIPT` in the tile), `agent` (prompt line), `desktop/ui` (`WebArchiveCard.tsx`,
  `tiles/kinds/archive.tsx`, `routes/archives.$id.tsx`, `library/sources/webArchives.ts`, wire types), `tui` (card
  text), `surface`/`snapshot.rs` (channel picture = thumbnail).
- **Tests:** unit — manifest round-trip, canonical-URL dedupe, unchanged detection, sanitiser corpus (scripts, `on*`,
  hidden inputs, `__NEXT_DATA__`, token query strings) red-first, size caps (a fixture server serving a 30 MB image and
  a zip bomb), sweep keeps format blobs; integration — a local `axum` fixture site (article, lazy images, web font,
  iframe, login wall, PDF URL) captured end to end, asserting format statuses and that `page.html` contains no
  `<script` and no `http(s)://` in `src`/`href` of loaded resources; replica loopback test (two engines see the index
  row, the second fetches the reader over the mesh); UI — vitest for the card/viewer states, the Library adapter's
  counts and tokens, and a CSP test that the viewer iframe has `sandbox=""` and the strict CSP; Chrome-headless
  screenshot of a fixture archive in the viewer, checked by eye; iOS simulator build.

### P2 — screenshots and PDF everywhere, share sheet (≈ 1.5k Rust + 1k Swift + 1k TS)

- **Scope:** `WebViewOp::Capture` offscreen render on macOS/iOS (WKWebView), Windows (WebView2), Linux (WebKitGTK);
  PDF on demand; Text diff tab (`similar`, word level) and `archive_read(format="diff")`; batch card and queue limits;
  share sheet **Save for later** mode, queue schema v2, Safari DOM preprocessing, `web_archive_capture` RPC,
  Library **+ Archive a URL**; phone prefetcher with `archive.offline_bytes` and the Offline here filter;
  `archive_update`, `archive_delete`.
- **Crates:** `desktop` (`apple_tile.rs`/`ios_webview.rs` capture, Windows/Linux equivalents, share extension
  Swift, `ios_share_queue.rs`), `artifact` (op, RPC, prefetcher), `desktop/ui` (share drain, viewer PDF/diff).
- **Tests:** share-queue v1/v2 compatibility in Rust + Swift (`ShareQueueStoreTests.swift`) + TS; the drain calls the
  RPC once per idempotency key; capture op per platform on the fixture page (golden size ± tolerance, not pixels);
  prefetch budget/eviction unit tests; simulator run of share → Library → airplane mode → reader opens (recorded per
  `procedure/theuth-phone-simulator-proof-for-a-phone-only-ui-change`).

### P3 — preservation grade (≈ 1.5k Rust + 0.5k TS)

- **Scope:** WARC capture (monolith's writer, header stripping) and WACZ export; zip export of items; notebook
  `source_add(archive=…)`; semantic search (embeddings into `vec0`); `search()` category `archives`; credentialed
  sharing guard in `share_publish` and contact sends.
- **Tests:** WACZ opens in ReplayWeb.page (manual, recorded); `warcio`-style record validation of our WARC in a test
  that parses it back with the `warc` crate; no `Cookie`/`Authorization` header in any record (property test).

### P4 — reader-app polish (size per item)

Highlights and notes on the reader (W3C selectors) with "send highlights to a note"; per-tag format policies;
watch/re-archive routine with change alerts; video via yt-dlp (opt-in, downloaded binary with checksum); Wayback
submission opt-in; imports (Linkwarden/Karakeep/Pocket/Omnivore exports, Netscape bookmarks, SingleFile `.html`);
EPUB export of the reader and of a tag.

## 14. Open questions for the owner (with recommendations)

1. **Q1 — One artifact kind with a manifest, or one artifact per format?** *Recommend one kind with a manifest*
   (§6): one card, one Library item, snapshots as a first-class idea; per-format artifacts would flood chats and the
   Library with four rows per page.
2. **Q2 — Approval for credentialed captures.** `archive_page` is read-only; a capture that uses the user's sign-in
   is gated as mutating (asks) **except** a capture of the user's own tile in their own session or from the share sheet
   / Library button. *Recommend exactly this*: the user's own explicit actions never prompt; an agent spending the
   user's cookies on a URL the user never opened does.
3. **Q3 — Default formats.** *Recommend reader + single-file page + screenshot + thumbnail by default, PDF on demand.*
   PDF of a web page is mostly a print of the screenshot at 3–10× the size; Linkwarden makes it a default and it is the
   format users open least. WARC off by default.
4. **Q4 — In-app WARC replay (wabac.js)?** *Recommend not in v1 or v2.* It needs a service-worker origin outside our
   script-free sandbox; the single-file page already shows what was rendered. Revisit after P3 if users import WACZs.
5. **Q5 — WARC for signed-in captures.** Raw responses can carry personal data in bodies even with headers stripped.
   *Recommend never by default for credentialed snapshots; only when asked by name, with the credentialed mark.*
6. **Q6 — Do archives outlive the chat that made them?** *Recommend yes*: deleting a chat removes its card, not the
   archive; the Library is the home. (Unlike other artifacts, which die with their session.)
7. **Q7 — Phone offline budget and policy.** *Recommend 1 GB, Wi-Fi only, prefetch reader + thumbnail for Later,
   unread ≤ 30 days and pinned; desktops mirror everything.*
8. **Q8 — Share sheet default mode.** *Recommend "Save for later" when the share is a single URL/page, "Send to chat"
   for text, images and files*, remembered per device after the user switches.
9. **Q9 — Where the code lives.** *Recommend a new `webarchive` crate* (pipeline, sanitiser, monolith adapter) used by
   `artifact`, so `artifact` does not pull monolith's html5ever/cssparser graph into everything that depends on it;
   measure in P1 and fold into `artifact` if the cost is negligible.
10. **Q10 — Tags beyond archives.** Tags are new to the Library. *Recommend archive-only in P1*, generalising later
    if the owner wants tags on notes and artifacts too.
11. **Q11 — Pin monolith master or wait for 3.0?** *Recommend pinning a reviewed master rev* (the capture API and
    size caps are master-only) and moving to the release when published; fallback is 2.12.0 with our own fetch +
    HTML pass, which costs the size caps and capture API.

## 15. Unverified, and what to check first

- **monolith 3.0 on crates.io:** not published as of 2026-12-18 (crates.io max is 2.12.0). The `Fetcher` trait,
  `create_monolithic_document_from_capture`, `max_asset_size`/`max_total_size` and WARC writing were read in master's
  source and README, not compiled. Licence: the repo `LICENSE` and master `Cargo.toml` say 0BSD; crates.io's 2.12.0
  metadata says CC0-1.0 — both are AGPL-compatible.
- **monolith on iOS:** it is pure Rust with no network when given our fetcher; not built for `aarch64-apple-ios` yet.
- **Whether the phone's embedded engine can run the scrape/obscura ladder** (V8 on iOS): not checked; P2 assumes the
  phone captures reader + page from the Safari DOM or a plain fetch and leaves rendering to a desktop.
- **Native full-page capture APIs:** WKWebView `takeSnapshot` with a tall `rect` and `createPDF`, WebView2
  `CallDevToolsProtocolMethod("Page.captureScreenshot")` with `captureBeyondViewport` and `PrintToPdfAsync`, WebKitGTK
  full-document snapshot — from platform docs knowledge, not tried in theuth's Tauri/wry setup. P2 spike.
- **dom_smoothie quality** against our fixture corpus (`firecrawl-native/tests/corpus.rs`) vs `select_main`: not run.
- **Omnivore's shutdown reason:** the README states the cloud was deprecated in November 2024; that the team joined
  another company is from press coverage, not re-read here.
- **Readeck's star count** is Codeberg's (1,227); its GitHub mirror shows 301 and is stale (last push 2023-12).
- No cargo build was run for this design (owner constraint); nothing here is measured.

## 16. Sources

Registries and repos read 2026-12-18 via the GitHub API (`gh api repos/<r>`, `/releases/latest`), the crates.io API
(`/api/v1/crates/<name>`), raw READMEs and source files:

- Linkwarden: [README](https://github.com/linkwarden/linkwarden/blob/main/README.md),
  [`archiveHandler.ts`](https://github.com/linkwarden/linkwarden/blob/main/apps/worker/lib/archiveHandler.ts),
  [`handleMonolith.ts`](https://github.com/linkwarden/linkwarden/blob/main/apps/worker/lib/preservationScheme/handleMonolith.ts),
  [`handleScreenshotAndPdf.ts`](https://github.com/linkwarden/linkwarden/blob/main/apps/worker/lib/preservationScheme/handleScreenshotAndPdf.ts),
  [`handleReadability.ts`](https://github.com/linkwarden/linkwarden/blob/main/apps/worker/lib/preservationScheme/handleReadability.ts)
- Karakeep: [README](https://github.com/karakeep-app/karakeep/blob/main/README.md),
  [`localCrawler.ts`](https://github.com/karakeep-app/karakeep/blob/main/apps/workers/workers/crawler/localCrawler.ts)
- [ArchiveBox README](https://github.com/ArchiveBox/ArchiveBox/blob/dev/README.md) (Output Formats),
  [wallabag](https://github.com/wallabag/wallabag), [Omnivore](https://github.com/omnivore-app/omnivore),
  [Shiori](https://github.com/go-shiori/shiori), [obelisk](https://github.com/go-shiori/obelisk),
  [Readeck](https://codeberg.org/readeck/readeck) (Codeberg API `repos/readeck/readeck`, releases)
- monolith: [README](https://github.com/Y2Z/monolith/blob/master/README.md),
  [`Cargo.toml`](https://github.com/Y2Z/monolith/blob/master/Cargo.toml), [`LICENSE`](https://github.com/Y2Z/monolith/blob/master/LICENSE),
  [`src/lib.rs`](https://github.com/Y2Z/monolith/blob/master/src/lib.rs), `src/core.rs`, `src/net.rs`, `src/replay.rs`,
  and the `v2.12.0` tag's `src/lib.rs`/`net.rs`/`session.rs` for comparison
- [SingleFile](https://github.com/gildas-lormeau/SingleFile), [single-file-cli README](https://github.com/gildas-lormeau/single-file-cli)
- Webrecorder: [WACZ 1.1.1](https://github.com/webrecorder/specs/blob/main/wacz/1.1.1/index.md),
  [wabac.js](https://github.com/webrecorder/wabac.js), [replayweb.page](https://github.com/webrecorder/replayweb.page),
  [browsertrix-crawler](https://github.com/webrecorder/browsertrix-crawler), [warcio](https://github.com/webrecorder/warcio),
  [py-wacz](https://github.com/webrecorder/py-wacz)
- Rust crates: [dom_smoothie](https://crates.io/crates/dom_smoothie) ([repo](https://github.com/niklak/dom_smoothie)),
  [readabilityrs](https://crates.io/crates/readabilityrs), [readability](https://crates.io/crates/readability),
  [readable-readability](https://crates.io/crates/readable-readability), [legible](https://crates.io/crates/legible),
  [trafilatura](https://crates.io/crates/trafilatura), [llm_readability](https://crates.io/crates/llm_readability),
  [html-to-markdown-rs](https://crates.io/crates/html-to-markdown-rs), [htmd](https://crates.io/crates/htmd),
  [lol_html](https://crates.io/crates/lol_html), [warc](https://crates.io/crates/warc),
  [chromiumoxide](https://crates.io/crates/chromiumoxide), [similar](https://crates.io/crates/similar)
- [yt-dlp](https://github.com/yt-dlp/yt-dlp), [mozilla/readability](https://github.com/mozilla/readability),
  [trafilatura (Python)](https://github.com/adbar/trafilatura), [obscura upstream](https://github.com/h4ckf0r0day/obscura)
- theuth code at `bd/main` `6d113e33a`, cited inline by path and line.
