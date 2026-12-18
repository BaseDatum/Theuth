#!/usr/bin/env python3
"""Startup probe for an ISOLATED theuth engine (design 254 §7). Read-only for the user's data:
it runs `t --headless` on a fresh temp data dir and a free loopback port, never on ~/.theuth.

  scripts/startup-bench.py [path/to/t] [runs=10]

Prints, for a first run (empty dir, all migrations) and for warm restarts of that dir, the time from
spawn to the RPC port accepting a connection, plus the per-phase ms the engine wrote to startup.json
(design 222). Numbers are wall-clock on a possibly busy machine: read the load average it prints.
"""
import json, os, shutil, signal, socket, statistics, subprocess, sys, tempfile, time

T = sys.argv[1] if len(sys.argv) > 1 else shutil.which("t") or sys.exit("no `t` binary given or on PATH")
RUNS = int(sys.argv[2]) if len(sys.argv) > 2 else 10


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def start_once(data_dir: str) -> tuple[float, dict]:
    port = free_port()
    env = {k: v for k, v in os.environ.items() if not k.startswith("THEUTH_")}
    env |= {"THEUTH_DATA_DIR": data_dir, "THEUTH_RPC__LISTEN": f"127.0.0.1:{port}", "THEUTH_SECRETS__KEY_STORE": "file"}
    null = subprocess.DEVNULL
    t0 = time.perf_counter()
    p = subprocess.Popen([T, "--headless"], env=env, stdin=null, stdout=null, stderr=null)
    ready = float("nan")
    while p.poll() is None and time.perf_counter() - t0 < 120:
        try:
            socket.create_connection(("127.0.0.1", port), timeout=0.05).close()
            ready = (time.perf_counter() - t0) * 1000
            break
        except OSError:
            time.sleep(0.002)
    time.sleep(0.4)  # let the reporter write the final record
    try:
        phases = {d["phase"]: d["ms"] for d in json.load(open(os.path.join(data_dir, "startup.json")))["done"]}
    except (OSError, ValueError, KeyError):
        phases = {}
    p.send_signal(signal.SIGTERM)
    try:
        p.wait(timeout=20)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
    return ready, phases


def report(name: str, runs: list[tuple[float, dict]]) -> None:
    ms = [r for r, _ in runs]
    print(f"{name}: n={len(ms)} median={statistics.median(ms):.0f} ms min={min(ms):.0f} max={max(ms):.0f}")
    keys = set().union(*(p.keys() for _, p in runs))
    med = {k: statistics.median(p.get(k, 0) for _, p in runs) for k in keys}
    for k, v in sorted(med.items(), key=lambda kv: -kv[1])[:10]:
        print(f"    {k:24s} {v:6.0f} ms")


root = tempfile.mkdtemp(prefix="theuth-startup-bench-")
try:
    print(f"binary {T} · load {os.getloadavg()[0]:.1f} on {os.cpu_count()} cores · data dir {root}")
    fresh = []
    for i in range(RUNS):
        d = os.path.join(root, f"fresh-{i}")
        os.makedirs(d)
        fresh.append(start_once(d))
    warm_dir = os.path.join(root, "fresh-0")
    report("first run (empty data dir)", fresh)
    report("warm restart (same data dir)", [start_once(warm_dir) for _ in range(RUNS)])
finally:
    shutil.rmtree(root, ignore_errors=True)
