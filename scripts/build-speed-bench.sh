#!/usr/bin/env bash
# Build-speed benchmark for design 253 (docs/design/253-build-speed.md). Read-only: it never starts,
# cancels or reruns a GitHub Actions run, and `units` / `shape` compile nothing.
#
#   scripts/build-speed-bench.sh ci [N]            per-job minutes of the last N finished Release runs
#   scripts/build-speed-bench.sh sccache <run-id>  cargo `Finished` times, sccache hits/misses and target-cache
#                                                  lines of every build job of one finished run
#   scripts/build-speed-bench.sh units             how many compilation units the usual cargo commands share
#                                                  (cargo --unit-graph; nothing is built)
#   scripts/build-speed-bench.sh shape             crate counts, duplicate versions, the workspace critical path
#
# Needs: gh (authenticated) for ci/sccache; python3; the rustup toolchain's cargo for units/shape.
set -euo pipefail
REPO="${THEUTH_GH_REPO:-BaseDatum/Theuth}"
cmd="${1:-}"; shift || true
tmp="$(mktemp -d "${TMPDIR:-/tmp}/build-speed-bench.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
cargo_bin() { rustup which cargo 2>/dev/null || command -v cargo; }

case "$cmd" in
  ci)
    n="${1:-10}"
    gh run list -R "$REPO" --workflow release.yml -L $((n * 3)) \
      --json databaseId,headBranch,conclusion,status,createdAt > "$tmp/runs.json"
    for id in $(python3 -c "import json; print('\n'.join(str(r['databaseId']) for r in json.load(open('$tmp/runs.json')) if r['status'] == 'completed'))" | head -n "$n"); do
      gh api "repos/$REPO/actions/runs/$id/jobs?per_page=100" > "$tmp/jobs_$id.json"
    done
    python3 - "$tmp" <<'PY'
import json, glob, os, sys
from datetime import datetime
tmp = sys.argv[1]
runs = {str(r["databaseId"]): r for r in json.load(open(f"{tmp}/runs.json"))}
cols = [("mac", "Build macOS"), ("lin-x64", "Build Linux (x86_64)"), ("lin-arm", "Build Linux (aarch64)"),
        ("win-x64", "Build Windows (x86_64)"), ("win-arm", "Build Windows (aarch64)"), ("ios", "Build iOS"),
        ("publish", "Sign, Publish")]
def mins(j):
    if not j.get("started_at") or not j.get("completed_at"): return None
    f = lambda s: datetime.fromisoformat(s.replace("Z", "+00:00"))
    return (f(j["completed_at"]) - f(j["started_at"])).total_seconds() / 60
print("run          ref                 result     " + " ".join(f"{c[0]:>8}" for c in cols))
for path in sorted(glob.glob(f"{tmp}/jobs_*.json"), reverse=True):
    rid = os.path.basename(path)[5:-5]; r = runs[rid]; jobs = json.load(open(path)).get("jobs", [])
    row = []
    for _, prefix in cols:
        j = next((j for j in jobs if j["name"].startswith(prefix)), None)
        m = mins(j) if j else None
        mark = "" if j and j["conclusion"] == "success" else "*"
        row.append(f"{m:.0f}{mark}" if m is not None else "-")
    print(f"{rid:<12} {r['headBranch'][:19]:<19} {(r['conclusion'] or '')[:10]:<10} " + " ".join(f"{x:>8}" for x in row))
print("minutes per job; * = job did not succeed (failed, cancelled or skipped)")
PY
    ;;
  sccache)
    run="${1:?usage: build-speed-bench.sh sccache <run-id>}"
    gh api "repos/$REPO/actions/runs/$run/jobs?per_page=100" > "$tmp/jobs.json"
    python3 -c "import json; [print(j['id'], j['name'].replace(' ','_')) for j in json.load(open('$tmp/jobs.json'))['jobs'] if j['name'].startswith('Build ') and j['conclusion'] in ('success','failure')]" > "$tmp/ids"
    while read -r id name; do
      gh api --allow-escape-sequences "repos/$REPO/actions/jobs/$id/logs" > "$tmp/log_$name.txt" 2>/dev/null || true
    done < "$tmp/ids"
    python3 - "$tmp" <<'PY'
import glob, os, re, sys
ansi = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
want = re.compile(r"Finished `|target/ cache (miss|save)|Restored target|Saved target|Cache hits \(Rust\)|Cache misses \(Rust\)"
                  r"|Cache hits rate \(Rust\)|Non-cacheable calls|Average compiler")
for path in sorted(glob.glob(f"{sys.argv[1]}/log_*.txt")):
    print("==", os.path.basename(path)[4:-4].replace("_", " "))
    for line in open(path, errors="replace"):
        line = ansi.sub("", line.rstrip("\n"))
        if want.search(line) and "echo" not in line:
            print("  ", re.sub(r"^\S+Z\s+", "", line.lstrip("\ufeff"))[:150].strip())
PY
    ;;
  units)
    cargo="$(cargo_bin)"
    export RUSTC_BOOTSTRAP=1 CARGO_TARGET_DIR="$tmp/target"   # --unit-graph is unstable; nothing is compiled
    ug() { out="$1"; shift; "$cargo" "$@" -Z unstable-options --unit-graph --locked > "$tmp/$out.json" 2>/dev/null; }
    ug build_theuth        build -p theuth
    ug build_workspace     build --workspace
    ug test_workspace      test --workspace --no-run
    ug test_agent          test -p agent --no-run
    ug test_tools          test -p tools --no-run
    ug release_full        build --release -p theuth
    ug release_lite        build --profile release-lite --no-default-features --features lite -p theuth
    ug release_lite_same   build --release --no-default-features --features lite -p theuth
    python3 - "$tmp" <<'PY'
import collections, hashlib, json, sys
sys.setrecursionlimit(1000000)
tmp = sys.argv[1]
def load(n): return json.load(open(f"{tmp}/{n}.json"))["units"]
# `cargo test` names the same dependency profile "test"; only these fields change what rustc produces
PROFILE_FIELDS = ("opt_level", "lto", "codegen_units", "debuginfo", "debug_assertions", "overflow_checks", "panic",
                  "strip", "incremental", "split_debuginfo", "rustflags")
def keys(units):
    memo = {}
    def k(i):
        if i in memo: return memo[i]
        u = units[i]; memo[i] = ""
        deps = sorted(k(d["index"]) for d in u["dependencies"])
        s = json.dumps([u["pkg_id"], u["target"]["name"], u["target"]["kind"], u["mode"], u.get("platform"),
                        sorted(u["features"]), {f: u["profile"].get(f) for f in PROFILE_FIELDS}, deps], sort_keys=True)
        memo[i] = hashlib.sha1(s.encode()).hexdigest(); return memo[i]
    return [k(i) for i in range(len(units))]
def libs(n):
    u = load(n); ks = keys(u)
    return {key: u[i] for i, key in enumerate(ks)
            if u[i]["mode"] == "build" and "custom-build" not in u[i]["target"]["kind"] and "bin" not in u[i]["target"]["kind"]}
dev = ["build_theuth", "build_workspace", "test_workspace", "test_agent", "test_tools"]
K = {n: libs(n) for n in dev + ["release_full", "release_lite", "release_lite_same"]}
print("library units per command:", {n: len(K[n]) for n in dev})
print("share of A's library units that B has already built (same unit hash, same target dir):")
for a in dev:
    print(f"  {a:<16}", "  ".join(f"{b}:{100 * len(set(K[a]) & set(K[b])) // len(K[a])}%" for b in dev if b != a))
union = set().union(*[set(K[n]) for n in dev])
crates = {(u["pkg_id"], u["target"]["name"]) for n in dev for u in K[n].values()}
print(f"distinct library units across the five dev commands: {len(union)} for {len(crates)} crates "
      f"({len(union) / len(crates):.2f} builds per crate; 1.00 is the floor)")
for lite in ("release_lite", "release_lite_same"):
    shared = len(set(K[lite]) & set(K["release_full"]))
    print(f"{lite}: {shared} of {len(K[lite])} library units reusable from the full release build")
PY
    ;;
  shape)
    "$(cargo_bin)" metadata --format-version 1 --locked > "$tmp/meta.json"
    python3 - "$tmp" <<'PY'
import collections, json, sys
sys.setrecursionlimit(100000)
m = json.load(open(f"{sys.argv[1]}/meta.json"))
pk = {p["id"]: p for p in m["packages"]}; ws = set(m["workspace_members"])
nodes = {n["id"]: n for n in m["resolve"]["nodes"]}
names = collections.defaultdict(set)
for p in pk.values(): names[p["name"]].add(p["version"])
dups = {n: v for n, v in names.items() if len(v) > 1}
print(f"packages {len(pk)}; workspace crates {len(ws)}; crate names with more than one version {len(dups)} "
      f"(extra copies {sum(len(v) - 1 for v in dups.values())})")
print("proc-macro crates", sum(1 for p in pk.values() if any("proc-macro" in t["kind"] for t in p["targets"])),
      "; crates with a build script", sum(1 for p in pk.values() if any("custom-build" in t["kind"] for t in p["targets"])),
      "; crates with `links`", sum(1 for p in pk.values() if p.get("links")))
def deps(i):
    return [d["pkg"] for d in nodes[i]["deps"] if any((k["kind"] or "normal") in ("normal", "build") for k in d["dep_kinds"])]
memo = {}
def chain(i):
    if i in memo: return memo[i]
    memo[i] = []
    best = max((chain(d) for d in deps(i) if d in ws), key=len, default=[])
    memo[i] = [pk[i]["name"]] + best; return memo[i]
for root in ("theuth", "desktop"):
    i = next(i for i in ws if pk[i]["name"] == root); c = chain(i)
    print(f"{root}: longest chain of workspace crates = {len(c)}: " + " -> ".join(c))
PY
    ;;
  *)
    sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
