# Build cache: how local builds share compiled work

Design 253 row 0.6. This page covers local builds on a developer machine. CI has its own cache, sccache
on Wasabi, set up in `.github/workflows/release.yml`.

## For agent briefs

> Build through the justfile: `just build -p <crate>`, `just test …`, or `eval "$(just build-env)"` once
> in your shell and then plain `cargo`. That environment routes rustc through the shared sccache, so a
> fresh worktree reuses what other worktrees compiled. Don't set your own `RUSTC_WRAPPER`, `SCCACHE_*` or
> `CARGO_INCREMENTAL=1`, and don't call the mbx cargo shim directly. Keep your own `CARGO_TARGET_DIR`
> per worktree. The cache sits one level below the target directory, so the target directory doesn't
> need to be shared.

## How it works

Each `cargo` that a `just` recipe runs (directly or from a script it calls) gets this environment from the
top of `justfile`:

| Variable | Value | Why |
|---|---|---|
| `PATH` | the rustup toolchain's `bin` first | the real `cargo`, not the mbx shim (see below) |
| `RUSTC_WRAPPER` | `sccache` | every rustc call goes through the cache |
| `CMAKE_C_COMPILER_LAUNCHER`, `CMAKE_CXX_COMPILER_LAUNCHER` | `sccache` | C/C++ built by `cmake`-based build scripts too |
| `SCCACHE_DIR` | `<cache dir>/theuth-sccache` (`~/Library/Caches/theuth-sccache` on macOS) | one cache per user, shared by every checkout |
| `SCCACHE_CACHE_SIZE` | `80G` | LRU-evicted above that |
| `SCCACHE_SERVER_PORT` | `4227` | theuth's own server, so it never lands on a default sccache server (4226, 10 GiB) another project started |
| `SCCACHE_BASEDIRS` | this checkout's root (`justfile_directory()`) | paths are hashed relative to the checkout, so worktree B hits what worktree A compiled |
| `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS` | `CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH` | crates that bake those paths in with `env!` stay per checkout, so no crate gets another checkout's path |
| `CARGO_INCREMENTAL` | `0` | sccache can't cache incremental units, so with incremental on, our own crates would never hit |

Every value yields to the same variable if it's already in the environment. It's all off when sccache
isn't installed, when `CI` is set (the workflows configure their own), or with `THEUTH_SCCACHE=0`.
`RUSTC_WRAPPER= just build` runs one build without a wrapper. `just build-env` prints the environment as
`export` lines. `just sccache-stats` shows hits, misses and cache size, and `just sccache-stats --zero`
resets the counters. sccache 0.21 or newer is required for per-compile basedirs and the verbatim
env-deps list: `brew install sccache` or `cargo install sccache --locked`.

The server reads `SCCACHE_DIR` and `SCCACHE_CACHE_SIZE` when it starts, and it stops after 10 idle
minutes. After you change either one, run `SCCACHE_SERVER_PORT=4227 sccache --stop-server`.
`SCCACHE_BASEDIRS` is read on every compile, so each worktree sends its own root.

### Why the basedir is the checkout root, not `~/Develop/skymoore`

sccache strips the longest basedir prefix from the paths it hashes. With `~/Develop/skymoore` as the
basedir, `theuth-wt/a/crates/wire/src/lib.rs` and `theuth-wt/b/crates/wire/src/lib.rs` still differ, and
nothing is shared. Measured on two copies of the same crate: with the parent directory as the basedir,
the second copy had 0 hits; with each copy's own root, it hit. The cargo target directory is added as a
basedir automatically, so separate target directories share too.

### What it can't cache

sccache never caches build scripts and binaries (`crate-type bin`), proc-macros, `cdylib`s, or anything
rustc links. That's about 500 calls per full build, and they're the floor of a warm build. Cargo still
runs every build script in a fresh target directory. Design 253 §2.3 has the numbers.

## sccache and mbx: which wrapper wins

mbx (mr_boxington) is still configured in `mise.toml`. Its `cargo` shim comes first on an interactive
shell's PATH, so plain `cargo` in a terminal goes through mbx. The two don't stack:

- **In `just` recipes and `eval "$(just build-env)"` shells**, the toolchain's `cargo` comes before the
  shim on PATH, so mbx never runs and sccache does the caching.
- **If something calls the mbx shim with `RUSTC_WRAPPER` set**, mbx steps aside and prints
  `RUSTC_WRAPPER is already set to sccache; deferring to it, so this build is not cached`. rustc then
  goes through mbx's pass-through shim to sccache, and only sccache caches.
- **Plain `cargo` in a shell with no `RUSTC_WRAPPER`** uses mbx, as before.

Whether mbx stays in `mise.toml` is the owner's call, based on `scripts/build-speed-local-bench.sh`.

## Measuring it

`scripts/build-speed-local-bench.sh [crate]` (default `wire`) creates two fresh detached worktrees. In
each, it times `cargo build -p <crate>` from a fresh target directory: plain, plain in the other
worktree, sccache cold, sccache warm in the other worktree, an edit-and-rebuild, and mbx when installed.
The sccache rows use a private cache and port, so the real cache stays untouched. It waits for the
machine gate before every row. For the design 253 §7 cold-worktree number, run it on an idle machine:
`BENCH_JOBS=8 scripts/build-speed-local-bench.sh theuth`.
