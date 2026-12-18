#!/usr/bin/env python3
"""briefme-live-drive — the RPC half of the 248 "Brief me" live proof (scripts/briefme-proof/briefme-live-proof.sh).

Talks JSON-RPC 2.0 over HTTP POST to the isolated dev engine, `Authorization: Bearer <data_dir>/token`
(crates/rpc/src/lib.rs:195-222 admits the header or `?token=`; jsonrpsee serves HTTP and WebSocket
on one port; scripts/lib/harness.ts:44 `rawRpc` does the same). Positional params throughout.

    briefme-live-drive.py ping --port P --data-dir D           exit 0 once `info` answers
    briefme-live-drive.py run  --port P --data-dir D [--out /tmp/briefme-live] [--model briefme/fake-1]

`run`: three sessions (A: `BRIEFME approval`, B: `BRIEFME ask`, C: `BRIEFME second`), waits for their
attention items, walks one briefing over them (A -> allow, B -> skip, C -> talk to it, undo, talk to it),
waits out the undo window, captures the after-state and session C, renders `<out>-proof.md`, prints
PASS/FAIL lines and exits 1 on any FAIL. Every non-poll RPC is a line of `<out>-steps.jsonl`.
"""
import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.request

TALK = "talk to it: use the release profile"
REPLY = "[briefing reply] use the release profile"
SESSIONS = {"A": "BRIEFME approval", "B": "BRIEFME ask", "C": "BRIEFME second"}


def now_ms():
    return int(time.time() * 1000)


class RpcError(Exception):
    pass


class Rpc:
    def __init__(self, port, data_dir, steps_path=None):
        self.url = f"http://127.0.0.1:{port}/"
        self.data_dir = data_dir
        self.steps_path = steps_path
        self.n = 0

    def token(self):
        with open(os.path.join(self.data_dir, "token"), encoding="utf-8") as f:
            return f.read().strip()

    def call(self, method, params, step=None, timeout=30):
        """`method(params)`; logs a steps line when `step` names it. Raises RpcError."""
        self.n += 1
        body = json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}).encode()
        req = urllib.request.Request(
            self.url,
            data=body,
            headers={"content-type": "application/json", "authorization": f"Bearer {self.token()}"},
            method="POST",
        )
        t0 = now_ms()
        row = {"step": step, "method": method, "params": params, "at_ms": t0}
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                reply = json.loads(r.read() or b"null")
        except (urllib.error.URLError, OSError, ValueError) as e:
            reply = {"error": {"code": -1, "message": f"transport: {e}"}}
        row["ms"] = now_ms() - t0
        if isinstance(reply, dict) and "error" in reply:
            row["error"] = reply["error"]
        else:
            row["result"] = reply.get("result") if isinstance(reply, dict) else reply
        if step and self.steps_path:
            with open(self.steps_path, "a", encoding="utf-8") as f:
                f.write(json.dumps(row) + "\n")
        if "error" in row:
            raise RpcError(f"{method}: {json.dumps(row['error'])}")
        return row["result"]

    def try_call(self, method, params, step=None, timeout=30):
        try:
            return self.call(method, params, step, timeout), None
        except RpcError as e:
            return None, str(e)


def log(msg):
    print(f"{time.strftime('%H:%M:%S')} {msg}", file=sys.stderr, flush=True)


def save(path, obj):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(obj, f, indent=2)
        f.write("\n")


# ---- ping --------------------------------------------------------------------------------------


def cmd_ping(a):
    rpc = Rpc(a.port, a.data_dir)
    if not os.path.exists(os.path.join(a.data_dir, "token")):
        return 1
    _, err = rpc.try_call("info", [], timeout=3)
    return 0 if err is None else 1


# ---- run ---------------------------------------------------------------------------------------


def find_items(items, sids):
    """{label: item} for the three items the proof needs, by kind + session."""
    # Item kinds are snake_case (crates/roster/src/attention.rs:186-194, 212); approval/ask items carry
    # `session` = `SessionId.to_string()` (attention.rs:1256, 1311), the hyphenated uuid — the same
    # string `new_session` returns (`SessionId` is `#[serde(transparent)]` over `Uuid`, runtime/src/lib.rs:600).
    want = {"A": "approval", "B": "ask", "C": "approval"}
    out = {}
    for label, kind in want.items():
        for it in items:
            if it.get("kind") == kind and it.get("session") == sids[label]:
                out[label] = it
                break
    return out


def session_view(rpc, sid, step=None):
    loaded, err1 = rpc.try_call("load_session", [sid, None, None, None], step)
    queued, err2 = rpc.try_call("list_queued", [sid], step)
    return {"session": sid, "load_session": loaded, "load_session_error": err1, "list_queued": queued, "list_queued_error": err2}


def replies_in(view):
    """Every `[briefing reply]` owner text in a session: delivered history rows and queued steers."""
    found = []
    hist = ((view.get("load_session") or {}).get("history")) or []
    for e in hist:
        # HistoryEntry is `#[serde(tag = "role", rename_all = "snake_case")]` (crates/agent/src/lib.rs:4480):
        # a delivered steer is a `{"role": "user", "text": …}` row.
        if isinstance(e, dict) and e.get("role") == "user" and "[briefing reply]" in str(e.get("text", "")):
            found.append({"where": "history", "text": e.get("text")})
    # The forward is `OwnerSendInput` with the default `Delivery::Steer` (crates/briefing/src/live.rs,
    # crates/agent/src/lib.rs:484-490): injected after the current tool batch. Observed on the
    # integration run: C's turn is parked on its own pending approval, and the steer is held inside that
    # turn — in neither `list_queued` nor `load_session.queued` — until the batch ends; it lands as a
    # `user` history row then (D10: the briefing moves on; the agent's reply comes back later). The run
    # therefore resolves C's approval on the "screen" after the briefing and looks for the history row.
    for q in (view.get("list_queued") or []) + ((view.get("load_session") or {}).get("queued") or []):
        if isinstance(q, dict) and "[briefing reply]" in str(q.get("text", "")):
            found.append({"where": "queued", "id": q.get("id"), "text": q.get("text")})
    # The same queued steer shows in both `list_queued` and `load_session.queued`: count it once.
    seen, unique = set(), []
    for f in found:
        key = (f["where"], f.get("id") or f["text"])
        if key not in seen:
            seen.add(key)
            unique.append(f)
    return unique


def acks_in(view):
    hist = ((view.get("load_session") or {}).get("history")) or []
    return [e.get("text") for e in hist if isinstance(e, dict) and e.get("role") == "assistant" and str(e.get("text", "")).startswith("ack:")]


def current_item(state):
    items = state.get("items") or []
    c = state.get("cursor", 0)
    if 0 <= c < len(items) and items[c].get("state") == "current":
        return items[c]["item"]
    return None


def cmd_run(a):
    out = a.out
    steps_path = f"{out}-steps.jsonl"
    open(steps_path, "w").close()
    rpc = Rpc(a.port, a.data_dir, steps_path)
    results = []

    def check(name, ok, detail=""):
        results.append((name, ok, detail))
        print(f"{'PASS' if ok else 'FAIL'} {name}{' — ' + detail if detail else ''}", flush=True)

    info, err = rpc.try_call("info", [], "info")
    log(f"engine info: {json.dumps(info)[:300] if info else err}")

    # The provider row is written before boot; ask the engine to list its models so the catalog
    # knows `briefme/fake-1` (crates/agent/src/rpc_settings.rs:389-392). Verified: it answers with
    # `models: 1` for the keyless local row, and set_model then resolves `briefme/fake-1`.
    _, err = rpc.try_call("refresh_provider_models", ["briefme"], "refresh_provider_models")
    if err:
        log(f"refresh_provider_models failed (continuing; agent.model is set in config): {err}")

    # ---- 1. three sessions, three scripted owner messages -------------------------------------
    sids = {}
    for label, text in SESSIONS.items():
        sid = rpc.call("new_session", [], f"new_session {label}")
        sids[label] = sid
        _, err = rpc.try_call("set_model", [sid, a.model, True], f"set_model {label}")
        if err:
            log(f"set_model {label} failed (continuing on agent.model): {err}")
        rpc.call("send_input", [sid, text, [], None, None], f"send_input {label}")
        log(f"session {label} = {sid}: sent {text!r}")
        time.sleep(0.5)  # a stable attention order: A, then B, then C

    deadline = time.time() + a.items_timeout
    items, found = [], {}
    while time.time() < deadline:
        items = rpc.call("attention_list", [])
        found = find_items(items, sids)
        if len(found) == 3:
            break
        time.sleep(0.5)
    items = rpc.call("attention_list", [], "attention_list before")
    found = find_items(items, sids)
    save(f"{out}-attention-before.json", {"sessions": sids, "items": items})
    check("attention items appeared (2 approvals + 1 ask)", len(found) == 3, f"found {sorted(found)} of A,B,C in {len(items)} items")
    if len(found) < 3:
        for label, sid in sids.items():
            save(f"{out}-session-{label.lower()}.json", session_view(rpc, sid, f"diagnose session {label}"))
        log("not every item appeared; session dumps saved; see the fake model log for what it was asked")
        return 1
    ids = {label: it["id"] for label, it in found.items()}
    by_id = {v: k for k, v in ids.items()}

    # ---- 2. the briefing ------------------------------------------------------------------------
    step = rpc.call("briefing_start", [{"surface": "test", "aec": True, "resume": False}], "briefing_start")
    bid = step["state"]["id"]
    log(f"briefing {bid}: {len(step['state']['items'])} items, status {step['state']['status']}")
    answered = {}
    talks = 0
    undo_step = None
    for _ in range(20):
        st = step["state"]
        status = st.get("status")
        if status in ("done", "paused"):
            break
        if status == "awaiting_read_back":
            # Shell approvals carry risk `destructive` (crates/tools/src/shell.rs:272), so `allow` is
            # read back first (crates/briefing/src/engine.rs:988-997); confirm it.
            step = rpc.call("briefing_answer", [{"briefing": bid, "transcript": "yes", "source": "text"}], "briefing_answer yes (read-back)")
            continue
        cur = current_item(st)
        if cur is None:
            last = (st.get("said") or [{}])[-1]
            if last.get("kind") == "boundary":
                # Not expected with `walk_when_you_can: never`; end after the stopped lane.
                step = rpc.call("briefing_answer", [{"briefing": bid, "transcript": "no", "source": "text"}], "briefing_answer no (boundary)")
                continue
            step = rpc.call("briefing_next", [bid], "briefing_next")
            if current_item(step["state"]) is None and step["state"].get("status") not in ("done", "paused", "awaiting_read_back"):
                log("no current item and briefing_next moved nothing; stopping the walk")
                break
            continue
        answered[cur] = answered.get(cur, 0) + 1
        if answered[cur] > 4:
            log(f"item {cur} answered {answered[cur] - 1} times without moving on; stopping the walk")
            break
        label = by_id.get(cur)
        if label == "A":
            transcript = "allow"
        elif label == "B":
            transcript = "skip"
        elif label == "C" and talks < 2:
            transcript = TALK
        else:
            transcript = "skip"  # any other stopped item on the engine, or C a third time
        # `item` targets the answer explicitly (BriefingAnswer.item, crates/briefing/src/wire.rs:165);
        # `source: text` because a voice answer passes the self-echo guard (engine.rs:853) and "allow"
        # repeated back from "Allow or deny?" is not what this proof is about.
        step = rpc.call(
            "briefing_answer",
            [{"briefing": bid, "transcript": transcript, "source": "text", "item": cur}],
            f"briefing_answer {label or 'other'}: {transcript}",
        )
        if label == "C" and transcript == TALK:
            talks += 1
            if talks == 1:
                undo_step = rpc.call("briefing_undo", [bid], "briefing_undo")
                step = undo_step
    else:
        log("walk did not finish in 20 answers")

    # ---- 3. let the held action commit (undo window + the actor's tick) -------------------------
    log(f"waiting {a.undo_wait}s for the undo window")
    time.sleep(a.undo_wait)
    final = rpc.call("briefing_state", [bid], "briefing_state")
    blog = rpc.call("briefing_log", [bid], "briefing_log")

    # The engine acts asynchronously after the commit (approval resolve -> the shell runs -> the
    # fake model answers; the forward -> an owner turn on C); poll the outcome briefly.
    deadline = time.time() + a.effect_timeout
    after, view_c = [], {}
    while True:
        after = rpc.call("attention_list", [])
        view_c = session_view(rpc, sids["C"])
        a_gone = ids["A"] not in {i.get("id") for i in after}
        if a_gone or time.time() > deadline:
            break
        time.sleep(1)
    # The forward to C waits inside C's turn until its pending approval is answered (see replies_in):
    # answer it as the owner would on the screen, then the steer lands as a user row and C acks it.
    c_approval = found["C"].get("approval")
    if c_approval and not any(r["where"] == "history" for r in replies_in(view_c)):
        _, err = rpc.try_call("resolve_approval", [c_approval, "allow"], "resolve_approval C (screen)")
        if err:
            log(f"resolve_approval C failed: {err}")
        t_end = time.time() + a.effect_timeout
        while time.time() < t_end:
            view_c = session_view(rpc, sids["C"])
            if any(r["where"] == "history" for r in replies_in(view_c)):
                break
            time.sleep(1)
    # A delivered reply makes C answer `ack: …`; give it a moment so the transcript shows it.
    if any(r["where"] == "history" for r in replies_in(view_c)):
        t_end = time.time() + 10
        while not acks_in(view_c) and time.time() < t_end:
            time.sleep(1)
            view_c = session_view(rpc, sids["C"])
    after = rpc.call("attention_list", [], "attention_list after")
    view_c = session_view(rpc, sids["C"], "session C")
    save(f"{out}-attention-after.json", {"sessions": sids, "items": after})
    save(f"{out}-session-c.json", view_c)

    # ---- 4. verdicts ------------------------------------------------------------------------------
    after_ids = {i.get("id") for i in after}
    items_final = {b["item"]: b for b in final.get("items") or []} if final else {}
    check("approval A resolved (gone from attention)", ids["A"] not in after_ids, f"{ids['A']} briefed {items_final.get(ids['A'], {}).get('state')}")
    check(
        "ask B still present (skipped)",
        ids["B"] in after_ids and items_final.get(ids["B"], {}).get("state") == "skipped",
        f"{ids['B']} in attention: {ids['B'] in after_ids}, briefed {items_final.get(ids['B'], {}).get('state')}",
    )
    replies = replies_in(view_c)
    exact = [r for r in replies if str(r["text"]).strip() == REPLY]
    check(
        "session C got exactly one [briefing reply] turn",
        len(replies) == 1 and len(exact) == 1,
        f"{len(replies)} found ({', '.join(r['where'] for r in replies) or 'none'}); ack: {acks_in(view_c) or 'none yet'}",
    )
    undone = [h for h in (final or {}).get("heard") or [] if (h.get("outcome") or {}).get("kind") == "undone"]
    check("undo reverted the first talk-to-it", bool(undone), f"{len(undone)} undone outcome(s)")
    recap = (final or {}).get("recap")
    check("briefing status done with recap", bool(final) and final.get("status") == "done" and bool(recap), f"status {final.get('status') if final else None}; recap {recap.get('text') if recap else None!r}")

    render(f"{out}-proof.md", a, sids, ids, items, after, step, final, blog, view_c, replies, results)
    log(f"report: {out}-proof.md")
    return 0 if all(ok for _, ok, _ in results) else 1


# ---- report ------------------------------------------------------------------------------------


def md_cell(s):
    return str(s).replace("|", "\\|").replace("\n", " ")


def outcome_text(o):
    if not o:
        return "—"
    kind = o.get("kind")
    rest = ", ".join(f"{k}={v}" for k, v in o.items() if k != "kind")
    return f"{kind}" + (f" ({rest})" if rest else "")


def render(path, a, sids, ids, before, after, last_step, final, blog, view_c, replies, results):
    label_of = {v: k for k, v in ids.items()}
    after_ids = {i.get("id") for i in after}
    L = []
    L.append("# 248 Brief me — live proof on an isolated dev engine\n")
    L.append(f"Generated {time.strftime('%Y-%m-%d %H:%M:%S')} · data dir `{a.data_dir}` · model `{a.model}` · RPC `127.0.0.1:{a.port}`\n")
    L.append("## Verdicts\n")
    for name, ok, detail in results:
        L.append(f"- **{'PASS' if ok else 'FAIL'}** {name}" + (f" — {detail}" if detail else ""))
    L.append("")
    L.append("## Sessions\n")
    for k, sid in sids.items():
        L.append(f"- {k}: `{sid}` — `{SESSIONS[k]}` → item `{ids.get(k)}`")
    L.append("")
    if not final:
        L.append("_No final briefing state._\n")
    else:
        L.append(f"## Briefing `{final.get('id')}` — status `{final.get('status')}`, surface `{final.get('surface')}`, push_to_talk `{final.get('push_to_talk')}`\n")
        L.append("### Spoken (in order)\n")
        L.append("| seq | kind | item | sentence | refs | earcon | labels |")
        L.append("|---:|---|---|---|---|---|---|")
        for u in final.get("said") or []:
            item = u.get("item")
            tag = f"{label_of.get(item, '')} `{item}`" if item else ""
            for n, s in enumerate(u.get("sentences") or []):
                L.append(
                    "| {} | {} | {} | {} | {} | {} | {} |".format(
                        u.get("seq") if n == 0 else "",
                        u.get("kind") if n == 0 else "",
                        md_cell(tag) if n == 0 else "",
                        md_cell(s.get("text")),
                        md_cell(", ".join(s.get("refs") or [])),
                        (u.get("earcon") or "") if n == 0 else "",
                        md_cell(" · ".join(u.get("labels") or [])) if n == 0 else "",
                    )
                )
        L.append("")
        L.append("### Heard\n")
        L.append("| after seq | transcript | mapped label | action | confidence | classifier | outcome |")
        L.append("|---:|---|---|---|---:|---|---|")
        for h in final.get("heard") or []:
            m = h.get("answer") or {}
            L.append(
                "| {} | {} | {} | {} | {} | {} | {} |".format(
                    h.get("after_seq"),
                    md_cell(h.get("transcript")),
                    md_cell(m.get("label", "—")),
                    md_cell(m.get("action") or "—"),
                    f"{m['confidence']:.2f}" if isinstance(m.get("confidence"), (int, float)) else "—",
                    md_cell(m.get("classifier", "—")),
                    md_cell(outcome_text(h.get("outcome"))),
                )
            )
        L.append("")
        undone = [h for h in final.get("heard") or [] if (h.get("outcome") or {}).get("kind") == "undone"]
        L.append("### Undo\n")
        L.append(
            "\n".join(f"- after seq {h.get('after_seq')}: `{outcome_text(h.get('outcome'))}`" for h in undone) if undone else "- none recorded"
        )
        L.append(f"- held action pending at capture: `undo_until_ms = {final.get('undo_until_ms')}`\n")
        recap = final.get("recap")
        L.append("### Recap\n")
        if recap:
            L.append(f"> {recap.get('text')}\n")
            L.append(
                "acted {acted} · forwarded {forwarded} · later {later} · skipped {skipped} · needs screen {needs_screen} · "
                "answered elsewhere {answered_elsewhere} · failed {failed}\n".format(**{k: recap.get(k) for k in ("acted", "forwarded", "later", "skipped", "needs_screen", "answered_elsewhere", "failed")})
            )
        else:
            L.append("_none_\n")
    L.append("## Items before → after\n")
    briefed = {b["item"]: b for b in (final or {}).get("items") or []}
    L.append("| who | item | kind | lane | title | briefed state | in attention after |")
    L.append("|---|---|---|---|---|---|---|")
    for it in before:
        iid = it.get("id")
        L.append(
            "| {} | `{}` | {} | {} | {} | {} | {} |".format(
                label_of.get(iid, ""),
                md_cell(iid),
                it.get("kind"),
                it.get("lane"),
                md_cell(it.get("title")),
                (briefed.get(iid) or {}).get("state", "—"),
                "yes" if iid in after_ids else "**gone**",
            )
        )
    new_after = [i for i in after if i.get("id") not in {b.get("id") for b in before}]
    for it in new_after:
        L.append(f"| new | `{md_cell(it.get('id'))}` | {it.get('kind')} | {it.get('lane')} | {md_cell(it.get('title'))} | — | yes (new) |")
    L.append("")
    L.append("## Session C (talk to it)\n")
    if replies:
        for r in replies:
            L.append(f"- `{md_cell(r['text'])}` — {r['where']}")
    else:
        L.append("- no `[briefing reply]` row in history or queue")
    acks = acks_in(view_c)
    L.append(f"- assistant `ack:` replies: {', '.join(f'`{md_cell(x)}`' for x in acks) if acks else 'none'}")
    L.append(
        "- note: the `steer` forward waits inside C's turn while C's own approval is pending; the run "
        "then allows that approval as the owner would on screen, and `history` means the reply reached C.\n"
    )
    L.append("## Script log (`briefing_log`)\n")
    L.append("| seq | item | validator | text | refs |")
    L.append("|---:|---|---|---|---|")
    for r in blog or []:
        L.append(f"| {r.get('seq')} | {md_cell(r.get('item') or '')} | {r.get('validator')} | {md_cell(r.get('text'))} | {md_cell(', '.join(r.get('refs') or []))} |")
    L.append("")
    L.append(f"Evidence: `{a.out}-steps.jsonl`, `{a.out}-attention-before.json`, `{a.out}-attention-after.json`, `{a.out}-session-c.json`, `{a.out}-engine.log`, `{a.out}-fake-model.jsonl`.\n")
    with open(path, "w", encoding="utf-8") as f:
        f.write("\n".join(L))


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("ping", "run"):
        p = sub.add_parser(name)
        p.add_argument("--port", type=int, required=True)
        p.add_argument("--data-dir", required=True)
        if name == "run":
            p.add_argument("--out", default="/tmp/briefme-live", help="evidence prefix")
            p.add_argument("--model", default="briefme/fake-1")
            p.add_argument("--items-timeout", type=float, default=60)
            p.add_argument("--undo-wait", type=float, default=7, help="seconds; > briefing.undo_ms")
            p.add_argument("--effect-timeout", type=float, default=20)
    a = ap.parse_args()
    return cmd_ping(a) if a.cmd == "ping" else cmd_run(a)


if __name__ == "__main__":
    sys.exit(main())
