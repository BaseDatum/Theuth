#!/usr/bin/env python3
"""Startup benchmark for an ISOLATED theuth engine and app (design 254 §7). Read-only for the user's data: every run
uses a fresh temp data dir it created itself and a free loopback port, never ~/.theuth; it refuses a THEUTH_DATA_DIR
it did not create.

  scripts/startup-bench.py [path/to/t] [runs=10] [--json] [--seed sessions=N,messages=M,schedules=K]
                           [--app path/to/theuth-desktop] [--methods scripts/startup-methods.txt]

Engine (path A): for a first run (empty dir, every migration) and warm restarts of that dir it reports
  serving_ms  spawn -> the RPC port accepts a connection (design 254: "accepting connections")
  ready_ms    spawn -> startup.json says `ready` (every plugin started; deferred phases may still run, see `background`)
  phases      the median ms of every startup.json `done` entry
With `--seed`, the same on a data dir filled by `t bench seed` (N sessions of M messages, K schedules): generated,
never copied from a user.
`missing_later`: the RPC methods the engine serves at `ready`, compared with `--methods`: by default the committed
OpenRPC fixture (`crates/theuth/tests/fixtures/wire/openrpc-v1.json`, its owner-audience methods), else a text file
of `method:<name>` / `plugin:<name>` lines (`#` comments; `--write-methods` writes one from this engine). Any name
missing fails the run (exit 2).

App (paths B and C, `--app`): launches the desktop app hidden (`--autostart`) with THEUTH_STARTUP_TRACE=1 on its own
data dir and reads `<data_dir>/startup-app.json` (shell_ready, first-frame, last-session-visible, interactive, live).
Path B starts an engine first; path C lets the app start it. It never runs against the default data dir, but the
app's WebKit storage is per bundle id: do not run --app on a machine whose owner uses the same app build.

Rules (design 254 §7): one discarded warm-up, then `runs` warm launches; median, min, max; machine and load printed;
no thresholds here. Numbers are wall clock on a possibly busy machine: read the load average.
"""
import base64, json, os, platform, shutil, signal, socket, statistics, struct, subprocess, sys, tempfile, time

ARGS = [a for a in sys.argv[1:]]


def opt(name, default=None):
    if name in ARGS:
        i = ARGS.index(name)
        v = ARGS[i + 1] if i + 1 < len(ARGS) else default
        del ARGS[i : i + 2]
        return v
    return default


def flag(name):
    if name in ARGS:
        ARGS.remove(name)
        return True
    return False


AS_JSON = flag("--json")
WRITE_METHODS = flag("--write-methods")
SEED = opt("--seed")
APP = opt("--app")
METHODS = opt("--methods", os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "crates", "theuth", "tests", "fixtures", "wire", "openrpc-v1.json"))
T = ARGS[0] if ARGS else shutil.which("t") or sys.exit("no `t` binary given or on PATH")
RUNS = int(ARGS[1]) if len(ARGS) > 1 else 10
OURS: set[str] = set()  # data dirs this script created; nothing else is ever used


def log(*a):
    print(*a, file=sys.stderr if AS_JSON else sys.stdout, flush=True)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def engine_env(data_dir: str, port: int) -> dict:
    if data_dir not in OURS:
        sys.exit(f"refusing a data dir this script did not create: {data_dir}")
    env = {k: v for k, v in os.environ.items() if not k.startswith("THEUTH_")}
    env |= {"THEUTH_DATA_DIR": data_dir, "THEUTH_RPC__LISTEN": f"127.0.0.1:{port}", "THEUTH_SECRETS__KEY_STORE": "file"}
    return env


def read_status(data_dir: str) -> dict:
    try:
        with open(os.path.join(data_dir, "startup.json")) as f:
            return json.load(f)
    except (OSError, ValueError):
        return {}


# ---- a minimal RFC 6455 client: enough for one JSON-RPC call over the loopback socket ----
def ws_call(port: int, token: str, method: str, params=None, timeout=30.0):
    s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    try:
        key = base64.b64encode(os.urandom(16)).decode()
        s.sendall(
            (f"GET /?token={token} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
             f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nAuthorization: Bearer {token}\r\n\r\n").encode()
        )
        head = b""
        while b"\r\n\r\n" not in head:
            chunk = s.recv(4096)
            if not chunk:
                raise OSError("closed during handshake")
            head += chunk
        rest = head.split(b"\r\n\r\n", 1)[1]
        if b" 101 " not in head.split(b"\r\n", 1)[0]:
            raise OSError(head.split(b"\r\n", 1)[0].decode(errors="replace"))
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or []}).encode()
        mask = os.urandom(4)
        n = len(body)
        hdr = bytes([0x81]) + (bytes([0x80 | n]) if n < 126 else bytes([0x80 | 126]) + struct.pack(">H", n) if n < 65536 else bytes([0x80 | 127]) + struct.pack(">Q", n))
        s.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(body)))
        buf = rest

        def need(k):
            nonlocal buf
            while len(buf) < k:
                chunk = s.recv(65536)
                if not chunk:
                    raise OSError("closed")
                buf += chunk

        msg = b""
        while True:
            need(2)
            b0, b1 = buf[0], buf[1]
            ln, off = b1 & 0x7F, 2
            if ln == 126:
                need(4); ln = struct.unpack(">H", buf[2:4])[0]; off = 4
            elif ln == 127:
                need(10); ln = struct.unpack(">Q", buf[2:10])[0]; off = 10
            need(off + ln)
            payload, buf = buf[off : off + ln], buf[off + ln :]
            op = b0 & 0x0F
            if op in (0x1, 0x0):
                msg += payload
                if b0 & 0x80:
                    reply = json.loads(msg)
                    if reply.get("id") == 1:
                        return reply
                    msg = b""
            elif op == 0x8:
                raise OSError("server closed the socket")
    finally:
        s.close()


def served_names(port: int, data_dir: str) -> list[str]:
    token = open(os.path.join(data_dir, "token")).read().strip()
    names = set()
    doc = ws_call(port, token, "rpc.discover").get("result") or {}
    for m in doc.get("methods", []):
        names.add(f"method:{m.get('name')}")
    caps = ws_call(port, token, "rpc.capabilities").get("result") or {}
    for p in caps.get("plugins", []):
        names.add(f"plugin:{p.get('name') if isinstance(p, dict) else p}")
    return sorted(names)


def start_once(data_dir: str, want_names: bool = False) -> dict:
    port = free_port()
    env = engine_env(data_dir, port)
    null = subprocess.DEVNULL
    t0 = time.perf_counter()
    p = subprocess.Popen([T, "--headless"], env=env, stdin=null, stdout=null, stderr=null)
    serving = ready = float("nan")
    while p.poll() is None and time.perf_counter() - t0 < 600:
        if serving != serving:  # nan: not yet
            try:
                socket.create_connection(("127.0.0.1", port), timeout=0.05).close()
                serving = (time.perf_counter() - t0) * 1000
            except OSError:
                pass
        st = read_status(data_dir)
        if st.get("pid") == p.pid and st.get("state") == "ready" and serving == serving:
            ready = (time.perf_counter() - t0) * 1000
            break
        if st.get("pid") == p.pid and st.get("state") == "failed":
            break
        time.sleep(0.002)
    names = []
    if want_names and ready == ready:
        try:
            names = served_names(port, data_dir)
        except Exception as e:  # noqa: BLE001 - reported, not fatal for the timing
            log(f"    could not list served names: {e}")
    time.sleep(0.3)
    st = read_status(data_dir)
    phases = {d["phase"]: d["ms"] for d in st.get("done", [])} if st.get("pid") == p.pid else {}
    p.send_signal(signal.SIGTERM)
    try:
        p.wait(timeout=30)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    return {"serving_ms": serving, "ready_ms": ready, "phases": phases, "names": names}


def summary(runs: list[dict]) -> dict:
    out = {}
    for key in ("serving_ms", "ready_ms"):
        v = [r[key] for r in runs if r[key] == r[key]]
        out[key] = {"n": len(v), "median": round(statistics.median(v)), "min": round(min(v)), "max": round(max(v))} if v else None
    keys = set().union(*(r["phases"].keys() for r in runs)) if runs else set()
    out["phases"] = {k: round(statistics.median(r["phases"].get(k, 0) for r in runs)) for k in sorted(keys)}
    return out


def report(name: str, s: dict) -> None:
    for key in ("serving_ms", "ready_ms"):
        v = s[key]
        log(f"{name} {key}: " + (f"n={v['n']} median={v['median']} ms min={v['min']} max={v['max']}" if v else "never"))
    for k, v in sorted(s["phases"].items(), key=lambda kv: -kv[1])[:12]:
        log(f"    {k:28s} {v:6d} ms")


def new_dir(root: str, name: str) -> str:
    d = os.path.join(root, name)
    os.makedirs(d)
    OURS.add(d)
    return d


def seed(data_dir: str, spec: str) -> None:
    args = [T, "bench", "seed", "--data-dir", data_dir]
    for part in spec.split(","):
        k, _, v = part.partition("=")
        args += [f"--{k.strip()}", v.strip()]
    env = engine_env(data_dir, free_port())
    subprocess.run(args, env=env, check=True, stdout=subprocess.DEVNULL)


def check_missing(names: list[str]) -> list[str]:
    if WRITE_METHODS and not METHODS.endswith(".json"):
        with open(METHODS, "w") as f:
            f.write("# Methods and plugins an engine serves at `ready` (scripts/startup-bench.py --write-methods).\n")
            f.write("\n".join(names) + "\n")
        return []
    try:
        if METHODS.endswith(".json"):
            doc = json.load(open(METHODS))
            want = [f"method:{m['name']}" for m in doc.get("methods", []) if m.get("x-theuth-audience", "owner") == "owner"]
        else:
            want = [l.strip() for l in open(METHODS) if l.strip() and not l.startswith("#")]
    except (OSError, ValueError, KeyError):
        return []
    have = set(names)
    return [w for w in want if w not in have]


def app_once(data_dir: str, with_engine: bool) -> dict:
    port = free_port()
    env = engine_env(data_dir, port) | {"THEUTH_STARTUP_TRACE": "1", "THEUTH_NO_COMPANION": "1"}
    engine = None
    if with_engine:
        engine = subprocess.Popen([T, "--headless"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        while read_status(data_dir).get("state") != "ready" and engine.poll() is None:
            time.sleep(0.01)
    trace = os.path.join(data_dir, "startup-app.json")
    if os.path.exists(trace):
        os.remove(trace)
    t0 = time.time() * 1000
    app = subprocess.Popen([APP, "--autostart"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    marks = {}
    deadline = time.time() + 120
    while time.time() < deadline and app.poll() is None:
        try:
            marks = json.load(open(trace)).get("marks", {})
        except (OSError, ValueError):
            pass
        if "live" in marks and "interactive" in marks:
            break
        time.sleep(0.02)
    app.terminate()
    try:
        app.wait(timeout=30)
    except subprocess.TimeoutExpired:
        app.kill()
    if engine:
        engine.send_signal(signal.SIGTERM)
        engine.wait(timeout=30)
    return {k: v["epoch_ms"] - t0 for k, v in marks.items()}


root = tempfile.mkdtemp(prefix="theuth-startup-bench-")
result = {
    "machine": {"os": platform.platform(), "cores": os.cpu_count(), "load": round(os.getloadavg()[0], 1)},
    "binary": T,
}
code = 0
try:
    log(f"binary {T} · load {os.getloadavg()[0]:.1f} on {os.cpu_count()} cores · {platform.platform()} · data dir {root}")
    fresh = [start_once(new_dir(root, f"fresh-{i}")) for i in range(RUNS)]
    warm_dir = os.path.join(root, "fresh-0")
    start_once(warm_dir)  # discarded warm-up
    warm = [start_once(warm_dir, want_names=(i == 0)) for i in range(RUNS)]
    result["engine"] = {"first_run": summary(fresh), "warm": summary(warm)}
    report("first run (empty data dir)", result["engine"]["first_run"])
    report("warm restart (same data dir)", result["engine"]["warm"])
    names = warm[0]["names"] if warm else []
    missing = check_missing(names) if names else ["<could not list served names>"]
    result["missing_later"] = missing
    if missing:
        log(f"MISSING at ready: {', '.join(missing)}")
        code = 2
    if SEED:
        sd = new_dir(root, "seeded")
        seed(sd, SEED)
        start_once(sd)  # migrations and first open, discarded
        seeded = [start_once(sd) for _ in range(RUNS)]
        result["engine"]["seeded"] = summary(seeded) | {"spec": SEED}
        report(f"seeded ({SEED})", result["engine"]["seeded"])
    if APP:
        for path, with_engine in (("attach", True), ("spawn", False)):
            d = new_dir(root, f"app-{path}")
            app_once(d, with_engine)  # discarded warm-up
            runs = [app_once(d, with_engine) for _ in range(RUNS)]
            keys = set().union(*runs)
            result.setdefault("app", {})[path] = {
                k: {"median": round(statistics.median([r[k] for r in runs if k in r])), "n": sum(k in r for r in runs)} for k in sorted(keys)
            }
            log(f"app {path}: {json.dumps(result['app'][path])}")
finally:
    shutil.rmtree(root, ignore_errors=True)
if AS_JSON:
    print(json.dumps(result, indent=2))
sys.exit(code)
