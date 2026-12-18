#!/usr/bin/env python3
"""briefme-fake-model — the scripted model of the 248 "Brief me" live proof.

A stdlib-only OpenAI-compatible server (`GET /v1/models`, `POST /v1/chat/completions`, streaming
SSE and non-streaming) that the isolated dev engine reaches as the keyless custom provider
`briefme` (`providers.yaml`). Each owner message below is answered with one scripted tool call, so
real attention items appear on the engine:

  BRIEFME approval   -> `shell` {"command": "touch <work>/formatted"}         (held for approval)
  BRIEFME ask        -> `ask_user` with one question and two options        (an ask item)
  BRIEFME second     -> `shell` {"command": "touch <work>/build-debug.stamp"} (held for approval)

A turn whose newest owner text carries `[briefing reply] <text>` (the briefing's talk-to-it
forward) is answered `ack: <text>`; a request that already carries a tool result for this turn, or
any other request (no tools, or no trigger), gets plain text. One JSON line per request goes to
`--log` (a summary, not the whole body: the tool schemas are large).

    scripts/briefme-proof/briefme-fake-model.py --port 18248 [--log FILE] [--work DIR] [--model fake-1]

Tool names / argument shapes are the engine's own: `shell` = `tools::shell::ShellArgs`
(crates/tools/src/shell.rs:26, NAME at :271), `ask_user` = `tools::ask::AskArgs` / `Question` /
`Choice` (crates/tools/src/ask.rs:520, :49, :37; NAME at :530).
"""
import argparse
import json
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

REPLY_RE = re.compile(r"\[briefing reply\]\s*(.+)")
USAGE = {"prompt_tokens": 37, "completion_tokens": 7, "total_tokens": 44}


def text_of(content):
    """A message's text: a plain string, or the `text` parts of a content array."""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        return "".join(p.get("text", "") for p in content if isinstance(p, dict) and isinstance(p.get("text"), str))
    return ""


def tool_names(body):
    names = []
    for t in body.get("tools") or []:
        if isinstance(t, dict):
            fn = t.get("function") if isinstance(t.get("function"), dict) else t
            if isinstance(fn.get("name"), str):
                names.append(fn["name"])
    return names


def plan(body, work):
    """What to answer: ("tool", name, args) or ("text", text), plus a short reason."""
    msgs = [m for m in body.get("messages") or [] if isinstance(m, dict)]
    roles = [m.get("role") for m in msgs]
    last_user = max((i for i, r in enumerate(roles) if r == "user"), default=-1)
    last_assistant = max((i for i, r in enumerate(roles) if r == "assistant"), default=-1)
    tools = tool_names(body)

    # The talk-to-it forward: any owner text since the model last spoke. A steer may land after a
    # tool result, so look at every message after the last assistant message, newest first.
    for m in reversed(msgs[last_assistant + 1:]):
        if m.get("role") in ("user", "tool"):
            hit = REPLY_RE.search(text_of(m.get("content")))
            if hit:
                said = hit.group(1).strip().splitlines()[0].strip()
                return ("text", f"ack: {said}"), "briefing reply"

    answered = any(r == "tool" for r in roles[last_user + 1:])
    if answered:
        return ("text", "Done — the tool finished; nothing else to do."), "tool result"

    text = text_of(msgs[last_user].get("content")) if last_user >= 0 else ""
    if "BRIEFME approval" in text and "shell" in tools:
        return ("tool", "shell", {"command": f"touch {work}/formatted"}), "approval"
    if "BRIEFME second" in text and "shell" in tools:
        return ("tool", "shell", {"command": f"touch {work}/build-debug.stamp"}), "second"
    if "BRIEFME ask" in text and "ask_user" in tools:
        return (
            "tool",
            "ask_user",
            {
                "questions": [
                    {
                        "id": "build_profile",
                        "question": "Which build profile should the nightly use?",
                        "options": [
                            {"label": "Debug profile", "description": "Faster build, slower binary."},
                            {"label": "Release profile", "description": "Slower build, the shipped binary."},
                        ],
                        "recommended": 1,
                    }
                ]
            },
        ), "ask"
    if any(k in text for k in ("BRIEFME approval", "BRIEFME second", "BRIEFME ask")):
        # A trigger without the tool it needs: say so, so the proof log shows why no item appeared.
        return ("text", f"fake model: no matching tool offered (tools: {', '.join(tools) or 'none'})"), "trigger without tool"
    return ("text", "ok."), "plain"


def chunk(model, choices, usage=None):
    obj = {"id": "chatcmpl-briefme", "object": "chat.completion.chunk", "created": int(time.time()), "model": model, "choices": choices}
    if usage:
        obj["usage"] = usage
    return f"data: {json.dumps(obj)}\n\n"


def sse_body(model, reply, call_id):
    if reply[0] == "text":
        parts = [
            chunk(model, [{"index": 0, "delta": {"role": "assistant", "content": reply[1]}, "finish_reason": None}]),
            chunk(model, [{"index": 0, "delta": {}, "finish_reason": "stop"}]),
        ]
    else:
        _, name, args = reply
        call = {"index": 0, "id": call_id, "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}
        parts = [
            chunk(model, [{"index": 0, "delta": {"role": "assistant", "tool_calls": [call]}, "finish_reason": None}]),
            chunk(model, [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]),
        ]
    parts.append(chunk(model, [], USAGE))
    parts.append("data: [DONE]\n\n")
    return "".join(parts)


def json_body(model, reply, call_id):
    if reply[0] == "text":
        message, finish = {"role": "assistant", "content": reply[1]}, "stop"
    else:
        _, name, args = reply
        message = {
            "role": "assistant",
            "content": None,
            "tool_calls": [{"id": call_id, "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}],
        }
        finish = "tool_calls"
    return json.dumps(
        {
            "id": "chatcmpl-briefme",
            "object": "chat.completion",
            "created": int(time.time()),
            "model": model,
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": USAGE,
        }
    )


class Server(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, addr, opts):
        super().__init__(addr, Handler)
        self.opts = opts
        self.lock = threading.Lock()
        self.calls = 0


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # quiet: the JSONL log is the record
        pass

    def send(self, status, ctype, body):
        data = body.encode()
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        if ctype.startswith("text/event-stream"):
            self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        self.wfile.write(data)

    def record(self, row):
        log = self.server.opts.log
        if not log:
            return
        with self.server.lock, open(log, "a", encoding="utf-8") as f:
            f.write(json.dumps(row) + "\n")

    def do_GET(self):
        if self.path.rstrip("/").endswith("/models"):
            model = self.server.opts.model
            self.send(200, "application/json", json.dumps({"object": "list", "data": [{"id": model, "object": "model", "owned_by": "briefme"}]}))
        else:
            self.send(404, "text/plain", "not found")

    def do_POST(self):
        if not self.path.rstrip("/").endswith("/chat/completions"):
            self.send(404, "text/plain", "not found")
            return
        try:
            n = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(n) or b"{}")
        except (ValueError, json.JSONDecodeError) as e:
            self.send(400, "application/json", json.dumps({"error": {"message": f"bad body: {e}"}}))
            return
        opts = self.server.opts
        with self.server.lock:
            self.server.calls += 1
            call_id = f"briefme_{self.server.calls}"
        reply, why = plan(body, opts.work)
        msgs = body.get("messages") or []
        last_user = next((text_of(m.get("content")) for m in reversed(msgs) if isinstance(m, dict) and m.get("role") == "user"), "")
        self.record(
            {
                "at_ms": int(time.time() * 1000),
                "stream": bool(body.get("stream")),
                "model": body.get("model"),
                "messages": len(msgs),
                "tools": len(tool_names(body)),
                "last_user": last_user[-300:],
                "why": why,
                "reply": {"tool": reply[1], "args": reply[2]} if reply[0] == "tool" else {"text": reply[1]},
            }
        )
        model = body.get("model") or opts.model
        if body.get("stream"):
            self.send(200, "text/event-stream", sse_body(model, reply, call_id))
        else:
            self.send(200, "application/json", json_body(model, reply, call_id))


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--log", default="", help="append one JSON line per chat request here")
    ap.add_argument("--work", default="/tmp/briefme-dev/work", help="directory the scripted shell commands touch")
    ap.add_argument("--model", default="fake-1", help="the id /v1/models lists")
    opts = ap.parse_args()
    srv = Server((opts.host, opts.port), opts)
    print(f"briefme-fake-model on http://{opts.host}:{opts.port}/v1/ (model {opts.model})", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        srv.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
