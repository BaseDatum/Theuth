# 249 — Front page deck: a personal front page written from your RSS feeds

Status: **design v1 for sign-off · 2026-12-16 · nothing built.** Written against `bd/main` `7cf683831`. Builds on
229 (Decks), 245 (`invoke`) and the `decks` skill (`crates/decks/decks.md`). Number 249 was free on `bd/main`
(highest was 248).

Mocks (open in a browser; `#dark` in the URL switches the theme): [`249-front-page-deck/`](249-front-page-deck/)

| Screen | HTML | Light | Dark |
|---|---|---|---|
| Front page deck, desktop | [frontpage-desktop.html](249-front-page-deck/frontpage-desktop.html) | [png](249-front-page-deck/png/frontpage-desktop-light.png) | [png](249-front-page-deck/png/frontpage-desktop-dark.png) |
| Front page deck, phone (model-down fallback state) | [frontpage-phone.html](249-front-page-deck/frontpage-phone.html) | [png](249-front-page-deck/png/frontpage-phone-light.png) | [png](249-front-page-deck/png/frontpage-phone-dark.png) |
| Configuration panel | [config-panel.html](249-front-page-deck/config-panel.html) | [png](249-front-page-deck/png/config-panel-light.png) | [png](249-front-page-deck/png/config-panel-dark.png) |

All sources, stories and model names in the mocks are invented sample data. Every PNG was rendered with headless Chrome
(1440 px desktop, 390 px phone in a 520 px frame, 1280 px panel) and checked by eye before commit.

## 0. Decisions in one screen (proposed; the owner rules on §10)

1. **A front page, not a title list.** Each *edition* has a lead story, stories clustered across feeds, and short
   briefs. Every sentence links to the feed items it came from.
2. **It is a deck template, not a new subsystem.** `deck_create(template="front-page")` scaffolds the sections and a
   review-gated Monty script, the way `deck_create(example=true)` scaffolds Workspace Pulse today. Cadence, checkpoint,
   approvals, rendering, mesh home and stale handling are the existing Deck runtime's.
3. **Two small host additions, because a deck script cannot do this today** (§2, proven by a dry run):
   a read-only `feed_fetch` tool (conditional GET plus RSS/Atom/JSON Feed parsing in Rust), and `invoke` reachable from
   deck sessions with a per-deck daily spend cap enforced by the host.
4. **The model runs only when something changed.** The script fetches on every tick (cheap, conditional). It calls the
   model only when a new or materially changed item arrives, and no more than once per minimum gap.
5. **The model never writes a URL or a name it was not given.** It returns item reference ids (`i12`), never links.
   A deterministic validator drops any sentence whose names or numbers are not in its cited items. Links are rendered
   from the stored item record.
6. **Full regeneration over a bounded window**, with the previous edition passed in so story clusters stay stable.
   No incremental patching in v1.
7. **Cost is capped twice.** A per-edition cap (input trimmed before the call, `invoke` `budget`) and a per-deck
   daily cap enforced by the host. When a cap is hit, the deck keeps the last edition and lists the raw new items
   under it. Fetching never stops.
8. **Failures are data, not exceptions.** Dead feeds, rate limits and parse errors go into per-feed state with
   backoff. When the model is down, the last good edition stays up with the raw new items below it.
9. **Configuration is a settings section driven by declared actions.** You add feeds by URL, import and export
   OPML, set a per-feed weight or mute, pick the model, write an editorial brief and set budgets. Cadence uses the
   existing owner-only deck schedule control.
10. **Phases:** P1 host plumbing (`feed_fetch`, deck `invoke` and the cap), P2 the template script and edition
    rendering, P3 the settings panel and OPML, P4 polish (editions history, alerts, optional article text).

## 1. The problem and the user story

### 1.1 In the owner's words

2026-12-16: *"an RSS reader thing for decks… my own personal front page based on RSS feeds… on some regular interval
read the latest stuff from the RSS feed and if there's a change it… makes my own front page with an LLM… the component
has to be configured with some set of RSS feeds and some LLM."*

### 1.2 Why a front page and not a reader

A classic reader gives you an unread count per feed and a list of titles. With 20–60 feeds that list is the problem:
the same event shows up five times from five outlets, the important thing sits next to trivia, and the count keeps
growing. What people want in the morning is an editor's pass: *what happened, what matters to me, who said it, and
where to read more*. An LLM does that pass well, as long as it is bound to the items it was given.

### 1.3 User story

> As a theuth user I add the feeds I read (by URL or OPML), pick a model, and write two lines about what I care
> about. I get a deck, **My front page**, that updates itself. When I open it I see one lead story, a handful of
> stories grouped across sources, and a short list of other news. Each sentence shows which sources it came from, and
> one click opens the original article. When nothing new arrived, nothing ran and nothing cost money. When a feed dies
> or the model is down, the page says so and still shows me what came in.

Generic by construction. Nothing here is specific to the owner's feeds. The template ships with an empty feed list
and an example brief, and works with whatever model the user has configured.

### 1.4 Non-goals (v1)

- Not a full reader: no per-article read state, no folders, no star/save. Feeds are inputs to an edition.
- No fetching of full article bodies by default (paywalls, cost, copyright). The edition is written from feed titles and
  summaries. Article text is an opt-in later (§10 D7).
- No per-viewer state on shared decks. An edition is a shared frame like every other deck frame.
- No push to channels in v1. P4 adds a sustained trigger ("big story") that can fire an existing routine.

## 2. What a deck script can do today (evidence)

The brief asked two questions. I answered them by reading the code and by **one dry run**: `deck_script_check` on a
scratch deck (`agrcozt4jf27do4ukyzyibffci`), which runs the exact approval-time type check plus one `collect()` step and
needs no approval. The probe called `invoke("Reply with the single word OK.")` and
`read_url("https://hnrss.org/frontpage", format="text")` inside `try` blocks and emitted the outcomes:

```json
{"invoke":   "err: InvokeError: no live session 01a232d1-7414-70e9-92c4-4eddecceff04",
 "read_url": "ok: {'url': 'https://hnrss.org/frontpage', 'title': 'Hacker News: Front Page', 'content': \"Hacker News: Front Pagehttps://news.ycombinator.com/Hacker News RSShttps://hnrss.org/hnrss v2.1.1Wed, 16 Dec 2026…"}
```

### 2.1 (a) HTTP GET of an arbitrary feed URL: partly yes, and not usable for this job

- A deck script can call any session tool. Deck tool calls go straight to `ToolRegistry::Invoke` with the deck's
  `SessionId` (`crates/decks/src/runtime.rs:983`). The only tools blocked are the direct-only ones and re-entrant
  `deck_*`/`show_deck` (`crates/decks/src/runtime.rs:74-85`).
- **`read_url` works** (it is `Risk::ReadOnly`, `crates/agent/src/communication/network.rs:9066-9067`) but it returns
  page text. The dry run shows the RSS XML flattened into one run of text with element boundaries gone. You can't
  get item boundaries, guids or links from that reliably, and it has no conditional GET and no status or headers.
- **`http_request` has the right shape but the wrong gate and an awkward error path.** It returns
  `{status, headers, body}` with a 1 MiB body cap (`crates/web/src/http.rs:39`, `:74-84`), so a script could send
  `If-None-Match`/`If-Modified-Since` and read `etag`/`last-modified`. However:
  - it is `Risk::Mutating` even for GET (`crates/web/src/http.rs:263`). A deck session runs with approvals on
    unless the owner granted deck trust (`SetApprovals { enabled: !trusted }`, `crates/decks/src/owner.rs:641`).
    In the default reviewed mode, every tick would raise an approval card for every feed.
  - a `304 Not Modified` is an error result (`ok_status = 200..300`, `crates/web/src/http.rs:207-208`). In Monty
    that becomes an exception carrying text, not the structured status.
  - Monty has no XML parser (the runtime's stdlib has no `xml`). Parsing RSS 0.9x/2.0, RDF, Atom and their
    namespace and CDATA variants with regexes in a sandboxed script is fragile and slow.
- **Verdict:** fetching works, but there is no read-only conditional fetch and no way to parse feeds.

### 2.2 (b) A one-shot model call with a chosen provider/model: no, not from a deck

- `invoke` is registered as a normal tool (`crates/agent/src/supervisor/startup.rs:756`, name `invoke` at
  `crates/agent/src/invoke.rs:35`), so it shows up in a deck's tool list.
- Its production backend forwards `InvokeSideCall` to the `Agents` supervisor (`crates/agent/src/invoke.rs:422-427`).
  The supervisor resolves the target with `side_target(m.session)` (`crates/agent/src/supervisor/role_models.rs:561`).
  That function only returns a live **native agent `Session` actor** and otherwise fails with
  `"no live session {session}"` (`crates/agent/src/supervisor/core/role_models.rs:222-227`).
- A deck's `SessionId` is a tool-registry seat (`tools::seat::set_deck_session`, `crates/decks/src/owner.rs:152-157`).
  It is not an agent `Session`. So `invoke` from a deck always fails, which is exactly what the dry run returned.
- **Verdict:** missing. The model picker has nothing to call.

### 2.3 What already fits

| Need | Existing piece | Where |
|---|---|---|
| Regular interval | `interval_secs` / `schedule_cron`; owner-only `deck_schedule_set` in `[5 s, 24 h]` without re-review | `crates/decks/src/model.rs:20-21`, `crates/decks/src/rpc.rs:365` |
| Seen-state across restarts | `deck_checkpoint(state)` / `on_start(last_state)`, capped at 512 KiB | `crates/decks/src/runtime.rs:1173`, `crates/decks/src/hub.rs:19` |
| Last good page survives failures | durable `deck_emit(..., durable=True)` snapshots; failures keep `last_ok_snapshot_id` and mark `stale` | 229 §2.3 |
| Rendering linked prose | `note` sections interpolate `{{path}}` into Markdown, then render it; links open in a new window | `crates/desktop/ui/src/components/decks/deck-markdown.tsx:61-63`, `:119`, `:222` |
| Interactive settings | declared actions with JSON Schema, `mutates_state`, owner `human_press` on the RPC path | 229 §2.4 |
| Scaffold a deck with sections and a script | `deck_create(example=true)` → `create_workspace_pulse_example` | `crates/decks/src/tools.rs:177-179`, `crates/decks/src/example.rs:388` |

One more gap: **strict-CSP `html` sections cannot open external links.** Their bridge `open` intent only accepts
theuth deep links (`parseDeepLink`, `crates/desktop/ui/src/components/decks/deck-html-bridge.ts:419-425`). That is why
the edition renders into `note` sections (§8.3, D1).

## 3. Configuration

### 3.1 What is configured

| Setting | Default | Stored in | Changed by |
|---|---|---|---|
| Feeds: URL, display name, weight (`less` · `normal` · `more`), muted | empty | checkpoint `config.feeds` | declared actions `add_feed`, `set_feed`, `remove_feed`, `import_opml` |
| Model | the user's subagent default (what `invoke` uses with `model=None`) | checkpoint `config.model` | `set_model` |
| Editorial brief: free text, ≤ 1 000 chars, e.g. *"I care about Rust, local-first software and space launches; skip celebrity news; prefer primary sources."* | an example, shown greyed | checkpoint `config.brief` | `set_brief` |
| Cadence | every 30 min | the deck's approved schedule | existing owner-only schedule control (`deck_schedule_set`) |
| Minimum gap between editions | 60 min | checkpoint `config.min_gap_min` | `set_limits` |
| Per-edition cap: input tokens, output tokens, USD | 30 k · 2.5 k · $0.05 | checkpoint `config.limits` | `set_limits` |
| Daily cap: USD, editions | $0.50 · 24 | the script revision's `limits` (host-enforced, §6.2) and mirrored in the checkpoint for display | owner, via the settings panel (re-review not needed; see §6.2) |
| Window | 48 h, ≤ 150 items into the model | checkpoint `config.window` | `set_limits` |

The configuration lives in the checkpoint, not in the script. Changing a feed or the brief is therefore a
declared-action call, not a new script revision, so it **never re-triggers review**. Mutating actions already require an
owner `human_press` on the RPC path (229 §2.4), so a shared-deck guest can read the page but not change the feeds.

### 3.2 The settings panel (mock: `config-panel.html`)

The template adds a **Settings** `openui` section (collapsed by default, opened from the deck toolbar's *Settings*
button). Its controls call the declared actions above.

- **Feeds.** A table with one row per feed: a letter glyph, the name, the host, a status pill (`ok` · `not modified`
  · `rate limited, retry 14:40` · `dead since Dec 12`), items in the last 24 h, the weight segment and a mute toggle.
  Above the table is *Add feed* (paste a URL). The script's `add_feed` runs `feed_fetch` once:
  - a feed URL is added with its title;
  - a site URL is resolved through `<link rel="alternate">` discovery (`feed_fetch(discover=True)`);
  - anything else is refused with the reason.
- **OPML import/export.** These run client-side in the panel. Import parses the file with the browser's `DOMParser`
  and sends `import_opml({feeds:[{url,title}]})`; duplicates are skipped and counted. Export builds OPML 2.0 from the
  frame's `config.feeds` and downloads it. No new Rust for OPML.
- **Model.** A picker with the models the user has configured (the same list `/model` shows). Each row shows an
  **estimated cost per edition** at the current window size (`input × in-price + output × out-price`). *Default* means
  "my subagent default".
- **Editorial brief.** A textarea with a counter. The brief goes to the model as data inside `<var name="brief">`. It
  steers selection and emphasis only, and the validator (§5.4) applies regardless.
- **Cadence.** Shows the deck's schedule ("every 30 min · next 14:35") and opens the existing schedule control. Quiet
  hours are not in v1.
- **Budget.** Per-edition and daily caps, today's spend ("$0.21 of $0.50"), and what happens at the cap: *keep the last
  edition and list new items under it*.
- **Footer.** Script revision and review state, and the tools the script uses with their risk: `feed_fetch`
  (read-only) and `invoke` (read-only).

### 3.3 Weight and mute

- `more` doubles an item's selection score and lets a single item from that feed lead the page.
- `less` halves the score, and its items appear only in briefs unless another feed covers the same story.
- `muted` keeps fetching (so you can unmute without a gap) but excludes the feed's items from the model input and the
  raw list.

## 4. Fetch and diff

### 4.1 `feed_fetch`: the new read-only tool

It lives in `crates/web` next to `http_request`, with the same fetcher, SSRF guard, redirect policy, timeout and 1 MiB
body cap. It is `Risk::ReadOnly` because it only does `GET`, sends no body, and accepts only the two conditional headers
from the caller.

```python
r = await feed_fetch(
    url="https://example.org/feed.xml",
    etag=prev.get("etag"),                    # → If-None-Match
    last_modified=prev.get("last_modified"),  # → If-Modified-Since
    max_items=60,                             # newest first, ≤ 200
    discover=False,                           # True: resolve a site URL via <link rel="alternate">
)
# never raises for HTTP/parse outcomes; returns structured data:
r == {
  "url": "...", "final_url": "...", "status": 200, "permanent_redirect": None,
  "outcome": "ok",   # ok | not_modified | rate_limited | gone | not_found | forbidden |
                     # server_error | timeout | not_a_feed | parse_error | too_large | blocked
  "retry_after_secs": None,
  "etag": "\"6f1c…\"", "last_modified": "Wed, 16 Dec 2026 13:02:11 GMT",
  "ttl_min": 30,     # from <ttl> / sy:updatePeriod when present
  "feed": {"kind": "rss2|rss1|atom|jsonfeed", "title": "...", "link": "...", "lang": "en"},
  "items": [{"guid": "...", "link": "...", "title": "...", "summary": "≤ 1 500 chars, HTML stripped",
             "author": "...", "published": "RFC 3339", "updated": "RFC 3339", "categories": ["..."],
             "summary_only": True}],
}
```

Parsing uses the `feed-rs` crate (RSS 0.9x/1.0/2.0, Atom, JSON Feed) behind the existing fetcher. HTML in summaries is
stripped to text, entities are decoded and the result is truncated on a character boundary. No images or enclosures
are passed on. The tool sends `User-Agent: theuth-feeds/<version> (+https://theuth.io)`.

### 4.2 Conditional GET and per-feed pacing

- Every tick, the script fetches only the feeds that are due. A feed is due when
  `now ≥ max(last_fetch + max(cadence, ttl_min, 15 min), next_try_at)`. The 15 min per-feed floor keeps a 5 s test
  cadence from hammering anyone.
- `304` → `outcome: "not_modified"`. The script updates `last_fetch` and nothing else. A server that ignores
  validators still costs one transfer, and the diff below finds nothing new.
- A `301`/`308` chain sets `permanent_redirect`. The script rewrites the stored URL and notes it in the feed's row.

### 4.3 Item identity

1. `guid` / Atom `id` / JSON Feed `id` when present, **scoped by feed** (`sha256(feed_url + "\n" + guid)`). Some
   feeds reuse short guids such as `"1"`.
2. Otherwise the canonical link: lower-cased scheme and host, fragment dropped, `utm_*`, `fbclid`, `gclid` and `ref`
   query keys dropped, trailing `/` normalised, then `sha256`.
3. Otherwise `sha256(feed_url + title + published)`.

A **content hash** `sha256(title + "\n" + summary)` detects material edits. An item whose only change is `updated`
is not "changed". Across feeds, identical canonical links merge into one item with several sources. That is the
common "five outlets, one wire story" case.

### 4.4 Seen-state in the checkpoint

```python
state = {
  "v": 1,
  "config": {...},                                   # §3.1
  "feeds": {feed_id: {"url", "title", "etag", "last_modified", "last_fetch", "last_ok",
                      "fail_count", "next_try_at", "outcome", "dead_since", "items_24h"}},
  "items": {item_id: {"feed": [feed_id, ...], "title", "link", "summary_280", "published",
                      "first_seen", "hash"}},        # the window only
  "generated_over": "sha256 of sorted (item_id, hash) the last edition used",
  "pending": [item_id, ...],                         # new or changed since that edition
  "edition": {"n": 41, "at": "...", "model": "...", "cost_usd": 0.031},
  "spend": {"day": "2026-12-16", "usd": 0.21, "editions": 6},
}
```

- **Bound:** the window (48 h, at most 600 items) is pruned on every tick. Summaries are kept to 280 chars in state;
  the model gets them in full (≤ 1 500) only from the current fetch. At ~450 bytes per item, 600 items is about 270 KB,
  well inside the 512 KiB checkpoint cap. If state grows past 400 KB the script prunes the oldest items first and
  records `deck_metric("front_page.state_kb", …)`.
- **Seen** means "in the window". An item that falls out of the window and comes back (a feed re-publishing old items)
  is suppressed by a second small set: `old_ids`, the last 2 000 pruned ids, 16 hex chars each, about 40 KB.
- The checkpoint is written after every tick that changed anything (`deck_checkpoint(state)`), so a restart repeats
  at most one fetch.

### 4.5 The tick

```python
async def collect():
    due = [f for f in state["feeds"].values() if is_due(f)]
    results = await asyncio.gather(*[fetch_one(f) for f in due])   # feed_fetch, never raises
    changed = merge(results)              # new ids / changed hashes → state["pending"]
    emit_sources_and_raw()                # cheap section updates (§8.3), no model
    if should_generate():                 # §5.1
        await generate_edition()          # invoke + validate + render, or fall back (§7.2)
    deck_checkpoint(state)
```

## 5. Generation

### 5.1 When the model runs

All of the following must hold:

1. `pending` has at least one item from a non-muted feed (new, or a material content change).
2. At least `min_gap_min` has passed since the last edition, **or** a `more`-weighted feed brought a new item and
   30 min have passed. A *Write now* action bypasses the gap but not the caps.
3. Today's edition count and spend are under the daily cap, and the projected cost of this edition is under the
   per-edition cap (§6).
4. The window fingerprint differs from `generated_over`, so a feed flapping between two versions does not trigger a
   rewrite.

If nothing changed, nothing runs: zero `invoke` calls and zero spend. This is acceptance criterion P2-2.

### 5.2 Full regeneration over a bounded window, with memory

Each edition is written **in full** from the current window. The previous edition's structure (cluster ids,
headlines, the lead's item ids) goes in as context. The rule given to the model: *keep a story's cluster id while it
is the same story; you may rename it.* The page then keeps its shape between editions without the drift and stale
claims that come with incremental patching. Cost stays bounded because the window is bounded.

Selecting the window input, when there are more than 150 items or the input cap would be exceeded:

`score = recency_decay(published, half_life=12 h) × weight × (1 + 0.5 × (sources − 1)) × (pending ? 1.5 : 1)`

The script takes the top items by score until the input-token estimate (chars ÷ 4, plus a 10 % margin) reaches the
per-edition cap. Items left out still appear in the raw list.

### 5.3 The call

```python
page = await invoke(
    INSTRUCTION,                    # fixed in the script; reviewed with it
    schema=EDITION_SCHEMA,          # validated by invoke; one schema retry is built in
    model=cfg["model"] or None,
    budget={"usd": cfg["limits"]["usd_per_edition"], "calls": 2},
    timeout_secs=90,
    brief=cfg["brief"],
    previous=prev_structure,        # cluster ids + headlines + lead ids, no prose
    items=[{"ref": "i12", "source": "Orbit Weekly", "title": "...", "summary": "...",
            "published": "...", "also": ["Kestrel Science"]} ...],
)
```

The model sees short reference ids (`i1…i150`) and source names. **It never sees or writes URLs.** The schema:

```json
{"lead":     {"cluster": "c-…", "headline": "≤ 90 chars", "dek": "≤ 160 chars",
              "sentences": [{"text": "≤ 240 chars", "refs": ["i12", "i40"]}]},
 "stories":  [{"cluster": "c-…", "headline": "...", "sentences": [{"text": "...", "refs": ["..."]}],
              "items": ["i3", "i9"]}],
 "briefs":   [{"text": "≤ 160 chars", "refs": ["i77"]}],
 "skipped":  ["i5", "i6"]}
```

The limits are 1 lead with ≤ 4 sentences, ≤ 8 stories with ≤ 3 sentences each, and ≤ 12 briefs. The instruction tells
the model to: write only what the cited items say; attribute claims ("X says"); never merge two items' numbers into one
claim; prefer the brief's interests; and put an item in `skipped` rather than pad.

### 5.4 The validator: names and links come only from fetched items

The validator runs in the script, deterministically, after `invoke` returns.

1. **Refs exist.** Every `refs` entry must be an id that was in this call's input. A sentence with no refs, or with an
   unknown ref, is dropped.
2. **Names are grounded.** Extract the sentence's *name-like tokens*: capitalised words not at sentence start, runs of
   them, acronyms, `@handles`, and words with digits. Each one must appear (case-insensitive, after Unicode
   normalisation) in the title, summary or source name of **one of that sentence's cited items**. A sentence with an
   ungrounded name is dropped.
3. **Numbers are grounded.** Every number (`42`, `3.5`, `1,200`, `$4M`, `12%`, dates) must appear in a cited item,
   after normalising thousands separators and `%`/`$`. Otherwise the sentence is dropped.
4. **Headlines** follow rules 2–3 against the union of their story's items.
5. **Edition-level rejection:** if the lead loses every sentence, or more than 30 % of all sentences are dropped, the
   edition is rejected. The script retries **once**, appending the validator's findings ("sentence 3 named 'Vance',
   which is in none of i12, i40"). A second failure goes to the fallback (§7.2).
6. **Links are never taken from the model.** The renderer turns each ref into `[Source](item.link)` from the stored
   item record, and the item record came from `feed_fetch`. So every link on the page is a link some feed
   published, and the `http(s)` scheme is checked again at render time.

Dropped sentences and rejected editions are counted with `deck_metric("front_page.dropped", n)`. The page footer
shows "2 sentences withheld (unsupported)" so the cleaning is visible, never silent.

### 5.5 What it writes (mock: `frontpage-desktop.html`)

- **Masthead:** the deck title, "Edition 41 · 14:05 · 9 new since 13:05", the model, the edition cost, and a
  *Previous edition* link (the last durable snapshot).
- **Lead:** headline, dek, 2–4 sentences. Each sentence ends with its sources as linked chips
  ("Orbit Weekly · Kestrel Science").
- **Stories:** 4–8 clusters, each with a headline, 1–3 sentences and a source row showing how many feeds covered it.
  A cluster new since the last edition gets a *New* tag; one with a new item gets *Updated*.
- **Briefs:** one line each, one link each.
- **Also in your feeds:** the raw list of new items that were not used, grouped by feed (title and link only, no
  model). Nothing you subscribed to is hidden behind the editor.
- **Sources & spend:** per-feed health, today's spend against the cap, and the next fetch.

## 6. Cost

### 6.1 Per-edition cap

- **Before the call:** the input is trimmed to the token estimate (§5.2) and output is limited by the schema's
  item counts plus `max_output` (2.5 k by default). The projected cost uses the model's catalog prices. If the
  projection is over `usd_per_edition`, the script shrinks the window by 25 % steps (at most twice). If it is still
  over, the script skips the edition and says so on the page.
- **At the call:** `invoke(..., budget={"usd": cap, "calls": 2})` is enforced by the host across the call and its
  schema retry (245). The validator retry (§5.4 step 5) is a second `invoke` with its own share of the same cap.

### 6.2 Daily cap, enforced by the host

A script-side counter is not enough. A buggy or edited script could loop, and the script cannot see `cost_usd`
today, because the `<theuth-invoke-record>` carrier is attached only on the REPL path (`crates/agent/src/repl.rs:3064`).
So:

- The script revision carries `limits: {invoke_usd_per_day, invoke_calls_per_day}`. It is approved together with
  the code. The template defaults are $0.50 and 60 calls.
- The deck `invoke` path (§8.2) sums today's `model_calls` rows (`kind = "invoke"`, this deck's `SessionId`, local
  day) before dispatch. When the next call would exceed the cap, it refuses with
  `InvokeError: deck daily budget reached ($0.50)`.
- A new read builtin, `deck_spend()`, returns `{"day", "usd", "calls", "cap_usd", "cap_calls"}` from those rows, so
  the page shows real numbers instead of estimates.
- **Raising the cap** is an owner `human_press` in the settings panel that updates the approved revision's `limits`
  without a new review, the same way `deck_schedule_set` changes cadence (229 §2.4). Lowering it is always allowed.
  Agents cannot raise it.

### 6.3 At the cap

- No model call. Fetching and diffing continue; they cost nothing.
- The last edition stays as it is. *Also in your feeds* fills with new items. A banner at the top reads:
  *"Daily budget reached ($0.50). Showing edition 41 from 14:05 and 23 new items. Next edition after midnight, or
  raise the cap in Settings."*
- `deck_metric("front_page.spend_usd", usd)`, so an owner-approved sustained trigger can fire a routine
  (e.g. "tell me on Telegram") if they want.

### 6.4 What it costs (illustrative)

With 25 feeds, about 120 new items a day, an edition every 60 min while anything is new (≈ 14 editions a day), about
20 k input and 1.8 k output tokens each, and a small model at $1/M in and $5/M out: about $0.03 per edition and
**about $0.40 a day**. Quiet days cost close to zero. The settings panel shows the projection for the chosen model,
from catalog prices, not these numbers.

## 7. Failures

| Case | Detected by | What the script does | What the page shows |
|---|---|---|---|
| Timeout, 5xx, DNS | `outcome: timeout / server_error` | `fail_count += 1`, `next_try_at = now + min(2^fail × 15 min, 24 h)` | feed row: *"retrying 14:40 (3 failures)"* |
| Rate limited (429, 503 + `Retry-After`) | `outcome: rate_limited`, `retry_after_secs` | `next_try_at = now + max(retry_after, 15 min)`; never retried earlier | *"rate limited · retry 14:40"* |
| Gone (410), or 404/403 on 3 fetches spanning ≥ 72 h | `outcome: gone / not_found / forbidden` | `dead_since = now`; fetch once a day only | red *dead* pill, with *Retry now* and *Remove* |
| Permanent redirect | `permanent_redirect` | stored URL updated | *"moved to …"* note for 7 days |
| Not a feed (HTML page) | `outcome: not_a_feed` | on add: try `discover=True`; on an existing feed: treat as failing | *"not a feed any more"* |
| Parse error / too large | `outcome: parse_error / too_large` | treat as failing; keep old items | *"unreadable feed"* |
| Paywalled or teaser-only items | `summary_only: true` and summary < 200 chars, or teaser markers | still eligible; the instruction says *write only what the summary says*; never fetch the article in v1 | 🔒 marker on that source chip |
| Model down, timeout, provider error | `invoke` raises | keep the last durable edition; emit the raw sections; `model_fail += 1`; next attempt after `min(2^n × 10 min, 2 h)` | banner (phone mock): *"Couldn't write a new edition (provider timeout). Showing edition 41 from 14:05 and 14 new items."* |
| Validator rejects twice | §5.4 step 5 | same as model down, with the reason "unsupported claims" | same banner, different reason |
| Budget reached | `deck_spend()` / `InvokeError` | §6.3 | §6.3 banner |
| All feeds failing (offline) | every outcome is a network error | no edition attempt | *"Offline since 13:40"* in the masthead |
| State near the checkpoint cap | encoded size > 400 KB | prune oldest items first | nothing (metric only) |

### 7.1 Failures don't make the deck stale

The script catches every fetch and model failure and handles it as data. `collect()` raises only on a genuine script
bug. The Deck runtime's `stale` flag and `consecutive_failures` backoff (229 §2.3) therefore mean *the script is
broken*, which is a different message from *a feed is down*.

### 7.2 The fallback page

The fallback never deletes the last edition. The lead, stories and briefs sections are simply not re-emitted, so they
keep the last durable snapshot. Only the masthead banner, *Also in your feeds* and *Sources & spend* update. That is
the "last good page plus raw new items" rule, and it falls out of per-section `deck_emit(..., section=…)` without new
runtime code.

## 8. Runtime fit

### 8.1 Template, not a new section kind

| | Deck template (scaffold + script) | New section kind `feed_page` |
|---|---|---|
| Fetch scheduling | the deck's cadence | the section needs its own scheduler: a new subsystem |
| Seen-state | `deck_checkpoint` | new storage |
| Review and trust | the script is reviewed like any deck script | a new trust story for a renderer that makes network and model calls |
| Rendering | existing `note` + `json_render` + `openui` | a new renderer on desktop, web and iOS, plus `deck_render` support |
| User can change it | yes: it's a normal script and normal sections, editable by the user or an agent | only through new config surface |
| Mesh home, stale handling, approvals, `deck_render` | inherited | to rebuild or special-case |

**Recommendation: a template.** Section kinds are renderers; behaviour belongs in the script. What the template needs
from the host is small and useful outside this feature: a read-only feed fetch, `invoke` for deck sessions, a daily
spend cap and `deck_spend()`.

### 8.2 The host additions (P1), exactly

1. **`feed_fetch`** (§4.1): `crates/web/src/feed.rs`, registered next to `http_request`, `Risk::ReadOnly`, with the
   `feed-rs` dependency and fixture tests (RSS 0.91/1.0/2.0, Atom, JSON Feed, CDATA, bad dates, 304, 410, 429 with
   `Retry-After`, a 3 MiB body, an HTML page with alternate links).
2. **`invoke` for deck sessions:** when `side_target` finds no native `Session` and `tools::seat::deck_for_session`
   says the id is a deck's (`crates/tools/src/seat.rs:54`), `Agents` runs the same `Side::call_cancellable` path that
   `Session::handle(InvokeSideCall)` runs (`crates/agent/src/loop_.rs:4625-4700`). That means model resolution through
   `role_model`, a per-deck `invoke_sem`, `CallKind::Invoke` rows attributed to the deck's `SessionId`, and the hourly
   `check_model_call` gate. In addition, before dispatch, it checks the revision's `limits` (§6.2). It does not create
   an agent `Session`: no transcript, no context, no tools.
3. **`deck_spend()`** builtin (read-only), next to `deck_state()` in `crates/decks/src/runtime.rs`.
4. **`limits` on script revisions**, plus an owner `human_press` RPC to change them (mirrors `deck_schedule_set`).

### 8.3 The template (P2)

`deck_create(template="front-page", title="My front page")` creates (one `create_*` fn beside
`create_workspace_pulse_example`):

| Section | Kind | Cols | Bound to | Content |
|---|---|---|---|---|
| s1 Masthead & lead | `note` | 12 | `{{page.banner_md}}`, `{{page.masthead_md}}`, `{{page.lead_md}}` | headline, dek, sourced sentences |
| s2 Stories | `note` | 8 | `{{page.stories_md}}` | clusters |
| s3 Briefs & also new | `note` | 4 | `{{page.briefs_md}}`, `{{raw.also_md}}` | one-liners, raw new items by feed |
| s4 Sources & spend | `json_render` | 12 | `sources`, `spend` | feed health table, spend meter, next fetch |
| s5 Settings | `openui` | 12 | `config`, declared actions | §3.2 |

The script renders validated structure to Markdown itself, so the model's text never becomes Markdown syntax:
characters like `[`, `]`, `(`, `*`, `_`, `<` and backtick are escaped before the item links are added. Section updates
use `deck_emit(payload, durable=True, section=…)` for editions and `durable=False` for the cheap per-tick source/raw
updates.

**Declared actions:** `add_feed`, `set_feed`, `remove_feed`, `import_opml`, `set_model`, `set_brief`, `set_limits`
(all `mutates_state: true`), `write_now`, `retry_feed` (`allow_while_paused: false`), and `export_config` (read).

**Review card:** the template's script is created `pending_review` like any other script. The card names the two
tools and their risk and states the default caps, so the owner approves exactly what will run. After that one
approval, ticks run headless, because both tools are read-only.

### 8.4 Phone (mock: `frontpage-phone.html`)

On a narrow screen, sections stack in order. The lead headline drops to 22 px, source chips wrap, and the stories
become a single column. *Sources & spend* collapses to one line ("23 feeds · 1 dead · $0.21 / $0.50"). The phone mock
shows the model-down fallback state, so the banner and *Also in your feeds* can be checked at phone width.

## 9. Phases

**P1 — host plumbing.** `feed_fetch`; `invoke` from deck sessions; revision `limits` with host enforcement;
`deck_spend()`.
- P1-1: the §2 dry-run probe, rerun, returns `invoke: "ok: OK"` and a `feed_fetch` result with ≥ 1 item, with no
  approval card in reviewed mode.
- P1-2: `feed_fetch` fixture tests pass for every format and outcome in §8.2; a `304` returns
  `outcome: "not_modified"` and does not raise.
- P1-3: with `invoke_usd_per_day: 0.01`, the second call of the day raises `InvokeError: deck daily budget reached`,
  and `deck_spend()` agrees with `model_calls`.
- P1-4: `feed_fetch` refuses private/loopback targets under the same SSRF policy as `read_url`.

**P2 — template and editions.** Scaffold, script, validator, rendering, fallbacks.
- P2-1: against 5 fixture feeds served locally, the first tick writes edition 1 with a lead, ≥ 2 stories and briefs.
- P2-2: a second tick with no feed change makes **zero** `invoke` calls (no new `model_calls` rows).
- P2-3: adding one item to one fixture triggers exactly one edition (two calls at most, if the validator retries).
- P2-4: validator unit tests. An injected sentence naming a person in none of its refs is dropped. A sentence with
  an unknown ref is dropped. Every link in the rendered Markdown is the `link` of a fetched item.
- P2-5: with the model endpoint failing, the last edition's sections are byte-identical and *Also in your feeds* lists
  the new items. A fixture returning 410 shows *dead* after the rule in §7.
- P2-6: the checkpoint stays under 400 KB with 60 feeds × 50 items.

**P3 — settings panel.** The `openui` section, declared actions, OPML import/export, model picker with cost
projection, per-feed weight/mute, budget controls.
- P3-1: importing a 40-feed OPML adds 40 feeds (duplicates counted, not added); export round-trips the list.
- P3-2: changing feeds, brief or model creates **no** new script revision.
- P3-3: a non-owner viewer sees the panel read-only.

**P4 — polish.** Edition history (previous/next through durable snapshots), a *big story* metric for sustained
triggers, optional article text for open sites (D7), quiet hours.

## 10. Open decisions

| # | Decision | Options | Recommendation |
|---|---|---|---|
| D1 | Where the edition renders | (a) `note` sections: zero renderer work, external links already open; (b) strict-CSP `html` for newspaper typography, which needs the bridge's `open` intent to accept `https` (`deck-html-bridge.ts:419-425`) | **(a) for P2.** Revisit (b) after the owner has used it for a week. |
| D2 | Default model | the subagent default · a named small model · force a choice at creation | **The subagent default**, with the picker and cost projection visible at creation. No new model setting. |
| D3 | Full vs incremental regeneration | full over a window with the previous structure · patch new items into existing clusters | **Full with memory (§5.2).** Incremental only if editions prove costly in practice. |
| D4 | Validator strictness | drop sentence · reject edition on any failure · warn only | **Drop the sentence, reject the edition** only when the lead is empty or > 30 % are dropped; show the withheld count. |
| D5 | Fetching | new `feed_fetch` (read-only, parses) · make `http_request` GET read-only and parse in Monty | **New `feed_fetch`.** Monty has no XML parser, and a read-only GET carve-out in `http_request` would also change every other caller's risk. |
| D6 | Daily cap default and who enforces it | script-only · host-enforced per deck | **Host-enforced**, default $0.50/day and 60 calls; raising it takes an owner press. |
| D7 | Article text | never · opt-in per feed through `read_url` · always | **Off in v1**; P4 opt-in per feed, never for feeds marked paywalled. |
| D8 | Where config lives | checkpoint via declared actions · a human-edited YAML `note` | **Checkpoint via actions**, with export (OPML + JSON) for backup and moving. |
| D9 | "New since you looked" per viewer | per-viewer read marks · per-edition "new since last edition" | **Per edition** in v1; per-viewer read state is a Deck-wide feature, not this one's. |
| D10 | Where the template is offered | `deck_create(template=…)` only · also *New deck ▸ From template* in the Decks popover | **Both.** The popover row sits under *Workspace Pulse (Example)*. |

## 11. What I verified and what I did not

- **Verified by running:** the §2 dry run (`deck_script_check`) on a scratch deck. `invoke` fails with
  `no live session`; `read_url` succeeds and returns flattened text.
- **Verified by reading:** every file:line above at `bd/main` `7cf683831`.
- **Not verified:** `http_request` from a deck in reviewed mode raising an approval card. I read this from
  `Risk::Mutating` plus `SetApprovals { enabled: !trusted }` and did not run it, so as not to put an approval card in
  front of the owner. Nothing was built and no cargo or bun command was run.
