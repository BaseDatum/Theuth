#!/usr/bin/env bash
# Design 253 §7, the local timings: what a fresh worktree costs with and without a compilation cache.
#
#   scripts/build-speed-local-bench.sh [crate]        default crate: wire (78 units, ~10 s cold at 4 jobs)
#
# Makes two fresh detached worktrees (A, B) of BENCH_REF and times `cargo build -p <crate> --locked`
# (dev profile, CARGO_INCREMENTAL=0) with a fresh target directory per row:
#
#   plain   A          no wrapper, cold                     the baseline
#   plain   B          no wrapper, another worktree         cold again: target dirs share nothing
#   sccache A          empty private cache                  cold + the cost of filling the cache
#   sccache B          the cache A filled                   the headline: a new worktree with a warm cache
#   sccache B edit     touch the crate's lib.rs, rebuild    the edit loop
#   mbx     A, B       the mbx cargo shim (when installed)  mbx's global store: NOT isolated, may be warm
#
# The sccache rows use a private cache directory and server port under BENCH_ROOT, so they neither read
# nor fill the real ~/Library/Caches/theuth-sccache (justfile) and never touch a running server.
# Results: a table on stdout and BENCH_ROOT/results.tsv. `units` counts cargo's "Compiling" lines, which include
# units sccache served; rust_hits/rust_misses are sccache's (build scripts, proc-macros and bins are never cached).
#
# Environment:
#   BENCH_REF       commit to build (default HEAD of this checkout)
#   BENCH_ROOT      scratch directory (default /tmp/theuth-local-bench.<pid>); removed at the end unless KEEP=1
#   BENCH_JOBS      CARGO_BUILD_JOBS (default 8, as in §7; use 4 when the machine is shared)
#   BENCH_MBX       1 = add the mbx rows when mbx is installed (default 1), 0 = skip them
#   BENCH_PORT      sccache server port for the private cache (default 4239)
#   BENCH_NO_GATE   1 = skip the machine gate below
#   KEEP            1 = keep worktrees, targets and the private cache for inspection
#
# Machine gate (333's shared-build rule), checked before every row: fewer than 3 cargo processes,
# more than 60 GiB free on /, and (macOS) memory_pressure at least 20 % free. Polls every 60 s.
set -euo pipefail

CRATE="${1:-wire}"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REF="${BENCH_REF:-$(git -C "$REPO" rev-parse HEAD)}"
ROOT="${BENCH_ROOT:-/tmp/theuth-local-bench.$$}"
JOBS="${BENCH_JOBS:-8}"
PORT="${BENCH_PORT:-4239}"
WANT_MBX="${BENCH_MBX:-1}"

now() { perl -MTime::HiRes=time -e 'printf "%.1f\n", time'; }
log() { printf '[bench] %s\n' "$*" >&2; }

gate() {
    [ "${BENCH_NO_GATE:-0}" = "1" ] && return 0
    while :; do
        local n free mem
        n=$(pgrep -x cargo | wc -l | tr -d ' ')
        free=$(df -k / | awk 'NR==2 {printf "%d", $4/1048576}')
        mem=100
        if command -v memory_pressure >/dev/null 2>&1; then
            mem=$(memory_pressure | tail -1 | grep -Eo '[0-9]+' | tail -1)
        fi
        if [ "$n" -lt 3 ] && [ "$free" -gt 60 ] && [ "$mem" -ge 20 ]; then return 0; fi
        log "waiting: $n cargo processes, ${free} GiB free, ${mem}% memory free"
        sleep 60
    done
}

# The toolchain rust-toolchain.toml selects, called directly (as the justfile does): no mbx shim on the plain rows.
TOOLCHAIN_BIN="$(dirname "$(cd "$REPO" && rustup which cargo)")"
SCCACHE="$(command -v sccache || true)"
MBX_CARGO=""
if [ "$WANT_MBX" = "1" ] && command -v mbx >/dev/null 2>&1; then
    for c in "$HOME/Library/Application Support/mbx/bin/cargo" "${XDG_DATA_HOME:-$HOME/.local/share}/mbx/bin/cargo"; do
        [ -x "$c" ] && MBX_CARGO="$c" && break
    done
fi
[ -n "$SCCACHE" ] || log "sccache not installed: the sccache rows are skipped (brew install sccache)"

mkdir -p "$ROOT"
WT_A="$ROOT/wt-a"
WT_B="$ROOT/wt-b"
RESULTS="$ROOT/results.tsv"

cleanup() {
    if [ -n "$SCCACHE" ]; then SCCACHE_SERVER_PORT="$PORT" "$SCCACHE" --stop-server >/dev/null 2>&1 || true; fi
    if [ "${KEEP:-0}" = "1" ]; then log "kept $ROOT"; return; fi
    git -C "$REPO" worktree remove --force "$WT_A" >/dev/null 2>&1 || true
    git -C "$REPO" worktree remove --force "$WT_B" >/dev/null 2>&1 || true
    rm -rf "$ROOT"
}
trap cleanup EXIT

log "ref $REF, crate $CRATE, $JOBS jobs, scratch $ROOT"
git -C "$REPO" worktree add --detach "$WT_A" "$REF" >/dev/null 2>&1
git -C "$REPO" worktree add --detach "$WT_B" "$REF" >/dev/null 2>&1
printf 'row\tworktree\twall_s\tunits\trust_hits\trust_misses\ttarget\n' >"$RESULTS"

# run <row> <worktree dir> <target dir> <mode: plain|sccache|mbx>
run() {
    local row="$1" wt="$2" target="$3" mode="$4" t0 t1 out compiled hits="-" misses="-" size
    gate
    out="$ROOT/$(echo "$row" | tr ' ' '-').log"
    local -a envs=(
        "PATH=$TOOLCHAIN_BIN:$PATH" "CARGO_TARGET_DIR=$target" "CARGO_BUILD_JOBS=$JOBS"
        "CARGO_INCREMENTAL=0" "RUSTC_WRAPPER=" "CMAKE_C_COMPILER_LAUNCHER=" "CMAKE_CXX_COMPILER_LAUNCHER="
        "SCCACHE_BASEDIRS=" "SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS="
    )
    local cargo="cargo"
    case "$mode" in
        sccache)
            envs+=("RUSTC_WRAPPER=$SCCACHE" "CMAKE_C_COMPILER_LAUNCHER=$SCCACHE" "CMAKE_CXX_COMPILER_LAUNCHER=$SCCACHE"
                "SCCACHE_BASEDIRS=$wt" "SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH")
            "$SCCACHE" --zero-stats >/dev/null 2>&1
            ;;
        mbx)
            # The shim must win on PATH and must not see a wrapper (mbx defers to RUSTC_WRAPPER).
            cargo="$MBX_CARGO"
            ;;
    esac
    log "$row ($wt)"
    t0=$(now)
    (cd "$wt" && env "${envs[@]}" "$cargo" build -p "$CRATE" --locked >"$out" 2>&1) || { log "$row failed, see $out"; tail -20 "$out" >&2; exit 1; }
    t1=$(now)
    compiled=$(grep -c '^ *Compiling ' "$out" || true)
    if [ "$mode" = "sccache" ]; then
        local stats
        stats="$("$SCCACHE" --show-stats)"
        hits=$(awk '/^Cache hits \(Rust\)/ {print $NF}' <<<"$stats"); hits="${hits:-0}"
        misses=$(awk '/^Cache misses \(Rust\)/ {print $NF}' <<<"$stats"); misses="${misses:-0}"
    fi
    size=$(du -sh "$target" 2>/dev/null | cut -f1)
    printf '%s\t%s\t%.1f\t%s\t%s\t%s\t%s\n' "$row" "$(basename "$wt")" "$(echo "$t1 - $t0" | bc)" "$compiled" "$hits" "$misses" "$size" >>"$RESULTS"
}

run "plain A" "$WT_A" "$ROOT/t-plain-a" plain
run "plain B" "$WT_B" "$ROOT/t-plain-b" plain

if [ -n "$SCCACHE" ]; then
    export SCCACHE_DIR="$ROOT/sccache" SCCACHE_CACHE_SIZE="20G" SCCACHE_SERVER_PORT="$PORT"
    "$SCCACHE" --stop-server >/dev/null 2>&1 || true
    "$SCCACHE" --start-server >/dev/null
    run "sccache A cold" "$WT_A" "$ROOT/t-sccache-a" sccache
    run "sccache B warm" "$WT_B" "$ROOT/t-sccache-b" sccache
    lib="$WT_B/crates/$CRATE/src/lib.rs"
    # shellcheck disable=SC2012 # a crate dir of plain .rs names
    [ -f "$lib" ] || lib="$(ls "$WT_B/crates/$CRATE/src/"*.rs | head -1)"
    touch "$lib"
    run "sccache B edit" "$WT_B" "$ROOT/t-sccache-b" sccache
    unset SCCACHE_DIR SCCACHE_CACHE_SIZE SCCACHE_SERVER_PORT
fi

if [ -n "$MBX_CARGO" ]; then
    run "mbx A" "$WT_A" "$ROOT/t-mbx-a" mbx
    run "mbx B" "$WT_B" "$ROOT/t-mbx-b" mbx
fi

echo
echo "crate $CRATE at $(git -C "$REPO" rev-parse --short "$REF"), CARGO_BUILD_JOBS=$JOBS, $(rustc -V 2>/dev/null)${SCCACHE:+, $("$SCCACHE" --version)}"
column -t -s $'\t' "$RESULTS"
if [ "${KEEP:-0}" = "1" ]; then echo "results: $RESULTS"; fi
