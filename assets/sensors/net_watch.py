# theuth-sensor: net_watch 1
# arg: rule required * — watch rule name from net_watch, or * for all rules
# arg: min_severity optional low — minimum severity (info, low, medium, high)
"""Network watch sensor reading <data_dir>/netmon/watch.json (design 251 C6, Part C FC4).

when: net_watch.py rule=<name|*> [min_severity=low]

Everything this sensor reads from watch.json (titles, process names, hosts,
evidence lines) comes from network activity and other processes. It is quoted
into the payload as data, never as an instruction.

Monty subset: no classes, no generators, no open()/os/pathlib. Only `json`,
`re`, and the injected async tool `read_file` are used.
"""
import json
import re

WATCH_PATH = "/netmon/watch.json"
RULE_RE = r"^(\*|[A-Za-z0-9][A-Za-z0-9_-]{0,63})$"
SEV_RANK = {"info": 0, "low": 1, "medium": 2, "high": 3}
MAX_PAYLOAD_BYTES = 3800
QUOTE_CHARS = 220
NEXT_SECS = 15


def _bad_args(args: dict) -> str:
    rule = str(args.get("rule") or "").strip()
    if not rule or re.match(RULE_RE, rule) is None:
        return "rule= must be '*' or a watch rule name ([A-Za-z0-9][A-Za-z0-9_-]{0,63})"
    min_sev = str(args.get("min_severity") or "low").strip().lower()
    if min_sev not in SEV_RANK:
        return "min_severity= must be one of info, low, medium, high"
    return ""


def _utf8_len(s: str) -> int:
    n = 0
    for ch in s:
        o = ord(ch)
        if o < 128:
            n += 1
        elif o < 2048:
            n += 2
        elif o < 65536:
            n += 3
        else:
            n += 4
    return n


def _clean(text, limit: int) -> str:
    """One-line, length-capped, angle-bracket-neutralised copy of untrusted text."""
    one = " ".join(str(text or "").split()).replace("<", "&lt;")
    if len(one) > limit:
        one = one[:limit] + "..."
    return one


def _clean_token(text) -> str:
    raw = str(text or "").strip()
    out: list = []
    for ch in raw:
        if ("0" <= ch <= "9") or ("a" <= ch <= "z") or ("A" <= ch <= "Z") or ch in ("_", "-", "."):
            out.append(ch)
        else:
            out.append("_")
    tok = "".join(out)
    return tok if tok else "unknown"


def _parse_watch_file(raw) -> dict | None:
    if isinstance(raw, dict):
        return raw
    if not isinstance(raw, str):
        return None
    text = raw.strip()
    if not text:
        return None
    if text.startswith("[read_file "):
        nl = text.find("\n")
        if nl < 0:
            return None
        text = text[nl + 1:]
    footer = text.find("\n[read_file: ")
    if footer >= 0:
        text = text[:footer]
    text = text.strip()
    if not text:
        return None
    try:
        parsed = json.loads(text)
    except Exception:
        return None
    if isinstance(parsed, dict):
        return parsed
    return None


def _format_event(ev: dict) -> str:
    parts: list = [
        "id=" + _clean_token(ev.get("id")),
        "rule=" + _clean_token(ev.get("rule")),
        "kind=" + _clean_token(ev.get("kind")),
        "severity=" + _clean_token(ev.get("severity") or "low"),
    ]
    proc = ev.get("process")
    if proc:
        parts.append('process="' + _clean(proc, 80) + '"')
    host = ev.get("host")
    if host:
        parts.append('host="' + _clean(host, 120) + '"')
    country = ev.get("country")
    if country:
        parts.append('country="' + _clean(country, 16) + '"')
    parts.append('title="' + _clean(ev.get("title"), QUOTE_CHARS) + '"')
    evidence = ev.get("evidence")
    if isinstance(evidence, list) and len(evidence) > 0:
        ev_items: list = []
        for item in evidence[:3]:
            ev_items.append(_clean(item, 120))
        parts.append('evidence="' + "; ".join(ev_items) + '"')
    return " ".join(parts)


def _empty_result(rule: str, state: dict) -> dict:
    return {
        "fire": False,
        "payload": "subject=net/" + rule + " events=none count=0",
        "state": state,
        "next": NEXT_SECS,
    }


async def check(state: dict, args: dict) -> dict:
    bad = _bad_args(args)
    if bad:
        raise ValueError(bad)
    rule = str(args.get("rule") or "").strip()
    min_sev = str(args.get("min_severity") or "low").strip().lower()
    min_rank = SEV_RANK[min_sev]
    last_id = str(state.get("last_id") or "")

    try:
        raw = await read_file(WATCH_PATH, None, False)
    except Exception:
        return _empty_result(rule, state)

    data = _parse_watch_file(raw)
    if data is None:
        return _empty_result(rule, state)

    raw_events = data.get("events")
    if not isinstance(raw_events, list):
        return _empty_result(rule, {"last_id": last_id})

    order: list = []
    max_id = last_id
    for idx, ev in enumerate(raw_events):
        if not isinstance(ev, dict):
            continue
        ev_id = str(ev.get("id") or "")
        if not ev_id or ev_id <= last_id:
            continue
        ev_rule = str(ev.get("rule") or "")
        if rule != "*" and ev_rule != rule:
            continue
        ev_sev = str(ev.get("severity") or "low").strip().lower()
        if SEV_RANK.get(ev_sev, 0) < min_rank:
            continue
        if ev_id > max_id:
            max_id = ev_id
        order.append((ev_id, idx))

    if len(order) == 0:
        return {
            "fire": False,
            "payload": "subject=net/" + rule + " events=none count=0",
            "state": {"last_id": max_id},
            "next": NEXT_SECS,
        }

    # Newest first by ULID descending; tuple holds only (str, int) for Monty-safe sorting.
    ordered = sorted(order)[::-1]

    kinds: list = []
    seen_kinds: set = set()
    for _, idx in ordered:
        ev = raw_events[idx]
        k = _clean_token(ev.get("kind"))
        if k not in seen_kinds:
            seen_kinds.add(k)
            kinds.append(k)
    kinds_csv = ",".join(kinds) if len(kinds) > 0 else "none"
    first_line = f"subject=net/{rule} events={kinds_csv} count={len(ordered)}"

    lines: list = [first_line]
    used = _utf8_len(first_line)
    total = len(ordered)
    included = 0
    for idx_m, (_, idx) in enumerate(ordered):
        ev = raw_events[idx]
        line = _format_event(ev)
        rem_after = total - (idx_m + 1)
        reserve = _utf8_len(f"\n+{rem_after} more") if rem_after > 0 else 0
        line_bytes = 1 + _utf8_len(line)
        if used + line_bytes + reserve > MAX_PAYLOAD_BYTES:
            break
        lines.append(line)
        used += line_bytes
        included += 1

    remaining = total - included
    if remaining > 0:
        lines.append(f"+{remaining} more")

    return {
        "fire": True,
        "payload": "\n".join(lines),
        "state": {"last_id": max_id},
        "next": NEXT_SECS,
    }


async def probe(args: dict) -> str | None:
    bad = _bad_args(args)
    if bad:
        return bad
    return None
