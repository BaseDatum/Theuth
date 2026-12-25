#!/usr/bin/env bash
# Verify T-854 release split-debuginfo configuration, Linux split helper, workflow wiring,
# and symbolication docs without cutting a release or invoking a heavy cargo build.
#
#   scripts/tests/release-debuginfo-test.sh   prints one `ok:` per check; any failure exits 1
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# 1. Cargo.toml [profile.release] emits workspace line tables, packs split debuginfo,
#    strips symbols from the shipped binary, keeps third-party deps at debug = false,
#    and keeps release-lite at debug = false + strip = "symbols".
python3 - "$ROOT/Cargo.toml" <<'PY' || fail "Cargo.toml release profile check"
import sys, tomllib

with open(sys.argv[1], "rb") as f:
    doc = tomllib.load(f)

rel = doc["profile"]["release"]
assert rel.get("strip") == "symbols", f"profile.release.strip={rel.get('strip')!r}, want 'symbols'"
assert rel.get("debug") == "line-tables-only", f"profile.release.debug={rel.get('debug')!r}, want 'line-tables-only'"
assert rel.get("split-debuginfo") == "packed", f"profile.release.split-debuginfo={rel.get('split-debuginfo')!r}, want 'packed'"
assert rel.get("codegen-units") == 1, f"profile.release.codegen-units={rel.get('codegen-units')!r}, want 1"

deps = rel.get("package", {}).get("*", {})
assert deps.get("debug") is False, f"profile.release.package.*.debug={deps.get('debug')!r}, want False"
assert deps.get("codegen-units") == 16, f"profile.release.package.*.codegen-units={deps.get('codegen-units')!r}, want 16"

lite = doc["profile"]["release-lite"]
assert lite.get("strip") == "symbols", f"profile.release-lite.strip={lite.get('strip')!r}, want 'symbols'"
assert lite.get("debug") is False, f"profile.release-lite.debug={lite.get('debug')!r}, want False"
PY
echo "ok: Cargo.toml [profile.release] and [profile.release-lite] debuginfo + strip settings"

# 2. Workflow checks: release.yml & warm-cache.yml do not force CARGO_PROFILE_RELEASE_DEBUG: '0',
#    keep THEUTH_BUILD_LITE: 'false', archive debuginfo for all 5 native targets, and upload them
#    to the GitHub Release without changing updater artefact names or latest.json logic.
python3 - "$ROOT/.github/workflows/release.yml" "$ROOT/.github/workflows/warm-cache.yml" <<'PY' || fail "workflow check"
import sys

rel_text = open(sys.argv[1], encoding="utf-8").read()
warm_text = open(sys.argv[2], encoding="utf-8").read()

assert "CARGO_PROFILE_RELEASE_DEBUG" not in rel_text, "release.yml must not force CARGO_PROFILE_RELEASE_DEBUG"
assert "CARGO_PROFILE_RELEASE_DEBUG" not in warm_text, "warm-cache.yml must not force CARGO_PROFILE_RELEASE_DEBUG"
assert "THEUTH_BUILD_LITE: 'false'" in rel_text, "release.yml must keep THEUTH_BUILD_LITE: 'false'"

expected_assets = [
    "t-aarch64-apple-darwin-debuginfo.tar.zst",
    "t-x86_64-unknown-linux-gnu-debuginfo.tar.zst",
    "t-aarch64-unknown-linux-gnu-debuginfo.tar.zst",
    "t-x86_64-pc-windows-msvc-debuginfo.zip",
    "t-aarch64-pc-windows-msvc-debuginfo.zip",
]
for asset in expected_assets:
    assert asset in rel_text, f"release.yml missing expected debuginfo asset reference: {asset}"

assert "pattern: debuginfo-*" in rel_text, "publish job must download debuginfo-* artifacts"
assert "target/release/debuginfo/t-*-debuginfo.*" in rel_text, "publish job must attach debuginfo archives to GitHub Release"
assert "/usr/bin/dwarfdump --uuid" in rel_text, "release.yml must call /usr/bin/dwarfdump --uuid (avoid Homebrew dwarfdump shadowing)"
assert "tar -L --no-xattrs" in rel_text, "release.yml must pass -L to tar so Cargo's t.dSYM symlink is dereferenced"
assert "CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO" in warm_text, "warm-cache.yml must stay in sync with Linux split-debuginfo=off"
PY
echo "ok: release.yml and warm-cache.yml debuginfo archive, upload, and cache parity"

# 3. scripts/split-linux-debuginfo.sh exists, is executable, runs --only-keep-debug BEFORE
#    --strip-all and --add-gnu-debuglink, and leaves the unstripped input untouched.
HELPER="$ROOT/scripts/split-linux-debuginfo.sh"
[[ -x "$HELPER" ]] || fail "missing executable $HELPER"

mkdir -p "$T/bin" "$T/work"
LOG="$T/objcopy.log"
cat >"$T/bin/fake-objcopy" <<SH
#!/usr/bin/env bash
set -euo pipefail
echo "\$*" >> "$LOG"
case "\$1" in
  --only-keep-debug)
    printf 'DEBUGINFO:%s\n' "\$(cat "\$2")" > "\$3"
    ;;
  --strip-all)
    printf 'STRIPPED:%s\n' "\$(cat "\$2")" > "\$2.tmp"
    mv "\$2.tmp" "\$2"
    ;;
  --add-gnu-debuglink=*)
    link="\${1#--add-gnu-debuglink=}"
    [[ -f "\$link" ]] || { echo "debuglink target missing: \$link" >&2; exit 1; }
    printf 'LINK:%s:%s\n' "\$(basename "\$link")" "\$(cat "\$2")" > "\$2.tmp"
    mv "\$2.tmp" "\$2"
    ;;
  *)
    echo "unexpected objcopy args: \$*" >&2
    exit 1
    ;;
esac
SH
chmod +x "$T/bin/fake-objcopy"

printf 'UNSTRIPPED-ELF-PAYLOAD' > "$T/work/t"
chmod 755 "$T/work/t"
OBJCOPY="$T/bin/fake-objcopy" "$HELPER" "$T/work/t" "$T/work/t.stripped" "$T/work/t.debug" >/dev/null

[[ "$(cat "$T/work/t")" == "UNSTRIPPED-ELF-PAYLOAD" ]] || fail "split-linux-debuginfo.sh mutated the unstripped input"
[[ "$(cat "$T/work/t.debug")" == "DEBUGINFO:UNSTRIPPED-ELF-PAYLOAD" ]] || fail "t.debug did not capture unstripped input"
[[ "$(cat "$T/work/t.stripped")" == "LINK:t.debug:STRIPPED:UNSTRIPPED-ELF-PAYLOAD" ]] || fail "t.stripped was not stripped + debuglinked"
[[ -x "$T/work/t.stripped" ]] || fail "t.stripped is not executable"
[[ ! -x "$T/work/t.debug" ]] || fail "t.debug should not be executable (0644)"

# Verify exact call order: only-keep-debug -> strip-all -> add-gnu-debuglink
LINES=()
while IFS= read -r line; do LINES+=("$line"); done < "$LOG"
[[ ${#LINES[@]} -eq 3 ]] || fail "expected 3 objcopy calls, got ${#LINES[@]}"
[[ "${LINES[0]}" == --only-keep-debug\ * ]] || fail "call 1 was '${LINES[0]}', want --only-keep-debug"
[[ "${LINES[1]}" == --strip-all\ * ]] || fail "call 2 was '${LINES[1]}', want --strip-all"
[[ "${LINES[2]}" == --add-gnu-debuglink=* ]] || fail "call 3 was '${LINES[2]}', want --add-gnu-debuglink=..."
echo "ok: scripts/split-linux-debuginfo.sh extracts before strip, attaches gnu-debuglink, leaves input intact"

# 4. Linux packaging scripts wire split-linux-debuginfo.sh and stage t.stripped.
for script in "$ROOT/scripts/package-linux.sh" "$ROOT/scripts/stage-linux.sh"; do
  grep -q 'CARGO_PROFILE_RELEASE_STRIP=none' "$script" || fail "$script missing CARGO_PROFILE_RELEASE_STRIP=none"
  grep -q 'CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off' "$script" || fail "$script missing CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off"
  grep -q 'split-linux-debuginfo.sh' "$script" || fail "$script missing split-linux-debuginfo.sh call"
  grep -q 't.stripped' "$script" || fail "$script must stage t.stripped"
done
echo "ok: scripts/package-linux.sh and scripts/stage-linux.sh wire Linux split debuginfo"

# 5. docs/release/symbolicate.md exists, covers all three platforms, and has no emoji.
DOC="$ROOT/docs/release/symbolicate.md"
[[ -s "$DOC" ]] || fail "missing $DOC"
for needle in "atos" "lldb" "dSYM" "addr2line" "gdb" ".debug" ".pdb" "t-aarch64-apple-darwin-debuginfo.tar.zst" "t-x86_64-unknown-linux-gnu-debuginfo.tar.zst" "t-x86_64-pc-windows-msvc-debuginfo.zip"; do
  grep -qF -- "$needle" "$DOC" || fail "$DOC missing expected documentation token: $needle"
done
python3 - "$DOC" <<'PY' || fail "emoji check"
import sys, unicodedata
text = open(sys.argv[1], encoding="utf-8").read()
for i, ch in enumerate(text):
    cp = ord(ch)
    if (0x1F300 <= cp <= 0x1FAFF) or (0x2600 <= cp <= 0x27BF) or cp == 0xFE0F:
        raise AssertionError(f"emoji/pictograph U+{cp:04X} ({ch!r}) at index {i}")
PY
echo "ok: docs/release/symbolicate.md covers macOS, Linux, and Windows with no emoji"

echo "all ok"
