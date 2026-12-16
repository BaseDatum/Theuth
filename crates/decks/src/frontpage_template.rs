//! Built-in `front-page` Deck template (design doc 249 P2, D1–D18).
//!
//! Creates a personal front page Deck written from the user's RSS/Atom/JSON feeds:
//! - Five sections per §8.3:
//!   - `s1` Masthead & lead (`note`, 12 cols)
//!   - `s2` Stories (`note`, 8 cols)
//!   - `s3` Briefs & also new (`note`, 4 cols)
//!   - `s4` Sources & spend (`json_render`, 12 cols)
//!   - `s5` Settings (`openui`, 12 cols, bound to `config`)
//! - A review-gated Monty script (`pending_review` until owner approves) with host-enforced
//!   daily caps (`$0.50/day`, `60 calls/day`, D6), conditional GET via `feed_fetch`, bounded
//!   checkpoint seen-state, deterministic D4 grounding validator, `frontpage_record()` writes,
//!   and model-down / budget-cap / dead-feed fallbacks.
//! - Zero owner-specific feeds or interests; ships with an empty feed list and general defaults.

use document::Principal;
use document::deck::{CreateDeck, DeckOp, SectionKind};
use serde_json::json;

use crate::model::{DeckDetail, DeckInvokeLimits, DeclaredAction, ScriptMode};
use crate::owner::DeckSupervisor;

/// Template slug accepted by `deck_create(template="front-page")`.
pub const FRONT_PAGE_TEMPLATE_ID: &str = "front-page";

/// Default host-enforced daily caps for the front-page template (249 §6.2, D6).
#[must_use]
pub fn front_page_default_limits() -> DeckInvokeLimits {
    DeckInvokeLimits {
        invoke_usd_per_day: 0.50,
        invoke_calls_per_day: 60,
    }
}

/// Section `s1`: Masthead & lead (`note`, 12 cols, 249 §8.3).
pub const FRONT_PAGE_LEAD_NOTE: &str = "\
{{page.banner_md|}}

{{page.masthead_md|## My front page\nApprove the script, then open **Settings** to add your RSS feeds.}}

{{page.lead_md|}}";

/// Section `s2`: Stories (`note`, 8 cols, 249 §8.3).
pub const FRONT_PAGE_STORIES_NOTE: &str = "\
{{page.stories_md|_No stories yet. Open **Settings** to add feeds or import OPML, then approve the script to write your first edition._}}";

/// Section `s3`: Briefs & also new (`note`, 4 cols, 249 §8.3).
pub const FRONT_PAGE_BRIEFS_NOTE: &str = "\
{{page.briefs_md|}}

{{raw.also_md|_New items from your feeds will appear here._}}";

/// Section `s4`: Sources & spend (`json_render`, 12 cols, 249 §8.3).
#[must_use]
pub fn front_page_sources_surface_json() -> String {
    serde_json::to_string_pretty(&json!({
        "root": "root",
        "elements": {
            "root": {
                "type": "Stack",
                "props": { "direction": "vertical", "gap": "md" },
                "children": ["summary", "feeds_table", "spend_progress", "spend_kv", "actions"]
            },
            "summary": {
                "type": "Text",
                "props": {
                    "text": "{{sources.summary|0 feeds · waiting for first fetch}}",
                    "variant": "muted"
                }
            },
            "feeds_table": {
                "type": "Table",
                "bind": "sources.table",
                "props": {
                    "columns": ["Feed", "Status", "24 h", "Next fetch"],
                    "rows": []
                }
            },
            "spend_progress": {
                "type": "Progress",
                "bind": "spend.meter",
                "props": {
                    "label": "Today · $0.00 of $0.50",
                    "value": 0,
                    "max": 100
                }
            },
            "spend_kv": {
                "type": "KeyValueList",
                "bind": "spend.details",
                "props": {
                    "items": [
                        { "key": "Today", "value": "$0.00 of $0.50" },
                        { "key": "Editions", "value": "0 of 24" },
                        { "key": "Per edition", "value": "≤ 30 k in · ≤ 2.5 k out · ≤ $0.05" },
                        { "key": "Window", "value": "48 h · 0 items" }
                    ]
                }
            },
            "actions": {
                "type": "Stack",
                "props": { "direction": "horizontal", "gap": "sm" },
                "children": ["btn_write_now"]
            },
            "btn_write_now": {
                "type": "ActionButton",
                "props": {
                    "action": "write_now",
                    "label": "Write now",
                    "args_json": "{}",
                    "tone": "default"
                }
            }
        }
    }))
    .expect("valid front-page sources json-render spec")
}

/// Section `s5`: Settings summary (`openui`, 12 cols, bound to `config`, 249 §3.2 & §8.3).
/// Uses only `deck_data` / `deck_status` so static OpenUI checks pass cleanly even before
/// the script is approved; full interactive controls live in the collapsible Settings panel.
pub const FRONT_PAGE_SETTINGS_OPENUI: &str = "\
live = Query(\"deck_data\", {}, {})
st = Query(\"deck_status\", {}, {})
root = Card([TextContent(\"Configure feeds, OPML import/export, model, editorial brief, cadence, and budgets using Settings in the toolbar above.\")])";

/// All 10 declared actions for the front-page template (249 §3.1, §8.3, D8).
#[must_use]
pub fn front_page_declared_actions() -> Vec<DeclaredAction> {
    vec![
        DeclaredAction {
            name: "add_feed".into(),
            title: "Add feed".into(),
            description: "Fetch and add an RSS, Atom, or JSON Feed URL (or discover a feed from a site URL).".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "minLength": 4, "maxLength": 2048 },
                    "title": { "type": ["string", "null"], "maxLength": 200 },
                    "weight": { "type": "string", "enum": ["less", "normal", "more"] }
                },
                "required": ["url"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "set_feed".into(),
            title: "Update feed".into(),
            description: "Update a feed's display title, selection weight (less/normal/more), or mute state.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "feed_id": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "title": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "weight": { "type": "string", "enum": ["less", "normal", "more"] },
                    "muted": { "type": "boolean" }
                },
                "required": ["feed_id"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "remove_feed".into(),
            title: "Remove feed".into(),
            description: "Remove a feed from this front page.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "feed_id": { "type": "string", "minLength": 1, "maxLength": 64 }
                },
                "required": ["feed_id"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "import_opml".into(),
            title: "Import OPML feeds".into(),
            description: "Bulk-add feeds parsed client-side from an OPML file, skipping duplicates.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "feeds": {
                        "type": "array",
                        "maxItems": 200,
                        "items": {
                            "type": "object",
                            "properties": {
                                "url": { "type": "string", "minLength": 4, "maxLength": 2048 },
                                "title": { "type": ["string", "null"], "maxLength": 200 }
                            },
                            "required": ["url"],
                            "additionalProperties": false
                        }
                    },
                    "filename": { "type": ["string", "null"], "maxLength": 200 }
                },
                "required": ["feeds"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "set_model".into(),
            title: "Set model".into(),
            description: "Select the model used to write editions (null resets to your subagent default).".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "model": { "type": ["string", "null"], "maxLength": 200 }
                },
                "required": ["model"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "set_brief".into(),
            title: "Set editorial brief".into(),
            description: "Set the editorial brief (<= 1 000 chars) that steers story selection and ordering.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "brief": { "type": "string", "maxLength": 1000 }
                },
                "required": ["brief"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "set_limits".into(),
            title: "Set limits".into(),
            description: "Update minimum edition gap, window size, and per-edition/daily budget display caps.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "min_gap_min": { "type": "integer", "minimum": 0, "maximum": 1440 },
                    "usd_per_edition": { "type": "number", "minimum": 0.005, "maximum": 5.0 },
                    "usd_per_day": { "type": "number", "minimum": 0.01, "maximum": 100.0 },
                    "editions_per_day": { "type": "integer", "minimum": 1, "maximum": 96 },
                    "input_tokens": { "type": "integer", "minimum": 1000, "maximum": 120000 },
                    "output_tokens": { "type": "integer", "minimum": 256, "maximum": 8000 },
                    "window_hours": { "type": "integer", "minimum": 1, "maximum": 168 },
                    "max_items": { "type": "integer", "minimum": 10, "maximum": 300 }
                },
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: true,
        },
        DeclaredAction {
            name: "write_now".into(),
            title: "Write now".into(),
            description: "Fetch due feeds and write a new edition immediately (bypasses min gap, respects caps).".into(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: false,
        },
        DeclaredAction {
            name: "retry_feed".into(),
            title: "Retry feed".into(),
            description: "Clear backoff for a feed and fetch it immediately.".into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "feed_id": { "type": "string", "minLength": 1, "maxLength": 64 }
                },
                "required": ["feed_id"],
                "additionalProperties": false
            }),
            mutates_state: true,
            allow_while_paused: false,
        },
        DeclaredAction {
            name: "export_config".into(),
            title: "Export config".into(),
            description: "Privately return the current front-page configuration JSON (no shared emit).".into(),
            schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            mutates_state: false,
            allow_while_paused: true,
        },
    ]
}

const FRONT_PAGE_SCRIPT_BODY: &str = r#####"# Front page deck — Portable Monty Deck Script (design doc 249)
# Uses: feed_fetch (read-only) and invoke (read-only, host-enforced daily caps).
# Configuration lives in the checkpoint and changes only through declared actions.

import asyncio
import datetime
import hashlib
import json
import re
import time

MIN_FETCH_FLOOR_SECS = 900
MAX_WINDOW_ITEMS = 600
MAX_OLD_IDS = 2000
CHECKPOINT_SOFT_BYTES = 400000
RECORD_CHUNK_BYTES = 360000

TRACKING_PARAMS = {
    "fbclid",
    "gclid",
    "ref",
    "mc_cid",
    "mc_eid",
    "igshid",
    "si",
}

COMMON_INITIAL_WORDS = {
    "a", "an", "the", "this", "that", "these", "those", "there", "here",
    "it", "its", "they", "their", "we", "our", "you", "your", "he", "she",
    "his", "her", "in", "on", "at", "by", "for", "from", "with", "about",
    "after", "before", "during", "under", "over", "between", "into", "new",
    "more", "most", "some", "many", "several", "two", "three", "four",
    "five", "six", "seven", "eight", "nine", "ten", "first", "second",
    "third", "last", "next", "latest", "researchers", "engineers", "officials",
    "local", "regional", "global", "national", "city", "state", "study",
    "report", "reports", "update", "updated", "covered", "grid", "browser",
    "export", "retail", "weekend", "annual", "monthly", "weekly", "daily",
    "open", "free", "public", "private", "major", "small", "large", "short",
    "long", "early", "late", "still", "also", "both", "each", "every", "all",
    "no", "not", "only", "one", "while", "when", "where", "how", "why",
    "what", "who", "another", "other", "other", "meanwhile", "however",
    "according", "following", "amid", "despite", "nearly", "almost", "around",
}

GLUE_CAP_WORDS = {
    "a", "an", "the", "in", "on", "at", "of", "for", "to", "and", "or",
    "but", "by", "with", "from", "as", "i",
}

WORD_NUMBERS = {
    "zero": "0", "one": "1", "two": "2", "three": "3", "four": "4",
    "five": "5", "six": "6", "seven": "7", "eight": "8", "nine": "9",
    "ten": "10", "eleven": "11", "twelve": "12", "thirteen": "13",
    "fourteen": "14", "fifteen": "15", "sixteen": "16", "seventeen": "17",
    "eighteen": "18", "nineteen": "19", "twenty": "20", "thirty": "30",
    "forty": "40", "fifty": "50", "hundred": "100", "thousand": "1000",
}

MONTH_NAMES = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun",
    "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
]

EDITION_SCHEMA = {
    "type": "object",
    "required": ["lead", "stories", "briefs", "skipped"],
    "additionalProperties": False,
    "properties": {
        "lead": {
            "type": "object",
            "required": ["cluster", "headline", "dek", "sentences"],
            "additionalProperties": False,
            "properties": {
                "cluster": {"type": "string", "minLength": 1, "maxLength": 40},
                "headline": {"type": "string", "minLength": 1, "maxLength": 120},
                "dek": {"type": "string", "maxLength": 200},
                "sentences": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 4,
                    "items": {
                        "type": "object",
                        "required": ["text", "refs"],
                        "additionalProperties": False,
                        "properties": {
                            "text": {"type": "string", "minLength": 1, "maxLength": 280},
                            "refs": {
                                "type": "array",
                                "minItems": 1,
                                "items": {"type": "string"},
                            },
                        },
                    },
                },
            },
        },
        "stories": {
            "type": "array",
            "maxItems": 8,
            "items": {
                "type": "object",
                "required": ["cluster", "headline", "sentences", "items"],
                "additionalProperties": False,
                "properties": {
                    "cluster": {"type": "string", "minLength": 1, "maxLength": 40},
                    "headline": {"type": "string", "minLength": 1, "maxLength": 120},
                    "sentences": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 3,
                        "items": {
                            "type": "object",
                            "required": ["text", "refs"],
                            "additionalProperties": False,
                            "properties": {
                                "text": {"type": "string", "minLength": 1, "maxLength": 280},
                                "refs": {
                                    "type": "array",
                                    "minItems": 1,
                                    "items": {"type": "string"},
                                },
                            },
                        },
                    },
                    "items": {
                        "type": "array",
                        "items": {"type": "string"},
                    },
                },
            },
        },
        "briefs": {
            "type": "array",
            "maxItems": 12,
            "items": {
                "type": "object",
                "required": ["text", "refs"],
                "additionalProperties": False,
                "properties": {
                    "text": {"type": "string", "minLength": 1, "maxLength": 200},
                    "refs": {
                        "type": "array",
                        "minItems": 1,
                        "items": {"type": "string"},
                    },
                },
            },
        },
        "skipped": {
            "type": "array",
            "items": {"type": "string"},
        },
    },
}

INSTRUCTION = (
    "You are the editor of a personal front page written strictly from the provided RSS feed items.\n"
    "Rules:\n"
    "1. Write ONLY facts explicitly stated in the cited items' title, summary, or source name.\n"
    "2. Every sentence and brief MUST cite at least one ref id from `items` (e.g. `i1`, `i2`). Never invent ref ids or URLs.\n"
    "3. Attribute claims to their source (e.g. 'Orbit Weekly reports ...'). Never merge numbers from two items into one claim.\n"
    "4. Every proper name, acronym, and number in a sentence MUST appear in one of that sentence's cited items.\n"
    "5. Cluster related items covering the same event into one story (1 lead with 1-4 sentences, up to 8 stories with 1-3 sentences each, up to 12 one-line briefs).\n"
    "6. Keep a story's `cluster` id from `previous` while it is the same ongoing story; use `new-1`, `new-2`, ... for new stories.\n"
    "7. Use `brief` (when non-empty) and each item's `weight` (`more` boosts lead priority; `less` prefers briefs unless corroborated) to steer selection.\n"
    "8. For `summary_only` items, write only what the summary says. Put low-value items in `skipped` rather than padding."
)


def _default_state() -> dict:
    return {
        "v": 1,
        "config": {
            "feeds": [],
            "model": None,
            "brief": "",
            "min_gap_min": 60,
            "limits": {
                "input_tokens": 30000,
                "output_tokens": 2500,
                "usd_per_edition": 0.05,
                "usd_per_day": 0.50,
                "editions_per_day": 24,
            },
            "window": {
                "hours": 48,
                "max_items": 150,
            },
            "last_import": None,
        },
        "feeds": {},
        "items": {},
        "old_ids": [],
        "generated_over": "",
        "pending": [],
        "edition": None,
        "spend": {
            "day": "",
            "usd": 0.0,
            "editions": 0,
            "calls": 0,
            "cap_usd": 0.50,
            "cap_calls": 60,
        },
        "model_fail": {
            "count": 0,
            "next_try_at": 0.0,
            "last_reason": "",
        },
        "stats": {
            "skipped_ticks": 0,
            "offline_since": None,
        },
    }


state: dict = _default_state()
_fresh_summaries: dict = {}
_ts_cache: dict = {}


def _now_ts() -> float:
    return float(time.time())


def _ts_to_iso(ts: float) -> str:
    dt = datetime.datetime.fromtimestamp(ts, datetime.timezone.utc)
    return dt.strftime("%Y-%m-%dT%H:%M:%SZ")


def _ts_to_hhmm(ts: float) -> str:
    dt = datetime.datetime.fromtimestamp(ts, datetime.timezone.utc)
    return dt.strftime("%H:%M")


def _ts_to_date_label(ts: float) -> str:
    dt = datetime.datetime.fromtimestamp(ts, datetime.timezone.utc)
    return f"{MONTH_NAMES[dt.month - 1]} {dt.day} {dt.strftime('%H:%M')}"


def _parse_iso_ts(raw: str | None, fallback: float) -> float:
    if not raw or not isinstance(raw, str):
        return fallback
    cached = _ts_cache.get(raw)
    if cached is not None:
        return cached
    s = raw.strip()
    if len(s) >= 19 and s[4] == "-" and s[7] == "-" and s[13] == ":" and s[16] == ":":
        try:
            dt = datetime.datetime(
                int(s[0:4]),
                int(s[5:7]),
                int(s[8:10]),
                int(s[11:13]),
                int(s[14:16]),
                int(s[17:19]),
                tzinfo=datetime.timezone.utc,
            )
            val = float(dt.timestamp())
            if len(_ts_cache) < 2048:
                _ts_cache[raw] = val
            return val
        except Exception:
            return fallback
    return fallback


def _sha256_hex(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _is_http_url(raw: str | None) -> bool:
    if not raw or not isinstance(raw, str):
        return False
    low = raw.strip().lower()
    return low.startswith("http://") or low.startswith("https://")


def _canonicalize_url(raw: str | None) -> str:
    if not _is_http_url(raw):
        return ""
    s = str(raw).strip()
    hash_idx = s.find("#")
    if hash_idx >= 0:
        s = s[:hash_idx]
    scheme_end = s.find("://")
    if scheme_end < 0:
        return ""
    scheme = s[:scheme_end].lower()
    rest = s[scheme_end + 3:]
    slash_idx = rest.find("/")
    q_idx = rest.find("?")
    if slash_idx >= 0 and (q_idx < 0 or slash_idx < q_idx):
        authority = rest[:slash_idx].lower()
        tail = rest[slash_idx:]
    elif q_idx >= 0:
        authority = rest[:q_idx].lower()
        tail = "/" + rest[q_idx:]
    else:
        authority = rest.lower()
        tail = "/"
    if scheme == "http" and authority.endswith(":80"):
        authority = authority[:-3]
    elif scheme == "https" and authority.endswith(":443"):
        authority = authority[:-4]
    if "?" in tail:
        path_part, query_part = tail.split("?", 1)
    else:
        path_part, query_part = tail, ""
    if not path_part:
        path_part = "/"
    if len(path_part) > 1 and path_part.endswith("/"):
        path_part = path_part.rstrip("/")
        if not path_part:
            path_part = "/"
    kept_pairs: list[str] = []
    if query_part:
        for pair in query_part.split("&"):
            if not pair:
                continue
            k = pair.split("=", 1)[0].lower()
            if k.startswith("utm_") or k in TRACKING_PARAMS:
                continue
            kept_pairs.append(pair)
        kept_pairs.sort()
    out = f"{scheme}://{authority}{path_part}"
    if kept_pairs:
        out = out + "?" + "&".join(kept_pairs)
    return out


def _is_loopback_url(url: str) -> bool:
    low = url.strip().lower()
    for prefix in ("http://127.0.0.1", "http://localhost", "http://[::1]", "https://127.0.0.1", "https://localhost"):
        if low.startswith(prefix):
            return True
    return False


def _host_label(url: str) -> str:
    s = url.strip()
    idx = s.find("://")
    if idx >= 0:
        s = s[idx + 3:]
    slash = s.find("/")
    if slash >= 0:
        s = s[:slash]
    if s.lower().startswith("www."):
        s = s[4:]
    return s or url


def _feed_id_for_url(url: str) -> str:
    norm = _canonicalize_url(url) or url.strip().lower()
    return "f-" + _sha256_hex(norm)[:10]


def _item_id_for(feed_url: str, guid: str | None, link: str | None, title: str, published: str | None) -> str:
    g = (guid or "").strip()
    if g:
        h = _sha256_hex(feed_url.strip() + "\n" + g)
        return "it-" + h[:16]
    canon = _canonicalize_url(link)
    if canon:
        h = _sha256_hex(canon)
        return "it-" + h[:16]
    h = _sha256_hex(feed_url.strip() + title.strip() + (published or "").strip())
    return "it-" + h[:16]


def _content_hash(title: str, summary: str) -> str:
    return _sha256_hex(title + "\n" + summary)


def _escape_md(text: str) -> str:
    out = str(text or "")
    out = out.replace("\\", "\\\\")
    for ch in ("[", "]", "(", ")", "*", "_", "<", ">", "`"):
        out = out.replace(ch, "\\" + ch)
    return out


def _escape_md_label(text: str) -> str:
    out = str(text or "").replace("\n", " ").replace("\r", " ").strip()
    out = out.replace("\\", "\\\\").replace("[", "\\[").replace("]", "\\]")
    return out or "Source"


def _normalize_text(s: str) -> str:
    t = str(s or "")
    t = t.replace("\u2019", "'").replace("\u2018", "'")
    t = t.replace("\u201c", '"').replace("\u201d", '"')
    t = t.replace("\u2013", "-").replace("\u2014", "-")
    return t


def _truncate(s: str, max_len: int) -> str:
    if len(s) <= max_len:
        return s
    return s[:max_len].rstrip()


def _hydrate_state(last_state) -> None:
    global state
    base = _default_state()
    if not isinstance(last_state, dict):
        state = base
        return
    if isinstance(last_state.get("config"), dict):
        c = last_state["config"]
        if isinstance(c.get("feeds"), list):
            base["config"]["feeds"] = list(c["feeds"])
        if c.get("model") is None or isinstance(c.get("model"), str):
            base["config"]["model"] = c.get("model")
        if isinstance(c.get("brief"), str):
            base["config"]["brief"] = c["brief"][:1000]
        if isinstance(c.get("min_gap_min"), (int, float)):
            base["config"]["min_gap_min"] = int(c["min_gap_min"])
        if isinstance(c.get("limits"), dict):
            for k in ("input_tokens", "output_tokens", "editions_per_day"):
                if isinstance(c["limits"].get(k), (int, float)):
                    base["config"]["limits"][k] = int(c["limits"][k])
            for k in ("usd_per_edition", "usd_per_day"):
                if isinstance(c["limits"].get(k), (int, float)):
                    base["config"]["limits"][k] = float(c["limits"][k])
        if isinstance(c.get("window"), dict):
            for k in ("hours", "max_items"):
                if isinstance(c["window"].get(k), (int, float)):
                    base["config"]["window"][k] = int(c["window"][k])
        if isinstance(c.get("last_import"), dict):
            base["config"]["last_import"] = dict(c["last_import"])
    for k in ("feeds", "items"):
        if isinstance(last_state.get(k), dict):
            base[k] = dict(last_state[k])
    for k in ("old_ids", "pending"):
        if isinstance(last_state.get(k), list):
            base[k] = list(last_state[k])
    if isinstance(last_state.get("generated_over"), str):
        base["generated_over"] = last_state["generated_over"]
    if isinstance(last_state.get("edition"), dict):
        base["edition"] = dict(last_state["edition"])
    if isinstance(last_state.get("spend"), dict):
        for k in ("day", "usd", "editions", "calls", "cap_usd", "cap_calls"):
            if k in last_state["spend"]:
                base["spend"][k] = last_state["spend"][k]
    if isinstance(last_state.get("model_fail"), dict):
        for k in ("count", "next_try_at", "last_reason"):
            if k in last_state["model_fail"]:
                base["model_fail"][k] = last_state["model_fail"][k]
    if isinstance(last_state.get("stats"), dict):
        for k in ("skipped_ticks", "offline_since"):
            if k in last_state["stats"]:
                base["stats"][k] = last_state["stats"][k]
    state = base


def _ensure_feed_runtime(fcfg: dict) -> dict:
    fid = fcfg["id"]
    frt = state["feeds"].get(fid)
    if not isinstance(frt, dict):
        frt = {
            "id": fid,
            "url": fcfg["url"],
            "title": fcfg.get("title") or _host_label(fcfg["url"]),
            "etag": None,
            "last_modified": None,
            "last_fetch": 0.0,
            "last_ok": 0.0,
            "fail_count": 0,
            "first_404_at": None,
            "next_try_at": 0.0,
            "outcome": "pending",
            "dead_since": None,
            "moved_to": None,
            "moved_at": 0.0,
            "ttl_min": 0,
            "summary_only": False,
            "items_24h": 0,
        }
        state["feeds"][fid] = frt
    else:
        frt["url"] = fcfg["url"]
        if fcfg.get("title"):
            frt["title"] = fcfg["title"]
    return frt


def _is_feed_due(fcfg: dict, frt: dict, now: float, ignore_floor: bool = False) -> bool:
    last_fetch = float(frt.get("last_fetch") or 0.0)
    next_try = float(frt.get("next_try_at") or 0.0)
    if next_try > now:
        return False
    if last_fetch <= 0.0:
        return True
    if ignore_floor or _is_loopback_url(str(fcfg.get("url") or "")):
        ttl_secs = float(frt.get("ttl_min") or 0) * 60.0
        return now >= last_fetch + ttl_secs
    ttl_secs = float(frt.get("ttl_min") or 0) * 60.0
    gap = max(float(MIN_FETCH_FLOOR_SECS), ttl_secs)
    return now >= last_fetch + gap


def _refresh_spend() -> dict:
    sp = deck_spend()
    day = str(sp.get("day") or "")
    prev_day = str(state["spend"].get("day") or "")
    editions_today = int(state["spend"].get("editions") or 0) if day == prev_day else 0
    state["spend"] = {
        "day": day,
        "usd": float(sp.get("usd") or 0.0),
        "calls": int(sp.get("calls") or 0),
        "editions": editions_today,
        "cap_usd": float(sp.get("cap_usd") or state["config"]["limits"]["usd_per_day"]),
        "cap_calls": int(sp.get("cap_calls") or 60),
    }
    return state["spend"]


def _recompute_feed_counts(now: float) -> None:
    cutoff_24h = now - 86400.0
    counts: dict = {}
    for item in state["items"].values():
        ts = _parse_iso_ts(item.get("published") or item.get("first_seen"), now)
        if ts >= cutoff_24h:
            for fid in item.get("feed") or []:
                counts[fid] = int(counts.get(fid, 0)) + 1
    for fcfg in state["config"]["feeds"]:
        frt = _ensure_feed_runtime(fcfg)
        frt["items_24h"] = int(counts.get(fcfg["id"], 0))
        moved_at = float(frt.get("moved_at") or 0.0)
        if moved_at > 0.0 and (now - moved_at) > 7 * 86400.0:
            frt["moved_to"] = None
            frt["moved_at"] = 0.0


def _prune_window(now: float) -> None:
    hours = int(state["config"]["window"].get("hours") or 48)
    cutoff = now - float(hours) * 3600.0
    old_set = set(state["old_ids"])
    keep_items: list[tuple[float, str]] = []
    pruned: list[str] = []
    for iid, item in list(state["items"].items()):
        ts = _parse_iso_ts(item.get("published") or item.get("first_seen"), now)
        if ts < cutoff:
            pruned.append(iid)
        else:
            keep_items.append((ts, iid))
    if len(keep_items) > MAX_WINDOW_ITEMS:
        keep_items.sort(key=lambda pair: pair[0], reverse=True)
        for _, iid in keep_items[MAX_WINDOW_ITEMS:]:
            pruned.append(iid)
    for iid in pruned:
        state["items"].pop(iid, None)
        _fresh_summaries.pop(iid, None)
        suffix = iid[3:] if iid.startswith("it-") else iid
        if suffix not in old_set:
            state["old_ids"].append(suffix)
            old_set.add(suffix)
    if len(state["old_ids"]) > MAX_OLD_IDS:
        state["old_ids"] = state["old_ids"][-MAX_OLD_IDS:]
    state["pending"] = [iid for iid in state["pending"] if iid in state["items"]]


def _enforce_checkpoint_budget(now: float) -> None:
    size = len(json.dumps(state).encode("utf-8"))
    if size <= CHECKPOINT_SOFT_BYTES:
        return
    # Prune oldest items in one shot using average bytes/item, then verify once.
    n_items = len(state["items"])
    if n_items > 0:
        target = CHECKPOINT_SOFT_BYTES - 24000
        avg = max(400, size // max(1, n_items))
        drop_n = min(n_items, max(25, ((size - target) // avg) + 20))
        ordered = sorted(
            state["items"].items(),
            key=lambda kv: _parse_iso_ts(kv[1].get("published") or kv[1].get("first_seen"), now),
        )
        old_set = set(state["old_ids"])
        for iid, _ in ordered[:drop_n]:
            state["items"].pop(iid, None)
            suffix = iid[3:] if iid.startswith("it-") else iid
            if suffix not in old_set:
                state["old_ids"].append(suffix)
                old_set.add(suffix)
        if len(state["old_ids"]) > MAX_OLD_IDS:
            state["old_ids"] = state["old_ids"][-MAX_OLD_IDS:]
        state["pending"] = [iid for iid in state["pending"] if iid in state["items"]]
        size = len(json.dumps(state).encode("utf-8"))
    if size > CHECKPOINT_SOFT_BYTES:
        # Fallback trim if items were unusually large.
        keep_ids = list(state["items"].keys())[:250]
        state["items"] = {k: state["items"][k] for k in keep_ids}
        state["pending"] = [iid for iid in state["pending"] if iid in state["items"]]
        state["old_ids"] = state["old_ids"][-500:]
        size = len(json.dumps(state).encode("utf-8"))
    deck_metric("front_page.state_kb", round(size / 1024.0, 1))


def _feed_cfg_by_id() -> dict:
    return {f["id"]: f for f in state["config"]["feeds"]}


def _non_muted_feed_ids() -> set:
    return {f["id"] for f in state["config"]["feeds"] if not f.get("muted")}


def _item_is_visible(item: dict, non_muted: set) -> bool:
    for fid in item.get("feed") or []:
        if fid in non_muted:
            return True
    return False


def _window_fingerprint() -> str:
    non_muted = _non_muted_feed_ids()
    parts: list[str] = []
    for iid, item in state["items"].items():
        if _item_is_visible(item, non_muted):
            parts.append(f"{iid}:{item.get('hash', '')}")
    parts.sort()
    return _sha256_hex("\n".join(parts))


def _est_record_item_bytes(it: dict) -> int:
    return (
        len(str(it.get("title") or ""))
        + len(str(it.get("summary") or ""))
        + len(str(it.get("link") or "")) * 2
        + 360
    )


def _record_items_chunked(record_items: list[dict], edition: dict | None = None) -> None:
    if not record_items and edition is None:
        return
    if edition is not None:
        trimmed: list[dict] = []
        used = len(json.dumps(edition).encode("utf-8"))
        for it in record_items:
            sz = _est_record_item_bytes(it)
            if used + sz <= RECORD_CHUNK_BYTES:
                trimmed.append(it)
                used += sz
            else:
                it_copy = dict(it)
                it_copy["summary"] = _truncate(str(it_copy.get("summary") or ""), 280)
                trimmed.append(it_copy)
        frontpage_record(items=trimmed, edition=edition)
        return

    chunk: list[dict] = []
    chunk_bytes = 0
    for it in record_items:
        sz = _est_record_item_bytes(it)
        if chunk and (chunk_bytes + sz > RECORD_CHUNK_BYTES or len(chunk) >= 150):
            frontpage_record(items=chunk, edition=None)
            chunk = []
            chunk_bytes = 0
        chunk.append(it)
        chunk_bytes += sz
    if chunk:
        frontpage_record(items=chunk, edition=None)


def _to_record_item(item: dict) -> dict:
    iid = item["id"]
    full_summary = _fresh_summaries.get(iid)
    if full_summary is None:
        full_summary = str(item.get("summary_280") or "")
    return {
        "id": iid,
        "feeds": list(item.get("feeds") or []),
        "aliases": list(item.get("aliases") or []),
        "sources": list(item.get("sources") or []),
        "title": str(item.get("title") or ""),
        "link": str(item.get("link") or ""),
        "summary": _truncate(str(full_summary), 1500),
        "summary_only": bool(item.get("summary_only")),
        "published": item.get("published"),
        "updated": item.get("updated"),
        "first_seen": item.get("first_seen"),
    }


def _build_item_indexes() -> tuple[dict, dict, set, set]:
    canon_index: dict = {}
    alias_index: dict = {}
    for eid, eitem in state["items"].items():
        cu = eitem.get("canon_url")
        if cu:
            canon_index[cu] = eid
        alias_index[eid] = eid
        for al in eitem.get("aliases") or []:
            alias_index[al] = eid
    return (canon_index, alias_index, set(state["old_ids"]), set(state["pending"]))


def _ingest_feed_result(
    fcfg: dict,
    frt: dict,
    res: dict,
    now: float,
    indexes: tuple[dict, dict, set, set] | None = None,
) -> list[str]:
    now_iso = _ts_to_iso(now)
    frt["last_fetch"] = now
    outcome = str(res.get("outcome") or "server_error")
    frt["outcome"] = outcome

    if res.get("etag"):
        frt["etag"] = res["etag"]
    if res.get("last_modified"):
        frt["last_modified"] = res["last_modified"]
    if res.get("ttl_min"):
        frt["ttl_min"] = int(res["ttl_min"])

    perm = res.get("permanent_redirect")
    if perm and _is_http_url(perm) and perm != fcfg["url"]:
        fcfg["url"] = perm
        frt["url"] = perm
        frt["moved_to"] = perm
        frt["moved_at"] = now

    if outcome == "not_modified":
        frt["fail_count"] = 0
        frt["first_404_at"] = None
        frt["dead_since"] = None
        frt["next_try_at"] = 0.0
        frt["last_ok"] = now
        return []

    if outcome == "rate_limited":
        retry_after = int(res.get("retry_after_secs") or 0)
        delay = max(retry_after, MIN_FETCH_FLOOR_SECS)
        frt["next_try_at"] = now + float(delay)
        return []

    if outcome == "gone":
        frt["fail_count"] = int(frt.get("fail_count") or 0) + 1
        if not frt.get("dead_since"):
            frt["dead_since"] = now_iso
        frt["next_try_at"] = now + 86400.0
        return []

    if outcome in ("not_found", "forbidden"):
        fails = int(frt.get("fail_count") or 0) + 1
        frt["fail_count"] = fails
        first_404 = frt.get("first_404_at")
        if not isinstance(first_404, (int, float)):
            first_404 = now
            frt["first_404_at"] = now
        if fails >= 3 and (now - float(first_404)) >= 72.0 * 3600.0:
            if not frt.get("dead_since"):
                frt["dead_since"] = now_iso
            frt["next_try_at"] = now + 86400.0
        else:
            delay = min((2 ** fails) * MIN_FETCH_FLOOR_SECS, 86400)
            frt["next_try_at"] = now + float(delay)
        return []

    if outcome != "ok":
        fails = int(frt.get("fail_count") or 0) + 1
        frt["fail_count"] = fails
        delay = min((2 ** fails) * MIN_FETCH_FLOOR_SECS, 86400)
        frt["next_try_at"] = now + float(delay)
        return []

    # outcome == "ok"
    frt["fail_count"] = 0
    frt["first_404_at"] = None
    frt["dead_since"] = None
    frt["next_try_at"] = 0.0
    frt["last_ok"] = now

    feed_meta = res.get("feed") or {}
    if isinstance(feed_meta, dict) and feed_meta.get("title"):
        if not fcfg.get("title") or fcfg["title"] == _host_label(fcfg["url"]):
            fcfg["title"] = str(feed_meta["title"])[:200]
            frt["title"] = fcfg["title"]

    feed_name = str(fcfg.get("title") or frt.get("title") or _host_label(fcfg["url"]))
    feed_url = str(fcfg["url"])
    fid = fcfg["id"]
    raw_items = res.get("items") or []
    if raw_items:
        summary_only_count = len([x for x in raw_items if isinstance(x, dict) and x.get("summary_only")])
        frt["summary_only"] = summary_only_count == len(raw_items)

    if indexes is None:
        canon_index, alias_index, old_set, pending_set = _build_item_indexes()
    else:
        canon_index, alias_index, old_set, pending_set = indexes
    changed_ids: list[str] = []

    for raw in raw_items:
        if not isinstance(raw, dict):
            continue
        link = raw.get("link")
        if not _is_http_url(link):
            continue
        link_str = str(link).strip()
        title = str(raw.get("title") or "").strip()
        if not title:
            continue
        summary = _truncate(str(raw.get("summary") or "").strip(), 1500)
        guid = raw.get("guid")
        published = raw.get("published")
        updated = raw.get("updated")
        summary_only = bool(raw.get("summary_only"))

        incoming_id = _item_id_for(feed_url, guid, link_str, title, published)
        suffix = incoming_id[3:]
        canon = _canonicalize_url(link_str)
        chash = _content_hash(title, summary)
        src_entry = {
            "feed": feed_name,
            "link": link_str,
            "guid": str(guid) if guid else None,
            "published": published,
            "updated": updated,
        }
        feed_ref = {"id": fid, "name": feed_name, "url": feed_url}

        existing_id = alias_index.get(incoming_id)
        if existing_id is None and canon:
            existing_id = canon_index.get(canon)

        if existing_id is None:
            if suffix in old_set:
                continue
            item_rec = {
                "id": incoming_id,
                "feed": [fid],
                "feeds": [feed_ref],
                "aliases": [],
                "sources": [src_entry],
                "title": title[:300],
                "link": link_str,
                "canon_url": canon,
                "summary_280": _truncate(summary, 280),
                "summary_only": summary_only,
                "published": published,
                "updated": updated,
                "first_seen": now_iso,
                "hash": chash,
            }
            state["items"][incoming_id] = item_rec
            _fresh_summaries[incoming_id] = summary
            alias_index[incoming_id] = incoming_id
            if canon:
                canon_index[canon] = incoming_id
            if incoming_id not in pending_set:
                state["pending"].append(incoming_id)
                pending_set.add(incoming_id)
            changed_ids.append(incoming_id)
            continue

        # Merge into existing item.
        ex = state["items"][existing_id]
        merged_changed = False
        if incoming_id != existing_id and incoming_id not in (ex.get("aliases") or []):
            ex["aliases"].append(incoming_id)
            alias_index[incoming_id] = existing_id
            merged_changed = True
        if fid not in (ex.get("feed") or []):
            ex["feed"].append(fid)
            ex["feeds"].append(feed_ref)
            ex["sources"].append(src_entry)
            merged_changed = True
        if ex.get("hash") != chash and (fid == (ex.get("feed") or [""])[0] or len(summary) > len(str(ex.get("summary_280") or ""))):
            ex["title"] = title[:300]
            ex["summary_280"] = _truncate(summary, 280)
            ex["hash"] = chash
            ex["summary_only"] = summary_only
            if updated:
                ex["updated"] = updated
            _fresh_summaries[existing_id] = summary
            merged_changed = True
        else:
            if existing_id not in _fresh_summaries and summary:
                _fresh_summaries[existing_id] = summary
        if merged_changed:
            if existing_id not in pending_set:
                state["pending"].append(existing_id)
                pending_set.add(existing_id)
            changed_ids.append(existing_id)

    return changed_ids


async def _fetch_one(fcfg: dict, frt: dict) -> tuple[dict, dict, dict]:
    try:
        res = await feed_fetch(
            url=str(fcfg["url"]),
            etag=frt.get("etag"),
            last_modified=frt.get("last_modified"),
            max_items=60,
            discover=False,
        )
        if not isinstance(res, dict):
            res = {"outcome": "server_error"}
    except Exception:
        res = {"outcome": "server_error"}
    return (fcfg, frt, res)


async def _fetch_feeds(now: float, ignore_floor: bool = False) -> tuple[list[str], bool]:
    coros = []
    for fcfg in state["config"]["feeds"]:
        frt = _ensure_feed_runtime(fcfg)
        if _is_feed_due(fcfg, frt, now, ignore_floor=ignore_floor):
            coros.append(_fetch_one(fcfg, frt))
    if not coros:
        return ([], False)

    results = await asyncio.gather(*coros)
    indexes = _build_item_indexes()
    changed_ids: list[str] = []
    network_errs = 0
    for fcfg, frt, res in results:
        outcome = str(res.get("outcome") or "server_error")
        if outcome in ("timeout", "server_error", "blocked"):
            network_errs += 1
        changed_ids.extend(_ingest_feed_result(fcfg, frt, res, now, indexes=indexes))

    all_offline = len(results) > 0 and network_errs == len(results)
    if all_offline:
        if not state["stats"].get("offline_since"):
            state["stats"]["offline_since"] = _ts_to_iso(now)
    else:
        state["stats"]["offline_since"] = None

    _prune_window(now)
    _recompute_feed_counts(now)
    # Dedupe changed_ids preserving order.
    seen: set = set()
    uniq_changed: list[str] = []
    for iid in changed_ids:
        if iid in state["items"] and iid not in seen:
            seen.add(iid)
            uniq_changed.append(iid)
    if uniq_changed:
        rec_items = [_to_record_item(state["items"][iid]) for iid in uniq_changed]
        _record_items_chunked(rec_items, edition=None)
    return (uniq_changed, all_offline)


def _select_model_items(now: float) -> tuple[list[dict], dict, dict]:
    non_muted = _non_muted_feed_ids()
    fby = _feed_cfg_by_id()
    pending_set = set(state["pending"])
    weight_mult = {"less": 0.5, "normal": 1.0, "more": 2.0}
    scored: list[tuple[float, str, dict, str]] = []
    for iid, item in state["items"].items():
        if not _item_is_visible(item, non_muted):
            continue
        pub_ts = _parse_iso_ts(item.get("published") or item.get("first_seen"), now)
        age_hours = max(0.0, (now - pub_ts) / 3600.0)
        recency = 0.5 ** (age_hours / 12.0)
        best_w = "normal"
        best_w_val = 0.0
        vis_feeds: list[str] = []
        for fid in item.get("feed") or []:
            if fid in non_muted:
                vis_feeds.append(fid)
                w = str((fby.get(fid) or {}).get("weight") or "normal")
                wv = weight_mult.get(w, 1.0)
                if wv > best_w_val:
                    best_w_val = wv
                    best_w = w
        if best_w_val <= 0.0:
            best_w_val = 1.0
        sources_boost = 1.0 + 0.5 * float(max(0, len(vis_feeds) - 1))
        pending_boost = 1.5 if iid in pending_set else 1.0
        score = recency * best_w_val * sources_boost * pending_boost
        scored.append((score, iid, item, best_w))

    scored.sort(key=lambda tup: tup[0], reverse=True)
    max_items = int(state["config"]["window"].get("max_items") or 150)
    input_cap = int(state["config"]["limits"].get("input_tokens") or 30000)

    model_items: list[dict] = []
    ref_to_iid: dict = {}
    iid_to_ref: dict = {}
    est_tokens = 1200

    for _, iid, item, best_w in scored[:max_items]:
        feeds_list = item.get("feeds") or []
        primary_source = str(feeds_list[0]["name"]) if feeds_list else "Feed"
        also_sources = [str(f["name"]) for f in feeds_list[1:] if f.get("name")]
        full_summary = _fresh_summaries.get(iid)
        if full_summary is None:
            full_summary = str(item.get("summary_280") or "")
        ref = f"i{len(model_items) + 1}"
        entry = {
            "ref": ref,
            "source": primary_source,
            "title": str(item.get("title") or ""),
            "summary": _truncate(str(full_summary), 1500),
            "published": item.get("published") or item.get("first_seen") or "",
            "also": also_sources,
            "weight": best_w,
            "summary_only": bool(item.get("summary_only")),
        }
        entry_chars = len(json.dumps(entry))
        entry_tokens = int((entry_chars / 4.0) * 1.1)
        if model_items and est_tokens + entry_tokens > input_cap:
            break
        est_tokens += entry_tokens
        model_items.append(entry)
        ref_to_iid[ref] = iid
        iid_to_ref[iid] = ref

    return (model_items, ref_to_iid, iid_to_ref)


def _previous_structure(iid_to_ref: dict) -> dict | None:
    ed = state.get("edition")
    if not isinstance(ed, dict):
        return None
    out: dict = {}
    lead = ed.get("lead")
    if isinstance(lead, dict):
        lead_refs = [iid_to_ref[iid] for iid in (lead.get("items") or []) if iid in iid_to_ref]
        out["lead"] = {
            "cluster": lead.get("cluster") or "",
            "headline": lead.get("headline") or "",
            "items": lead_refs,
        }
    prev_stories: list[dict] = []
    for st in ed.get("stories") or []:
        if isinstance(st, dict):
            st_refs = [iid_to_ref[iid] for iid in (st.get("items") or []) if iid in iid_to_ref]
            prev_stories.append({
                "cluster": st.get("cluster") or "",
                "headline": st.get("headline") or "",
                "items": st_refs,
            })
    out["stories"] = prev_stories
    return out


# ---------------------------------------------------------------------------
# D4 Deterministic Validator (§5.4)
# ---------------------------------------------------------------------------

def _build_corpus(cited_refs: list[str], model_item_by_ref: dict) -> tuple[str, set, set]:
    parts: list[str] = []
    for r in cited_refs:
        it = model_item_by_ref.get(r)
        if not isinstance(it, dict):
            continue
        parts.append(str(it.get("title") or ""))
        parts.append(str(it.get("summary") or ""))
        parts.append(str(it.get("source") or ""))
        parts.append(str(it.get("published") or ""))
        for al in it.get("also") or []:
            parts.append(str(al))
    raw = _normalize_text(" ".join(parts))
    low = raw.lower()
    words: set = set()
    for tok in re.findall(r"@?[a-z0-9][a-z0-9_.-]*", low):
        t = tok.rstrip(".,:;!?")
        if t.endswith("'s"):
            t = t[:-2]
        if t:
            words.add(t)
        for sub in re.split(r"[-_./]", t):
            if sub:
                words.add(sub)
    nums: set = set()
    for m in re.findall(r"[$€£¥]?\d[\d,]*(?:\.\d+)?%?", raw):
        norm = m.replace("$", "").replace("€", "").replace("£", "").replace("¥", "").replace(",", "").replace("%", "")
        if norm:
            nums.add(norm)
    for w, digit in WORD_NUMBERS.items():
        if w in words:
            nums.add(digit)
    return (low, words, nums)


def _has_digit(s: str) -> bool:
    for ch in s:
        if "0" <= ch <= "9":
            return True
    return False


def _has_alpha(s: str) -> bool:
    for ch in s:
        if ch.isalpha():
            return True
    return False


def _extract_name_tokens(text: str, check_initial: bool = False) -> list[str]:
    norm = _normalize_text(text)
    sentences = re.split(r"[.!?]+\s+", norm.strip())
    tokens: list[str] = []
    for sent in sentences:
        words = re.findall(r"@?[A-Za-z0-9][A-Za-z0-9_.'-]*", sent)
        for idx, m_raw in enumerate(words):
            raw = m_raw.rstrip(".,:;!?")
            if raw.endswith("'s"):
                raw = raw[:-2]
            if not raw or len(raw) < 2:
                continue
            at_start = idx == 0
            if raw.startswith("@"):
                tokens.append(raw)
                continue
            has_d = _has_digit(raw)
            has_a = _has_alpha(raw)
            if has_d and has_a:
                tokens.append(raw)
                continue
            if raw.isupper() and has_a and len(raw) >= 2:
                tokens.append(raw)
                continue
            if raw[0].isupper() and has_a:
                low = raw.lower()
                if at_start:
                    if check_initial and low not in COMMON_INITIAL_WORDS:
                        tokens.append(raw)
                else:
                    if low not in GLUE_CAP_WORDS:
                        tokens.append(raw)
    return tokens


def _token_grounded(tok: str, corpus_low: str, corpus_words: set) -> bool:
    low = tok.lower()
    if low in corpus_words:
        return True
    if len(low) >= 3 and low in corpus_low:
        return True
    if "-" in low:
        parts = [p for p in low.split("-") if len(p) >= 2]
        if parts and all([(p in corpus_words or (len(p) >= 3 and p in corpus_low)) for p in parts]):
            return True
    return False


def _validate_text(
    text: str,
    refs: list[str],
    model_item_by_ref: dict,
    label: str,
    check_initial: bool = False,
) -> str | None:
    if not refs:
        return f"{label} has no refs"
    unknown = [r for r in refs if r not in model_item_by_ref]
    if unknown:
        return f"{label} cites unknown ref(s) {unknown}"
    corpus_low, corpus_words, corpus_nums = _build_corpus(refs, model_item_by_ref)
    for tok in _extract_name_tokens(text, check_initial=check_initial):
        if not _token_grounded(tok, corpus_low, corpus_words):
            return f"{label} named '{tok}', which is in none of {refs}"
    norm = _normalize_text(text)
    for raw_num in re.findall(r"[$€£¥]?\d[\d,]*(?:\.\d+)?%?", norm):
        cleaned = raw_num.replace("$", "").replace("€", "").replace("£", "").replace("¥", "").replace(",", "").replace("%", "")
        if cleaned and cleaned not in corpus_nums:
            return f"{label} used number '{raw_num}', which is in none of {refs}"
    return None


def _validate_edition(raw_page: dict, model_item_by_ref: dict, ref_to_iid: dict) -> tuple[bool, dict | None, list[str], int]:
    findings: list[str] = []
    total_sents = 0
    dropped_sents = 0

    raw_lead = raw_page.get("lead")
    if not isinstance(raw_lead, dict):
        return (False, None, ["missing lead object"], 0)

    kept_lead_sents: list[dict] = []
    lead_refs_union: list[str] = []
    for idx, sent in enumerate(raw_lead.get("sentences") or []):
        total_sents += 1
        if not isinstance(sent, dict):
            dropped_sents += 1
            findings.append(f"lead sentence {idx + 1} is malformed")
            continue
        txt = str(sent.get("text") or "").strip()
        refs = [str(r) for r in (sent.get("refs") or []) if isinstance(r, str)]
        err = _validate_text(txt, refs, model_item_by_ref, f"lead sentence {idx + 1}", check_initial=False)
        if err is not None:
            dropped_sents += 1
            findings.append(err)
        else:
            item_ids = []
            for r in refs:
                iid = ref_to_iid[r]
                if iid not in item_ids:
                    item_ids.append(iid)
                if r not in lead_refs_union:
                    lead_refs_union.append(r)
            kept_lead_sents.append({"text": txt, "refs": refs, "item_ids": item_ids})

    lead_headline = str(raw_lead.get("headline") or "").strip()
    lead_dek = str(raw_lead.get("dek") or "").strip()
    lead_headline_failed = False
    if lead_refs_union:
        hl_err = _validate_text(lead_headline, lead_refs_union, model_item_by_ref, "lead headline", check_initial=True)
        if hl_err is not None:
            lead_headline_failed = True
            findings.append(hl_err)
        if lead_dek:
            dek_err = _validate_text(lead_dek, lead_refs_union, model_item_by_ref, "lead dek", check_initial=False)
            if dek_err is not None:
                lead_dek = ""
                findings.append(dek_err)

    kept_stories: list[dict] = []
    for s_idx, st in enumerate(raw_page.get("stories") or []):
        if not isinstance(st, dict):
            continue
        st_kept_sents: list[dict] = []
        st_refs_union: list[str] = []
        for idx, sent in enumerate(st.get("sentences") or []):
            total_sents += 1
            if not isinstance(sent, dict):
                dropped_sents += 1
                findings.append(f"story {s_idx + 1} sentence {idx + 1} is malformed")
                continue
            txt = str(sent.get("text") or "").strip()
            refs = [str(r) for r in (sent.get("refs") or []) if isinstance(r, str)]
            err = _validate_text(
                txt,
                refs,
                model_item_by_ref,
                f"story {s_idx + 1} sentence {idx + 1}",
                check_initial=False,
            )
            if err is not None:
                dropped_sents += 1
                findings.append(err)
            else:
                item_ids = []
                for r in refs:
                    iid = ref_to_iid[r]
                    if iid not in item_ids:
                        item_ids.append(iid)
                    if r not in st_refs_union:
                        st_refs_union.append(r)
                st_kept_sents.append({"text": txt, "refs": refs, "item_ids": item_ids})
        if not st_kept_sents:
            continue
        for extra_r in st.get("items") or []:
            if isinstance(extra_r, str) and extra_r in model_item_by_ref and extra_r not in st_refs_union:
                st_refs_union.append(extra_r)
        st_hl = str(st.get("headline") or "").strip()
        if _validate_text(st_hl, st_refs_union, model_item_by_ref, f"story {s_idx + 1} headline", check_initial=True) is not None:
            st_hl = str(model_item_by_ref[st_refs_union[0]].get("title") or "Story")
        st_iids: list[str] = []
        for r in st_refs_union:
            iid = ref_to_iid[r]
            if iid not in st_iids:
                st_iids.append(iid)
        kept_stories.append({
            "cluster": str(st.get("cluster") or ""),
            "headline": st_hl,
            "sentences": st_kept_sents,
            "item_ids": st_iids,
        })

    kept_briefs: list[dict] = []
    for b_idx, br in enumerate(raw_page.get("briefs") or []):
        total_sents += 1
        if not isinstance(br, dict):
            dropped_sents += 1
            findings.append(f"brief {b_idx + 1} is malformed")
            continue
        txt = str(br.get("text") or "").strip()
        refs = [str(r) for r in (br.get("refs") or []) if isinstance(r, str)]
        err = _validate_text(txt, refs, model_item_by_ref, f"brief {b_idx + 1}", check_initial=False)
        if err is not None:
            dropped_sents += 1
            findings.append(err)
        else:
            item_ids = []
            for r in refs:
                iid = ref_to_iid[r]
                if iid not in item_ids:
                    item_ids.append(iid)
            kept_briefs.append({"text": txt, "refs": refs, "item_ids": item_ids})

    if dropped_sents > 0:
        deck_metric("front_page.dropped", dropped_sents)

    rejected = (
        len(kept_lead_sents) == 0
        or lead_headline_failed
        or total_sents == 0
        or (dropped_sents * 100) > (total_sents * 30)
    )
    if rejected:
        return (False, None, findings, dropped_sents)

    lead_iids: list[str] = []
    for r in lead_refs_union:
        iid = ref_to_iid[r]
        if iid not in lead_iids:
            lead_iids.append(iid)

    cleaned = {
        "lead": {
            "cluster": str(raw_lead.get("cluster") or ""),
            "headline": lead_headline,
            "dek": lead_dek,
            "sentences": kept_lead_sents,
            "item_ids": lead_iids,
        },
        "stories": kept_stories,
        "briefs": kept_briefs,
        "withheld": dropped_sents,
    }
    return (True, cleaned, findings, dropped_sents)


# ---------------------------------------------------------------------------
# Rendering & section payload builders (§5.5, §7.2, §8.3, §9.5)
# ---------------------------------------------------------------------------

def _source_chip_md(item_id: str) -> str:
    item = state["items"].get(item_id)
    if not isinstance(item, dict):
        return ""
    link = str(item.get("link") or "")
    if not _is_http_url(link):
        return ""
    feeds_list = item.get("feeds") or []
    name = _escape_md_label(feeds_list[0]["name"] if feeds_list else "Source")
    deep = f"theuth://decks/{DECK_ID}/items/{item_id}"
    return f'[{name}]({link} "{deep}")'


def _render_sentences_md(sentences: list[dict]) -> str:
    paras: list[str] = []
    for sent in sentences:
        chips: list[str] = []
        for iid in sent.get("item_ids") or []:
            c = _source_chip_md(iid)
            if c:
                chips.append(c)
        suffix = (" " + " ".join(chips)) if chips else ""
        paras.append(_escape_md(str(sent.get("text") or "")) + suffix)
    return "\n\n".join(paras)


def _unique_feed_names(item_ids: list[str]) -> list[str]:
    names: list[str] = []
    for iid in item_ids:
        item = state["items"].get(iid)
        if not isinstance(item, dict):
            continue
        for f in item.get("feeds") or []:
            n = str(f.get("name") or "")
            if n and n not in names:
                names.append(n)
    return names


def _build_raw_payload(now: float) -> dict:
    non_muted = _non_muted_feed_ids()
    cited_set = set((state.get("edition") or {}).get("cited_items") or [])
    pending_set = set(state["pending"])
    by_feed: dict = {}
    new_uncited = 0
    for iid, item in state["items"].items():
        if not _item_is_visible(item, non_muted):
            continue
        if iid in cited_set and iid not in pending_set:
            continue
        feeds_list = item.get("feeds") or []
        fname = str(feeds_list[0]["name"]) if feeds_list else "Feed"
        pub_ts = _parse_iso_ts(item.get("published") or item.get("first_seen"), now)
        is_new = iid in pending_set
        if is_new:
            new_uncited += 1
        by_feed.setdefault(fname, []).append((1 if is_new else 0, pub_ts, iid, item))

    if not by_feed:
        return {"also_md": "_All recent items from your feeds are covered above._", "new_count": 0}

    lines: list[str] = [f"#### Also in your feeds ({new_uncited} new)" if new_uncited > 0 else "#### Also in your feeds"]
    for fname in sorted(by_feed.keys()):
        entries = by_feed[fname]
        entries.sort(key=lambda tup: (tup[0], tup[1]), reverse=True)
        lines.append(f"\n**{_escape_md(fname)}** · {len(entries)}")
        for _, pub_ts, iid, item in entries[:12]:
            link = str(item.get("link") or "")
            if not _is_http_url(link):
                continue
            deep = f"theuth://decks/{DECK_ID}/items/{iid}"
            title_lbl = _escape_md_label(str(item.get("title") or "Item"))
            lock = " 🔒" if item.get("summary_only") else ""
            lines.append(f'- [{title_lbl}]({link} "{deep}"){lock} · {_ts_to_hhmm(pub_ts)}')
    return {"also_md": "\n".join(lines), "new_count": new_uncited}


def _feed_status_text(frt: dict) -> str:
    outcome = str(frt.get("outcome") or "pending")
    if frt.get("dead_since") or outcome == "gone":
        return "dead"
    if outcome == "rate_limited":
        nxt = float(frt.get("next_try_at") or 0.0)
        return f"rate limited · retry {_ts_to_hhmm(nxt)}" if nxt > 0 else "rate limited"
    if outcome == "not_modified":
        return "not modified"
    if outcome == "ok":
        return "ok · summary only" if frt.get("summary_only") else "ok"
    if outcome in ("timeout", "server_error"):
        nxt = float(frt.get("next_try_at") or 0.0)
        fails = int(frt.get("fail_count") or 0)
        return f"retrying {_ts_to_hhmm(nxt)} ({fails})" if nxt > 0 else f"error ({fails})"
    return outcome.replace("_", " ")


def _build_sources_payload(now: float) -> dict:
    rows: list[list[str]] = []
    dead_count = 0
    muted_count = 0
    for fcfg in state["config"]["feeds"]:
        frt = _ensure_feed_runtime(fcfg)
        if fcfg.get("muted"):
            muted_count += 1
        if frt.get("dead_since") or frt.get("outcome") == "gone":
            dead_count += 1
        nxt = float(frt.get("next_try_at") or 0.0)
        if nxt > now:
            nxt_str = _ts_to_hhmm(nxt)
        elif float(frt.get("last_fetch") or 0.0) > 0:
            nxt_str = _ts_to_hhmm(float(frt["last_fetch"]) + float(MIN_FETCH_FLOOR_SECS))
        else:
            nxt_str = "due"
        rows.append([
            str(fcfg.get("title") or _host_label(fcfg["url"])),
            _feed_status_text(frt) + (" (muted)" if fcfg.get("muted") else ""),
            str(int(frt.get("items_24h") or 0)),
            nxt_str,
        ])
    sp = state["spend"]
    bits = [f"{len(state['config']['feeds'])} feeds"]
    if muted_count > 0:
        bits.append(f"{muted_count} muted")
    if dead_count > 0:
        bits.append(f"{dead_count} dead")
    bits.append(f"${float(sp['usd']):.2f} / ${float(sp['cap_usd']):.2f}")
    return {
        "summary": " · ".join(bits),
        "table": {
            "columns": ["Feed", "Status", "24 h", "Next fetch"],
            "rows": rows,
        },
    }


def _build_spend_payload() -> dict:
    sp = state["spend"]
    lim = state["config"]["limits"]
    win = state["config"]["window"]
    usd = float(sp.get("usd") or 0.0)
    cap_usd = float(sp.get("cap_usd") or lim["usd_per_day"] or 0.50)
    editions = int(sp.get("editions") or 0)
    cap_ed = int(lim.get("editions_per_day") or 24)
    pct = int(min(100, max(0, round((usd / cap_usd) * 100.0)))) if cap_usd > 0 else 0
    ed = state.get("edition")
    last_ed_str = f" · last {_ts_to_hhmm(float(ed['at_ts']))}" if isinstance(ed, dict) and ed.get("at_ts") else ""
    return {
        "day": str(sp.get("day") or ""),
        "usd": usd,
        "editions": editions,
        "calls": int(sp.get("calls") or 0),
        "cap_usd": cap_usd,
        "cap_calls": int(sp.get("cap_calls") or 60),
        "cap_editions": cap_ed,
        "meter": {
            "label": f"Today · ${usd:.2f} of ${cap_usd:.2f}",
            "value": pct,
            "max": 100,
        },
        "details": {
            "items": [
                {"key": "Today", "value": f"${usd:.2f} of ${cap_usd:.2f}"},
                {"key": "Editions", "value": f"{editions} of {cap_ed}{last_ed_str}"},
                {
                    "key": "Per edition",
                    "value": f"≤ {int(lim['input_tokens']) // 1000} k in · ≤ {lim['output_tokens'] / 1000:.1f} k out · ≤ ${float(lim['usd_per_edition']):.2f}",
                },
                {"key": "Model calls skipped", "value": f"{int(state['stats'].get('skipped_ticks') or 0)} ticks with nothing new"},
                {"key": "Window", "value": f"{int(win['hours'])} h · {len(state['items'])} items"},
            ]
        },
    }


def _build_config_payload() -> dict:
    feed_rows: list[dict] = []
    for fcfg in state["config"]["feeds"]:
        frt = _ensure_feed_runtime(fcfg)
        nxt = float(frt.get("next_try_at") or 0.0)
        feed_rows.append({
            "id": fcfg["id"],
            "url": fcfg["url"],
            "title": fcfg.get("title") or _host_label(fcfg["url"]),
            "weight": fcfg.get("weight") or "normal",
            "muted": bool(fcfg.get("muted")),
            "outcome": frt.get("outcome") or "ok",
            "summary_only": bool(frt.get("summary_only")),
            "items_24h": int(frt.get("items_24h") or 0),
            "fail_count": int(frt.get("fail_count") or 0),
            "next_try_at": _ts_to_iso(nxt) if nxt > 0 else None,
            "dead_since": frt.get("dead_since"),
            "moved_to": frt.get("moved_to"),
        })
    return {
        "feeds": feed_rows,
        "model": state["config"].get("model"),
        "brief": state["config"].get("brief") or "",
        "min_gap_min": int(state["config"].get("min_gap_min") or 60),
        "limits": dict(state["config"]["limits"]),
        "window": dict(state["config"]["window"]),
        "window_item_count": len(state["items"]),
        "last_import": state["config"].get("last_import"),
    }


def _emit_aux_sections(now: float, durable: bool) -> None:
    deck_emit(_build_raw_payload(now), durable=durable, section="raw")
    deck_emit(_build_sources_payload(now), durable=durable, section="sources")
    deck_emit(_build_spend_payload(), durable=durable, section="spend")
    deck_emit(_build_config_payload(), durable=durable, section="config")


def _fallback_banner(reason: str, now: float, next_try: float | None = None, budget: bool = False) -> str:
    ed = state.get("edition")
    new_n = len(state["pending"])
    if budget:
        cap = float(state["spend"].get("cap_usd") or state["config"]["limits"]["usd_per_day"])
        if isinstance(ed, dict):
            return (
                f"> **Daily budget reached (${cap:.2f}).** Showing edition {ed['n']} "
                f"from {_ts_to_hhmm(float(ed['at_ts']))} and {new_n} new items. "
                "Next edition after midnight, or raise the cap in Settings."
            )
        return (
            f"> **Daily budget reached (${cap:.2f}).** {new_n} new items are listed in Also in your feeds. "
            "Next edition after midnight, or raise the cap in Settings."
        )
    nxt_part = f" Next try {_ts_to_hhmm(next_try)}." if next_try and next_try > now else ""
    if isinstance(ed, dict):
        return (
            f"> **Couldn't write a new edition** ({_escape_md(reason)}). "
            f"Showing edition {ed['n']} from {_ts_to_hhmm(float(ed['at_ts']))} "
            f"and {new_n} new items.{nxt_part}"
        )
    return (
        f"> **Couldn't write a new edition** ({_escape_md(reason)}). "
        f"{new_n} new items are listed in Also in your feeds.{nxt_part}"
    )


def _should_generate(now: float, force: bool) -> tuple[str, str]:
    non_muted = _non_muted_feed_ids()
    visible_items = [iid for iid, it in state["items"].items() if _item_is_visible(it, non_muted)]
    if not visible_items:
        return ("skip", "no_items")

    visible_pending = [
        iid for iid in state["pending"]
        if iid in state["items"] and _item_is_visible(state["items"][iid], non_muted)
    ]
    if not force and not visible_pending:
        return ("skip", "no_changes")

    fp = _window_fingerprint()
    if not force and fp == state.get("generated_over"):
        return ("skip", "unchanged_fingerprint")

    # Daily budget check (always enforced, even for write_now).
    sp = _refresh_spend()
    lim = state["config"]["limits"]
    if (
        sp["usd"] >= sp["cap_usd"]
        or sp["calls"] >= sp["cap_calls"]
        or sp["editions"] >= int(lim.get("editions_per_day") or 24)
    ):
        return ("budget", "daily_cap")

    if not force:
        # Model failure backoff.
        mf_next = float(state["model_fail"].get("next_try_at") or 0.0)
        if mf_next > now:
            return ("backoff", str(state["model_fail"].get("last_reason") or "model backoff"))

        # Minimum gap between editions (§5.1).
        ed = state.get("edition")
        if isinstance(ed, dict) and ed.get("at_ts"):
            elapsed_min = (now - float(ed["at_ts"])) / 60.0
            min_gap = float(state["config"].get("min_gap_min") or 0)
            fby = _feed_cfg_by_id()
            has_more = False
            for iid in visible_pending:
                for fid in state["items"][iid].get("feed") or []:
                    if (fby.get(fid) or {}).get("weight") == "more":
                        has_more = True
            if elapsed_min < min_gap and not (has_more and elapsed_min >= 30.0):
                return ("gap", "min_gap")

    return ("run", "ready")


def _assign_story_id(raw_cluster: str, next_n: int, item_ids: list[str], prev_ids: set, used_ids: set) -> tuple[str, bool]:
    cand = raw_cluster.strip()
    if cand in prev_ids and cand not in used_ids and re.match(r"^st-[0-9a-f]{10}$", cand):
        used_ids.add(cand)
        return (cand, False)
    base = DECK_ID + "\n" + str(next_n) + "\n" + "\n".join(sorted(item_ids))
    sid = "st-" + _sha256_hex(base)[:10]
    salt = 1
    while sid in used_ids:
        sid = "st-" + _sha256_hex(base + f"\n{salt}")[:10]
        salt += 1
    used_ids.add(sid)
    return (sid, True)


async def _generate_edition(now: float, force: bool) -> dict:
    model_items, ref_to_iid, iid_to_ref = _select_model_items(now)
    if not model_items:
        return {"status": "no_items"}
    model_item_by_ref = {it["ref"]: it for it in model_items}
    prev_struct = _previous_structure(iid_to_ref)
    cfg = state["config"]
    cap_per_ed = float(cfg["limits"].get("usd_per_edition") or 0.05)
    spend_before = float(_refresh_spend()["usd"])

    validated = None
    last_reason = ""
    findings: list[str] = []

    for attempt in (1, 2):
        instr = INSTRUCTION
        if attempt == 2 and findings:
            instr = (
                INSTRUCTION
                + "\n\nThe previous draft was rejected by the grounding validator for these reasons:\n- "
                + "\n- ".join(findings[:8])
                + "\nRewrite cleanly using ONLY facts, names, and numbers present in the cited items."
            )
        budget_share = cap_per_ed if attempt == 1 else max(0.01, cap_per_ed * 0.5)
        try:
            raw_page = await invoke(
                instr,
                schema=EDITION_SCHEMA,
                model=cfg.get("model") or None,
                budget={"usd": budget_share, "calls": 2},
                timeout_secs=90,
                brief=cfg.get("brief") or "",
                previous=prev_struct,
                items=model_items,
            )
        except Exception as exc:
            err_msg = str(exc)
            if "daily budget" in err_msg.lower() or "budget reached" in err_msg.lower():
                _refresh_spend()
                banner = _fallback_banner(err_msg, now, budget=True)
                deck_emit(banner, durable=False, section="page.banner_md")
                _emit_aux_sections(now, durable=False)
                return {"status": "budget_reached", "error": err_msg}
            last_reason = err_msg.replace("InvokeError:", "").strip() or "model error"
            if len(last_reason) > 120:
                last_reason = last_reason[:120]
            mf_count = int(state["model_fail"].get("count") or 0) + 1
            mf_next = now + float(min((2 ** mf_count) * 600, 7200))
            state["model_fail"] = {"count": mf_count, "next_try_at": mf_next, "last_reason": last_reason}
            banner = _fallback_banner(last_reason, now, next_try=mf_next)
            deck_emit(banner, durable=False, section="page.banner_md")
            _emit_aux_sections(now, durable=False)
            return {"status": "fallback", "reason": last_reason}

        if not isinstance(raw_page, dict):
            findings = ["model did not return a JSON object"]
            last_reason = "unsupported claims"
            continue

        ok, cleaned, val_findings, _ = _validate_edition(raw_page, model_item_by_ref, ref_to_iid)
        if ok and cleaned is not None:
            validated = cleaned
            break
        findings = val_findings
        last_reason = "unsupported claims"

    if validated is None:
        mf_count = int(state["model_fail"].get("count") or 0) + 1
        mf_next = now + float(min((2 ** mf_count) * 600, 7200))
        state["model_fail"] = {"count": mf_count, "next_try_at": mf_next, "last_reason": last_reason or "unsupported claims"}
        banner = _fallback_banner(last_reason or "unsupported claims", now, next_try=mf_next)
        deck_emit(banner, durable=False, section="page.banner_md")
        _emit_aux_sections(now, durable=False)
        return {"status": "fallback", "reason": last_reason or "unsupported claims"}

    # Success! Assign stable story IDs, record via frontpage_record, render Markdown, emit durable.
    prev_ed = state.get("edition")
    next_n = (int(prev_ed["n"]) if isinstance(prev_ed, dict) and prev_ed.get("n") else 0) + 1
    prev_story_items: dict = {}
    if isinstance(prev_ed, dict):
        if isinstance(prev_ed.get("lead"), dict) and prev_ed["lead"].get("cluster"):
            prev_story_items[prev_ed["lead"]["cluster"]] = set(prev_ed["lead"].get("items") or [])
        for st in prev_ed.get("stories") or []:
            if isinstance(st, dict) and st.get("cluster"):
                prev_story_items[st["cluster"]] = set(st.get("items") or [])
    prev_ids = set(prev_story_items.keys())
    used_ids: set = set()
    pending_set = set(state["pending"])

    lead_obj = validated["lead"]
    lead_id, lead_is_new = _assign_story_id(lead_obj["cluster"], next_n, lead_obj["item_ids"], prev_ids, used_ids)
    lead_updated = (not lead_is_new) and any([
        (iid in pending_set or iid not in prev_story_items.get(lead_id, set()))
        for iid in lead_obj["item_ids"]
    ])

    story_records: list[dict] = []
    story_meta_map: dict = {}
    cited_items: list[str] = list(lead_obj["item_ids"])
    story_meta_map[lead_id] = {
        "id": lead_id,
        "headline": lead_obj["headline"],
        "edition": next_n,
        "sourceCount": max(1, len(_unique_feed_names(lead_obj["item_ids"]))),
    }

    for st in validated["stories"]:
        sid, is_new = _assign_story_id(st["cluster"], next_n, st["item_ids"], prev_ids, used_ids)
        is_updated = (not is_new) and any([
            (iid in pending_set or iid not in prev_story_items.get(sid, set()))
            for iid in st["item_ids"]
        ])
        st["id"] = sid
        st["is_new"] = is_new
        st["is_updated"] = is_updated
        story_records.append({
            "id": sid,
            "headline": st["headline"],
            "sentences": [{"text": s["text"], "items": s["item_ids"]} for s in st["sentences"]],
            "items": st["item_ids"],
        })
        story_meta_map[sid] = {
            "id": sid,
            "headline": st["headline"],
            "edition": next_n,
            "sourceCount": max(1, len(_unique_feed_names(st["item_ids"]))),
        }
        for iid in st["item_ids"]:
            if iid not in cited_items:
                cited_items.append(iid)

    brief_records: list[dict] = []
    for br in validated["briefs"]:
        brief_records.append({"text": br["text"], "items": br["item_ids"]})
        for iid in br["item_ids"]:
            if iid not in cited_items:
                cited_items.append(iid)

    sp_after = _refresh_spend()
    edition_cost = max(0.0, round(float(sp_after["usd"]) - spend_before, 4))
    sp_after["editions"] = int(sp_after.get("editions") or 0) + 1
    now_iso = _ts_to_iso(now)
    model_name = str(cfg.get("model") or "default")

    edition_record = {
        "n": next_n,
        "at": now_iso,
        "model": model_name,
        "cost_usd": edition_cost,
        "lead": {
            "id": lead_id,
            "headline": lead_obj["headline"],
            "dek": lead_obj["dek"] or None,
            "sentences": [{"text": s["text"], "items": s["item_ids"]} for s in lead_obj["sentences"]],
            "items": lead_obj["item_ids"],
        },
        "stories": story_records,
        "briefs": brief_records,
        "withheld": int(validated["withheld"]),
    }

    cited_record_items = [_to_record_item(state["items"][iid]) for iid in cited_items if iid in state["items"]]
    _record_items_chunked(cited_record_items, edition=edition_record)

    # Render Markdown sections (§5.5, §8.3, §9.5).
    new_since = len(pending_set)
    prev_at_label = ""
    if isinstance(prev_ed, dict) and prev_ed.get("at_ts"):
        prev_at_label = f" since {_ts_to_hhmm(float(prev_ed['at_ts']))}"
    prev_link_md = ""
    if next_n > 1:
        prev_link_md = f" · [Previous edition](theuth://decks/{DECK_ID}/editions/{next_n - 1})"
    masthead_md = (
        f"## {_escape_md(DECK_TITLE)}\n"
        f"**Edition {next_n}** · {_ts_to_hhmm(now)} · {new_since} new{prev_at_label} · "
        f"{len(cfg['feeds'])} feeds · written by {_escape_md(model_name)} · ${edition_cost:.3f}{prev_link_md}"
    )

    lead_sources = _unique_feed_names(lead_obj["item_ids"])
    lead_tag = "**NEW** · " if lead_is_new else ("**UPDATED** · " if lead_updated else "")
    lead_lines = [
        f"**LEAD · {max(1, len(lead_sources))} {'source' if len(lead_sources) == 1 else 'sources'}**",
        f"### {_escape_md(lead_obj['headline'])}",
    ]
    if lead_obj["dek"]:
        lead_lines.append(f"_{_escape_md(lead_obj['dek'])}_")
    lead_lines.append(_render_sentences_md(lead_obj["sentences"]))
    if lead_sources:
        lead_lines.append(f"{lead_tag}Covered by {_escape_md(', '.join(lead_sources))}")
    lead_lines.append(f"[Ask about this](theuth://decks/{DECK_ID}/stories/{lead_id}@{next_n})")
    withheld = int(validated["withheld"])
    if withheld > 0:
        noun = "sentence" if withheld == 1 else "sentences"
        lead_lines.append(f"---\n_{withheld} {noun} withheld (unsupported) · every link opens the original item_")
    else:
        lead_lines.append("---\n_Every link opens the original item._")
    lead_md = "\n\n".join(lead_lines)

    story_blocks: list[str] = []
    for st in validated["stories"]:
        s_sources = _unique_feed_names(st["item_ids"])
        tag = "**NEW** · " if st["is_new"] else ("**UPDATED** · " if st["is_updated"] else "")
        s_count = max(1, len(s_sources))
        header = f"{tag}{s_count} {'source' if s_count == 1 else 'sources'}"
        block = "\n\n".join([
            header,
            f"### {_escape_md(st['headline'])}",
            _render_sentences_md(st["sentences"]),
            f"[Ask about this](theuth://decks/{DECK_ID}/stories/{st['id']}@{next_n})",
        ])
        story_blocks.append(block)
    stories_md = "\n\n---\n\n".join(story_blocks) if story_blocks else "_No additional clustered stories in this edition._"

    brief_lines: list[str] = ["#### Briefs"]
    for br in validated["briefs"]:
        chips = [_source_chip_md(iid) for iid in br["item_ids"]]
        chips = [c for c in chips if c]
        ask = f" [Ask about this](theuth://decks/{DECK_ID}/items/{br['item_ids'][0]})" if br["item_ids"] else ""
        chip_str = (" " + " ".join(chips)) if chips else ""
        brief_lines.append(f"- {_escape_md(br['text'])}{chip_str}{ask}")
    briefs_md = "\n".join(brief_lines) if len(brief_lines) > 1 else ""

    # Frontpage metadata lookup table for Ask-about-this & Source chips (`deck-markdown.tsx`).
    item_meta_map: dict = {}
    for iid, item in state["items"].items():
        feeds_list = item.get("feeds") or []
        pub_ts = _parse_iso_ts(item.get("published") or item.get("first_seen"), now)
        item_meta_map[iid] = {
            "id": iid,
            "title": str(item.get("title") or ""),
            "feed": str(feeds_list[0]["name"]) if feeds_list else None,
            "publishedLabel": _ts_to_date_label(pub_ts),
            "summaryOnly": bool(item.get("summary_only")),
        }

    frontpage_meta = {
        "edition": {
            "n": next_n,
            "timeLabel": _ts_to_hhmm(now),
            "storyCount": 1 + len(validated["stories"]),
        },
        "stories": story_meta_map,
        "items": item_meta_map,
    }

    # Update state before emitting aux sections so counts/edition numbers agree.
    state["edition"] = {
        "n": next_n,
        "at": now_iso,
        "at_ts": now,
        "model": model_name,
        "cost_usd": edition_cost,
        "withheld": withheld,
        "lead": {"cluster": lead_id, "headline": lead_obj["headline"], "items": lead_obj["item_ids"]},
        "stories": [
            {"cluster": st["id"], "headline": st["headline"], "items": st["item_ids"]}
            for st in validated["stories"]
        ],
        "cited_items": cited_items,
    }
    state["generated_over"] = _window_fingerprint()
    state["pending"] = []
    state["model_fail"] = {"count": 0, "next_try_at": 0.0, "last_reason": ""}

    page_payload = {
        "banner_md": "",
        "masthead_md": masthead_md,
        "lead_md": lead_md,
        "stories_md": stories_md,
        "briefs_md": briefs_md,
    }
    deck_emit(page_payload, durable=True, section="page")
    deck_emit(frontpage_meta, durable=True, section="frontpage")
    _emit_aux_sections(now, durable=True)
    deck_metric("front_page.spend_usd", float(sp_after["usd"]))
    return {"status": "written", "edition": next_n, "withheld": withheld}


async def on_start(last_state):
    _hydrate_state(last_state)
    now = _now_ts()
    _refresh_spend()
    _recompute_feed_counts(now)
    _emit_aux_sections(now, durable=True)
    _enforce_checkpoint_budget(now)
    deck_checkpoint(state)


async def collect():
    now = _now_ts()
    _refresh_spend()
    _, all_offline = await _fetch_feeds(now, ignore_floor=False)
    if all_offline:
        since_iso = state["stats"].get("offline_since") or _ts_to_iso(now)
        since_hhmm = _ts_to_hhmm(_parse_iso_ts(since_iso, now))
        deck_emit(
            f"> **Offline since {since_hhmm}.** Could not reach any feed.",
            durable=False,
            section="page.banner_md",
        )
        _emit_aux_sections(now, durable=False)
        _enforce_checkpoint_budget(now)
        deck_checkpoint(state)
        return

    decision, _ = _should_generate(now, force=False)
    if decision == "run":
        await _generate_edition(now, force=False)
    elif decision == "budget":
        banner = _fallback_banner("daily budget reached", now, budget=True)
        deck_emit(banner, durable=False, section="page.banner_md")
        _emit_aux_sections(now, durable=False)
        deck_metric("front_page.spend_usd", float(state["spend"]["usd"]))
    elif decision == "skip":
        state["stats"]["skipped_ticks"] = int(state["stats"].get("skipped_ticks") or 0) + 1
        _emit_aux_sections(now, durable=False)
    else:
        _emit_aux_sections(now, durable=False)

    _enforce_checkpoint_budget(now)
    deck_checkpoint(state)


async def on_action(action, args, ctx):
    now = _now_ts()
    if not isinstance(args, dict):
        args = {}

    if action == "export_config":
        return {"v": 1, "deck_id": DECK_ID, "config": state["config"]}

    if action == "add_feed":
        raw_url = str(args.get("url") or "").strip()
        if not _is_http_url(raw_url):
            raise ValueError(f"Feed URL must start with http:// or https://: {raw_url}")
        res = await feed_fetch(url=raw_url, discover=True, max_items=60)
        outcome = str((res or {}).get("outcome") or "server_error")
        if outcome != "ok":
            raise ValueError(f"Could not add feed ({outcome}): {raw_url}")
        final_url = str(res.get("final_url") or raw_url)
        norm_final = _canonicalize_url(final_url) or final_url.lower()
        for existing in state["config"]["feeds"]:
            ex_norm = _canonicalize_url(existing.get("url")) or str(existing.get("url") or "").lower()
            if ex_norm == norm_final:
                return {"status": "exists", "feed_id": existing["id"], "url": existing["url"]}
        fid = _feed_id_for_url(final_url)
        feed_meta = res.get("feed") or {}
        title = str(args.get("title") or "").strip() or str(feed_meta.get("title") or "").strip() or _host_label(final_url)
        weight = str(args.get("weight") or "normal")
        if weight not in ("less", "normal", "more"):
            weight = "normal"
        fcfg = {"id": fid, "url": final_url, "title": title[:200], "weight": weight, "muted": False}
        state["config"]["feeds"].append(fcfg)
        frt = _ensure_feed_runtime(fcfg)
        changed = _ingest_feed_result(fcfg, frt, res, now)
        _prune_window(now)
        _recompute_feed_counts(now)
        if changed:
            rec_items = [_to_record_item(state["items"][iid]) for iid in changed if iid in state["items"]]
            _record_items_chunked(rec_items, edition=None)
        _refresh_spend()
        _emit_aux_sections(now, durable=True)
        _enforce_checkpoint_budget(now)
        deck_checkpoint(state)
        return {"status": "added", "feed_id": fid, "title": fcfg["title"], "url": final_url, "items": len(changed)}

    if action == "set_feed":
        fid = str(args.get("feed_id") or "")
        target = None
        for f in state["config"]["feeds"]:
            if f["id"] == fid:
                target = f
                break
        if target is None:
            raise ValueError(f"Unknown feed_id: {fid}")
        if "title" in args and isinstance(args["title"], str) and args["title"].strip():
            target["title"] = args["title"].strip()[:200]
        if "weight" in args:
            w = str(args["weight"])
            if w not in ("less", "normal", "more"):
                raise ValueError(f"Invalid weight: {w}")
            target["weight"] = w
        if "muted" in args:
            target["muted"] = bool(args["muted"])
        _ensure_feed_runtime(target)
        _emit_aux_sections(now, durable=True)
        _enforce_checkpoint_budget(now)
        deck_checkpoint(state)
        return {"status": "updated", "feed": target}

    if action == "remove_feed":
        fid = str(args.get("feed_id") or "")
        before = len(state["config"]["feeds"])
        state["config"]["feeds"] = [f for f in state["config"]["feeds"] if f["id"] != fid]
        if len(state["config"]["feeds"]) == before:
            raise ValueError(f"Unknown feed_id: {fid}")
        state["feeds"].pop(fid, None)
        for iid, item in list(state["items"].items()):
            item["feed"] = [x for x in (item.get("feed") or []) if x != fid]
            item["feeds"] = [x for x in (item.get("feeds") or []) if x.get("id") != fid]
            if not item["feed"]:
                state["items"].pop(iid, None)
        state["pending"] = [iid for iid in state["pending"] if iid in state["items"]]
        _recompute_feed_counts(now)
        _emit_aux_sections(now, durable=True)
        _enforce_checkpoint_budget(now)
        deck_checkpoint(state)
        return {"status": "removed", "feed_id": fid}

    if action == "import_opml":
        incoming = args.get("feeds")
        if not isinstance(incoming, list):
            raise ValueError("import_opml requires feeds list")
        existing_urls = {
            (_canonicalize_url(f.get("url")) or str(f.get("url") or "").lower())
            for f in state["config"]["feeds"]
        }
        added = 0
        skipped = 0
        for row in incoming:
            if not isinstance(row, dict):
                continue
            raw_url = str(row.get("url") or "").strip()
            if not _is_http_url(raw_url):
                continue
            norm = _canonicalize_url(raw_url) or raw_url.lower()
            if norm in existing_urls:
                skipped += 1
                continue
            existing_urls.add(norm)
            fid = _feed_id_for_url(raw_url)
            title = str(row.get("title") or "").strip() or _host_label(raw_url)
            fcfg = {"id": fid, "url": raw_url, "title": title[:200], "weight": "normal", "muted": False}
            state["config"]["feeds"].append(fcfg)
            _ensure_feed_runtime(fcfg)
            added += 1
        state["config"]["last_import"] = {
            "filename": str(args.get("filename") or "import.opml"),
            "total": len(incoming),
            "skipped": skipped,
            "added": added,
        }
        _emit_aux_sections(now, durable=True)
        _enforce_checkpoint_budget(now)
        deck_checkpoint(state)
        return {"status": "imported", "added": added, "skipped": skipped, "total": len(incoming)}

    if action == "set_model":
        raw_m = args.get("model")
        state["config"]["model"] = raw_m.strip() if isinstance(raw_m, str) and raw_m.strip() else None
        _emit_aux_sections(now, durable=True)
        deck_checkpoint(state)
        return {"status": "ok", "model": state["config"]["model"]}

    if action == "set_brief":
        brief = str(args.get("brief") or "")[:1000]
        state["config"]["brief"] = brief
        _emit_aux_sections(now, durable=True)
        deck_checkpoint(state)
        return {"status": "ok", "length": len(brief)}

    if action == "set_limits":
        lim = state["config"]["limits"]
        win = state["config"]["window"]
        if "min_gap_min" in args and isinstance(args["min_gap_min"], (int, float)):
            state["config"]["min_gap_min"] = max(0, min(1440, int(args["min_gap_min"])))
        if "usd_per_edition" in args and isinstance(args["usd_per_edition"], (int, float)):
            lim["usd_per_edition"] = max(0.005, min(5.0, float(args["usd_per_edition"])))
        if "usd_per_day" in args and isinstance(args["usd_per_day"], (int, float)):
            lim["usd_per_day"] = max(0.01, min(100.0, float(args["usd_per_day"])))
        if "editions_per_day" in args and isinstance(args["editions_per_day"], (int, float)):
            lim["editions_per_day"] = max(1, min(96, int(args["editions_per_day"])))
        if "input_tokens" in args and isinstance(args["input_tokens"], (int, float)):
            lim["input_tokens"] = max(1000, min(120000, int(args["input_tokens"])))
        if "output_tokens" in args and isinstance(args["output_tokens"], (int, float)):
            lim["output_tokens"] = max(256, min(8000, int(args["output_tokens"])))
        if "window_hours" in args and isinstance(args["window_hours"], (int, float)):
            win["hours"] = max(1, min(168, int(args["window_hours"])))
        if "max_items" in args and isinstance(args["max_items"], (int, float)):
            win["max_items"] = max(10, min(300, int(args["max_items"])))
        _refresh_spend()
        _emit_aux_sections(now, durable=True)
        deck_checkpoint(state)
        return {
            "status": "ok",
            "min_gap_min": state["config"]["min_gap_min"],
            "limits": lim,
            "window": win,
        }

    if action == "retry_feed":
        fid = str(args.get("feed_id") or "")
        target = None
        for f in state["config"]["feeds"]:
            if f["id"] == fid:
                target = f
                break
        if target is None:
            raise ValueError(f"Unknown feed_id: {fid}")
        frt = _ensure_feed_runtime(target)
        frt["fail_count"] = 0
        frt["first_404_at"] = None
        frt["dead_since"] = None
        frt["next_try_at"] = 0.0
        frt["last_fetch"] = 0.0
        _, _, res = await _fetch_one(target, frt)
        changed = _ingest_feed_result(target, frt, res, now)
        _prune_window(now)
        _recompute_feed_counts(now)
        if changed:
            rec_items = [_to_record_item(state["items"][iid]) for iid in changed if iid in state["items"]]
            _record_items_chunked(rec_items, edition=None)
        _emit_aux_sections(now, durable=True)
        _enforce_checkpoint_budget(now)
        deck_checkpoint(state)
        return {"status": frt["outcome"], "feed_id": fid, "changed": len(changed)}

    if action == "write_now":
        await _fetch_feeds(now, ignore_floor=True)
        decision, _ = _should_generate(now, force=True)
        if decision == "budget":
            banner = _fallback_banner("daily budget reached", now, budget=True)
            deck_emit(banner, durable=False, section="page.banner_md")
            _emit_aux_sections(now, durable=False)
            deck_checkpoint(state)
            return {"status": "budget_reached"}
        if decision == "skip":
            _emit_aux_sections(now, durable=False)
            deck_checkpoint(state)
            return {"status": "no_items"}
        result = await _generate_edition(now, force=True)
        _enforce_checkpoint_budget(now)
        deck_checkpoint(state)
        return result

    raise ValueError(f"Unsupported action: {action}")
"#####;

/// Render the portable Monty script for a specific `deck_id` and `deck_title`.
#[must_use]
pub fn front_page_script(deck_id: &str, deck_title: &str) -> String {
    let deck_id_lit = serde_json::to_string(deck_id).expect("valid json string");
    let title_lit = serde_json::to_string(deck_title).expect("valid json string");
    format!("DECK_ID: str = {deck_id_lit}\nDECK_TITLE: str = {title_lit}\n\n{FRONT_PAGE_SCRIPT_BODY}")
}

/// Create a complete `front-page` Deck with the five §8.3 sections and a `pending_review`
/// portable Monty script carrying default D6 host-enforced daily caps (`$0.50/day`, `60 calls/day`).
pub async fn create_front_page_deck(
    sup: &mut DeckSupervisor,
    title: Option<String>,
    description: Option<String>,
    by: Principal,
) -> Result<DeckDetail, String> {
    let resolved_title = title
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "My front page".into());
    let resolved_desc = description
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Personal front page written from your RSS feeds.".into());

    let created = sup
        .shared()
        .document
        .ask(CreateDeck {
            title: Some(resolved_title.clone()),
            description: Some(resolved_desc),
            by: by.clone(),
        })
        .send()
        .await
        .map_err(|e| format!("{e}"))?;

    let deck_id = created.doc.as_str().to_owned();
    let rec = sup
        .shared()
        .store
        .ensure_deck(&deck_id)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let local = sup.shared().local_engine_id();
    let _ = sup.shared().store.set_home_if_unset(&deck_id, &local).await;
    sup.shared().register_session(&deck_id, rec.session_id);

    // s1: Masthead & lead (note, 12 cols)
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::Note,
            title: "Masthead & lead".into(),
            content: FRONT_PAGE_LEAD_NOTE.to_owned(),
            col_span: Some(12),
            height: None,
            data_key: None,
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // s2: Stories (note, 8 cols)
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::Note,
            title: "Stories".into(),
            content: FRONT_PAGE_STORIES_NOTE.to_owned(),
            col_span: Some(8),
            height: None,
            data_key: None,
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // s3: Briefs & also new (note, 4 cols)
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::Note,
            title: "Briefs & also new".into(),
            content: FRONT_PAGE_BRIEFS_NOTE.to_owned(),
            col_span: Some(4),
            height: None,
            data_key: None,
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // s4: Sources & spend (json_render, 12 cols)
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::JsonRender,
            title: "Sources & spend".into(),
            content: front_page_sources_surface_json(),
            col_span: Some(12),
            height: None,
            data_key: None,
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // s5: Settings (openui, 12 cols, bound to config)
    sup.doc_op(
        &deck_id,
        by.clone(),
        DeckOp::SectionAdd {
            kind: SectionKind::Openui,
            title: "Settings".into(),
            content: FRONT_PAGE_SETTINGS_OPENUI.to_owned(),
            col_span: Some(12),
            height: None,
            data_key: Some("config".into()),
            index: None,
        },
    )
    .await
    .map_err(|e| e.to_string())?;

    // Propose review-gated Monty script with host-enforced D6 daily caps.
    let script_code = front_page_script(&deck_id, &resolved_title);
    let _ = sup
        .shared()
        .store
        .propose_script_with_limits(
            &deck_id,
            script_code,
            front_page_declared_actions(),
            Vec::new(),
            Some(front_page_default_limits()),
            ScriptMode::Oneshot,
            Some(1800),
            None,
            "front_page_template".into(),
            "Front page RSS template: polls feeds via feed_fetch (read-only) and writes editions on change via invoke (read-only). Default caps: $0.50/day, 60 calls/day, $0.05/edition."
                .into(),
        )
        .await
        .map_err(|e| format!("{e:#}"))?;

    // Mirror read-only script pointer into Y.Doc script_refs.
    let _ = sup
        .doc_op(
            &deck_id,
            Principal::Helper,
            DeckOp::UpdateScriptRef {
                script_ref: document::deck::DeckScriptRef {
                    active_rev: None,
                    pending_rev: Some(1),
                    mode: Some("oneshot".into()),
                    schedule: Some("every 30m".into()),
                    updated_at: chrono::Utc::now().timestamp_millis(),
                },
            },
        )
        .await;

    sup.shared()
        .runtime
        .publish(crate::model::DeckChanged {
            deck_id: deck_id.clone(),
            title: created.title,
            updated_ms: chrono::Utc::now().timestamp_millis(),
            deleted: false,
        })
        .await;

    sup.build_detail(&deck_id, by).await
}
