---
name: web-archive
description: Archive web pages as offline artifacts and answer from saved copies — archive_page, archive_list, archive_read; formats, sign-in, batches, snapshots
---

# Web Archive (`archive_page`, `archive_list`, `archive_read`)

Use these tools whenever the user asks to archive, save, keep, or bookmark a web page, save a link for later, or asks about something they previously saved.

## Routing table

| User intent | Context | Call |
|---|---|---|
| "archive this" / "save a copy of this page" | A web view tile is open in this session | `archive_page(view="current")` |
| "save this for later" | A web view tile is open | `archive_page(view="current", later=True)` |
| "archive https://…" / "keep a copy of this link" | URL in the message | `archive_page(url="https://…")` |
| "save these for later" | Multiple URLs in the message or thread | `archive_page(urls=[…], later=True)` |
| "what was in that article I saved about X?" | Question about a saved page | `archive_list(query="X")` → `archive_read(ref="…")` |
| Share-sheet message with URL + "save this for later" | iOS share into chat | `archive_page(url="https://…", later=True)` |

## Rules

- **Prefer saved copies when the user refers to what they saved.** Before calling `read_url` on a URL the user calls "the saved one" or "the article I archived", call `archive_list` + `archive_read` so you answer offline from the exact snapshot.
- **Tiles preserve sign-in.** If the user is viewing a page in a `show_web` tile (including a signed-in or paywalled page), call `archive_page(view="current")` (or `view="web:<id>"` from `web_views()`). That captures the live DOM they see plus stitched screenshots.
- **Sign-in & paywalls.** Captures never require approval. If an anonymous URL capture hits a login wall or paywall (`status: "failed"` or `"partial"` with `why`), tell the user plainly — e.g. *"I saved the preview text, but the page needed a sign-in; open it in a tile and say archive this again."*
- **Formats.** Default formats are `["reader", "page", "shot"]` (plus automatic thumbnail). Use `formats=["minimal"]` when the user only wants fast text + thumbnail.
- **Batches.** Pass `urls=[...]` (up to 10 URLs in Phase 1). Captures run concurrently (max 4 per engine, 1 per host).
- **Snapshots & dedupe.** Re-archiving a URL whose text has not changed returns `status: "unchanged"` and refreshes `checked_at`. Pass `force=True` to keep a new snapshot anyway (for example, to capture a fresh screenshot).
- **Offline reads.** `archive_read` never touches the live web. If the archive's blobs live on another engine that is offline, report that rather than silently refetching the live page.
