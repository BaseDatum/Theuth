#!/usr/bin/env bash
# Build and run the `t` bin-test that exports the wire contract (bindings/).
#
# On macOS arm64 the debug `t` test executable is large enough (>2 GB with its debug map and
# symbol table) that its segments reach into the dyld shared region at 0x180000000 and it aborts
# at launch with "dyld cache '(null)' not loaded: syscall to map cache into shared region failed".
# Stripping symbols (`strip`) shrinks __LINKEDIT back under the line; `strip -S` alone leaves the
# non-debug symbol table intact and still overflows. Elsewhere the binary runs as built.
set -euo pipefail
out=$(cargo test -p theuth --bin t --no-run 2>&1) || { printf '%s\n' "$out" >&2; exit 1; }
bin=$(printf '%s\n' "$out" | sed -n 's/.*Executable unittests src\/main.rs (\(.*\))$/\1/p' | tail -1)
if [ -z "$bin" ] || [ ! -x "$bin" ]; then
    printf '%s\n' "$out" >&2
    echo "wire-schema: could not find the t test executable in cargo output" >&2
    exit 1
fi
if [ "$(uname -s)" = "Darwin" ]; then
    strip "$bin" 2>/dev/null || true
    codesign -f -s - "$bin" 2>/dev/null || true
fi
exec "$bin" --quiet export_bindings
