#!/usr/bin/env bash
# Build and run the `t` bin-test that exports the wire contract (bindings/).
#
# On macOS arm64 the debug `t` test executable is large enough (>2 GB with its debug map) that
# its segments reach into the dyld shared region at 0x180000000 and it aborts at launch with
# "dyld cache '(null)' not loaded: syscall to map cache into shared region failed". Stripping the
# debug-map stabs (`strip -S`, symbols stay, so panics still name functions) brings it back
# under the line. When the mapped segments still exceed 2 GiB (millions of global symbols in
# __LINKEDIT), the symbol table goes too (`strip`): the export does not need it, only backtraces
# lose function names. Elsewhere the binary runs as built.
set -euo pipefail
out=$(cargo test -p theuth --bin t --no-run 2>&1) || { printf '%s\n' "$out" >&2; exit 1; }
bin=$(printf '%s\n' "$out" | sed -n 's/.*Executable unittests src\/main.rs (\(.*\))$/\1/p' | tail -1)
if [ -z "$bin" ] || [ ! -x "$bin" ]; then
    printf '%s\n' "$out" >&2
    echo "wire-schema: could not find the t test executable in cargo output" >&2
    exit 1
fi
if [ "$(uname -s)" = "Darwin" ]; then
    strip -S "$bin" 2>/dev/null || true
    mapped=$(size -m "$bin" | awk '/^Segment __(TEXT|DATA_CONST|DATA|LINKEDIT):/ {s += $3} END {print s + 0}')
    if [ "$mapped" -gt 2147483648 ]; then
        strip "$bin" 2>/dev/null || true
    fi
    codesign -f -s - "$bin" 2>/dev/null || true
fi
exec "$bin" --quiet export_bindings
