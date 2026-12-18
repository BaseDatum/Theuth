#!/usr/bin/env bash
# Print sccache's stats and warn (never fail) when the Rust hit rate is below a floor (design 253 row 0.5).
#
# A cold cache — a toolchain bump, a profile edit, a version bump that reaches half the workspace —
# used to be noticed days later from job times. This turns it into a `::warning::` annotation on the
# run the same day. Always exits 0.
#
#   scripts/ci-sccache-report.sh            # floor 80 %
#   SCCACHE_MIN_RUST_HIT_RATE=90 scripts/ci-sccache-report.sh
#
# Reads the "Cache hits (Rust)" / "Cache misses (Rust)" rows of `sccache --show-stats`
# (sccache 0.20/0.21). No rows, or no Rust compilations, is reported as a notice, not a warning.
set -uo pipefail

MIN="${SCCACHE_MIN_RUST_HIT_RATE:-80}"
LABEL="${SCCACHE_REPORT_LABEL:-${GITHUB_JOB:-local}}"

if ! command -v sccache >/dev/null 2>&1; then
  echo "::notice::sccache not on PATH; no hit-rate check ($LABEL)"
  exit 0
fi

STATS="$(sccache --show-stats 2>&1)" || {
  echo "::notice::sccache --show-stats failed; no hit-rate check ($LABEL)"
  printf '%s\n' "$STATS"
  exit 0
}

# Rows look like "Cache hits (Rust)                  2282"; take the last integer on the row.
row() { printf '%s\n' "$STATS" | awk -v k="$1" 'index($0, k) == 1 { n = $NF } END { if (n ~ /^[0-9]+$/) print n; else print 0 }'; }
HITS="$(row 'Cache hits (Rust)')"
MISSES="$(row 'Cache misses (Rust)')"
TOTAL=$((HITS + MISSES))

if [[ "$TOTAL" -eq 0 ]]; then
  echo "::notice::sccache saw no cacheable Rust compilations ($LABEL); no hit-rate check"
  exit 0
fi

RATE=$((HITS * 100 / TOTAL))
echo "sccache Rust hit rate ($LABEL): ${RATE}% (${HITS} hits / ${MISSES} misses; floor ${MIN}%)"
if [[ "$RATE" -lt "$MIN" ]]; then
  echo "::warning title=sccache cold::sccache cold: Rust hit rate ${RATE}% (${HITS}/${TOTAL}) in ${LABEL}, below ${MIN}%. A toolchain, profile or workspace-version change probably reset the cache keys (design 253 §2.3)."
fi
exit 0
